//! 文件与目录相关系统调用。

#[allow(unused_imports)]
use super::*;

pub(super) fn open(path: &str, flags: u32, mode: u16) -> SyscallResult<Fd> {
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

    let file =
        FileDescriptor::open(path, open_flags, FileMode::from(mode)).map_err(fs_error_to_errno)?;
    let tid = current_task_id()?;
    let sched = SCHEDULER.lock();
    let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
    Ok(task.alloc_fd(file))
}

pub(super) fn close(fd: usize) -> SyscallResult<()> {
    let tid = current_task_id()?;
    let mut sched = SCHEDULER.lock();
    let task = sched.task_mut(tid).ok_or(PosixErrno::ESRCH)?;
    task.close_fd(fd).ok_or(PosixErrno::EBADF)?;
    Ok(())
}

pub(super) fn read(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
    let file = open_file(fd)?;
    if !file.flags().can_read() {
        return Err(PosixErrno::EBADF);
    }
    file.read(buf).map_err(fs_error_to_errno)
}

pub(super) fn write(fd: usize, buf: &[u8]) -> SyscallResult<usize> {
    let file = open_file(fd)?;
    if !file.flags().can_write() {
        return Err(PosixErrno::EBADF);
    }
    file.write(buf).map_err(fs_error_to_errno)
}

pub(super) fn stat(fd: usize) -> SyscallResult<i32> {
    let file = open_file(fd)?;
    file.stat().map_err(fs_error_to_errno)?;
    Ok(0)
}

pub(super) fn file_stat(path: &str) -> SyscallResult<i32> {
    let cred = current_credential()?;
    let components = normalize_components(path)?;
    check_ancestors_exec(&components, &cred)?;
    VFS.stat(&Path::new(path)).map_err(fs_error_to_errno)?;
    Ok(0)
}

pub(super) fn read_dir(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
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

pub(super) fn pipe(flags: u32) -> SyscallResult<(Fd, Fd)> {
    let open_flags = OpenFlags::from(flags);
    let (read_desc, write_desc) = crate::ipc::pipe::create_pipe(open_flags);
    let tid = current_task_id()?;
    let sched = SCHEDULER.lock();
    let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
    let read_fd = task.alloc_fd(read_desc);
    let write_fd = task.alloc_fd(write_desc);
    Ok((read_fd, write_fd))
}
