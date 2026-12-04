use alloc::{
    collections::BTreeMap,
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use core::{
    arch::asm,
    ptr::{slice_from_raw_parts, slice_from_raw_parts_mut},
    str,
};

use goethite_abi::{
    Fd, ForkFlags, ID_UNCHANGED, IpcControlCommand, IpcFlags, MMAP_NO_FD, MemoryMapFlags,
    MemoryProtection, MemorySyncFlags, MessageFlags, MessageQueueStat, PosixErrno, REBOOT_MAGIC1,
    REBOOT_MAGIC2, RebootCommand, SharedMemoryAttachFlags, SharedMemoryStat, Syscall, SyscallOps,
    SyscallResult, WaitOptions, WaitStatus, WaitTarget,
};
use goethite_config::TIMER_FREQUENCY_HZ;
use goethite_fs::{
    error::FsError,
    path::Path,
    types::{AccessRequest, FileMode, FileType},
    vfs::{FileSystem, OpenFlags},
};
use goethite_riscv64::{
    registers::{Registers, csr::Time},
    sbi::srst::{ResetReason, ResetType},
};
use goethite_sync::SpinLock;

use crate::{
    fs::{FileDescriptor, VFS},
    ipc::{
        message::{MAX_MESSAGE_SIZE, Message, MessageId, MessageQueueAttrs, MessageQueueCommand},
        shared_memory::{SharedMemoryAttrs, SharedMemoryCommand, SharedMemoryId},
    },
    mm::stack::Stack,
    proc::{
        BlockReason, CURRENT_TASK, Task, TaskId, TaskStatus, alloc_task_group_id, alloc_task_id,
        credential::{Credential, Gid, Uid},
        dealloc_task_group_id, dealloc_task_id,
        exec::load_task_image,
        schedule::SCHEDULER,
    },
};

/// `sstatus.SUM`（bit 18）：允许 S-mode 临时访问 U=1 的用户态页。
const SSTATUS_SUM: usize = 1 << 18;

/// RAII 守卫：构造时置位 `sstatus.SUM`，析构时清除，用于内核安全读写用户态缓冲区。
pub struct UserAccessGuard;

impl UserAccessGuard {
    #[inline]
    pub fn enter() -> Self {
        unsafe {
            asm!("csrs sstatus, {}", in(reg) SSTATUS_SUM, options(nomem, nostack));
        }
        Self
    }
}

impl Drop for UserAccessGuard {
    #[inline]
    fn drop(&mut self) {
        unsafe {
            asm!("csrc sstatus, {}", in(reg) SSTATUS_SUM, options(nomem, nostack));
        }
    }
}

fn fs_error_to_errno(err: FsError) -> PosixErrno {
    PosixErrno::from(err.errno() as i64)
}

fn current_task_id() -> SyscallResult<TaskId> {
    (*CURRENT_TASK.current()).ok_or(PosixErrno::ESRCH)
}

fn current_credential() -> SyscallResult<Credential> {
    let tid = current_task_id()?;
    let sched = SCHEDULER.lock();
    let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
    Ok(task.credential)
}

/// 按 POSIX 进程级语义更新当前任务所属线程组（同 `tgid`）的全部任务凭据。
fn update_credential(f: impl FnOnce(&mut Credential) -> SyscallResult<()>) -> SyscallResult<()> {
    let tid = current_task_id()?;
    let mut sched = SCHEDULER.lock();
    let (tgid, mut cred) = {
        let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
        (task.task_group_id, task.credential)
    };
    f(&mut cred)?;
    for task in sched.tasks.values_mut() {
        if task.task_group_id == tgid {
            task.credential = cred;
        }
    }
    Ok(())
}

#[inline]
fn parse_optional_uid(raw: u32) -> Option<Uid> {
    (raw != ID_UNCHANGED).then_some(Uid(raw))
}

#[inline]
fn parse_optional_gid(raw: u32) -> Option<Gid> {
    (raw != ID_UNCHANGED).then_some(Gid(raw))
}

/// 词法规范化绝对路径为分量切片（跳过 `.`，回退 `..`）。
fn normalize_components(path: &str) -> SyscallResult<Vec<&str>> {
    if !path.starts_with('/') {
        return Err(PosixErrno::EINVAL);
    }
    let mut parts = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    Ok(parts)
}

fn join_components(parts: &[&str]) -> String {
    if parts.is_empty() {
        return String::from("/");
    }
    let mut out = String::new();
    for part in parts {
        out.push('/');
        out.push_str(part);
    }
    out
}

/// 校验路径所有祖先目录的遍历（`x`）权限。
fn check_ancestors_exec(components: &[&str], cred: &Credential) -> SyscallResult<()> {
    if cred.is_root() || components.is_empty() {
        return Ok(());
    }
    for depth in 0..components.len() {
        let prefix = join_components(&components[..depth]);
        let stat = VFS.stat(&Path::new(&prefix)).map_err(fs_error_to_errno)?;
        if stat.mode.file_type() != FileType::DIRECTORY {
            return Err(PosixErrno::ENOTDIR);
        }
        if !stat.check_access(
            cred.effective_uid.0,
            cred.effective_gid.0,
            AccessRequest::EXECUTE,
        ) {
            return Err(PosixErrno::EACCES);
        }
    }
    Ok(())
}

fn open_file(fd: usize) -> SyscallResult<FileDescriptor> {
    let tid = current_task_id()?;
    let sched = SCHEDULER.lock();
    let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
    task.fd(fd).ok_or(PosixErrno::EBADF)
}

/// 单次 `wait` / `wait_pid` 尝试的结果。
enum WaitAttempt {
    /// 找到已退出的子任务（按 `options.no_wait()` 决定是否回收）。
    Reaped { tid: usize, status: WaitStatus },
    /// 置位 `WNOHANG` 且匹配子任务仍在运行。
    NoHang,
    /// 匹配子任务仍在运行，已将当前任务转入 [`TaskStatus::Blocking`] 等待唤醒。
    Blocked,
}

/// 按 Linux `waitpid(2)` 语义尝试等待子任务退出；若需阻塞则将当前任务置为
/// [`TaskStatus::Blocking(BlockReason::WaitChild(target))`]。
fn try_wait_child(target: WaitTarget, options: WaitOptions) -> SyscallResult<WaitAttempt> {
    let self_tid = current_task_id()?;
    let mut sched = SCHEDULER.lock();
    let (caller_cred, caller_pgid) = {
        let caller = sched.task(self_tid).ok_or(PosixErrno::ESRCH)?;
        (caller.credential, caller.process_group_id)
    };

    let mut matched_any = false;
    let mut zombie: Option<(TaskId, i32)> = None;

    match target {
        WaitTarget::Task(target_id) => {
            if target_id == self_tid.0 {
                return Err(PosixErrno::ECHILD);
            }
            let tid = TaskId(target_id);
            match sched.task(tid) {
                None => return Err(PosixErrno::ECHILD),
                Some(t) if !caller_cred.can_access_task(&t.credential) => {
                    return Err(PosixErrno::EPERM);
                }
                Some(t) if t.parent_id.is_some() && t.parent_id != Some(self_tid) => {
                    return Err(PosixErrno::ECHILD);
                }
                Some(t) => {
                    matched_any = true;
                    if matches!(t.status, TaskStatus::Zombie) {
                        zombie = Some((tid, t.exit_code.unwrap_or(0)));
                    }
                }
            }
        }
        WaitTarget::Any | WaitTarget::CurrentProcessGroup | WaitTarget::ProcessGroup(_) => {
            for t in sched.tasks() {
                if t.task_id == self_tid || !caller_cred.can_access_task(&t.credential) {
                    continue;
                }
                if t.parent_id.is_some() && t.parent_id != Some(self_tid) {
                    continue;
                }
                let pgid_match = match target {
                    WaitTarget::Any => true,
                    WaitTarget::CurrentProcessGroup => t.process_group_id == caller_pgid,
                    WaitTarget::ProcessGroup(pgid) => t.process_group_id == pgid,
                    WaitTarget::Task(_) => unreachable!(),
                };
                if !pgid_match {
                    continue;
                }
                matched_any = true;
                if matches!(t.status, TaskStatus::Zombie) {
                    zombie = Some((t.task_id, t.exit_code.unwrap_or(0)));
                    break;
                }
            }
        }
    }

    if let Some((ztid, code)) = zombie {
        if !options.no_wait() {
            sched.remove_task(ztid);
            drop(sched);
            dealloc_task_id(ztid);
        }
        return Ok(WaitAttempt::Reaped {
            tid: ztid.0,
            status: WaitStatus::exited(code),
        });
    }

    if !matched_any {
        return Err(PosixErrno::ECHILD);
    }

    if options.no_hang() {
        return Ok(WaitAttempt::NoHang);
    }

    sched.block_task(self_tid, BlockReason::WaitChild(target));
    Ok(WaitAttempt::Blocked)
}

/// 将当前任务置入定时休眠阻塞态；返回 `Ok(true)` 表示已阻塞，`Ok(false)` 表示时长为 0 仅需让出 CPU。
fn try_sleep_current(duration: core::time::Duration) -> SyscallResult<bool> {
    let tid = current_task_id()?;
    let total_ns = (duration.as_secs() as u128)
        .saturating_mul(1_000_000_000)
        .saturating_add(duration.subsec_nanos() as u128);
    if total_ns == 0 {
        return Ok(false);
    }
    let ticks = (total_ns.saturating_mul(TIMER_FREQUENCY_HZ as u128)).div_ceil(1_000_000_000);
    let ticks = u64::try_from(ticks).unwrap_or(u64::MAX);
    let wake_at = Time::read().saturating_add(ticks);

    let mut sched = SCHEDULER.lock();
    sched.block_task(tid, BlockReason::Sleep { wake_at });
    sched.arm_next_timer();
    Ok(true)
}

fn encode_result<T>(result: SyscallResult<T>, ok_val: impl FnOnce(T) -> i64) -> u64 {
    match result {
        Ok(v) => ok_val(v) as u64,
        Err(errno) => (-i64::from(errno)) as u64,
    }
}

pub struct SyscallHandler;

impl SyscallOps for SyscallHandler {
    fn open(path: &str, flags: u32, mode: u16) -> SyscallResult<Fd> {
        let cred = current_credential()?;
        let open_flags = OpenFlags::from(flags);
        let components = normalize_components(path)?;
        check_ancestors_exec(&components, &cred)?;

        match VFS.stat(&Path::new(path)) {
            Ok(stat) => {
                if open_flags.create() && open_flags.exclusive() {
                    return Err(PosixErrno::EEXIST);
                }
                let req = AccessRequest {
                    read: open_flags.can_read(),
                    write: open_flags.can_write() || open_flags.truncate(),
                    execute: false,
                };
                if !stat.check_access(cred.effective_uid.0, cred.effective_gid.0, req) {
                    return Err(PosixErrno::EACCES);
                }
            }
            Err(FsError::NotFound) => {
                if !open_flags.create() {
                    return Err(PosixErrno::ENOENT);
                }
                let parent = join_components(&components[..components.len().saturating_sub(1)]);
                let pstat = VFS.stat(&Path::new(&parent)).map_err(fs_error_to_errno)?;
                if !pstat.check_access(
                    cred.effective_uid.0,
                    cred.effective_gid.0,
                    AccessRequest::WRITE_EXECUTE,
                ) {
                    return Err(PosixErrno::EACCES);
                }
            }
            Err(err) => return Err(fs_error_to_errno(err)),
        }

        let file = FileDescriptor::open(path, open_flags, FileMode::from(mode))
            .map_err(fs_error_to_errno)?;
        let tid = current_task_id()?;
        let sched = SCHEDULER.lock();
        let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
        Ok(task.alloc_fd(file))
    }

    fn close(fd: usize) -> SyscallResult<()> {
        let tid = current_task_id()?;
        let mut sched = SCHEDULER.lock();
        let task = sched.task_mut(tid).ok_or(PosixErrno::ESRCH)?;
        task.close_fd(fd).ok_or(PosixErrno::EBADF)?;
        Ok(())
    }

    fn read(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
        let file = open_file(fd)?;
        if !file.flags().can_read() {
            return Err(PosixErrno::EBADF);
        }
        file.read(buf).map_err(fs_error_to_errno)
    }

    fn write(fd: usize, buf: &[u8]) -> SyscallResult<usize> {
        let file = open_file(fd)?;
        if !file.flags().can_write() {
            return Err(PosixErrno::EBADF);
        }
        file.write(buf).map_err(fs_error_to_errno)
    }

    fn stat(fd: usize) -> SyscallResult<i32> {
        let file = open_file(fd)?;
        file.stat().map_err(fs_error_to_errno)?;
        Ok(0)
    }

    fn file_stat(path: &str) -> SyscallResult<i32> {
        let cred = current_credential()?;
        let components = normalize_components(path)?;
        check_ancestors_exec(&components, &cred)?;
        VFS.stat(&Path::new(path)).map_err(fs_error_to_errno)?;
        Ok(0)
    }

    fn fork(flags: ForkFlags, user_sp: usize, entry: usize, arg: usize) -> SyscallResult<usize> {
        // 同一线程组（share_tgid）必须共享同一虚拟地址空间（share_vm）。
        if flags.share_tgid() && !flags.share_vm() {
            return Err(PosixErrno::EINVAL);
        }

        let parent_tid = current_task_id()?;
        let (
            parent_tgid,
            parent_pgid,
            parent_vm,
            parent_fds,
            parent_stack,
            parent_priority,
            parent_context,
            parent_cred,
        ) = {
            let sched = SCHEDULER.lock();
            let parent = sched.task(parent_tid).ok_or(PosixErrno::ESRCH)?;
            (
                parent.task_group_id,
                parent.process_group_id,
                Arc::clone(&parent.memory_set),
                Arc::clone(&parent.files),
                parent.stack.clone(),
                parent.priority,
                parent.context.clone(),
                parent.credential,
            )
        };

        // 1. 地址空间与 tgid：共享或按 COW 克隆。
        let (child_vm, child_tgid, allocated_new_tgid) = if flags.share_vm() {
            let tgid = if flags.share_tgid() {
                parent_tgid
            } else {
                alloc_task_group_id().ok_or(PosixErrno::EAGAIN)?
            };
            (parent_vm, tgid, !flags.share_tgid())
        } else {
            let cow_ms = parent_vm
                .lock()
                .fork_cow()
                .map_err(|_| PosixErrno::ENOMEM)?;
            let tgid = cow_ms.task_group_id;
            (Arc::new(SpinLock::new(cow_ms)), tgid, false)
        };

        // 2. 分配子任务 tid。
        let Some(child_tid) = alloc_task_id(child_tgid) else {
            if allocated_new_tgid {
                dealloc_task_group_id(child_tgid);
            }
            return Err(PosixErrno::EAGAIN);
        };

        // 3. 文件描述符表：共享同一表或克隆独立副本。
        let child_fds = if flags.share_files() {
            parent_fds
        } else {
            let cloned = parent_fds.lock().clone();
            Arc::new(SpinLock::new(cloned))
        };

        // 4. 内核栈：共享或分配独立栈。
        let child_stack = if flags.share_stack() {
            parent_stack
        } else {
            Stack::try_new().map_err(|_| PosixErrno::ENOMEM)?
        };

        // 5. 构造子任务上下文。
        let mut child_context = parent_context;
        child_context.satp = child_vm.lock().satp();
        if user_sp != 0 {
            child_context.registers.sp = user_sp as u64;
        }
        if entry != 0 {
            child_context.sepc = entry as u64;
            child_context.registers.a0 = arg as u64;
        } else {
            child_context.registers.a0 = 0;
        }

        let child_task = Task {
            task_id: child_tid,
            task_group_id: child_tgid,
            parent_id: Some(parent_tid),
            process_group_id: parent_pgid,
            exit_code: None,
            parent: None,
            children: Vec::new(),
            memory_set: child_vm,
            status: TaskStatus::Ready,
            files: child_fds,
            priority: parent_priority,
            stack: child_stack,
            context: child_context,
            credential: parent_cred,
        };

        SCHEDULER.lock().insert_task(child_task);
        Ok(child_tid.0)
    }

    fn execve(path: &str, args: &[&str], env: &[(&str, &str)]) -> SyscallResult<i32> {
        let tid = current_task_id()?;
        let cred = current_credential()?;
        let components = normalize_components(path)?;
        check_ancestors_exec(&components, &cred)?;

        let stat = VFS.stat(&Path::new(path)).map_err(fs_error_to_errno)?;
        if stat.mode.file_type() != FileType::REGULAR {
            return Err(PosixErrno::EACCES);
        }
        if !stat.check_access(
            cred.effective_uid.0,
            cred.effective_gid.0,
            AccessRequest::EXECUTE,
        ) {
            return Err(PosixErrno::EACCES);
        }

        let argv: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        let mut envp = BTreeMap::new();
        for &(k, v) in env {
            envp.insert(k.to_string(), v.to_string());
        }

        let (new_ms, mut new_ctx) =
            load_task_image(&Path::new(path), argv, &envp).map_err(|_| PosixErrno::ENOENT)?;

        let vm = {
            let sched = SCHEDULER.lock();
            let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
            Arc::clone(&task.memory_set)
        };

        // 保留任务原有的 tgid，原地替换地址空间与 VMA。
        let new_satp = {
            let mut ms = vm.lock();
            ms.replace_with(new_ms);
            ms.satp()
        };
        new_ctx.satp = new_satp;

        let mut sched = SCHEDULER.lock();
        let task = sched.task_mut(tid).ok_or(PosixErrno::ESRCH)?;
        task.context = new_ctx;
        task.credential.apply_exec(stat.mode, stat.uid, stat.gid);
        Ok(0)
    }

    fn read_dir(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
        let file = open_file(fd)?;
        if !file.flags().can_read() {
            return Err(PosixErrno::EBADF);
        }
        let Some(entry) = file.read_dir().map_err(fs_error_to_errno)? else {
            return Ok(0);
        };
        let bytes = entry.name.as_bytes();
        let n = bytes.len().min(buf.len());
        buf[..n].copy_from_slice(&bytes[..n]);
        Ok(n)
    }

    fn exit(code: i32) -> SyscallResult<()> {
        let tid = current_task_id()?;
        let cleanup_tgid = {
            let mut sched = SCHEDULER.lock();
            let (parent_id, pgid, tgid, cred) = {
                let task = sched.task_mut(tid).ok_or(PosixErrno::ESRCH)?;
                task.exit_code = Some(code);
                (
                    task.parent_id,
                    task.process_group_id,
                    task.task_group_id,
                    task.credential,
                )
            };
            sched.change_status(tid, TaskStatus::Zombie);
            sched.reparent_children(tid);
            sched.wake_waiters_for(tid, parent_id, pgid, &cred);
            let group_alive = sched
                .tasks()
                .any(|t| t.task_group_id == tgid && !matches!(t.status, TaskStatus::Zombie));
            (!group_alive).then_some(tgid.0)
        };
        if let Some(pid) = cleanup_tgid {
            crate::ipc::semaphore::cleanup_process_semaphores(pid);
        }
        Ok(())
    }

    fn wait(target_tid: usize) -> SyscallResult<usize> {
        let target = if target_tid == 0 {
            WaitTarget::Any
        } else {
            WaitTarget::Task(target_tid)
        };
        match try_wait_child(target, WaitOptions::new())? {
            WaitAttempt::Reaped { tid, .. } => Ok(tid),
            WaitAttempt::NoHang | WaitAttempt::Blocked => Err(PosixErrno::EAGAIN),
        }
    }

    fn wait_pid(
        target: WaitTarget,
        options: WaitOptions,
    ) -> SyscallResult<Option<(usize, WaitStatus)>> {
        match try_wait_child(target, options)? {
            WaitAttempt::Reaped { tid, status } => Ok(Some((tid, status))),
            WaitAttempt::NoHang => Ok(None),
            WaitAttempt::Blocked => Err(PosixErrno::EAGAIN),
        }
    }

    fn sleep(duration: core::time::Duration) -> SyscallResult<()> {
        let _ = try_sleep_current(duration)?;
        Ok(())
    }

    fn yield_now() -> SyscallResult<()> {
        Ok(())
    }

    fn reboot(magic1: u32, magic2: u32, command: RebootCommand) -> SyscallResult<()> {
        if !current_credential()?.is_root() {
            return Err(PosixErrno::EPERM);
        }
        if magic1 == REBOOT_MAGIC1 && magic2 == REBOOT_MAGIC2 {
            match command {
                RebootCommand::SHUTDOWN => goethite_riscv64::sbi::srst::system_reset(
                    ResetType::SHUTDOWN,
                    ResetReason::NONE,
                ),
                RebootCommand::COLD_REBOOT => goethite_riscv64::sbi::srst::system_reset(
                    ResetType::COLD_REBOOT,
                    ResetReason::NONE,
                ),
                RebootCommand::WARM_REBOOT => goethite_riscv64::sbi::srst::system_reset(
                    ResetType::WARM_REBOOT,
                    ResetReason::NONE,
                ),
                _ => {
                    return Err(PosixErrno::EINVAL);
                }
            }
            .map_err(|_| PosixErrno::EFAULT)?;

            Ok(())
        } else {
            Err(PosixErrno::EINVAL)
        }
    }

    fn uid() -> SyscallResult<u32> {
        Ok(current_credential()?.uid.0)
    }

    fn effective_uid() -> SyscallResult<u32> {
        Ok(current_credential()?.effective_uid.0)
    }

    fn gid() -> SyscallResult<u32> {
        Ok(current_credential()?.gid.0)
    }

    fn effective_gid() -> SyscallResult<u32> {
        Ok(current_credential()?.effective_gid.0)
    }

    fn set_uid(uid: u32) -> SyscallResult<()> {
        update_credential(|cred| cred.set_uid(Uid(uid)))
    }

    fn set_effective_uid(euid: u32) -> SyscallResult<()> {
        update_credential(|cred| cred.set_effective_uid(Uid(euid)))
    }

    fn set_gid(gid: u32) -> SyscallResult<()> {
        update_credential(|cred| cred.set_gid(Gid(gid)))
    }

    fn set_effective_gid(egid: u32) -> SyscallResult<()> {
        update_credential(|cred| cred.set_effective_gid(Gid(egid)))
    }

    fn set_re_uid(ruid: u32, euid: u32) -> SyscallResult<()> {
        update_credential(|cred| {
            cred.set_re_uid(parse_optional_uid(ruid), parse_optional_uid(euid))
        })
    }

    fn set_re_gid(rgid: u32, egid: u32) -> SyscallResult<()> {
        update_credential(|cred| {
            cred.set_re_gid(parse_optional_gid(rgid), parse_optional_gid(egid))
        })
    }

    fn set_res_uid(ruid: u32, euid: u32, suid: u32) -> SyscallResult<()> {
        update_credential(|cred| {
            cred.set_res_uid(
                parse_optional_uid(ruid),
                parse_optional_uid(euid),
                parse_optional_uid(suid),
            )
        })
    }

    fn set_res_gid(rgid: u32, egid: u32, sgid: u32) -> SyscallResult<()> {
        update_credential(|cred| {
            cred.set_res_gid(
                parse_optional_gid(rgid),
                parse_optional_gid(egid),
                parse_optional_gid(sgid),
            )
        })
    }

    fn res_uid() -> SyscallResult<(u32, u32, u32)> {
        let cred = current_credential()?;
        Ok((cred.uid.0, cred.effective_uid.0, cred.saved_uid.0))
    }

    fn res_gid() -> SyscallResult<(u32, u32, u32)> {
        let cred = current_credential()?;
        Ok((cred.gid.0, cred.effective_gid.0, cred.saved_gid.0))
    }

    fn message_queue_get(key: usize, flags: IpcFlags) -> SyscallResult<usize> {
        crate::ipc::message::open_queue(key, flags).map(MessageId::into_usize)
    }

    fn message_queue_send(
        msqid: usize,
        msgtyp: i64,
        payload: &[u8],
        flags: MessageFlags,
    ) -> SyscallResult<()> {
        let message = Message::new(msgtyp, payload.to_vec())?;
        crate::ipc::message::send_message(MessageId(msqid), message, flags)
    }

    fn message_queue_recv(
        msqid: usize,
        buf: &mut [u8],
        msgtyp: i64,
        flags: MessageFlags,
    ) -> SyscallResult<(i64, usize)> {
        let msg = crate::ipc::message::receive_message(MessageId(msqid), buf.len(), msgtyp, flags)?;
        let len = msg.payload.len();
        buf[..len].copy_from_slice(&msg.payload);
        Ok((msg.message_type, len))
    }

    fn message_queue_ctl(
        msqid: usize,
        cmd: IpcControlCommand,
        buf: Option<&mut MessageQueueStat>,
    ) -> SyscallResult<()> {
        match cmd {
            IpcControlCommand::STAT => {
                let ds = buf.ok_or(PosixErrno::EFAULT)?;
                if let Some(stat) =
                    crate::ipc::message::control_queue(MessageId(msqid), MessageQueueCommand::Stat)?
                {
                    *ds = stat;
                }
                Ok(())
            }
            IpcControlCommand::SET => {
                let ds = buf.ok_or(PosixErrno::EFAULT)?;
                let attr = MessageQueueAttrs::from(&*ds);
                crate::ipc::message::control_queue(
                    MessageId(msqid),
                    MessageQueueCommand::Set(attr),
                )?;
                Ok(())
            }
            IpcControlCommand::REMOVE_ID => {
                crate::ipc::message::control_queue(MessageId(msqid), MessageQueueCommand::Remove)?;
                Ok(())
            }
            _ => Err(PosixErrno::EINVAL),
        }
    }

    fn memory_map(
        addr: Option<usize>,
        len: usize,
        prot: MemoryProtection,
        flags: MemoryMapFlags,
        fd: Option<Fd>,
        offset: usize,
    ) -> SyscallResult<usize> {
        let tid = current_task_id()?;
        let (pid, vm, file) = {
            let sched = SCHEDULER.lock();
            let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
            let file = if flags.anonymous() {
                None
            } else {
                let raw_fd = fd.ok_or(PosixErrno::EBADF)?;
                Some(task.fd(raw_fd).ok_or(PosixErrno::EBADF)?)
            };
            (task.task_group_id.0, Arc::clone(&task.memory_set), file)
        };

        let (mapped_va, detached_shms) =
            vm.lock().memory_map(addr, len, prot, flags, file, offset)?;
        for shm_id in detached_shms {
            crate::ipc::shared_memory::on_detach(shm_id, pid);
        }
        Ok(mapped_va)
    }

    fn memory_unmap(addr: usize, len: usize) -> SyscallResult<()> {
        let tid = current_task_id()?;
        let (pid, vm) = {
            let sched = SCHEDULER.lock();
            let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
            (task.task_group_id.0, Arc::clone(&task.memory_set))
        };

        let detached_shms = vm.lock().unmap_range(addr, len)?;
        for shm_id in detached_shms {
            crate::ipc::shared_memory::on_detach(shm_id, pid);
        }
        Ok(())
    }

    fn memory_protect(addr: usize, len: usize, prot: MemoryProtection) -> SyscallResult<()> {
        let tid = current_task_id()?;
        let vm = {
            let sched = SCHEDULER.lock();
            let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
            Arc::clone(&task.memory_set)
        };
        vm.lock().protect_range(addr, len, prot)
    }

    fn memory_sync(addr: usize, len: usize, flags: MemorySyncFlags) -> SyscallResult<()> {
        let raw_flags = u32::from(flags);
        if (raw_flags & !0x7) != 0 || (flags.async_sync() && flags.sync()) {
            return Err(PosixErrno::EINVAL);
        }
        let tid = current_task_id()?;
        let vm = {
            let sched = SCHEDULER.lock();
            let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
            Arc::clone(&task.memory_set)
        };
        vm.lock().sync_range(addr, len)
    }

    fn shared_memory_get(key: usize, size: usize, flags: IpcFlags) -> SyscallResult<usize> {
        crate::ipc::shared_memory::open_segment(key, size, flags).map(SharedMemoryId::into_usize)
    }

    fn shared_memory_attach(
        shm_id: usize,
        addr: Option<usize>,
        flags: SharedMemoryAttachFlags,
    ) -> SyscallResult<usize> {
        crate::ipc::shared_memory::attach_segment(SharedMemoryId(shm_id), addr, flags)
    }

    fn shared_memory_detach(addr: usize) -> SyscallResult<()> {
        crate::ipc::shared_memory::detach_segment(addr)
    }

    fn shared_memory_ctl(
        shm_id: usize,
        cmd: IpcControlCommand,
        buf: Option<&mut SharedMemoryStat>,
    ) -> SyscallResult<()> {
        match cmd {
            IpcControlCommand::STAT => {
                let ds = buf.ok_or(PosixErrno::EFAULT)?;
                if let Some(stat) = crate::ipc::shared_memory::control_segment(
                    SharedMemoryId(shm_id),
                    SharedMemoryCommand::Stat,
                )? {
                    *ds = stat;
                }
                Ok(())
            }
            IpcControlCommand::SET => {
                let ds = buf.ok_or(PosixErrno::EFAULT)?;
                let attr = SharedMemoryAttrs::from(&*ds);
                crate::ipc::shared_memory::control_segment(
                    SharedMemoryId(shm_id),
                    SharedMemoryCommand::Set(attr),
                )?;
                Ok(())
            }
            IpcControlCommand::REMOVE_ID => {
                crate::ipc::shared_memory::control_segment(
                    SharedMemoryId(shm_id),
                    SharedMemoryCommand::Remove,
                )?;
                Ok(())
            }
            _ => Err(PosixErrno::EINVAL),
        }
    }

    fn pipe(flags: u32) -> SyscallResult<(Fd, Fd)> {
        let open_flags = OpenFlags::from(flags);
        let (read_desc, write_desc) = crate::ipc::pipe::create_pipe(open_flags);
        let tid = current_task_id()?;
        let sched = SCHEDULER.lock();
        let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
        let read_fd = task.alloc_fd(read_desc);
        let write_fd = task.alloc_fd(write_desc);
        Ok((read_fd, write_fd))
    }
}

/// 系统调用分发后的控制流结果。
pub enum SyscallOutcome {
    /// 将返回值写入 `a0` 并返回原任务继续执行。
    Return(u64),
    /// 将返回值写入 `a0` 后主动让出 CPU，切换到下一个可运行任务。
    Yield(u64),
    /// 当前任务已转入 [`TaskStatus::Blocking`]，切入下一个可运行任务：
    /// - `restart == true`：保持 `sepc` 指向 `ecall`，唤醒后在自身地址空间重入完成系统调用（用于阻塞 `wait`）；
    /// - `restart == false`：推进 `sepc` 并写入返回值 `0`，唤醒后直接继续执行（用于 `sleep`）。
    Block { restart: bool },
    /// 当前任务已退出，直接切入下一个可运行任务。
    Exit,
    /// `execve` 已替换当前任务映像与上下文，直接恢复新上下文。
    ExecReplaced,
}

/// 根据用户态寄存器 `a0..a7` 分发系统调用。
pub fn handle_syscall(regs: &Registers) -> SyscallOutcome {
    match Syscall::from(regs.a7) {
        Syscall::OPEN => {
            if regs.a0 == 0 && regs.a1 != 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            let _sum = UserAccessGuard::enter();
            let bytes = unsafe { &*slice_from_raw_parts(regs.a0 as *const u8, regs.a1 as usize) };
            let Ok(path) = str::from_utf8(bytes) else {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EINVAL)) as u64);
            };
            SyscallOutcome::Return(encode_result(
                SyscallHandler::open(path, regs.a2 as u32, regs.a3 as u16),
                |fd| fd as i64,
            ))
        }
        Syscall::CLOSE => SyscallOutcome::Return(encode_result(
            SyscallHandler::close(regs.a0 as usize),
            |_| 0,
        )),
        Syscall::READ => {
            if regs.a1 == 0 && regs.a2 != 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            let _sum = UserAccessGuard::enter();
            let buf =
                unsafe { &mut *slice_from_raw_parts_mut(regs.a1 as *mut u8, regs.a2 as usize) };
            SyscallOutcome::Return(encode_result(
                SyscallHandler::read(regs.a0 as usize, buf),
                |n| n as i64,
            ))
        }
        Syscall::WRITE => {
            if regs.a1 == 0 && regs.a2 != 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            let _sum = UserAccessGuard::enter();
            let buf = unsafe { &*slice_from_raw_parts(regs.a1 as *const u8, regs.a2 as usize) };
            SyscallOutcome::Return(encode_result(
                SyscallHandler::write(regs.a0 as usize, buf),
                |n| n as i64,
            ))
        }
        Syscall::STAT => {
            SyscallOutcome::Return(encode_result(SyscallHandler::stat(regs.a0 as usize), |v| {
                v as i64
            }))
        }
        Syscall::FILE_STAT => {
            if regs.a0 == 0 && regs.a1 != 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            let _sum = UserAccessGuard::enter();
            let bytes = unsafe { &*slice_from_raw_parts(regs.a0 as *const u8, regs.a1 as usize) };
            let Ok(path) = str::from_utf8(bytes) else {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EINVAL)) as u64);
            };
            SyscallOutcome::Return(encode_result(SyscallHandler::file_stat(path), |v| v as i64))
        }
        Syscall::FORK => SyscallOutcome::Return(encode_result(
            SyscallHandler::fork(
                ForkFlags::from(regs.a0),
                regs.a1 as usize,
                regs.a2 as usize,
                regs.a3 as usize,
            ),
            |tid| tid as i64,
        )),
        Syscall::EXECVE => {
            if regs.a0 == 0 && regs.a1 != 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            // 先在开启 SUM 期间把用户态路径与 argv/envp 字符串拷贝到内核内存。
            let (path, argv_owned, env_owned) = {
                let _sum = UserAccessGuard::enter();
                let path_bytes =
                    unsafe { &*slice_from_raw_parts(regs.a0 as *const u8, regs.a1 as usize) };
                let Ok(path) = str::from_utf8(path_bytes) else {
                    return SyscallOutcome::Return((-i64::from(PosixErrno::EINVAL)) as u64);
                };
                let mut argv_owned = Vec::new();
                if regs.a2 != 0 && regs.a3 != 0 {
                    let arg_slices =
                        unsafe { &*slice_from_raw_parts(regs.a2 as *const &str, regs.a3 as usize) };
                    for &s in arg_slices {
                        argv_owned.push(s.to_string());
                    }
                }
                let mut env_owned: Vec<(String, String)> = Vec::new();
                if regs.a4 != 0 && regs.a5 != 0 {
                    let env_slices = unsafe {
                        &*slice_from_raw_parts(regs.a4 as *const (&str, &str), regs.a5 as usize)
                    };
                    for &(k, v) in env_slices {
                        env_owned.push((k.to_string(), v.to_string()));
                    }
                }
                (path.to_string(), argv_owned, env_owned)
            };

            let arg_refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
            let env_refs: Vec<(&str, &str)> = env_owned
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            match SyscallHandler::execve(&path, &arg_refs, &env_refs) {
                Ok(_) => SyscallOutcome::ExecReplaced,
                Err(errno) => SyscallOutcome::Return((-i64::from(errno)) as u64),
            }
        }
        Syscall::SPAWN_PROCESS => {
            SyscallOutcome::Return(encode_result(SyscallHandler::spawn_process(), |tid| {
                tid as i64
            }))
        }
        Syscall::SPAWN_THREAD => SyscallOutcome::Return(encode_result(
            SyscallHandler::spawn_thread(regs.a0 as usize, regs.a1 as usize, regs.a2 as usize),
            |tid| tid as i64,
        )),
        Syscall::READ_DIR => {
            if regs.a1 == 0 && regs.a2 != 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            let _sum = UserAccessGuard::enter();
            let buf =
                unsafe { &mut *slice_from_raw_parts_mut(regs.a1 as *mut u8, regs.a2 as usize) };
            SyscallOutcome::Return(encode_result(
                SyscallHandler::read_dir(regs.a0 as usize, buf),
                |n| n as i64,
            ))
        }
        Syscall::EXIT => {
            let _ = SyscallHandler::exit(regs.a0 as i32);
            SyscallOutcome::Exit
        }
        Syscall::WAIT => {
            let target = if regs.a0 == 0 {
                WaitTarget::Any
            } else {
                WaitTarget::Task(regs.a0 as usize)
            };
            match try_wait_child(target, WaitOptions::new()) {
                Ok(WaitAttempt::Reaped { tid, .. }) => SyscallOutcome::Return(tid as u64),
                Ok(WaitAttempt::NoHang) => SyscallOutcome::Return(0),
                Ok(WaitAttempt::Blocked) => SyscallOutcome::Block { restart: true },
                Err(errno) => SyscallOutcome::Return((-i64::from(errno)) as u64),
            }
        }
        Syscall::YIELD => {
            let _ = SyscallHandler::yield_now();
            SyscallOutcome::Yield(0)
        }
        Syscall::REBOOT => SyscallOutcome::Return(encode_result(
            SyscallHandler::reboot(
                regs.a0 as u32,
                regs.a1 as u32,
                RebootCommand::from(regs.a2 as u32),
            ),
            |_| 0,
        )),
        Syscall::GET_UID => {
            SyscallOutcome::Return(encode_result(SyscallHandler::uid(), |v| v as i64))
        }
        Syscall::GET_EUID => {
            SyscallOutcome::Return(encode_result(SyscallHandler::effective_uid(), |v| v as i64))
        }
        Syscall::GET_GID => {
            SyscallOutcome::Return(encode_result(SyscallHandler::gid(), |v| v as i64))
        }
        Syscall::GET_EGID => {
            SyscallOutcome::Return(encode_result(SyscallHandler::effective_gid(), |v| v as i64))
        }
        Syscall::SET_UID => SyscallOutcome::Return(encode_result(
            SyscallHandler::set_uid(regs.a0 as u32),
            |_| 0,
        )),
        Syscall::SET_EUID => SyscallOutcome::Return(encode_result(
            SyscallHandler::set_effective_uid(regs.a0 as u32),
            |_| 0,
        )),
        Syscall::SET_GID => SyscallOutcome::Return(encode_result(
            SyscallHandler::set_gid(regs.a0 as u32),
            |_| 0,
        )),
        Syscall::SET_EGID => SyscallOutcome::Return(encode_result(
            SyscallHandler::set_effective_gid(regs.a0 as u32),
            |_| 0,
        )),
        Syscall::SET_RE_UID => SyscallOutcome::Return(encode_result(
            SyscallHandler::set_re_uid(regs.a0 as u32, regs.a1 as u32),
            |_| 0,
        )),
        Syscall::SET_RE_GID => SyscallOutcome::Return(encode_result(
            SyscallHandler::set_re_gid(regs.a0 as u32, regs.a1 as u32),
            |_| 0,
        )),
        Syscall::SET_RES_UID => SyscallOutcome::Return(encode_result(
            SyscallHandler::set_res_uid(regs.a0 as u32, regs.a1 as u32, regs.a2 as u32),
            |_| 0,
        )),
        Syscall::SET_RES_GID => SyscallOutcome::Return(encode_result(
            SyscallHandler::set_res_gid(regs.a0 as u32, regs.a1 as u32, regs.a2 as u32),
            |_| 0,
        )),
        Syscall::GET_RES_UID => {
            if regs.a0 == 0 || regs.a1 == 0 || regs.a2 == 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            match SyscallHandler::res_uid() {
                Ok((r, e, s)) => {
                    let _sum = UserAccessGuard::enter();
                    unsafe {
                        *(regs.a0 as *mut u32) = r;
                        *(regs.a1 as *mut u32) = e;
                        *(regs.a2 as *mut u32) = s;
                    }
                    SyscallOutcome::Return(0)
                }
                Err(errno) => SyscallOutcome::Return((-i64::from(errno)) as u64),
            }
        }
        Syscall::GET_RES_GID => {
            if regs.a0 == 0 || regs.a1 == 0 || regs.a2 == 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            match SyscallHandler::res_gid() {
                Ok((r, e, s)) => {
                    let _sum = UserAccessGuard::enter();
                    unsafe {
                        *(regs.a0 as *mut u32) = r;
                        *(regs.a1 as *mut u32) = e;
                        *(regs.a2 as *mut u32) = s;
                    }
                    SyscallOutcome::Return(0)
                }
                Err(errno) => SyscallOutcome::Return((-i64::from(errno)) as u64),
            }
        }
        Syscall::MSG_GET => SyscallOutcome::Return(encode_result(
            SyscallHandler::message_queue_get(regs.a0 as usize, IpcFlags::from(regs.a1 as u32)),
            |id| id as i64,
        )),
        Syscall::MSG_SEND => {
            let len = regs.a3 as usize;
            if regs.a2 == 0 && len != 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            if len > MAX_MESSAGE_SIZE {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EINVAL)) as u64);
            }
            let payload = if len == 0 {
                Vec::new()
            } else {
                let _sum = UserAccessGuard::enter();
                let user_slice = unsafe { &*slice_from_raw_parts(regs.a2 as *const u8, len) };
                user_slice.to_vec()
            };
            SyscallOutcome::Return(encode_result(
                SyscallHandler::message_queue_send(
                    regs.a0 as usize,
                    regs.a1 as i64,
                    &payload,
                    MessageFlags::from(regs.a4 as u32),
                ),
                |_| 0,
            ))
        }
        Syscall::MSG_RECV => {
            let max_size = regs.a2 as usize;
            if regs.a1 == 0 && max_size != 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            match crate::ipc::message::receive_message(
                MessageId(regs.a0 as usize),
                max_size,
                regs.a3 as i64,
                MessageFlags::from(regs.a4 as u32),
            ) {
                Ok(msg) => {
                    let len = msg.payload.len();
                    let _sum = UserAccessGuard::enter();
                    if len != 0 {
                        let user_buf =
                            unsafe { &mut *slice_from_raw_parts_mut(regs.a1 as *mut u8, len) };
                        user_buf.copy_from_slice(&msg.payload);
                    }
                    if regs.a5 != 0 {
                        unsafe {
                            *(regs.a5 as *mut i64) = msg.message_type;
                        }
                    }
                    SyscallOutcome::Return(len as u64)
                }
                Err(errno) => SyscallOutcome::Return((-i64::from(errno)) as u64),
            }
        }
        Syscall::MSG_CTL => {
            let cmd = IpcControlCommand::from(regs.a1 as u32);
            let res = match cmd {
                IpcControlCommand::STAT => {
                    if regs.a2 == 0 {
                        Err(PosixErrno::EFAULT)
                    } else {
                        let mut ds = MessageQueueStat::default();
                        let r =
                            SyscallHandler::message_queue_ctl(regs.a0 as usize, cmd, Some(&mut ds));
                        if r.is_ok() {
                            let _sum = UserAccessGuard::enter();
                            unsafe {
                                *(regs.a2 as *mut MessageQueueStat) = ds;
                            }
                        }
                        r
                    }
                }
                IpcControlCommand::SET => {
                    if regs.a2 == 0 {
                        Err(PosixErrno::EFAULT)
                    } else {
                        let mut ds = {
                            let _sum = UserAccessGuard::enter();
                            unsafe { *(regs.a2 as *const MessageQueueStat) }
                        };
                        SyscallHandler::message_queue_ctl(regs.a0 as usize, cmd, Some(&mut ds))
                    }
                }
                IpcControlCommand::REMOVE_ID => {
                    SyscallHandler::message_queue_ctl(regs.a0 as usize, cmd, None)
                }
                _ => Err(PosixErrno::EINVAL),
            };
            SyscallOutcome::Return(encode_result(res, |_| 0))
        }
        Syscall::MMAP => {
            let addr = (regs.a0 != 0).then_some(regs.a0 as usize);
            let fd = (regs.a4 as usize != MMAP_NO_FD).then_some(regs.a4 as usize);
            SyscallOutcome::Return(encode_result(
                SyscallHandler::memory_map(
                    addr,
                    regs.a1 as usize,
                    MemoryProtection::from(regs.a2 as u32),
                    MemoryMapFlags::from(regs.a3 as u32),
                    fd,
                    regs.a5 as usize,
                ),
                |va| va as i64,
            ))
        }
        Syscall::MUNMAP => SyscallOutcome::Return(encode_result(
            SyscallHandler::memory_unmap(regs.a0 as usize, regs.a1 as usize),
            |_| 0,
        )),
        Syscall::MPROTECT => SyscallOutcome::Return(encode_result(
            SyscallHandler::memory_protect(
                regs.a0 as usize,
                regs.a1 as usize,
                MemoryProtection::from(regs.a2 as u32),
            ),
            |_| 0,
        )),
        Syscall::MSYNC => SyscallOutcome::Return(encode_result(
            SyscallHandler::memory_sync(
                regs.a0 as usize,
                regs.a1 as usize,
                MemorySyncFlags::from(regs.a2 as u32),
            ),
            |_| 0,
        )),
        Syscall::SHM_GET => SyscallOutcome::Return(encode_result(
            SyscallHandler::shared_memory_get(
                regs.a0 as usize,
                regs.a1 as usize,
                IpcFlags::from(regs.a2 as u32),
            ),
            |id| id as i64,
        )),
        Syscall::SHM_ATTACH => {
            let addr = (regs.a1 != 0).then_some(regs.a1 as usize);
            SyscallOutcome::Return(encode_result(
                SyscallHandler::shared_memory_attach(
                    regs.a0 as usize,
                    addr,
                    SharedMemoryAttachFlags::from(regs.a2 as u32),
                ),
                |va| va as i64,
            ))
        }
        Syscall::SHM_DETACH => SyscallOutcome::Return(encode_result(
            SyscallHandler::shared_memory_detach(regs.a0 as usize),
            |_| 0,
        )),
        Syscall::SHM_CTL => {
            let cmd = IpcControlCommand::from(regs.a1 as u32);
            let res = match cmd {
                IpcControlCommand::STAT => {
                    if regs.a2 == 0 {
                        Err(PosixErrno::EFAULT)
                    } else {
                        let mut ds = SharedMemoryStat::default();
                        let r =
                            SyscallHandler::shared_memory_ctl(regs.a0 as usize, cmd, Some(&mut ds));
                        if r.is_ok() {
                            let _sum = UserAccessGuard::enter();
                            unsafe {
                                *(regs.a2 as *mut SharedMemoryStat) = ds;
                            }
                        }
                        r
                    }
                }
                IpcControlCommand::SET => {
                    if regs.a2 == 0 {
                        Err(PosixErrno::EFAULT)
                    } else {
                        let mut ds = {
                            let _sum = UserAccessGuard::enter();
                            unsafe { *(regs.a2 as *const SharedMemoryStat) }
                        };
                        SyscallHandler::shared_memory_ctl(regs.a0 as usize, cmd, Some(&mut ds))
                    }
                }
                IpcControlCommand::REMOVE_ID => {
                    SyscallHandler::shared_memory_ctl(regs.a0 as usize, cmd, None)
                }
                _ => Err(PosixErrno::EINVAL),
            };
            SyscallOutcome::Return(encode_result(res, |_| 0))
        }
        Syscall::PIPE => {
            if regs.a0 == 0 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EFAULT)) as u64);
            }
            match SyscallHandler::pipe(regs.a1 as u32) {
                Ok((read_fd, write_fd)) => {
                    let _sum = UserAccessGuard::enter();
                    unsafe {
                        let out = regs.a0 as *mut [usize; 2];
                        (*out)[0] = read_fd;
                        (*out)[1] = write_fd;
                    }
                    SyscallOutcome::Return(0)
                }
                Err(errno) => SyscallOutcome::Return((-i64::from(errno)) as u64),
            }
        }
        Syscall::WAIT_PID => {
            let target = WaitTarget::from_raw(regs.a0 as i64);
            let status_ptr = regs.a1 as *mut i32;
            let options = WaitOptions::from(regs.a2 as u32);
            match try_wait_child(target, options) {
                Ok(WaitAttempt::Reaped { tid, status }) => {
                    if !status_ptr.is_null() {
                        let _sum = UserAccessGuard::enter();
                        unsafe {
                            *status_ptr = status.raw();
                        }
                    }
                    SyscallOutcome::Return(tid as u64)
                }
                Ok(WaitAttempt::NoHang) => SyscallOutcome::Return(0),
                Ok(WaitAttempt::Blocked) => SyscallOutcome::Block { restart: true },
                Err(errno) => SyscallOutcome::Return((-i64::from(errno)) as u64),
            }
        }
        Syscall::SLEEP => {
            let secs = regs.a0;
            let nanos = regs.a1;
            if nanos >= 1_000_000_000 {
                return SyscallOutcome::Return((-i64::from(PosixErrno::EINVAL)) as u64);
            }
            let duration = core::time::Duration::new(secs, nanos as u32);
            match try_sleep_current(duration) {
                Ok(true) => SyscallOutcome::Block { restart: false },
                Ok(false) => SyscallOutcome::Yield(0),
                Err(errno) => SyscallOutcome::Return((-i64::from(errno)) as u64),
            }
        }
        _ => SyscallOutcome::Return((-i64::from(PosixErrno::ENOSYS)) as u64),
    }
}
