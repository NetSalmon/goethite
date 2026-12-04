//! POSIX `<unistd.h>` / `<fcntl.h>` / `<sys/wait.h>` 系统调用转换层。
//!
//! 将 C 风格参数（NUL 结尾字符串、`char *const argv[]`、`"KEY=VALUE"` `char *const envp[]`）
//! 转换为 goethite 原生切片 ABI，并将 `PosixErrno` 转换为 `-1` + `errno`。

#![cfg(target_arch = "riscv64")]

use core::{
    ffi::{c_char, c_int, c_uint, c_void},
    mem::size_of,
    slice, str,
};

use goethite_abi::{PosixErrno, SyscallOps, SyscallResult};
use goethite_syscall::Syscalls;

use crate::{
    alloc::{free, malloc},
    errno::set_errno,
    string::strlen,
};

#[inline]
fn convert_i32<T: TryInto<c_int>>(res: SyscallResult<T>) -> c_int {
    match res {
        Ok(v) => v.try_into().unwrap_or(0),
        Err(e) => {
            set_errno(e.0 as c_int);
            -1
        }
    }
}

#[inline]
fn convert_isize(res: SyscallResult<usize>) -> isize {
    match res {
        Ok(v) => v as isize,
        Err(e) => {
            set_errno(e.0 as c_int);
            -1
        }
    }
}

