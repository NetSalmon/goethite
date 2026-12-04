use goethite_abi::{
    ForkFlags, IPC_PRIVATE, IpcControlCommand, IpcFlags, MMAP_NO_FD, MemoryMapFlags,
    MemoryProtection, MemorySyncFlags, MessageFlags, MessageQueueStat, PosixErrno,
    SharedMemoryAttachFlags, SharedMemoryStat, Syscall, SyscallOps, SyscallResult, WaitOptions,
    WaitStatus, WaitTarget,
};

#[test]
fn errno_values_match_linux() {
    assert_eq!(PosixErrno::EPERM.0, 1);
    assert_eq!(PosixErrno::ENOENT.0, 2);
    assert_eq!(PosixErrno::EIO.0, 5);
    assert_eq!(PosixErrno::EAGAIN.0, 11);
    assert_eq!(PosixErrno::ENOMEM.0, 12);
    assert_eq!(PosixErrno::EINVAL.0, 22);
    assert_eq!(PosixErrno::ENOSYS.0, 38);
    assert_eq!(PosixErrno::ENOTSUP.0, 95);
    assert_eq!(PosixErrno::EHWPOISON.0, 133);
}

#[test]
fn errno_aliases_share_values() {
    assert_eq!(PosixErrno::EAGAIN, PosixErrno::EWOULDBLOCK);
    assert_eq!(PosixErrno::EDEADLK, PosixErrno::EDEADLOCK);
    assert_eq!(PosixErrno::EOPNOTSUPP, PosixErrno::ENOTSUP);
}

#[test]
fn errno_conversions_and_debug() {
    let errno: i64 = PosixErrno::ENOENT.into();
    assert_eq!(errno, 2);
    assert_eq!(PosixErrno::from(22i64), PosixErrno::EINVAL);
    assert_eq!(format!("{:?}", PosixErrno::EACCES), "PosixErrno::EACCES");
    assert_eq!(format!("{:?}", PosixErrno::from(41i64)), "unknown");
}

#[test]
fn syscall_numbers() {
    assert_eq!(Syscall::OPEN.0, 0);
    assert_eq!(Syscall::CLOSE.0, 1);
    assert_eq!(Syscall::READ.0, 2);
    assert_eq!(Syscall::WRITE.0, 3);
    assert_eq!(Syscall::EXECVE.0, 7);
    assert_eq!(Syscall::SPAWN_PROCESS.0, 8);
    assert_eq!(Syscall::SPAWN_THREAD.0, 9);
    assert_eq!(Syscall::GET_UID.0, 15);
    assert_eq!(Syscall::GET_EUID.0, 16);
    assert_eq!(Syscall::GET_GID.0, 17);
    assert_eq!(Syscall::GET_EGID.0, 18);
    assert_eq!(Syscall::SET_UID.0, 19);
    assert_eq!(Syscall::SET_EUID.0, 20);
    assert_eq!(Syscall::SET_GID.0, 21);
    assert_eq!(Syscall::SET_EGID.0, 22);
    assert_eq!(Syscall::SET_RE_UID.0, 23);
    assert_eq!(Syscall::SET_RE_GID.0, 24);
    assert_eq!(Syscall::SET_RES_UID.0, 25);
    assert_eq!(Syscall::SET_RES_GID.0, 26);
    assert_eq!(Syscall::GET_RES_UID.0, 27);
    assert_eq!(Syscall::GET_RES_GID.0, 28);
    assert_eq!(Syscall::MSG_GET.0, 29);
    assert_eq!(Syscall::MSG_SEND.0, 30);
    assert_eq!(Syscall::MSG_RECV.0, 31);
    assert_eq!(Syscall::MSG_CTL.0, 32);
    assert_eq!(Syscall::MMAP.0, 33);
    assert_eq!(Syscall::MUNMAP.0, 34);
    assert_eq!(Syscall::MPROTECT.0, 35);
    assert_eq!(Syscall::MSYNC.0, 36);
    assert_eq!(Syscall::SHM_GET.0, 37);
    assert_eq!(Syscall::SHM_ATTACH.0, 38);
    assert_eq!(Syscall::SHM_DETACH.0, 39);
    assert_eq!(Syscall::SHM_CTL.0, 40);
    assert_eq!(Syscall::PIPE.0, 41);
    assert_eq!(Syscall::WAIT_PID.0, 42);
    assert_eq!(Syscall::SLEEP.0, 43);

    let number: u64 = Syscall::WRITE.into();
    assert_eq!(number, 3);
    assert_eq!(Syscall::from(6u64), Syscall::FORK);
    assert_eq!(Syscall::from(19u64), Syscall::SET_UID);
    assert_eq!(Syscall::from(28u64), Syscall::GET_RES_GID);
    assert_eq!(Syscall::from(29u64), Syscall::MSG_GET);
    assert_eq!(Syscall::from(32u64), Syscall::MSG_CTL);
    assert_eq!(Syscall::from(33u64), Syscall::MMAP);
    assert_eq!(Syscall::from(36u64), Syscall::MSYNC);
    assert_eq!(Syscall::from(37u64), Syscall::SHM_GET);
    assert_eq!(Syscall::from(40u64), Syscall::SHM_CTL);
    assert_eq!(Syscall::from(41u64), Syscall::PIPE);
    assert_eq!(Syscall::from(42u64), Syscall::WAIT_PID);
    assert_eq!(Syscall::from(43u64), Syscall::SLEEP);
}

