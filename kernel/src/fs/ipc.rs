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
// 1. PipeFs（命名管道 FIFO 文件系统）
// ---------------------------------------------------------------------------

/// 命名管道文件系统（`pipefs`），管理 `/<name>` 形式的 FIFO 节点。
pub struct PipeFs {
    pipes: DashMap<String, Arc<Pipe>>,
}

impl PipeFs {
    pub fn new() -> Self {
        Self {
            pipes: DashMap::new(),
        }
    }

    fn open_pipe_file(name: &str, pipe: &Arc<Pipe>, flags: OpenFlags) -> File {
        match flags.access_mode() {
            AccessMode::READ_ONLY => pipe.open_read(name, flags),
            AccessMode::WRITE_ONLY => pipe.open_write(name, flags),
            _ => pipe.open_duplex(name, flags),
        }
    }
}

impl Default for PipeFs {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystem for PipeFs {
    fn open(&self, path: &Path, flags: OpenFlags, mode: FileMode) -> FsResult<File> {
        let Some(name) = parse_flat_path(path, |n| self.pipes.contains_key(n))? else {
            if flags.can_write() {
                return Err(FsError::IsDirectory);
            }
            let entries: Vec<DirEntry> = self
                .pipes
                .iter()
                .map(|entry| DirEntry {
                    inode_id: PIPE_INODE_BASE + entry.value().inode_id(),
                    name: entry.key().clone(),
                    file_type: FileType::FIFO,
                })
                .collect();
            let ops: Arc<dyn FileOps> = Arc::new(SnapshotDirOps::new(entries));
            return Ok(File::from_ops(
                "/",
                PIPE_DIR_INODE_ID,
                dir_mode(),
                ops,
                flags,
            ));
        };

        if flags.directory() {
            return Err(FsError::NotDirectory);
        }

        let pipe = match self.pipes.entry(name.to_string()) {
            Entry::Occupied(occ) => {
                if flags.create() && flags.exclusive() {
                    return Err(FsError::AlreadyExists);
                }
                Arc::clone(occ.get())
            }
            Entry::Vacant(vac) => {
                if !flags.create() {
                    return Err(FsError::NotFound);
                }
                let cred = current_credential();
                let pipe = Pipe::new(
                    DEFAULT_PIPE_CAPACITY,
                    default_perm_bits(mode),
                    cred.effective_uid.0,
                    cred.effective_gid.0,
                );
                vac.insert(Arc::clone(&pipe));
                pipe
            }
        };

        Ok(Self::open_pipe_file(name, &pipe, flags))
    }

    fn stat(&self, path: &Path) -> FsResult<Stat> {
        let Some(name) = parse_flat_path(path, |n| self.pipes.contains_key(n))? else {
            return Ok(dir_stat(PIPE_DIR_INODE_ID));
        };
        let pipe = self.pipes.get(name).ok_or(FsError::NotFound)?;
        let mut st = pipe.stat();
        st.inode_id += PIPE_INODE_BASE;
        Ok(st)
    }

    fn create_dir(&self, _path: &Path, _mode: FileMode) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn unlink(&self, path: &Path) -> FsResult<()> {
        let Some(name) = parse_flat_path(path, |n| self.pipes.contains_key(n))? else {
            return Err(FsError::IsDirectory);
        };
        self.pipes.remove(name).ok_or(FsError::NotFound)?;
        Ok(())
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
        "pipefs"
    }
}

// ---------------------------------------------------------------------------
// 2. MessageQueueFs（消息队列文件系统，对应 Linux mqueue）
// ---------------------------------------------------------------------------

/// 消息队列文件系统（`mqueue`），将命名消息队列封装为可读写的文件节点。
pub struct MessageQueueFs {
    queues: DashMap<String, MessageId>,
}

impl MessageQueueFs {
    pub fn new() -> Self {
        Self {
            queues: DashMap::new(),
        }
    }

