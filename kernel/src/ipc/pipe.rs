//! 管道（匿名管道 `pipe` / `pipe2` 与命名管道 FIFO 共享底座）。
//!
//! # 设计说明
//!
//! - [`Pipe`] 内部使用自旋锁保护的 [`VecDeque<u8>`] 环形字节缓冲，并维护活跃读端计数
//!   `readers` 与写端计数 `writers`。
//! - 读端（[`PipeReadEnd`]）、写端（[`PipeWriteEnd`]）与双向端（[`PipeDuplexEnd`]，用于
//!   命名 FIFO 的 `O_RDWR` 打开）均实现 [`FileOps`]，由 [`File`] 的 `Arc<dyn FileOps>`
//!   持有：
//!   - `fork` 克隆文件描述符表时共享同一 `Arc<dyn FileOps>`，因此只有当所有进程都关闭了
//!     对应打开文件描述时才会触发 `Drop` 并递减端计数，与 Linux `pipe_release` 语义一致；
//!   - 写端全部关闭且缓冲读空后，`read` 返回 `Ok(0)`（EOF）；
//!   - 读端全部关闭后，`write` 返回 [`FsError::BrokenPipe`]（`EPIPE`）；
//!   - 缓冲空且仍有写端时 `read` 返回 [`FsError::WouldBlock`]（`EAGAIN`）；缓冲满且仍有读端时
//!     `write` 返回 [`FsError::WouldBlock`]（`EAGAIN`）；
//!   - 管道不支持随机定位，`seek` 统一返回 [`FsError::IllegalSeek`]（`ESPIPE`）。

use alloc::{collections::VecDeque, sync::Arc};
use core::sync::atomic::{AtomicU64, Ordering};

use goethite_fs::{
    error::{FsError, FsResult},
    types::{FileMode, FileType},
    vfs::{
        File, OpenFlags, Stat,
        file_ops::{FileOps, Whence},
    },
};
use goethite_riscv64::registers::csr::Time;
use goethite_sync::SpinLock;

use crate::{
    fs::FileDescriptor,
    proc::{CURRENT_TASK, credential::Credential, schedule::SCHEDULER},
};

/// 匿名 / 命名管道默认缓冲区容量（64 KiB，对应 Linux 16 页管道缓冲）。
pub const DEFAULT_PIPE_CAPACITY: usize = 65536;

/// 管道允许配置的最大缓冲区容量（1 MiB）。
pub const MAX_PIPE_CAPACITY: usize = 1024 * 1024;

/// 匿名管道与 FIFO 的单调 inode 号分配器。
static NEXT_PIPE_INODE: AtomicU64 = AtomicU64::new(1);

#[inline]
fn alloc_pipe_inode() -> u64 {
    NEXT_PIPE_INODE.fetch_add(1, Ordering::Relaxed)
}

/// 构造带 `S_IFIFO` 文件类型与低 9 位权限的 [`FileMode`]。
pub fn fifo_mode(perm_bits: u16) -> FileMode {
    let mut mode = FileMode::from(perm_bits & 0o777);
    mode.set_file_type(FileType::FIFO);
    mode
}

/// 管道内部状态（受自旋锁保护）。
struct PipeBuffer {
    data: VecDeque<u8>,
    capacity: usize,
    readers: usize,
    writers: usize,
    mode: FileMode,
    uid: u32,
    gid: u32,
    modified_time: i64,
}

/// 内核管道核心对象，可同时承载匿名管道（`pipe` / `pipe2`）与命名管道（FIFO）。
pub struct Pipe {
    inode_id: u64,
    inner: SpinLock<PipeBuffer>,
}

impl Pipe {
    /// 创建一条新管道；`capacity` 会被钳制在 `[1, MAX_PIPE_CAPACITY]`。
    pub fn new(capacity: usize, perm_bits: u16, uid: u32, gid: u32) -> Arc<Self> {
        let cap = capacity.clamp(1, MAX_PIPE_CAPACITY);
        let now = Time::read() as i64;
        Arc::new(Self {
            inode_id: alloc_pipe_inode(),
            inner: SpinLock::new(PipeBuffer {
                data: VecDeque::new(),
                capacity: cap,
                readers: 0,
                writers: 0,
                mode: fifo_mode(perm_bits),
                uid,
                gid,
                modified_time: now,
            }),
        })
    }

