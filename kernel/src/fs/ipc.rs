//! IPC 虚拟文件系统封装（`pipefs` / `mqueue` / `semfs` / `shmfs` / `ipcfs`）。
//!
//! 仿照 Linux 将各类 IPC 对象统一映射到 VFS 命名空间与 [`FileOps`] 抽象：
//!
//! - [`PipeFs`]（`fs_type = "pipefs"`）：命名管道（FIFO），支持 `open` / `read` / `write` /
//!   `stat` / `unlink` / `read_dir`；
//! - [`MessageQueueFs`]（`fs_type = "mqueue"`）：对应 Linux `/dev/mqueue`，每个文件映射一个
//!   [`MessageQueue`](crate::ipc::message::MessageQueue)，`write` 发送消息、`read` 接收消息；
//! - [`SemaphoreFs`]（`fs_type = "semfs"`）：将单信号量集合封装为类似 Linux `eventfd` 的
//!   8 字节小端计数文件，`read` 执行 P（获取）操作、`write` 执行 V（释放）操作；
//! - [`SharedMemoryFs`]（`fs_type = "shmfs"`）：对应 Linux `/dev/shm`，每个文件直接读写底层
//!   [`SharedMemorySegment`](crate::ipc::shared_memory::SharedMemorySegment) 的共享物理页，
//!   支持随机 `read_at` / `write_at` / `seek` / `O_TRUNC` / `mmap`；
//! - [`IpcFs`]（`fs_type = "ipcfs"`，默认挂载到 `/ipc`）：聚合以上四个子命名空间为
//!   `/ipc/pipe`、`/ipc/mqueue`、`/ipc/sem`、`/ipc/shm`。

mod mqueue;
mod pipe;
mod semaphore;
mod shared_memory;

use alloc::{
    string::{String, ToString},
    sync::Arc,
    vec,
    vec::Vec,
};
use core::sync::atomic::{AtomicUsize, Ordering};

use goethite_abi::PosixErrno;
use goethite_dashmap::{DashMap, Entry};
use goethite_fs::{
    error::{FsError, FsResult},
    path::{Path, PathBuf},
    types::{FileMode, FileType},
    vfs::{
        AccessMode, DirEntry, File, FileSystem, OpenFlags, Stat,
        file_ops::{FileOps, Whence},
    },
};

pub use self::{
    mqueue::MessageQueueFs, pipe::PipeFs, semaphore::SemaphoreFs, shared_memory::SharedMemoryFs,
};
use crate::{
    ipc::{
        IPC_PRIVATE, IpcFlags,
        message::{
            Message, MessageFlags, MessageId, MessageQueueCommand, control_queue, open_queue,
            receive_message, send_message,
        },
        pipe::{DEFAULT_PIPE_CAPACITY, Pipe},
        semaphore::{
            MAX_SEMAPHORE_VALUE, SemaphoreCommand, SemaphoreControlResult, SemaphoreId,
            SemaphoreOp, control_semaphore, open_semaphore, operate_semaphore,
        },
        shared_memory::{
            SharedMemoryCommand, SharedMemoryId, control_segment, open_segment, read_segment_at,
            write_segment_at, zero_segment,
        },
    },
    proc::{CURRENT_TASK, credential::Credential, schedule::SCHEDULER},
};

/// 根目录与子目录固定 inode 基址。
const ROOT_INODE_ID: u64 = 1;
const PIPE_DIR_INODE_ID: u64 = 2;
const MQUEUE_DIR_INODE_ID: u64 = 3;
const SEM_DIR_INODE_ID: u64 = 4;
const SHM_DIR_INODE_ID: u64 = 5;

/// 各类 IPC 对象的 inode 偏移基址，避免在同一挂载点内发生碰撞。
const MQUEUE_INODE_BASE: u64 = 0x1000_0000;
const SEM_INODE_BASE: u64 = 0x2000_0000;
const SHM_INODE_BASE: u64 = 0x3000_0000;
const PIPE_INODE_BASE: u64 = 0x4000_0000;

/// 通过 `shmfs` 创建共享内存文件时的默认段大小（64 KiB）。
pub const DEFAULT_SHMFS_SIZE: usize = 65536;

/// `mqueue` 通过 VFS `write` 发送消息时使用的默认消息类型。
const DEFAULT_MQUEUE_MSG_TYPE: i64 = 1;

fn dir_mode() -> FileMode {
    FileMode::builder()
        .set_file_type(FileType::DIRECTORY)
        .set_user_read(true)
        .set_user_write(true)
        .set_user_execute(true)
        .set_group_read(true)
        .set_group_execute(true)
        .set_other_read(true)
        .set_other_execute(true)
        .build()
}

fn regular_mode(perm_bits: u16) -> FileMode {
    let mut mode = FileMode::from(perm_bits & 0o777);
    mode.set_file_type(FileType::REGULAR);
    mode
}

fn default_perm_bits(mode: FileMode) -> u16 {
    let raw = u16::from(mode) & 0o777;
    if raw == 0 { 0o666 } else { raw }
}