    fn stat_id(id: MessageId) -> FsResult<Stat> {
        let ds = control_queue(id, MessageQueueCommand::Stat)
            .map_err(errno_to_fs_error)?
            .ok_or(FsError::NotFound)?;
        Ok(Stat {
            device_id: 0,
            inode_id: MQUEUE_INODE_BASE + id.into_usize() as u64,
            mode: regular_mode(ds.permissions.mode),
            size: ds.current_bytes as u64,
            link_count: 1,
            modified_time: ds.change_time as i64,
            uid: ds.permissions.uid,
            gid: ds.permissions.gid,
        })
    }
}

impl Default for MessageQueueFs {
    fn default() -> Self {
        Self::new()
    }
}

struct MessageQueueFileOps {
    id: MessageId,
    flags: OpenFlags,
}

impl FileOps for MessageQueueFileOps {
    fn read(&self, buf: &mut [u8]) -> FsResult<usize> {
        if !self.flags.can_read() {
            return Err(FsError::PermissionDenied);
        }
        let msg_flags = MessageFlags::builder()
            .set_no_wait(self.flags.non_blocking())
            .build();
        let msg = receive_message(self.id, buf.len(), 0, msg_flags).map_err(errno_to_fs_error)?;
        let len = msg.payload.len();
        buf[..len].copy_from_slice(&msg.payload);
        Ok(len)
    }

    fn write(&self, buf: &[u8]) -> FsResult<usize> {
        if !self.flags.can_write() {
            return Err(FsError::PermissionDenied);
        }
        let msg = Message::new(DEFAULT_MQUEUE_MSG_TYPE, buf.to_vec()).map_err(errno_to_fs_error)?;
        let msg_flags = MessageFlags::builder()
            .set_no_wait(self.flags.non_blocking())
            .build();
        send_message(self.id, msg, msg_flags).map_err(errno_to_fs_error)?;
        Ok(buf.len())
    }

    fn seek(&self, _current: u64, _offset: i64, _whence: Whence) -> FsResult<i64> {
        Err(FsError::IllegalSeek)
    }

    fn stat(&self) -> FsResult<Stat> {
        MessageQueueFs::stat_id(self.id)
    }
}

impl FileSystem for MessageQueueFs {
    fn open(&self, path: &Path, flags: OpenFlags, mode: FileMode) -> FsResult<File> {
        let Some(name) = parse_flat_path(path, |n| self.queues.contains_key(n))? else {
            if flags.can_write() {
                return Err(FsError::IsDirectory);
            }
            let entries: Vec<DirEntry> = self
                .queues
                .iter()
                .map(|entry| DirEntry {
                    inode_id: MQUEUE_INODE_BASE + entry.value().into_usize() as u64,
                    name: entry.key().clone(),
                    file_type: FileType::REGULAR,
                })
                .collect();
            let ops: Arc<dyn FileOps> = Arc::new(SnapshotDirOps::new(entries));
            return Ok(File::from_ops(
                "/",
                MQUEUE_DIR_INODE_ID,
                dir_mode(),
                ops,
                flags,
            ));
        };

        if flags.directory() {
            return Err(FsError::NotDirectory);
        }

        let id = match self.queues.entry(name.to_string()) {
            Entry::Occupied(occ) => {
                if flags.create() && flags.exclusive() {
                    return Err(FsError::AlreadyExists);
                }
                *occ.get()
            }
            Entry::Vacant(vac) => {
                if !flags.create() {
                    return Err(FsError::NotFound);
                }
                let ipc_flags = IpcFlags::builder()
                    .set_create(true)
                    .set_mode(default_perm_bits(mode) as u32)
                    .build();
                let id = open_queue(IPC_PRIVATE, ipc_flags).map_err(errno_to_fs_error)?;
                vac.insert(id);
                id
            }
        };

        let st = Self::stat_id(id)?;
        let ops: Arc<dyn FileOps> = Arc::new(MessageQueueFileOps { id, flags });
        Ok(File::from_ops(name, st.inode_id, st.mode, ops, flags))
    }

    fn stat(&self, path: &Path) -> FsResult<Stat> {
        let Some(name) = parse_flat_path(path, |n| self.queues.contains_key(n))? else {
            return Ok(dir_stat(MQUEUE_DIR_INODE_ID));
        };
        let id = *self.queues.get(name).ok_or(FsError::NotFound)?;
        Self::stat_id(id)
    }