    /// 返回本管道的 inode 号。
    #[inline]
    pub const fn inode_id(&self) -> u64 {
        self.inode_id
    }

    /// 返回当前缓冲中的可读字节数。
    #[inline]
    pub fn len(&self) -> usize {
        self.inner.lock().data.len()
    }

    /// 返回当前缓冲是否为空。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.lock().data.is_empty()
    }

    /// 返回管道缓冲区容量上限（字节）。
    #[inline]
    pub fn capacity(&self) -> usize {
        self.inner.lock().capacity
    }

    /// 返回当前活跃读端数量。
    #[inline]
    pub fn readers(&self) -> usize {
        self.inner.lock().readers
    }

    /// 返回当前活跃写端数量。
    #[inline]
    pub fn writers(&self) -> usize {
        self.inner.lock().writers
    }

    /// 从管道读取最多 `buf.len()` 字节。
    pub fn read(&self, buf: &mut [u8]) -> FsResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut inner = self.inner.lock();
        if inner.data.is_empty() {
            return if inner.writers == 0 {
                Ok(0)
            } else {
                Err(FsError::WouldBlock)
            };
        }
        let n = buf.len().min(inner.data.len());
        for slot in &mut buf[..n] {
            *slot = inner.data.pop_front().expect("pipe buffer non-empty");
        }
        Ok(n)
    }

    /// 向管道写入最多 `buf.len()` 字节。
    pub fn write(&self, buf: &[u8]) -> FsResult<usize> {
        let mut inner = self.inner.lock();
        if inner.readers == 0 {
            return Err(FsError::BrokenPipe);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let free = inner.capacity.saturating_sub(inner.data.len());
        if free == 0 {
            return Err(FsError::WouldBlock);
        }
        let n = buf.len().min(free);
        inner.data.extend(&buf[..n]);
        inner.modified_time = Time::read() as i64;
        Ok(n)
    }

    /// 返回管道当前实时元数据快照（`FileType::FIFO`，`size` 为当前可读字节数）。
    pub fn stat(&self) -> Stat {
        let inner = self.inner.lock();
        Stat {
            device_id: 0,
            inode_id: self.inode_id,
            mode: inner.mode,
            size: inner.data.len() as u64,
            link_count: 1,
            modified_time: inner.modified_time,
            uid: inner.uid,
            gid: inner.gid,
        }
    }

    /// 以只读端打开本管道，返回绑定 [`PipeReadEnd`] 的 VFS [`File`]。
    pub fn open_read(self: &Arc<Self>, name: &str, flags: OpenFlags) -> File {
        let mode = {
            let mut inner = self.inner.lock();
            inner.readers = inner.readers.saturating_add(1);
            inner.mode
        };
        let ops: Arc<dyn FileOps> = Arc::new(PipeReadEnd {
            pipe: Arc::clone(self),
        });
        File::from_ops(name, self.inode_id, mode, ops, flags)
    }

    /// 以只写端打开本管道，返回绑定 [`PipeWriteEnd`] 的 VFS [`File`]。
    pub fn open_write(self: &Arc<Self>, name: &str, flags: OpenFlags) -> File {
        let mode = {
            let mut inner = self.inner.lock();
            inner.writers = inner.writers.saturating_add(1);
            inner.mode
        };
        let ops: Arc<dyn FileOps> = Arc::new(PipeWriteEnd {
            pipe: Arc::clone(self),
        });
        File::from_ops(name, self.inode_id, mode, ops, flags)
    }

    /// 以读写双向端打开本管道（对应命名 FIFO 的 `O_RDWR` 语义）。
    pub fn open_duplex(self: &Arc<Self>, name: &str, flags: OpenFlags) -> File {
        let mode = {
            let mut inner = self.inner.lock();
            inner.readers = inner.readers.saturating_add(1);
            inner.writers = inner.writers.saturating_add(1);
            inner.mode
        };
        let ops: Arc<dyn FileOps> = Arc::new(PipeDuplexEnd {
            pipe: Arc::clone(self),
        });
        File::from_ops(name, self.inode_id, mode, ops, flags)
    }
}

/// 管道只读端的 [`FileOps`] 封装；最后一个句柄析构时递减 `readers`。
struct PipeReadEnd {
    pipe: Arc<Pipe>,
}

