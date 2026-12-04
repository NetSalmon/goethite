use crate::device::IoError;

/// 统一文件系统错误，语义对应 POSIX errno（见 [`FsError::errno`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FsError {
    /// 路径分量不存在（ENOENT）。
    #[error("not found")]
    NotFound,
    /// 路径上的某个分量不是目录（ENOTDIR）。
    #[error("not a directory")]
    NotDirectory,
    /// 目标本身是目录，却按普通文件操作（EISDIR）。
    #[error("is a directory")]
    IsDirectory,
    /// 已存在（EEXIST）。
    #[error("already exists")]
    AlreadyExists,
    /// 目录非空（ENOTEMPTY）。
    #[error("directory not empty")]
    NotEmpty,
    /// 权限不足（EACCES）。
    #[error("permission denied")]
    PermissionDenied,
    /// 文件名过长（ENAMETOOLONG）。
    #[error("name too long")]
    NameTooLong,
    /// 符号链接跳数过多（ELOOP）。
    #[error("too many symbolic links")]
    TooManyLinks,
    /// 资源忙（EBUSY），如卸载仍被使用的挂载、删除挂载点。
    #[error("device or resource busy")]
    Busy,
    /// 没有对应的设备 / 文件系统类型（ENODEV）。
    #[error("no such device")]
    NoDevice,
    /// 只读文件系统（EROFS）。
    #[error("read-only file system")]
    ReadOnly,
    /// 跨设备（EXDEV）。
    #[error("cross-device operation")]
    CrossDevice,
    /// 磁盘空间不足（ENOSPC）。
    #[error("no space left on device")]
    NoSpace,
    /// 参数非法（EINVAL）。
    #[error("invalid argument")]
    InvalidArgument,
    /// 设备 I/O 错误（EIO）。
    #[error("I/O error")]
    Io,
    /// 内存不足（ENOMEM）。
    #[error("out of memory")]
    OutOfMemory,
    /// 操作会阻塞或资源暂时不可用（EAGAIN / EWOULDBLOCK）。
    #[error("resource temporarily unavailable")]
    WouldBlock,
    /// 不支持偏移定位，如管道或消息队列（ESPIPE）。
    #[error("illegal seek")]
    IllegalSeek,
    /// 管道或套接字对端已关闭（EPIPE）。
    #[error("broken pipe")]
    BrokenPipe,
    /// 不支持的操作（ENOTSUP）。
    #[error("operation not supported")]
    Unsupported,
}

impl FsError {
    /// 映射为 Linux errno 数值，供系统调用层直接返回。
    pub const fn errno(self) -> isize {
        use FsError::*;

        match self {
            NotFound => 2,          // ENOENT
            Io => 5,                // EIO
            WouldBlock => 11,       // EAGAIN
            OutOfMemory => 12,      // ENOMEM
            PermissionDenied => 13, // EACCES
            Busy => 16,             // EBUSY
            AlreadyExists => 17,    // EEXIST
            CrossDevice => 18,      // EXDEV
            NoDevice => 19,         // ENODEV
            NotDirectory => 20,     // ENOTDIR
            IsDirectory => 21,      // EISDIR
            InvalidArgument => 22,  // EINVAL
            NoSpace => 28,          // ENOSPC
            IllegalSeek => 29,      // ESPIPE
            ReadOnly => 30,         // EROFS
            BrokenPipe => 32,       // EPIPE
            NameTooLong => 36,      // ENAMETOOLONG
            NotEmpty => 39,         // ENOTEMPTY
            TooManyLinks => 40,     // ELOOP
            Unsupported => 95,      // ENOTSUP
        }
    }
}

impl From<IoError> for FsError {
    fn from(_: IoError) -> Self {
        Self::Io
    }
}

/// 统一错误类型别名。
pub type FsResult<T> = core::result::Result<T, FsError>;