    fn create_dir(&self, _path: &Path, _mode: FileMode) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn unlink(&self, path: &Path) -> FsResult<()> {
        let Some(name) = parse_flat_path(path, |n| self.queues.contains_key(n))? else {
            return Err(FsError::IsDirectory);
        };
        let (_, id) = self.queues.remove(name).ok_or(FsError::NotFound)?;
        control_queue(id, MessageQueueCommand::Remove).map_err(errno_to_fs_error)?;
        Ok(())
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
        "mqueue"
    }
}

// ---------------------------------------------------------------------------
// 3. SemaphoreFs（信号量文件系统，类似 Linux eventfd 计数文件接口）
// ---------------------------------------------------------------------------

/// 信号量文件系统（`semfs`），将命名单信号量封装为类似 Linux `eventfd` 的 8 字节计数文件：
/// - `write` 写入小端 `u64` 增量执行 V（释放）操作；
/// - `read` 执行 P（获取，`-1`）操作并返回操作后的小端 `u64` 计数值。
pub struct SemaphoreFs {
    semaphores: DashMap<String, SemaphoreId>,
}

impl SemaphoreFs {
    pub fn new() -> Self {
        Self {
            semaphores: DashMap::new(),
        }
    }

    fn stat_id(id: SemaphoreId) -> FsResult<Stat> {
        let SemaphoreControlResult::Stat(ds) =
            control_semaphore(id, SemaphoreCommand::Stat).map_err(errno_to_fs_error)?
        else {
            return Err(FsError::Io);
        };
        let val = match control_semaphore(id, SemaphoreCommand::GetVal(0)) {
            Ok(SemaphoreControlResult::Value(v)) => v as u64,
            _ => 0,
        };
        Ok(Stat {
            device_id: 0,
            inode_id: SEM_INODE_BASE + id.into_usize() as u64,
            mode: regular_mode(ds.permissions.mode),
            size: val,
            link_count: 1,
            modified_time: ds.change_time as i64,
            uid: ds.permissions.uid,
            gid: ds.permissions.gid,
        })
    }
}

impl Default for SemaphoreFs {
    fn default() -> Self {
        Self::new()
    }
}

struct SemaphoreFileOps {
    id: SemaphoreId,
    flags: OpenFlags,
}

impl FileOps for SemaphoreFileOps {
    fn read(&self, buf: &mut [u8]) -> FsResult<usize> {
        if !self.flags.can_read() {
            return Err(FsError::PermissionDenied);
        }
        if buf.len() < 8 {
            return Err(FsError::InvalidArgument);
        }
        let op = SemaphoreOp::acquire(0).with_no_wait(self.flags.non_blocking());
        operate_semaphore(self.id, &[op]).map_err(errno_to_fs_error)?;
        let val = match control_semaphore(self.id, SemaphoreCommand::GetVal(0))
            .map_err(errno_to_fs_error)?
        {
            SemaphoreControlResult::Value(v) => v as u64,
            _ => 0,
        };
        buf[..8].copy_from_slice(&val.to_le_bytes());
        Ok(8)
    }

    fn write(&self, buf: &[u8]) -> FsResult<usize> {
        if !self.flags.can_write() {
            return Err(FsError::PermissionDenied);
        }
        if buf.len() < 8 {
            return Err(FsError::InvalidArgument);
        }
        let delta = u64::from_le_bytes([
            buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
        ]);
        if delta == 0 || delta > u64::from(MAX_SEMAPHORE_VALUE) {
            return Err(FsError::InvalidArgument);
        }
        let op = SemaphoreOp::new(0, delta as i16).with_no_wait(self.flags.non_blocking());
        operate_semaphore(self.id, &[op]).map_err(errno_to_fs_error)?;
        Ok(8)
    }

    fn seek(&self, _current: u64, _offset: i64, _whence: Whence) -> FsResult<i64> {
        Err(FsError::IllegalSeek)
    }