unsafe fn cstr_to_str<'a>(s: *const c_char) -> Result<&'a str, PosixErrno> {
    if s.is_null() {
        return Err(PosixErrno::EFAULT);
    }
    let len = unsafe { strlen(s) };
    let bytes = unsafe { slice::from_raw_parts(s as *const u8, len) };
    str::from_utf8(bytes).map_err(|_| PosixErrno::EINVAL)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn open(path: *const c_char, flags: c_int, mode: c_uint) -> c_int {
    let Ok(path_str) = (unsafe { cstr_to_str(path) }) else {
        set_errno(PosixErrno::EINVAL.0 as c_int);
        return -1;
    };
    convert_i32(Syscalls::open(path_str, flags as u32, mode as u16))
}

#[unsafe(no_mangle)]
pub extern "C" fn close(fd: c_int) -> c_int {
    if fd < 0 {
        set_errno(PosixErrno::EBADF.0 as c_int);
        return -1;
    }
    match Syscalls::close(fd as usize) {
        Ok(()) => 0,
        Err(e) => {
            set_errno(e.0 as c_int);
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize {
    if fd < 0 {
        set_errno(PosixErrno::EBADF.0 as c_int);
        return -1;
    }
    if buf.is_null() && count != 0 {
        set_errno(PosixErrno::EFAULT.0 as c_int);
        return -1;
    }
    let dst = unsafe { slice::from_raw_parts_mut(buf as *mut u8, count) };
    convert_isize(Syscalls::read(fd as usize, dst))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn write(fd: c_int, buf: *const c_void, count: usize) -> isize {
    if fd < 0 {
        set_errno(PosixErrno::EBADF.0 as c_int);
        return -1;
    }
    if buf.is_null() && count != 0 {
        set_errno(PosixErrno::EFAULT.0 as c_int);
        return -1;
    }
    let src = unsafe { slice::from_raw_parts(buf as *const u8, count) };
    convert_isize(Syscalls::write(fd as usize, src))
}

#[unsafe(no_mangle)]
pub extern "C" fn fork() -> c_int {
    convert_i32(Syscalls::spawn_process())
}

/// POSIX `execve`：把 C 风格 `argv` / `envp`（`"K=V"`）转换为 goethite 原生 `&[&str]` / `&[(&str, &str)]`。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn execve(
    path: *const c_char,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int {
    let path_str = match unsafe { cstr_to_str(path) } {
        Ok(s) => s,
        Err(e) => {
            set_errno(e.0 as c_int);
            return -1;
        }
    };

    // 统计 argv 长度
    let mut argc = 0usize;
    if !argv.is_null() {
        unsafe {
            while !(*argv.add(argc)).is_null() {
                argc += 1;
            }
        }
    }
    let args_buf = if argc > 0 {
        let p = unsafe { malloc(argc * size_of::<&str>()) as *mut &str };
        if p.is_null() {
            set_errno(PosixErrno::ENOMEM.0 as c_int);
            return -1;
        }
        for i in 0..argc {
            match unsafe { cstr_to_str(*argv.add(i)) } {
                Ok(s) => unsafe { p.add(i).write(s) },
                Err(e) => {
                    unsafe { free(p as *mut c_void) };
                    set_errno(e.0 as c_int);
                    return -1;
                }
            }
        }
        p
    } else {
        core::ptr::null_mut()
    };

    // 统计 envp 长度并拆分为 (&str, &str)
    let mut env_cap = 0usize;
    if !envp.is_null() {
        unsafe {
            while !(*envp.add(env_cap)).is_null() {
                env_cap += 1;
            }
        }
    }
    let mut env_count = 0usize;
    let env_buf = if env_cap > 0 {
        let p = unsafe { malloc(env_cap * size_of::<(&str, &str)>()) as *mut (&str, &str) };
        if p.is_null() {
            if !args_buf.is_null() {
                unsafe { free(args_buf as *mut c_void) };
            }
            set_errno(PosixErrno::ENOMEM.0 as c_int);
            return -1;
        }
        for i in 0..env_cap {
            match unsafe { cstr_to_str(*envp.add(i)) } {
                Ok(entry) => {
                    if let Some((k, v)) = entry.split_once('=') {
                        unsafe { p.add(env_count).write((k, v)) };
                        env_count += 1;
                    }
                }
                Err(e) => {
                    unsafe {
                        free(p as *mut c_void);
                        if !args_buf.is_null() {
                            free(args_buf as *mut c_void);
                        }
                    }
                    set_errno(e.0 as c_int);
                    return -1;
                }
            }
        }
        p
    } else {
        core::ptr::null_mut()
    };

    let args_slice = if argc > 0 {
        unsafe { slice::from_raw_parts(args_buf, argc) }
    } else {
        &[]
    };
    let env_slice = if env_count > 0 {
        unsafe { slice::from_raw_parts(env_buf, env_count) }
    } else {
        &[]
    };

    let res = Syscalls::execve(path_str, args_slice, env_slice);

    // 仅在 execve 失败返回时释放临时缓冲
    unsafe {
        if !env_buf.is_null() {
            free(env_buf as *mut c_void);
        }
        if !args_buf.is_null() {
            free(args_buf as *mut c_void);
        }
    }
    convert_i32(res)
}

/// POSIX `WNOHANG` 标志。
pub const WNOHANG: c_int = 1;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int {
    let target = goethite_abi::WaitTarget::from_raw(pid as i64);
    let opts = goethite_abi::WaitOptions::from(options as u32);
    match Syscalls::wait_pid(target, opts) {
        Ok(Some((tid, wstatus))) => {
            if !status.is_null() {
                unsafe { *status = wstatus.raw() };
            }
            tid as c_int
        }
        Ok(None) => 0,
        Err(e) => {
            set_errno(e.0 as c_int);
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wait(status: *mut c_int) -> c_int {
    unsafe { waitpid(-1, status, 0) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sleep(seconds: u32) -> u32 {
    match Syscalls::sleep(core::time::Duration::from_secs(seconds as u64)) {
        Ok(()) => 0,
        Err(e) => {
            set_errno(e.0 as c_int);
            seconds
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn usleep(usec: u32) -> c_int {
    match Syscalls::sleep(core::time::Duration::from_micros(usec as u64)) {
        Ok(()) => 0,
        Err(e) => {
            set_errno(e.0 as c_int);
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sched_yield() -> c_int {
    match Syscalls::yield_now() {
        Ok(()) => 0,
        Err(e) => {
            set_errno(e.0 as c_int);
            -1
        }
    }
}

#[inline]
fn convert_unit(res: SyscallResult<()>) -> c_int {
    match res {
        Ok(()) => 0,
        Err(e) => {
            set_errno(e.0 as c_int);
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn getuid() -> c_uint {
    Syscalls::uid().unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn geteuid() -> c_uint {
    Syscalls::effective_uid().unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn getgid() -> c_uint {
    Syscalls::gid().unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn getegid() -> c_uint {
    Syscalls::effective_gid().unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn setuid(uid: c_uint) -> c_int {
    convert_unit(Syscalls::set_uid(uid))
}

#[unsafe(no_mangle)]
pub extern "C" fn seteuid(euid: c_uint) -> c_int {
    convert_unit(Syscalls::set_effective_uid(euid))
}

#[unsafe(no_mangle)]
pub extern "C" fn setgid(gid: c_uint) -> c_int {
    convert_unit(Syscalls::set_gid(gid))
}

#[unsafe(no_mangle)]
pub extern "C" fn setegid(egid: c_uint) -> c_int {
    convert_unit(Syscalls::set_effective_gid(egid))
}

#[unsafe(no_mangle)]
pub extern "C" fn setreuid(ruid: c_uint, euid: c_uint) -> c_int {
    convert_unit(Syscalls::set_re_uid(ruid, euid))
}

#[unsafe(no_mangle)]
pub extern "C" fn setregid(rgid: c_uint, egid: c_uint) -> c_int {
    convert_unit(Syscalls::set_re_gid(rgid, egid))
}

#[unsafe(no_mangle)]
pub extern "C" fn setresuid(ruid: c_uint, euid: c_uint, suid: c_uint) -> c_int {
    convert_unit(Syscalls::set_res_uid(ruid, euid, suid))
}

#[unsafe(no_mangle)]
pub extern "C" fn setresgid(rgid: c_uint, egid: c_uint, sgid: c_uint) -> c_int {
    convert_unit(Syscalls::set_res_gid(rgid, egid, sgid))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getresuid(
    ruid: *mut c_uint,
    euid: *mut c_uint,
    suid: *mut c_uint,
) -> c_int {
    if ruid.is_null() || euid.is_null() || suid.is_null() {
        set_errno(PosixErrno::EFAULT.0 as c_int);
        return -1;
    }
    match Syscalls::res_uid() {
        Ok((r, e, s)) => {
            unsafe {
                *ruid = r;
                *euid = e;
                *suid = s;
            }
            0
        }
        Err(err) => {
            set_errno(err.0 as c_int);
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getresgid(
    rgid: *mut c_uint,
    egid: *mut c_uint,
    sgid: *mut c_uint,
) -> c_int {
    if rgid.is_null() || egid.is_null() || sgid.is_null() {
        set_errno(PosixErrno::EFAULT.0 as c_int);
        return -1;
    }
    match Syscalls::res_gid() {
        Ok((r, e, s)) => {
            unsafe {
                *rgid = r;
                *egid = e;
                *sgid = s;
            }
            0
        }
        Err(err) => {
            set_errno(err.0 as c_int);
            -1
        }
    }
}
