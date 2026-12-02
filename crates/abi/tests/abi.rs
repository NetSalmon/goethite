use goethite_abi::{
    ForkFlags, IPC_PRIVATE, IpcControlCommand, IpcFlags, MessageFlags, MessageQueueStat,
    PosixErrno, Syscall, SyscallOps, SyscallResult,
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

    let number: u64 = Syscall::WRITE.into();
    assert_eq!(number, 3);
    assert_eq!(Syscall::from(6u64), Syscall::FORK);
    assert_eq!(Syscall::from(19u64), Syscall::SET_UID);
    assert_eq!(Syscall::from(28u64), Syscall::GET_RES_GID);
    assert_eq!(Syscall::from(29u64), Syscall::MSG_GET);
    assert_eq!(Syscall::from(32u64), Syscall::MSG_CTL);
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
        Unimplemented::anonymous_map(0x1000, 0, 0x1000, 0),
        Err(PosixErrno::ENOSYS)
    );
    assert_eq!(
        Unimplemented::file_map(0x1000, 0, 0x1000, 0, "/init", 0),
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

    let result: SyscallResult<()> = Err(PosixErrno::EINVAL);
    assert_eq!(result, Err(PosixErrno::EINVAL));
}
