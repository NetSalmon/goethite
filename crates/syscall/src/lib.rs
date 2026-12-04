#![no_std]

use core::arch::asm;

use goethite_abi::{
    Fd, ForkFlags, IpcControlCommand, IpcFlags, MMAP_NO_FD, MemoryMapFlags, MemoryProtection,
    MemorySyncFlags, MessageFlags, MessageQueueStat, PosixErrno, RebootCommand,
    SharedMemoryAttachFlags, SharedMemoryStat, Syscall, SyscallOps, SyscallResult, WaitOptions,
    WaitStatus, WaitTarget,
};

pub fn syscall(args: [u64; 8]) -> SyscallResult<u64> {
    let mut ret = args[0];
    unsafe {
        asm!(
            "ecall",
            inout("a0") ret,
            in("a1") args[1],
            in("a2") args[2],
            in("a3") args[3],
            in("a4") args[4],
            in("a5") args[5],
            in("a6") args[6],
            in("a7") args[7],
        );
    }
    let result = ret as i64;

    if result < 0 {
        Err(PosixErrno::from(result.abs()))
    } else {
        Ok(result as u64)
    }
}

pub struct Syscalls;

impl SyscallOps for Syscalls {
    fn open(path: &str, flags: u32, mode: u16) -> SyscallResult<Fd> {
        let result = syscall([
            path.as_ptr() as u64,
            path.len() as u64,
            flags as u64,
            mode as u64,
            0,
            0,
            0,
            Syscall::OPEN.into(),
        ]);

        result.map(|fd| fd as usize)
    }

    fn close(fd: usize) -> SyscallResult<()> {
        syscall([fd as u64, 0, 0, 0, 0, 0, 0, Syscall::CLOSE.into()]).map(|_| ())
    }

    fn read(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
        let result = syscall([
            fd as u64,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            0,
            0,
            0,
            0,
            Syscall::READ.into(),
        ]);

        result.map(|len| len as usize)
    }

    fn write(fd: usize, buf: &[u8]) -> SyscallResult<usize> {
        let result = syscall([
            fd as u64,
            buf.as_ptr() as u64,
            buf.len() as u64,
            0,
            0,
            0,
            0,
            Syscall::WRITE.into(),
        ]);

        result.map(|len| len as usize)
    }

    fn fork(flags: ForkFlags, user_sp: usize, entry: usize, arg: usize) -> SyscallResult<usize> {
        let result = syscall([
            u64::from(flags),
            user_sp as u64,
            entry as u64,
            arg as u64,
            0,
            0,
            0,
            Syscall::FORK.into(),
        ]);

        result.map(|tid| tid as usize)
    }

    fn execve(path: &str, args: &[&str], env: &[(&str, &str)]) -> SyscallResult<i32> {
        let result = syscall([
            path.as_ptr() as u64,
            path.len() as u64,
            args.as_ptr() as u64,
            args.len() as u64,
            env.as_ptr() as u64,
            env.len() as u64,
            0,
            Syscall::EXECVE.into(),
        ]);

        result.map(|v| v as i32)
    }

    fn spawn_process() -> SyscallResult<usize> {
        let result = syscall([0, 0, 0, 0, 0, 0, 0, Syscall::SPAWN_PROCESS.into()]);
        result.map(|tid| tid as usize)
    }

    fn spawn_thread(entry: usize, user_sp: usize, arg: usize) -> SyscallResult<usize> {
        let result = syscall([
            entry as u64,
            user_sp as u64,
            arg as u64,
            0,
            0,
            0,
            0,
            Syscall::SPAWN_THREAD.into(),
        ]);

        result.map(|tid| tid as usize)
    }

    fn read_dir(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
        let result = syscall([
            fd as u64,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            0,
            0,
            0,
            0,
            Syscall::READ_DIR.into(),
        ]);

        result.map(|len| len as usize)
    }

    fn exit(code: i32) -> SyscallResult<()> {
        syscall([code as u64, 0, 0, 0, 0, 0, 0, Syscall::EXIT.into()]).map(|_| ())
    }

    fn wait(tid: usize) -> SyscallResult<usize> {
        let result = syscall([tid as u64, 0, 0, 0, 0, 0, 0, Syscall::WAIT.into()]);
        result.map(|v| v as usize)
    }

    fn wait_pid(
        target: WaitTarget,
        options: WaitOptions,
    ) -> SyscallResult<Option<(usize, WaitStatus)>> {
        let mut raw_status = 0i32;
        let tid = syscall([
            target.to_raw() as u64,
            (&mut raw_status as *mut i32) as u64,
            u32::from(options) as u64,
            0,
            0,
            0,
            0,
            Syscall::WAIT_PID.into(),
        ])?;
        if tid == 0 {
            Ok(None)
        } else {
            Ok(Some((tid as usize, WaitStatus(raw_status))))
        }
    }

