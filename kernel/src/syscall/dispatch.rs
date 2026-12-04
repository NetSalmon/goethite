//! 系统调用分发：按 `a7` 解码并调用 [`SyscallHandler`]。

#[allow(unused_imports)]
use super::*;

fn encode_result<T>(result: SyscallResult<T>, ok_val: impl FnOnce(T) -> i64) -> u64 {
    match result {
        Ok(v) => ok_val(v) as u64,
        Err(errno) => (-i64::from(errno)) as u64,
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
