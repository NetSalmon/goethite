//! 内存映射相关系统调用。

#[allow(unused_imports)]
use super::*;

pub(super) fn memory_map(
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

    let (mapped_va, detached_shms) = vm.lock().memory_map(addr, len, prot, flags, file, offset)?;
    for shm_id in detached_shms {
        crate::ipc::shared_memory::on_detach(shm_id, pid);
    }
    Ok(mapped_va)
}

pub(super) fn memory_unmap(addr: usize, len: usize) -> SyscallResult<()> {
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

pub(super) fn memory_protect(addr: usize, len: usize, prot: MemoryProtection) -> SyscallResult<()> {
    let tid = current_task_id()?;
    let vm = {
        let sched = SCHEDULER.lock();
        let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
        Arc::clone(&task.memory_set)
    };
    vm.lock().protect_range(addr, len, prot)
}

pub(super) fn memory_sync(addr: usize, len: usize, flags: MemorySyncFlags) -> SyscallResult<()> {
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