    fn sleep(duration: core::time::Duration) -> SyscallResult<()> {
        syscall([
            duration.as_secs(),
            duration.subsec_nanos() as u64,
            0,
            0,
            0,
            0,
            0,
            Syscall::SLEEP.into(),
        ])
        .map(|_| ())
    }

    fn yield_now() -> SyscallResult<()> {
        syscall([0, 0, 0, 0, 0, 0, 0, Syscall::YIELD.into()]).map(|_| ())
    }

    fn reboot(magic1: u32, magic2: u32, command: RebootCommand) -> SyscallResult<()> {
        syscall([
            magic1 as u64,
            magic2 as u64,
            u32::from(command) as u64,
            0,
            0,
            0,
            0,
            Syscall::REBOOT.into(),
        ])
        .map(|_| ())
    }

    fn uid() -> SyscallResult<u32> {
        syscall([0, 0, 0, 0, 0, 0, 0, Syscall::GET_UID.into()]).map(|v| v as u32)
    }

    fn effective_uid() -> SyscallResult<u32> {
        syscall([0, 0, 0, 0, 0, 0, 0, Syscall::GET_EUID.into()]).map(|v| v as u32)
    }

    fn gid() -> SyscallResult<u32> {
        syscall([0, 0, 0, 0, 0, 0, 0, Syscall::GET_GID.into()]).map(|v| v as u32)
    }

    fn effective_gid() -> SyscallResult<u32> {
        syscall([0, 0, 0, 0, 0, 0, 0, Syscall::GET_EGID.into()]).map(|v| v as u32)
    }

    fn set_uid(uid: u32) -> SyscallResult<()> {
        syscall([uid as u64, 0, 0, 0, 0, 0, 0, Syscall::SET_UID.into()]).map(|_| ())
    }

    fn set_effective_uid(effective_uid: u32) -> SyscallResult<()> {
        syscall([
            effective_uid as u64,
            0,
            0,
            0,
            0,
            0,
            0,
            Syscall::SET_EUID.into(),
        ])
        .map(|_| ())
    }

    fn set_gid(gid: u32) -> SyscallResult<()> {
        syscall([gid as u64, 0, 0, 0, 0, 0, 0, Syscall::SET_GID.into()]).map(|_| ())
    }

    fn set_effective_gid(effective_gid: u32) -> SyscallResult<()> {
        syscall([
            effective_gid as u64,
            0,
            0,
            0,
            0,
            0,
            0,
            Syscall::SET_EGID.into(),
        ])
        .map(|_| ())
    }

    fn set_re_uid(real_uid: u32, effective_uid: u32) -> SyscallResult<()> {
        syscall([
            real_uid as u64,
            effective_uid as u64,
            0,
            0,
            0,
            0,
            0,
            Syscall::SET_RE_UID.into(),
        ])
        .map(|_| ())
    }

    fn set_re_gid(real_gid: u32, effective_gid: u32) -> SyscallResult<()> {
        syscall([
            real_gid as u64,
            effective_gid as u64,
            0,
            0,
            0,
            0,
            0,
            Syscall::SET_RE_GID.into(),
        ])
        .map(|_| ())
    }

    fn set_res_uid(real_uid: u32, effective_uid: u32, saved_uid: u32) -> SyscallResult<()> {
        syscall([
            real_uid as u64,
            effective_uid as u64,
            saved_uid as u64,
            0,
            0,
            0,
            0,
            Syscall::SET_RES_UID.into(),
        ])
        .map(|_| ())
    }

    fn set_res_gid(real_gid: u32, effective_gid: u32, saved_gid: u32) -> SyscallResult<()> {
        syscall([
            real_gid as u64,
            effective_gid as u64,
            saved_gid as u64,
            0,
            0,
            0,
            0,
            Syscall::SET_RES_GID.into(),
        ])
        .map(|_| ())
    }

    fn res_uid() -> SyscallResult<(u32, u32, u32)> {
        let mut real_uid = 0u32;
        let mut effective_uid = 0u32;
        let mut saved_uid = 0u32;
        syscall([
            (&mut real_uid as *mut u32) as u64,
            (&mut effective_uid as *mut u32) as u64,
            (&mut saved_uid as *mut u32) as u64,
            0,
            0,
            0,
            0,
            Syscall::GET_RES_UID.into(),
        ])?;
        Ok((real_uid, effective_uid, saved_uid))
    }

    fn res_gid() -> SyscallResult<(u32, u32, u32)> {
        let mut real_gid = 0u32;
        let mut effective_gid = 0u32;
        let mut saved_gid = 0u32;
        syscall([
            (&mut real_gid as *mut u32) as u64,
            (&mut effective_gid as *mut u32) as u64,
            (&mut saved_gid as *mut u32) as u64,
            0,
            0,
            0,
            0,
            Syscall::GET_RES_GID.into(),
        ])?;
        Ok((real_gid, effective_gid, saved_gid))
    }

    fn message_queue_get(key: usize, flags: IpcFlags) -> SyscallResult<usize> {
        syscall([
            key as u64,
            u32::from(flags) as u64,
            0,
            0,
            0,
            0,
            0,
            Syscall::MSG_GET.into(),
        ])
        .map(|id| id as usize)
    }

