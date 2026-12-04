use alloc::{
    collections::BTreeMap,
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use core::{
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

mod credential;
mod dispatch;
mod file;
mod ipc;
mod memory;
mod process;
mod uaccess;

pub use self::{
    dispatch::{SyscallOutcome, handle_syscall},
    uaccess::UserAccessGuard,
};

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

/// 内核侧系统调用实现；各子模块提供具体逻辑。
pub struct SyscallHandler;

impl SyscallOps for SyscallHandler {
    fn open(path: &str, flags: u32, mode: u16) -> SyscallResult<Fd> {
        file::open(path, flags, mode)
    }

    fn close(fd: usize) -> SyscallResult<()> {
        file::close(fd)
    }

    fn read(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
        file::read(fd, buf)
    }

    fn write(fd: usize, buf: &[u8]) -> SyscallResult<usize> {
        file::write(fd, buf)
    }

    fn stat(fd: usize) -> SyscallResult<i32> {
        file::stat(fd)
    }

    fn file_stat(path: &str) -> SyscallResult<i32> {
        file::file_stat(path)
    }

    fn fork(flags: ForkFlags, user_sp: usize, entry: usize, arg: usize) -> SyscallResult<usize> {
        process::fork(flags, user_sp, entry, arg)
    }

    fn execve(path: &str, args: &[&str], env: &[(&str, &str)]) -> SyscallResult<i32> {
        process::execve(path, args, env)
    }

    fn read_dir(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
        file::read_dir(fd, buf)
    }

    fn exit(code: i32) -> SyscallResult<()> {
        process::exit(code)
    }

    fn wait(target_tid: usize) -> SyscallResult<usize> {
        process::wait(target_tid)
    }

    fn wait_pid(
        target: WaitTarget,
        options: WaitOptions,
    ) -> SyscallResult<Option<(usize, WaitStatus)>> {
        process::wait_pid(target, options)
    }

    fn sleep(duration: core::time::Duration) -> SyscallResult<()> {
        process::sleep(duration)
    }

    fn yield_now() -> SyscallResult<()> {
        process::yield_now()
    }

    fn reboot(magic1: u32, magic2: u32, command: RebootCommand) -> SyscallResult<()> {
        process::reboot(magic1, magic2, command)
    }

    fn uid() -> SyscallResult<u32> {
        credential::uid()
    }

    fn effective_uid() -> SyscallResult<u32> {
        credential::effective_uid()
    }

    fn gid() -> SyscallResult<u32> {
        credential::gid()
    }

    fn effective_gid() -> SyscallResult<u32> {
        credential::effective_gid()
    }

    fn set_uid(uid: u32) -> SyscallResult<()> {
        credential::set_uid(uid)
    }

    fn set_effective_uid(euid: u32) -> SyscallResult<()> {
        credential::set_effective_uid(euid)
    }

    fn set_gid(gid: u32) -> SyscallResult<()> {
        credential::set_gid(gid)
    }

    fn set_effective_gid(egid: u32) -> SyscallResult<()> {
        credential::set_effective_gid(egid)
    }

    fn set_re_uid(ruid: u32, euid: u32) -> SyscallResult<()> {
        credential::set_re_uid(ruid, euid)
    }

    fn set_re_gid(rgid: u32, egid: u32) -> SyscallResult<()> {
        credential::set_re_gid(rgid, egid)
    }

    fn set_res_uid(ruid: u32, euid: u32, suid: u32) -> SyscallResult<()> {
        credential::set_res_uid(ruid, euid, suid)
    }

    fn set_res_gid(rgid: u32, egid: u32, sgid: u32) -> SyscallResult<()> {
        credential::set_res_gid(rgid, egid, sgid)
    }

    fn res_uid() -> SyscallResult<(u32, u32, u32)> {
        credential::res_uid()
    }

    fn res_gid() -> SyscallResult<(u32, u32, u32)> {
        credential::res_gid()
    }

    fn message_queue_get(key: usize, flags: IpcFlags) -> SyscallResult<usize> {
        ipc::message_queue_get(key, flags)
    }

    fn message_queue_send(
        msqid: usize,
        msgtyp: i64,
        payload: &[u8],
        flags: MessageFlags,
    ) -> SyscallResult<()> {
        ipc::message_queue_send(msqid, msgtyp, payload, flags)
    }

    fn message_queue_recv(
        msqid: usize,
        buf: &mut [u8],
        msgtyp: i64,
        flags: MessageFlags,
    ) -> SyscallResult<(i64, usize)> {
        ipc::message_queue_recv(msqid, buf, msgtyp, flags)
    }

    fn message_queue_ctl(
        msqid: usize,
        cmd: IpcControlCommand,
        buf: Option<&mut MessageQueueStat>,
    ) -> SyscallResult<()> {
        ipc::message_queue_ctl(msqid, cmd, buf)
    }

    fn memory_map(
        addr: Option<usize>,
        len: usize,
        prot: MemoryProtection,
        flags: MemoryMapFlags,
        fd: Option<Fd>,
        offset: usize,
    ) -> SyscallResult<usize> {
        memory::memory_map(addr, len, prot, flags, fd, offset)
    }

    fn memory_unmap(addr: usize, len: usize) -> SyscallResult<()> {
        memory::memory_unmap(addr, len)
    }

    fn memory_protect(addr: usize, len: usize, prot: MemoryProtection) -> SyscallResult<()> {
        memory::memory_protect(addr, len, prot)
    }

    fn memory_sync(addr: usize, len: usize, flags: MemorySyncFlags) -> SyscallResult<()> {
        memory::memory_sync(addr, len, flags)
    }

    fn shared_memory_get(key: usize, size: usize, flags: IpcFlags) -> SyscallResult<usize> {
        ipc::shared_memory_get(key, size, flags)
    }

    fn shared_memory_attach(
        shm_id: usize,
        addr: Option<usize>,
        flags: SharedMemoryAttachFlags,
    ) -> SyscallResult<usize> {
        ipc::shared_memory_attach(shm_id, addr, flags)
    }

    fn shared_memory_detach(addr: usize) -> SyscallResult<()> {
        ipc::shared_memory_detach(addr)
    }

    fn shared_memory_ctl(
        shm_id: usize,
        cmd: IpcControlCommand,
        buf: Option<&mut SharedMemoryStat>,
    ) -> SyscallResult<()> {
        ipc::shared_memory_ctl(shm_id, cmd, buf)
    }

    fn pipe(flags: u32) -> SyscallResult<(Fd, Fd)> {
        file::pipe(flags)
    }
}
