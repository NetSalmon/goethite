//! 进程生命周期、等待、休眠与重启相关系统调用。

#[allow(unused_imports)]
use super::*;

pub(super) fn fork(
    flags: ForkFlags,
    user_sp: usize,
    entry: usize,
    arg: usize,
) -> SyscallResult<usize> {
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

pub(super) fn execve(path: &str, args: &[&str], env: &[(&str, &str)]) -> SyscallResult<i32> {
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

pub(super) fn exit(code: i32) -> SyscallResult<()> {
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

pub(super) fn wait(target_tid: usize) -> SyscallResult<usize> {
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

pub(super) fn wait_pid(
    target: WaitTarget,
    options: WaitOptions,
) -> SyscallResult<Option<(usize, WaitStatus)>> {
    match try_wait_child(target, options)? {
        WaitAttempt::Reaped { tid, status } => Ok(Some((tid, status))),
        WaitAttempt::NoHang => Ok(None),
        WaitAttempt::Blocked => Err(PosixErrno::EAGAIN),
    }
}

pub(super) fn sleep(duration: core::time::Duration) -> SyscallResult<()> {
    let _ = try_sleep_current(duration)?;
    Ok(())
}

pub(super) fn yield_now() -> SyscallResult<()> {
    Ok(())
}

pub(super) fn reboot(magic1: u32, magic2: u32, command: RebootCommand) -> SyscallResult<()> {
    if !current_credential()?.is_root() {
        return Err(PosixErrno::EPERM);
    }
    if magic1 == REBOOT_MAGIC1 && magic2 == REBOOT_MAGIC2 {
        match command {
            RebootCommand::SHUTDOWN => {
                goethite_riscv64::sbi::srst::system_reset(ResetType::SHUTDOWN, ResetReason::NONE)
            }
            RebootCommand::COLD_REBOOT => {
                goethite_riscv64::sbi::srst::system_reset(ResetType::COLD_REBOOT, ResetReason::NONE)
            }
            RebootCommand::WARM_REBOOT => {
                goethite_riscv64::sbi::srst::system_reset(ResetType::WARM_REBOOT, ResetReason::NONE)
            }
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