    fn stat(&self) -> FsResult<Stat> {
        SemaphoreFs::stat_id(self.id)
    }
}

impl FileSystem for SemaphoreFs {
    fn open(&self, path: &Path, flags: OpenFlags, mode: FileMode) -> FsResult<File> {
        let Some(name) = parse_flat_path(path, |n| self.semaphores.contains_key(n))? else {
            if flags.can_write() {
                return Err(FsError::IsDirectory);
            }
            let entries: Vec<DirEntry> = self
                .semaphores
                .iter()
                .map(|entry| DirEntry {
                    inode_id: SEM_INODE_BASE + entry.value().into_usize() as u64,
                    name: entry.key().clone(),
                    file_type: FileType::REGULAR,
                })
                .collect();
            let ops: Arc<dyn FileOps> = Arc::new(SnapshotDirOps::new(entries));
            return Ok(File::from_ops(
                "/",
                SEM_DIR_INODE_ID,
                dir_mode(),
                ops,
                flags,
            ));
        };

        if flags.directory() {
            return Err(FsError::NotDirectory);
        }

        let id = match self.semaphores.entry(name.to_string()) {
            Entry::Occupied(occ) => {
                if flags.create() && flags.exclusive() {
                    return Err(FsError::AlreadyExists);
                }
                *occ.get()
            }
            Entry::Vacant(vac) => {
                if !flags.create() {
                    return Err(FsError::NotFound);
                }
                let ipc_flags = IpcFlags::builder()
                    .set_create(true)
                    .set_mode(default_perm_bits(mode) as u32)
                    .build();
                let id = open_semaphore(IPC_PRIVATE, 1, ipc_flags).map_err(errno_to_fs_error)?;
                vac.insert(id);
                id
            }
        };

        let st = Self::stat_id(id)?;
        let ops: Arc<dyn FileOps> = Arc::new(SemaphoreFileOps { id, flags });
        Ok(File::from_ops(name, st.inode_id, st.mode, ops, flags))
    }

    fn stat(&self, path: &Path) -> FsResult<Stat> {
        let Some(name) = parse_flat_path(path, |n| self.semaphores.contains_key(n))? else {
            return Ok(dir_stat(SEM_DIR_INODE_ID));
        };
        let id = *self.semaphores.get(name).ok_or(FsError::NotFound)?;
        Self::stat_id(id)
    }

    fn create_dir(&self, _path: &Path, _mode: FileMode) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn unlink(&self, path: &Path) -> FsResult<()> {
        let Some(name) = parse_flat_path(path, |n| self.semaphores.contains_key(n))? else {
            return Err(FsError::IsDirectory);
        };
        let (_, id) = self.semaphores.remove(name).ok_or(FsError::NotFound)?;
        control_semaphore(id, SemaphoreCommand::Remove).map_err(errno_to_fs_error)?;
        Ok(())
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
        "semfs"
    }
}

// ---------------------------------------------------------------------------
// 4. SharedMemoryFs（共享内存文件系统，对应 Linux /dev/shm）
// ---------------------------------------------------------------------------

/// 共享内存文件系统（`shmfs`），将命名共享内存段暴露为支持随机读写、`seek` 与 `mmap` 的普通文件。
pub struct SharedMemoryFs {
    segments: DashMap<String, SharedMemoryId>,
}

impl SharedMemoryFs {
    pub fn new() -> Self {
        Self {
            segments: DashMap::new(),
        }
    }

    fn stat_id(id: SharedMemoryId) -> FsResult<Stat> {
        let ds = control_segment(id, SharedMemoryCommand::Stat)
            .map_err(errno_to_fs_error)?
            .ok_or(FsError::NotFound)?;
        Ok(Stat {
            device_id: 0,
            inode_id: SHM_INODE_BASE + id.into_usize() as u64,
            mode: regular_mode(ds.permissions.mode),
            size: ds.segment_size as u64,
            link_count: 1,
            modified_time: ds.change_time as i64,
            uid: ds.permissions.uid,
            gid: ds.permissions.gid,
        })
    }
}

impl Default for SharedMemoryFs {
    fn default() -> Self {
        Self::new()
    }
}

struct SharedMemoryFileOps {
    id: SharedMemoryId,
    flags: OpenFlags,
}

impl FileOps for SharedMemoryFileOps {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> FsResult<usize> {
        if !self.flags.can_read() {
            return Err(FsError::PermissionDenied);
        }
        let off = usize::try_from(offset).map_err(|_| FsError::InvalidArgument)?;
        read_segment_at(self.id, off, buf).map_err(errno_to_fs_error)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> FsResult<usize> {
        if !self.flags.can_write() {
            return Err(FsError::PermissionDenied);
        }
        let off = usize::try_from(offset).map_err(|_| FsError::InvalidArgument)?;
        write_segment_at(self.id, off, buf).map_err(errno_to_fs_error)
    }