#[test]
fn ipc_flags_and_commands_match_linux() {
    assert_eq!(IPC_PRIVATE, 0);
    assert_eq!(IpcControlCommand::REMOVE_ID.0, 0);
    assert_eq!(IpcControlCommand::SET.0, 1);
    assert_eq!(IpcControlCommand::STAT.0, 2);

    let ipc = IpcFlags::builder()
        .set_create(true)
        .set_exclusive(true)
        .set_no_wait(true)
        .set_mode(0o640)
        .build();
    assert_eq!(u32::from(ipc), 0o07640);
    assert!(ipc.create());
    assert!(ipc.exclusive());
    assert!(ipc.no_wait());
    assert_eq!(ipc.mode(), 0o640);

    let msg = MessageFlags::builder()
        .set_no_error(true)
        .set_except(true)
        .set_copy(true)
        .set_no_wait(true)
        .build();
    assert_eq!(u32::from(msg), 0o74000);
    assert!(msg.no_error());
    assert!(msg.except());
    assert!(msg.copy());
    assert!(msg.no_wait());
    assert!(msg.ipc().no_wait());

    let shm_attach = SharedMemoryAttachFlags::builder()
        .set_read_only(true)
        .set_round_down(true)
        .set_remap(true)
        .set_exec(true)
        .build();
    assert_eq!(u32::from(shm_attach), 0o170000);
    assert!(shm_attach.read_only());
    assert!(shm_attach.round_down());
    assert!(shm_attach.remap());
    assert!(shm_attach.exec());
}

#[test]
fn mmap_flags_and_protections_match_linux() {
    assert_eq!(MMAP_NO_FD, usize::MAX);

    assert_eq!(u32::from(MemoryProtection::none()), 0x0);
    assert_eq!(u32::from(MemoryProtection::read_only()), 0x1);
    assert_eq!(u32::from(MemoryProtection::read_write()), 0x3);
    assert_eq!(u32::from(MemoryProtection::read_exec()), 0x5);

    let prot = MemoryProtection::builder()
        .set_read(true)
        .set_write(true)
        .set_execute(true)
        .build();
    assert_eq!(u32::from(prot), 0x7);

    assert_eq!(u32::from(MemoryMapFlags::shared_file()), 0x01);
    assert_eq!(u32::from(MemoryMapFlags::private_file()), 0x02);
    assert_eq!(u32::from(MemoryMapFlags::shared_anonymous()), 0x21);
    assert_eq!(u32::from(MemoryMapFlags::private_anonymous()), 0x22);

    let map_flags = MemoryMapFlags::builder()
        .set_private(true)
        .set_anonymous(true)
        .set_fixed(true)
        .set_fixed_no_replace(true)
        .build();
    assert_eq!(u32::from(map_flags), 0x100032);
    assert!(map_flags.private());
    assert!(map_flags.anonymous());
    assert!(map_flags.fixed());
    assert!(map_flags.fixed_no_replace());

    let sync_flags = MemorySyncFlags::builder()
        .set_sync(true)
        .set_invalidate(true)
        .build();
    assert_eq!(u32::from(sync_flags), 0x6);
    assert!(!sync_flags.async_sync());
    assert!(sync_flags.invalidate());
    assert!(sync_flags.sync());
}

#[test]
fn wait_types_match_linux() {
    assert_eq!(WaitTarget::Any.to_raw(), -1);
    assert_eq!(WaitTarget::CurrentProcessGroup.to_raw(), 0);
    assert_eq!(WaitTarget::Task(42).to_raw(), 42);
    assert_eq!(WaitTarget::ProcessGroup(7).to_raw(), -7);

    assert_eq!(WaitTarget::from_raw(-1), WaitTarget::Any);
    assert_eq!(WaitTarget::from_raw(0), WaitTarget::CurrentProcessGroup);
    assert_eq!(WaitTarget::from_raw(42), WaitTarget::Task(42));
    assert_eq!(WaitTarget::from_raw(-7), WaitTarget::ProcessGroup(7));

    let opts = WaitOptions::builder()
        .set_no_hang(true)
        .set_untraced(true)
        .set_continued(true)
        .set_no_wait(true)
        .build();
    assert_eq!(u32::from(opts), 0x0100_000b);
    assert!(opts.no_hang());
    assert!(opts.untraced());
    assert!(opts.continued());
    assert!(opts.no_wait());

    let st = WaitStatus::exited(42);
    assert_eq!(st.raw(), 42 << 8);
    assert!(st.is_exited());
    assert_eq!(st.exit_code(), Some(42));
}