fn dir_stat(inode_id: u64) -> Stat {
    Stat {
        device_id: 0,
        inode_id,
        mode: dir_mode(),
        size: 0,
        link_count: 2,
        modified_time: 0,
        uid: 0,
        gid: 0,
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

fn errno_to_fs_error(err: PosixErrno) -> FsError {
    match err {
        PosixErrno::ENOENT => FsError::NotFound,
        PosixErrno::EEXIST => FsError::AlreadyExists,
        PosixErrno::EACCES | PosixErrno::EPERM => FsError::PermissionDenied,
        PosixErrno::ENOMEM => FsError::OutOfMemory,
        PosixErrno::ENOSPC => FsError::NoSpace,
        PosixErrno::EAGAIN | PosixErrno::ENOMSG => FsError::WouldBlock,
        PosixErrno::EPIPE => FsError::BrokenPipe,
        PosixErrno::ESPIPE => FsError::IllegalSeek,
        PosixErrno::EBUSY => FsError::Busy,
        PosixErrno::EIO => FsError::Io,
        _ => FsError::InvalidArgument,
    }
}

/// 解析扁平单级命名空间路径（`/` 返回 `Ok(None)`，`/<name>` 返回 `Ok(Some(name))`）。
fn parse_flat_path(path: &Path, has_entry: impl FnOnce(&str) -> bool) -> FsResult<Option<&str>> {
    let mut parts = path.as_str().split('/').filter(|s| !s.is_empty());
    let Some(first) = parts.next() else {
        return Ok(None);
    };
    if parts.next().is_some() {
        return if has_entry(first) {
            Err(FsError::NotDirectory)
        } else {
            Err(FsError::NotFound)
        };
    }
    Ok(Some(first))
}

/// 静态/快照目录遍历器，供各 IPC 文件系统的目录 `open` 共用。
struct SnapshotDirOps {
    entries: Vec<DirEntry>,
    cursor: AtomicUsize,
}

impl SnapshotDirOps {
    fn new(entries: Vec<DirEntry>) -> Self {
        Self {
            entries,
            cursor: AtomicUsize::new(0),
        }
    }
}

impl FileOps for SnapshotDirOps {
    fn read_dir(&self) -> FsResult<Option<DirEntry>> {
        let idx = self.cursor.fetch_add(1, Ordering::Relaxed);
        Ok(self.entries.get(idx).cloned())
    }
}

// ---------------------------------------------------------------------------
// 5. IpcFs（统一聚合文件系统，默认挂载到 /ipc）
// ---------------------------------------------------------------------------

/// 统一 IPC 虚拟文件系统（`ipcfs`），聚合 `/pipe`、`/mqueue`、`/sem`、`/shm` 四个子命名空间。
pub struct IpcFs {
    pipe: PipeFs,
    mqueue: MessageQueueFs,
    sem: SemaphoreFs,
    shm: SharedMemoryFs,
}

impl IpcFs {
    pub fn new() -> Self {
        Self {
            pipe: PipeFs::new(),
            mqueue: MessageQueueFs::new(),
            sem: SemaphoreFs::new(),
            shm: SharedMemoryFs::new(),
        }
    }

    /// 按一级目录名路由到对应子文件系统与子路径。
    fn route(&self, path: &Path) -> FsResult<Option<(&dyn FileSystem, String)>> {
        let trimmed = path.as_str().trim_start_matches('/');
        if trimmed.is_empty() {
            return Ok(None);
        }
        let (head, rest) = match trimmed.split_once('/') {
            Some((h, r)) => (h, r),
            None => (trimmed, ""),
        };
        let sub_path = if rest.is_empty() {
            String::from("/")
        } else {
            let mut s = String::with_capacity(rest.len() + 1);
            s.push('/');
            s.push_str(rest);
            s
        };
        let fs: &dyn FileSystem = match head {
            "pipe" => &self.pipe,
            "mqueue" => &self.mqueue,
            "sem" => &self.sem,
            "shm" => &self.shm,
            _ => return Err(FsError::NotFound),
        };
        Ok(Some((fs, sub_path)))
    }
}

impl Default for IpcFs {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystem for IpcFs {
    fn open(&self, path: &Path, flags: OpenFlags, mode: FileMode) -> FsResult<File> {
        let Some((sub_fs, sub_path)) = self.route(path)? else {
            if flags.can_write() {
                return Err(FsError::IsDirectory);
            }
            let entries = vec![
                DirEntry {
                    inode_id: PIPE_DIR_INODE_ID,
                    name: String::from("pipe"),
                    file_type: FileType::DIRECTORY,
                },
                DirEntry {
                    inode_id: MQUEUE_DIR_INODE_ID,
                    name: String::from("mqueue"),
                    file_type: FileType::DIRECTORY,
                },
                DirEntry {
                    inode_id: SEM_DIR_INODE_ID,
                    name: String::from("sem"),
                    file_type: FileType::DIRECTORY,
                },
                DirEntry {
                    inode_id: SHM_DIR_INODE_ID,
                    name: String::from("shm"),
                    file_type: FileType::DIRECTORY,
                },
            ];
            let ops: Arc<dyn FileOps> = Arc::new(SnapshotDirOps::new(entries));
            return Ok(File::from_ops("/", ROOT_INODE_ID, dir_mode(), ops, flags));
        };
        sub_fs.open(&Path::new(&sub_path), flags, mode)
    }

    fn stat(&self, path: &Path) -> FsResult<Stat> {
        let Some((sub_fs, sub_path)) = self.route(path)? else {
            return Ok(dir_stat(ROOT_INODE_ID));
        };
        sub_fs.stat(&Path::new(&sub_path))
    }

    fn create_dir(&self, _path: &Path, _mode: FileMode) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn unlink(&self, path: &Path) -> FsResult<()> {
        let Some((sub_fs, sub_path)) = self.route(path)? else {
            return Err(FsError::IsDirectory);
        };
        sub_fs.unlink(&Path::new(&sub_path))
    }

    fn remove_dir(&self, _path: &Path) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn rename(&self, _old: &Path, _new: &Path) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn link(&self, _old: &Path, _new: &Path) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn symlink(&self, _target: &str, _link_path: &Path) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn read_link(&self, _path: &Path) -> FsResult<PathBuf> {
        Err(FsError::Unsupported)
    }

    fn sync(&self) -> FsResult<()> {
        Ok(())
    }

    fn fs_type(&self) -> &str {
        "ipcfs"
    }
}