    fn seek(&self, current: u64, offset: i64, whence: Whence) -> FsResult<i64> {
        let size = SharedMemoryFs::stat_id(self.id)?.size;
        let base = match whence {
            Whence::START => 0i64,
            Whence::CURRENT => i64::try_from(current).map_err(|_| FsError::InvalidArgument)?,
            Whence::END => i64::try_from(size).map_err(|_| FsError::InvalidArgument)?,
            _ => return Err(FsError::InvalidArgument),
        };
        let target = base.checked_add(offset).ok_or(FsError::InvalidArgument)?;
        if target < 0 {
            return Err(FsError::InvalidArgument);
        }
        Ok(target)
    }

    fn stat(&self) -> FsResult<Stat> {
        SharedMemoryFs::stat_id(self.id)
    }
}

impl FileSystem for SharedMemoryFs {
    fn open(&self, path: &Path, flags: OpenFlags, mode: FileMode) -> FsResult<File> {
        let Some(name) = parse_flat_path(path, |n| self.segments.contains_key(n))? else {
            if flags.can_write() {
                return Err(FsError::IsDirectory);
            }
            let entries: Vec<DirEntry> = self
                .segments
                .iter()
                .map(|entry| DirEntry {
                    inode_id: SHM_INODE_BASE + entry.value().into_usize() as u64,
                    name: entry.key().clone(),
                    file_type: FileType::REGULAR,
                })
                .collect();
            let ops: Arc<dyn FileOps> = Arc::new(SnapshotDirOps::new(entries));
            return Ok(File::from_ops(
                "/",
                SHM_DIR_INODE_ID,
                dir_mode(),
                ops,
                flags,
            ));
        };

        if flags.directory() {
            return Err(FsError::NotDirectory);
        }

        let id = match self.segments.entry(name.to_string()) {
            Entry::Occupied(occ) => {
                if flags.create() && flags.exclusive() {
                    return Err(FsError::AlreadyExists);
                }
                *occ.get()
            }
            Entry::Vacant(vac) => {
                if !flags.create() {
                    return Err(FsError::NotFound);
                }
                let ipc_flags = IpcFlags::builder()
                    .set_create(true)
                    .set_mode(default_perm_bits(mode) as u32)
                    .build();
                let id = open_segment(IPC_PRIVATE, DEFAULT_SHMFS_SIZE, ipc_flags)
                    .map_err(errno_to_fs_error)?;
                vac.insert(id);
                id
            }
        };

        if flags.truncate() && flags.can_write() {
            zero_segment(id).map_err(errno_to_fs_error)?;
        }

        let st = Self::stat_id(id)?;
        let ops: Arc<dyn FileOps> = Arc::new(SharedMemoryFileOps { id, flags });
        Ok(File::from_ops(name, st.inode_id, st.mode, ops, flags))
    }

    fn stat(&self, path: &Path) -> FsResult<Stat> {
        let Some(name) = parse_flat_path(path, |n| self.segments.contains_key(n))? else {
            return Ok(dir_stat(SHM_DIR_INODE_ID));
        };
        let id = *self.segments.get(name).ok_or(FsError::NotFound)?;
        Self::stat_id(id)
    }

    fn create_dir(&self, _path: &Path, _mode: FileMode) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn unlink(&self, path: &Path) -> FsResult<()> {
        let Some(name) = parse_flat_path(path, |n| self.segments.contains_key(n))? else {
            return Err(FsError::IsDirectory);
        };
        let (_, id) = self.segments.remove(name).ok_or(FsError::NotFound)?;
        control_segment(id, SharedMemoryCommand::Remove).map_err(errno_to_fs_error)?;
        Ok(())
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
        "shmfs"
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
