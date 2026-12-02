use alloc::string::String;
use core::panic::PanicInfo;

use fdt::FdtError;
use goethite_console::eprintln;
use goethite_fs::{device::IoError as FsIoError, error::FsError};
use goethite_riscv64::sbi::srst::{ResetReason, ResetType};

use crate::{
    mm::{address_space::AddressSpaceError, object::AllocError},
    proc::exec::ExecError,
};

#[panic_handler]
fn panic_handler(info: &PanicInfo<'_>) -> ! {
    eprintln!("kernel panicked at : {}:", info);
    eprintln!("{}", info.message());
    let _ = goethite_riscv64::sbi::srst::system_reset(ResetType::SHUTDOWN, ResetReason::NONE);

    loop {
        core::hint::spin_loop();
    }
}

/// 用户账户（`passwd`）与口令凭据（`shadow`）数据库操作错误。
#[derive(Debug, thiserror::Error)]
pub enum UserError {
    /// 输入字节流不是合法 UTF-8。
    #[error("invalid utf-8 in user database")]
    InvalidUtf8(#[from] core::str::Utf8Error),
    /// 某一行记录的字段数不符合格式要求（`line` 为 1-based 行号）。
    #[error("invalid field count at line {line}: expected {expected}")]
    InvalidFieldCount { line: usize, expected: usize },
    /// 字段为空或包含非法字符（`:`、`\n`、`\r`、`\0` 等）。
    #[error("invalid field `{field}`")]
    InvalidField { field: &'static str },
    /// 整数字段解析失败。
    #[error("invalid integer in field `{field}`")]
    InvalidInt { field: &'static str },
    /// PHC 密码哈希解析或校验失败。
    #[error("password hash error: {0}")]
    PasswordHash(argon2::password_hash::Error),
    /// Argon2 算法或参数错误。
    #[error("argon2 error: {0}")]
    Argon2(argon2::Error),
    /// 用户名重复。
    #[error("duplicate user name: {0}")]
    DuplicateName(String),
    /// UID 重复。
    #[error("duplicate uid: {0}")]
    DuplicateUid(u32),
    /// 未找到目标用户。
    #[error("user not found")]
    NotFound,
    /// 未找到硬件熵源设备（`/dev/hwrng`），无法生成随机盐。
    #[error("no entropy source available")]
    NoEntropy,
    /// 从硬件熵源设备读取随机字节失败。
    #[error("entropy source i/o error")]
    EntropyIo,
    /// 文件系统读写错误。
    #[error(transparent)]
    Fs(#[from] FsError),
}

impl From<argon2::password_hash::Error> for UserError {
    fn from(err: argon2::password_hash::Error) -> Self {
        Self::PasswordHash(err)
    }
}

impl From<argon2::password_hash::phc::Error> for UserError {
    fn from(err: argon2::password_hash::phc::Error) -> Self {
        Self::PasswordHash(err.into())
    }
}

impl From<argon2::Error> for UserError {
    fn from(err: argon2::Error) -> Self {
        Self::Argon2(err)
    }
}

/// 用户子系统统一结果类型。
pub type UserResult<T> = Result<T, UserError>;

/// 用户组（`group`）数据库操作错误。
#[derive(Debug, thiserror::Error)]
pub enum GroupError {
    /// 输入字节流不是合法 UTF-8。
    #[error("invalid utf-8 in group database")]
    InvalidUtf8(#[from] core::str::Utf8Error),
    /// 某一行记录的字段数不符合格式要求（`line` 为 1-based 行号）。
    #[error("invalid field count at line {line}: expected {expected}")]
    InvalidFieldCount { line: usize, expected: usize },
    /// 字段为空或包含非法字符（`:`、`,`、`\n`、`\r`、`\0` 等）。
    #[error("invalid field `{field}`")]
    InvalidField { field: &'static str },
    /// 整数字段解析失败。
    #[error("invalid integer in field `{field}`")]
    InvalidInt { field: &'static str },
    /// 组名重复。
    #[error("duplicate group name: {0}")]
    DuplicateName(String),
    /// GID 重复。
    #[error("duplicate gid: {0}")]
    DuplicateGid(u32),
    /// 未找到目标用户组。
    #[error("group not found")]
    NotFound,
    /// 文件系统读写错误。
    #[error(transparent)]
    Fs(#[from] FsError),
}

/// 用户组子系统统一结果类型。
pub type GroupResult<T> = Result<T, GroupError>;

#[derive(thiserror::Error, Debug)]
pub enum KernelError {
    #[error(transparent)]
    MemoryAlloc(#[from] AllocError),
    #[error(transparent)]
    AddressSpace(#[from] AddressSpaceError),
    /// 用户程序（ELF）加载错误。
    #[error(transparent)]
    Exec(#[from] ExecError),
    #[error("memory reg not found")]
    MissingMemoryReg,
    #[error("memory node not found")]
    MissingMemoryNode,
    #[error("{0}")]
    Fdt(FdtError),
    /// 设备树中没有任何块设备可供挂载根文件系统。
    #[error("no block device found")]
    NoBlockDevice,
    /// 块设备上不是 MINIX v1 文件系统。
    #[error("block device is not a minix v1 filesystem")]
    NotMinixFs,
    /// 文件系统层 I/O 错误。
    #[error(transparent)]
    FsIo(#[from] FsIoError),
    /// 文件系统层通用错误。
    #[error(transparent)]
    Fs(#[from] FsError),
    /// 用户账户 / 口令数据库错误。
    #[error(transparent)]
    User(#[from] UserError),
    /// 用户组数据库错误。
    #[error(transparent)]
    Group(#[from] GroupError),
}

pub type KernelResult<T> = Result<T, KernelError>;