#[test]
fn fork_flags_presets() {
    let proc_flags = ForkFlags::process();
    assert!(!proc_flags.share_vm());
    assert!(!proc_flags.share_files());
    assert!(!proc_flags.share_tgid());
    assert!(!proc_flags.share_stack());

    let thread_flags = ForkFlags::thread();
    assert!(thread_flags.share_vm());
    assert!(thread_flags.share_files());
    assert!(thread_flags.share_tgid());
    assert!(!thread_flags.share_stack());
}

struct Unimplemented;

impl SyscallOps for Unimplemented {}

#[test]
fn default_syscall_methods_report_enosys() {
    assert_eq!(Unimplemented::open("/init", 0, 0), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::close(3), Err(PosixErrno::ENOSYS));

    let mut buffer = [0u8; 4];
    assert_eq!(Unimplemented::read(3, &mut buffer), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::write(3, b"data"), Err(PosixErrno::ENOSYS));
    assert_eq!(
        Unimplemented::read_dir(3, &mut buffer),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(Unimplemented::exit(0), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::wait(0), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::yield_now(), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::stat(3), Err(PosixErrno::ENOSYS));
    assert_eq!(
        Unimplemented::file_stat("/etc/passwd"),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::fork(ForkFlags::process(), 0, 0, 0),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(Unimplemented::spawn_process(), Err(PosixErrno::ENOSYS));
    assert_eq!(
        Unimplemented::spawn_thread(0x1000, 0x2000, 42),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::execve("/bin/sh", &["sh"], &[("PATH", "/")]),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::memory_map(
            None,
            4096,
            MemoryProtection::read_write(),
            MemoryMapFlags::private_anonymous(),
            None,
            0,
        ),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::memory_unmap(0x1000, 4096),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::memory_protect(0x1000, 4096, MemoryProtection::read_only()),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::memory_sync(0x1000, 4096, MemorySyncFlags::new()),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(Unimplemented::uid(), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::effective_uid(), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::gid(), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::effective_gid(), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::set_uid(1000), Err(PosixErrno::ENOSYS));
    assert_eq!(
        Unimplemented::set_effective_uid(1000),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(Unimplemented::set_gid(1000), Err(PosixErrno::ENOSYS));
    assert_eq!(
        Unimplemented::set_effective_gid(1000),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::set_re_uid(goethite_abi::ID_UNCHANGED, 1000),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::set_re_gid(goethite_abi::ID_UNCHANGED, 1000),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::set_res_uid(1000, 1000, 1000),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::set_res_gid(1000, 1000, 1000),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(Unimplemented::res_uid(), Err(PosixErrno::ENOSYS));
    assert_eq!(Unimplemented::res_gid(), Err(PosixErrno::ENOSYS));
    assert_eq!(
        Unimplemented::message_queue_get(IPC_PRIVATE, IpcFlags::new()),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::message_queue_send(0, 1, b"hi", MessageFlags::new()),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::message_queue_recv(0, &mut buffer, 0, MessageFlags::new()),
        Err(PosixErrno::ENOSYS)
    );
    let mut stat = MessageQueueStat::default();
    assert_eq!(
        Unimplemented::message_queue_ctl(0, IpcControlCommand::STAT, Some(&mut stat)),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::shared_memory_get(IPC_PRIVATE, 4096, IpcFlags::new()),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::shared_memory_attach(0, None, SharedMemoryAttachFlags::new()),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::shared_memory_detach(0x2_0000_0000),
        Err(PosixErrno::ENOSYS)
    );
    let mut shm_stat = SharedMemoryStat::default();
    assert_eq!(
        Unimplemented::shared_memory_ctl(0, IpcControlCommand::STAT, Some(&mut shm_stat)),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(Unimplemented::pipe(0), Err(PosixErrno::ENOSYS));
    assert_eq!(
        Unimplemented::wait_pid(WaitTarget::Any, WaitOptions::new()),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::sleep(core::time::Duration::from_millis(10)),
        Err(PosixErrno::ENOSYS)
    );

    let result: SyscallResult<()> = Err(PosixErrno::EINVAL);
    assert_eq!(result, Err(PosixErrno::EINVAL));
}