    fn message_queue_send(
        queue_id: usize,
        message_type: i64,
        payload: &[u8],
        flags: MessageFlags,
    ) -> SyscallResult<()> {
        syscall([
            queue_id as u64,
            message_type as u64,
            payload.as_ptr() as u64,
            payload.len() as u64,
            u32::from(flags) as u64,
            0,
            0,
            Syscall::MSG_SEND.into(),
        ])
        .map(|_| ())
    }

    fn message_queue_recv(
        queue_id: usize,
        buf: &mut [u8],
        message_type: i64,
        flags: MessageFlags,
    ) -> SyscallResult<(i64, usize)> {
        let mut out_type = 0i64;
        let len = syscall([
            queue_id as u64,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            message_type as u64,
            u32::from(flags) as u64,
            (&mut out_type as *mut i64) as u64,
            0,
            Syscall::MSG_RECV.into(),
        ])?;
        Ok((out_type, len as usize))
    }

    fn message_queue_ctl(
        queue_id: usize,
        command: IpcControlCommand,
        buf: Option<&mut MessageQueueStat>,
    ) -> SyscallResult<()> {
        let buf_ptr = match buf {
            Some(stat) => (stat as *mut MessageQueueStat) as u64,
            None => 0,
        };
        syscall([
            queue_id as u64,
            u32::from(command) as u64,
            buf_ptr,
            0,
            0,
            0,
            0,
            Syscall::MSG_CTL.into(),
        ])
        .map(|_| ())
    }

    fn memory_map(
        addr: Option<usize>,
        len: usize,
        prot: MemoryProtection,
        flags: MemoryMapFlags,
        fd: Option<Fd>,
        offset: usize,
    ) -> SyscallResult<usize> {
        syscall([
            addr.unwrap_or(0) as u64,
            len as u64,
            u32::from(prot) as u64,
            u32::from(flags) as u64,
            fd.unwrap_or(MMAP_NO_FD) as u64,
            offset as u64,
            0,
            Syscall::MMAP.into(),
        ])
        .map(|va| va as usize)
    }

    fn memory_unmap(addr: usize, len: usize) -> SyscallResult<()> {
        syscall([
            addr as u64,
            len as u64,
            0,
            0,
            0,
            0,
            0,
            Syscall::MUNMAP.into(),
        ])
        .map(|_| ())
    }

    fn memory_protect(addr: usize, len: usize, prot: MemoryProtection) -> SyscallResult<()> {
        syscall([
            addr as u64,
            len as u64,
            u32::from(prot) as u64,
            0,
            0,
            0,
            0,
            Syscall::MPROTECT.into(),
        ])
        .map(|_| ())
    }

    fn memory_sync(addr: usize, len: usize, flags: MemorySyncFlags) -> SyscallResult<()> {
        syscall([
            addr as u64,
            len as u64,
            u32::from(flags) as u64,
            0,
            0,
            0,
            0,
            Syscall::MSYNC.into(),
        ])
        .map(|_| ())
    }

    fn shared_memory_get(key: usize, size: usize, flags: IpcFlags) -> SyscallResult<usize> {
        syscall([
            key as u64,
            size as u64,
            u32::from(flags) as u64,
            0,
            0,
            0,
            0,
            Syscall::SHM_GET.into(),
        ])
        .map(|id| id as usize)
    }

    fn shared_memory_attach(
        shm_id: usize,
        addr: Option<usize>,
        flags: SharedMemoryAttachFlags,
    ) -> SyscallResult<usize> {
        syscall([
            shm_id as u64,
            addr.unwrap_or(0) as u64,
            u32::from(flags) as u64,
            0,
            0,
            0,
            0,
            Syscall::SHM_ATTACH.into(),
        ])
        .map(|va| va as usize)
    }

    fn shared_memory_detach(addr: usize) -> SyscallResult<()> {
        syscall([addr as u64, 0, 0, 0, 0, 0, 0, Syscall::SHM_DETACH.into()]).map(|_| ())
    }

    fn shared_memory_ctl(
        shm_id: usize,
        command: IpcControlCommand,
        buf: Option<&mut SharedMemoryStat>,
    ) -> SyscallResult<()> {
        let buf_ptr = match buf {
            Some(stat) => (stat as *mut SharedMemoryStat) as u64,
            None => 0,
        };
        syscall([
            shm_id as u64,
            u32::from(command) as u64,
            buf_ptr,
            0,
            0,
            0,
            0,
            Syscall::SHM_CTL.into(),
        ])
        .map(|_| ())
    }

    fn pipe(flags: u32) -> SyscallResult<(Fd, Fd)> {
        let mut fds = [0usize; 2];
        syscall([
            fds.as_mut_ptr() as u64,
            flags as u64,
            0,
            0,
            0,
            0,
            0,
            Syscall::PIPE.into(),
        ])?;
        Ok((fds[0], fds[1]))
    }
}