impl Drop for PipeReadEnd {
    fn drop(&mut self) {
        let mut inner = self.pipe.inner.lock();
        inner.readers = inner.readers.saturating_sub(1);
    }
}

impl FileOps for PipeReadEnd {
    fn read(&self, buf: &mut [u8]) -> FsResult<usize> {
        self.pipe.read(buf)
    }

    fn write(&self, _buf: &[u8]) -> FsResult<usize> {
        Err(FsError::PermissionDenied)
    }

    fn seek(&self, _current: u64, _offset: i64, _whence: Whence) -> FsResult<i64> {
        Err(FsError::IllegalSeek)
    }

    fn stat(&self) -> FsResult<Stat> {
        Ok(self.pipe.stat())
    }
}

/// 管道只写端的 [`FileOps`] 封装；最后一个句柄析构时递减 `writers`。
struct PipeWriteEnd {
    pipe: Arc<Pipe>,
}

impl Drop for PipeWriteEnd {
    fn drop(&mut self) {
        let mut inner = self.pipe.inner.lock();
        inner.writers = inner.writers.saturating_sub(1);
    }
}

impl FileOps for PipeWriteEnd {
    fn read(&self, _buf: &mut [u8]) -> FsResult<usize> {
        Err(FsError::PermissionDenied)
    }

    fn write(&self, buf: &[u8]) -> FsResult<usize> {
        self.pipe.write(buf)
    }

    fn seek(&self, _current: u64, _offset: i64, _whence: Whence) -> FsResult<i64> {
        Err(FsError::IllegalSeek)
    }

    fn stat(&self) -> FsResult<Stat> {
        Ok(self.pipe.stat())
    }
}

/// 命名管道 `O_RDWR` 双向端的 [`FileOps`] 封装；析构时同时递减 `readers` 与 `writers`。
struct PipeDuplexEnd {
    pipe: Arc<Pipe>,
}

impl Drop for PipeDuplexEnd {
    fn drop(&mut self) {
        let mut inner = self.pipe.inner.lock();
        inner.readers = inner.readers.saturating_sub(1);
        inner.writers = inner.writers.saturating_sub(1);
    }
}

impl FileOps for PipeDuplexEnd {
    fn read(&self, buf: &mut [u8]) -> FsResult<usize> {
        self.pipe.read(buf)
    }

    fn write(&self, buf: &[u8]) -> FsResult<usize> {
        self.pipe.write(buf)
    }

    fn seek(&self, _current: u64, _offset: i64, _whence: Whence) -> FsResult<i64> {
        Err(FsError::IllegalSeek)
    }

    fn stat(&self) -> FsResult<Stat> {
        Ok(self.pipe.stat())
    }
}

fn current_credential() -> Credential {
    if let Some(tid) = *CURRENT_TASK.current()
        && let Some(task) = SCHEDULER.lock().task(tid)
    {
        return task.credential;
    }
    Credential::root()
}

/// 创建一对默认容量的匿名管道文件描述符 `(read_end, write_end)`。
///
/// 透传 `flags` 中的 `non_blocking`（`O_NONBLOCK`），并自动为读端设置 `O_RDONLY`、
/// 写端设置 `O_WRONLY`。
pub fn create_pipe(flags: OpenFlags) -> (FileDescriptor, FileDescriptor) {
    create_pipe_with_capacity(DEFAULT_PIPE_CAPACITY, flags)
}

/// 创建一对指定缓冲区容量的匿名管道文件描述符 `(read_end, write_end)`。
pub fn create_pipe_with_capacity(
    capacity: usize,
    flags: OpenFlags,
) -> (FileDescriptor, FileDescriptor) {
    let cred = current_credential();
    let pipe = Pipe::new(capacity, 0o600, cred.effective_uid.0, cred.effective_gid.0);

    let mut read_flags = OpenFlags::read_only();
    read_flags.set_non_blocking(flags.non_blocking());
    let mut write_flags = OpenFlags::write_only();
    write_flags.set_non_blocking(flags.non_blocking());

    let read_file = pipe.open_read("pipe:[read]", read_flags);
    let write_file = pipe.open_write("pipe:[write]", write_flags);
    (
        FileDescriptor::new(read_file),
        FileDescriptor::new(write_file),
    )
}
