//! VFS（虚拟文件系统层）：与具体文件系统解耦的统一访问接口。
//!
//! 提供：
//! - 统一错误 [`FsError`]（可映射为 POSIX errno，供系统调用层直接返回）；
//! - 元数据与打开标志（[`Stat`]、[`OpenFlags`]、[`DirEntry`]、[`SeekFrom`]）；
//! - 操作 trait：路径级 [`FileSystem`]、文件对象级 [`FileOps`]；
//! - 通用结构：内存超级块 [`SuperBlock`]、内存 inode [`Inode`]、目录项缓存
//!   [`Dentry`]、打开的文件 [`File`]；
//! - 挂载：按路径分量做最长前缀匹配的挂载表（[`Vfs`]），支持挂载 / 卸载、
//!   只读挂载（[`MountFlags`]）、按类型名挂载（[`FsFactory`] 注册表）、挂载点
//!   忙检测（`EBUSY`）、虚拟挂载点（挂载点在父文件系统中不存在时，由 VFS
//!   在父目录的 `read_dir` 中补出对应目录项）与挂载信息查询（[`MountInfo`]）。

#![allow(unused)]

pub mod file_ops;

use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::{
    fmt::Debug,
    sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
};

use goethite_config::DEVICE_ID_MINOR_BITS;
use goethite_id_alloc::IdAllocator;
use goethite_macros::{bits, numeric};
use goethite_sync::RwLock;

/// 无底层设备的虚拟文件系统匿名设备号上界（`major = 0`，`minor ∈ 1..2^DEVICE_ID_MINOR_BITS`）。
const ANON_DEVICE_END: u64 = 1u64 << DEVICE_ID_MINOR_BITS;

use crate::{
    device::Whence,
    error::{FsError, FsResult},
    path::{Path, PathBuf},
    types::{AccessRequest, FileMode, FileType},
    vfs::file_ops::FileOps,
};

/// 文件元数据（对应 `stat` / `fstat` 系统调用返回的核心字段）。
#[derive(Debug, Clone)]
pub struct Stat {
    /// 所在文件系统的设备号（对应 POSIX `st_dev`）。
    pub device_id: u64,
    pub inode_id: u64,
    /// mode 位：文件类型（bits 15..12）+ 访问权限位。
    pub mode: FileMode,
    pub size: u64,
    pub link_count: u32,
    pub modified_time: i64,
    pub uid: u32,
    pub gid: u32,
}

impl Stat {
    /// 按 POSIX DAC 规则校验 `(euid, egid)` 是否具备对本文件的 `request` 权限。
    pub fn check_access(&self, euid: u32, egid: u32, request: AccessRequest) -> bool {
        self.mode
            .check_access(self.uid, self.gid, euid, egid, request)
    }
}

/// 访问模式：对应 POSIX `O_ACCMODE` 字段（低 2 位的取值）。
numeric! {
    pub enum AccessMode : u32 {
        READ_ONLY = 0,   // O_RDONLY
        WRITE_ONLY = 1,  // O_WRONLY
        READ_WRITE = 2,  // O_RDWR
    }
}

/// 打开标志：按 POSIX `open` 的位布局定义（位位置与 Linux `O_*` 常量一致），
/// 便于系统调用层直接用用户态传来的原始整数构造（`From<u32>`）。
bits! {
    pub type OpenFlags : u32 {
        // 访问模式（bits 0..1，即 POSIX O_ACCMODE）。
        access_mode: AccessMode : 0 => 1,
        // O_CREAT（bit 6）：不存在则创建。
        create: 6,
        // O_EXCL（bit 7）：与 `create` 连用，已存在则报错。
        exclusive: 7,
        // O_TRUNC（bit 9）：打开即截断为零。
        truncate: 9,
        // O_APPEND（bit 10）：写入追加到文件末尾。
        append: 10,
        // O_NONBLOCK（bit 11）。
        non_blocking: 11,
        // O_DIRECTORY（bit 16）：要求目标是目录。
        directory: 16,
    }
}

impl OpenFlags {
    /// 只读。
    pub const fn read_only() -> Self {
        Self::from(0) // O_RDONLY
    }

    /// 只写。
    pub const fn write_only() -> Self {
        Self::from(1) // O_WRONLY
    }

    /// 读写。
    pub const fn read_write() -> Self {
        Self::from(2) // O_RDWR
    }

    /// 是否允许读取（访问模式不是 O_WRONLY）。
    pub fn can_read(&self) -> bool {
        self.access_mode() != AccessMode::WRITE_ONLY
    }

    /// 是否允许写入（访问模式不是 O_RDONLY）。
    pub fn can_write(&self) -> bool {
        self.access_mode() != AccessMode::READ_ONLY
    }
}

/// 目录项（`getdents` / `readdir` 的底层产物）。
#[derive(Debug, Clone)]
pub struct DirEntry {
    pub inode_id: u64,
    pub name: String,
    pub file_type: FileType,
}

/// 路径级文件系统操作：供挂载表分发，由具体文件系统实现。
///
/// 输入路径是相对本文件系统根目录的完整路径（`/` 开头）。返回的 [`File`]
/// 是类型擦除的文件句柄，不再依赖具体文件系统类型。
pub trait FileSystem: Send + Sync {
    /// 按 `flags` 打开（必要时创建）`path`，返回文件句柄。
    fn open(&self, path: &Path, flags: OpenFlags, mode: FileMode) -> FsResult<File>;
    /// 读取路径元数据。
    fn stat(&self, path: &Path) -> FsResult<Stat>;
    /// 创建目录。
    fn create_dir(&self, path: &Path, mode: FileMode) -> FsResult<()>;
    /// 删除非目录文件 / 符号链接。
    fn unlink(&self, path: &Path) -> FsResult<()>;
    /// 删除空目录。
    fn remove_dir(&self, path: &Path) -> FsResult<()>;
    /// 重命名（`old` → `new`）。
    fn rename(&self, old: &Path, new: &Path) -> FsResult<()>;
    /// 创建硬链接（`new` 指向 `old`）。
    fn link(&self, old: &Path, new: &Path) -> FsResult<()>;
    /// 创建符号链接，内容为 `target` 路径。
    fn symlink(&self, target: &str, link_path: &Path) -> FsResult<()>;
    /// 读取符号链接的目标路径。
    fn read_link(&self, path: &Path) -> FsResult<PathBuf>;
    /// 把本文件系统的缓存 / 脏数据写回磁盘。
    fn sync(&self) -> FsResult<()>;
    /// 文件系统类型名（如 `"tmpfs"`、`"minix"`），用于挂载信息展示。
    fn fs_type(&self) -> &str {
        "unknown"
    }
    /// 底层设备号（对应 POSIX `st_dev`）：有实际底层设备时返回 `Some(device_id)`，
    /// 虚拟 / 内存文件系统返回 `None`，由 [`Vfs`] 在挂载时从匿名设备号分配器分配。
    fn device_id(&self) -> Option<u64> {
        None
    }
}

/// 挂载标志：位位置与 Linux `MS_*` 常量一致，便于系统调用层直接透传。
bits! {
    pub type MountFlags : u32 {
        // MS_RDONLY（bit 0）：只读挂载，所有修改操作返回 `EROFS`。
        read_only: 0,
        // MS_REMOUNT（bit 5）：重新挂载，修改已有挂载点的标志。
        remount: 5,
    }
}

/// 文件系统构造函数：按挂载源（`source`，如块设备名）创建文件系统实例。
///
/// 通过 [`Vfs::register_fs_type`] 以类型名注册后，可用 [`Vfs::mount_type`]
/// 按名字挂载（`mount -t <type> <source> <target>` 的内核侧实现）。
pub type FsFactory = fn(source: &str) -> FsResult<Arc<dyn FileSystem>>;

/// 内存超级块：一个已挂载文件系统的元数据与路径级操作。
pub struct SuperBlock {
    /// 该文件系统的设备号（对应 POSIX `st_dev`）：有底层设备时为实际设备号，
    /// 否则由 [`Vfs`] 在挂载时从匿名设备号分配器分配。
    pub device_id: u64,
    /// 该文件系统的路径级操作实现。
    pub fs: Arc<dyn FileSystem>,
    /// 根目录项。
    pub root: Arc<Dentry>,
}

/// 内存 inode：文件 / 目录在内存中的元数据缓存。
#[derive(Debug)]
pub struct Inode {
    pub inode_id: u64,
    pub mode: FileMode,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub modified_time: i64,
    pub link_count: u32,
    /// 所属超级块（弱引用，避免 `SuperBlock → Dentry → Inode` 成环泄漏）。
    pub super_block: Weak<SuperBlock>,
    /// 指向该 inode 的目录项（别名的弱引用，对应 Linux 的 `i_dentry`）。
    pub dentries: Vec<Weak<Dentry>>,
}

/// 目录项缓存：命名空间树上的一个节点。
#[derive(Debug)]
pub struct Dentry {
    pub name: String,
    pub inode: Arc<Inode>,
    pub parent: Weak<Dentry>,
    /// 子目录项（按名字索引）。
    pub children: BTreeMap<String, Arc<Dentry>>,
}

pub struct File {
    /// 具体文件系统提供的文件操作（含该打开文件的内部状态）。
    pub ops: Arc<dyn FileOps>,
    /// 对应目录项（元数据 / 挂载信息）。
    pub dentry: Arc<Dentry>,
    /// 当前读写位置。
    pub offset: Arc<AtomicU64>,
    pub flags: OpenFlags,
    /// 文件所在挂载（经 [`Vfs`] 打开时设置）；持有期间该挂载不可卸载。
    mount: Option<MountRef>,
}

impl Clone for File {
    fn clone(&self) -> Self {
        Self {
            ops: self.ops.clone(),
            dentry: self.dentry.clone(),
            offset: self.offset.clone(),
            flags: self.flags,
            mount: self.mount.clone(),
        }
    }
}

impl Debug for File {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("File")
            .field("ops", &"<dyn FileOps>")
            .field("dentry", &self.dentry)
            .field("offset", &self.offset.load(Ordering::Relaxed))
            .field("flags", &self.flags)
            .field("mount", &self.mount.as_ref().map(|m| m.0.path()))
            .finish()
    }
}

impl File {
    /// 创建一个由文件系统提供操作实现的打开文件。
    pub fn from_ops(
        name: &str,
        inode_id: u64,
        mode: FileMode,
        ops: Arc<dyn FileOps>,
        flags: OpenFlags,
    ) -> Self {
        let inode = Arc::new(Inode {
            inode_id,
            mode,
            uid: 0,
            gid: 0,
            size: 0,
            modified_time: 0,
            link_count: 1,
            super_block: Weak::new(),
            dentries: Vec::new(),
        });
        let dentry = Arc::new(Dentry {
            name: String::from(name),
            inode,
            parent: Weak::new(),
            children: BTreeMap::new(),
        });

        Self {
            ops,
            dentry,
            offset: Arc::new(AtomicU64::new(0)),
            flags,
            mount: None,
        }
    }

    /// 从当前偏移读取，到文件末尾返回 0；推进内部偏移。
    pub fn read(&self, buf: &mut [u8]) -> FsResult<usize> {
        let offset = self.offset.load(Ordering::Acquire);
        let n = self.ops.read_at(buf, offset)?;
        self.offset.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }

    /// 从当前偏移写入；`append` 模式下无视偏移、总是写到文件末尾。
    ///
    /// 文件末尾由 [`FileOps::seek`]（`SEEK_END`）求得；不支持定位的文件
    /// （如字符设备）退化为普通写入。
    pub fn write(&self, buf: &[u8]) -> FsResult<usize> {
        let current = self.offset.load(Ordering::Acquire);
        if self.flags.append() {
            match self.ops.seek(current, 0, Whence::END) {
                Ok(end) => {
                    let end = u64::try_from(end).map_err(|_| FsError::InvalidArgument)?;
                    let n = self.ops.write_at(buf, end)?;
                    self.offset.store(end + n as u64, Ordering::Release);
                    return Ok(n);
                }
                Err(FsError::Unsupported) => {}
                Err(err) => return Err(err),
            }
        }
        let n = self.ops.write_at(buf, current)?;
        self.offset.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }

    /// 从指定偏移读取，不改变当前文件偏移。
    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> FsResult<usize> {
        self.ops.read_at(buf, offset)
    }

    /// 从指定偏移写入，不改变当前文件偏移。
    pub fn write_at(&self, buf: &[u8], offset: u64) -> FsResult<usize> {
        self.ops.write_at(buf, offset)
    }

    /// 移动读写位置，返回新的偏移。
    pub fn seek(&self, offset: i64, whence: Whence) -> FsResult<i64> {
        let current = self.offset.load(Ordering::Acquire);
        let new_offset = self.ops.seek(current, offset, whence)?;
        if new_offset >= 0 {
            self.offset.store(new_offset as u64, Ordering::Relaxed);
        }
        Ok(new_offset)
    }

    /// 文件元数据：优先取文件系统提供的实时值（[`FileOps::stat`]），
    /// 不支持时退回打开时记录的 inode 快照。
    pub fn stat(&self) -> FsResult<Stat> {
        let mut stat = match self.ops.stat() {
            Err(FsError::Unsupported) => Stat {
                device_id: 0,
                inode_id: self.dentry.inode.inode_id,
                mode: self.dentry.inode.mode,
                size: self.dentry.inode.size,
                link_count: self.dentry.inode.link_count,
                modified_time: self.dentry.inode.modified_time,
                uid: self.dentry.inode.uid,
                gid: self.dentry.inode.gid,
            },
            other => other?,
        };
        if stat.device_id == 0
            && let Some(mount) = self.mount()
        {
            stat.device_id = mount.super_block.device_id;
        }
        Ok(stat)
    }

    /// 读取下一个目录项（仅目录文件有效）。
    pub fn read_dir(&self) -> FsResult<Option<DirEntry>> {
        self.ops.read_dir()
    }

    pub fn flags(&self) -> OpenFlags {
        self.flags
    }

    pub fn offset(&self) -> u64 {
        self.offset.load(Ordering::Relaxed)
    }

    pub fn dentry(&self) -> &Arc<Dentry> {
        &self.dentry
    }

    /// 文件所在的挂载（不经 [`Vfs`] 打开的文件为 `None`）。
    pub fn mount(&self) -> Option<&Arc<Mount>> {
        self.mount.as_ref().map(|m| &m.0)
    }
}

/// 一个挂载实例：挂载路径 + 挂载上来的超级块 + 挂载参数。
pub struct Mount {
    /// 规范化后的挂载路径（如 `/`、`/dev`）。
    path: String,
    /// 挂载路径的分量（`/` → `[]`、`/dev/shm` → `["dev", "shm"]`）。
    components: Vec<String>,
    /// 挂载源（块设备名等，无实际来源时为 `"none"`）。
    source: String,
    flags: AtomicU32,
    super_block: Arc<SuperBlock>,
    /// `super_block.device_id` 是否由 [`Vfs`] 的匿名设备号分配器分配（卸载时需归还）。
    is_anon_device: bool,
    /// 经此挂载打开且尚未关闭的文件数（含克隆出的句柄）。
    open_files: AtomicUsize,
}

impl Mount {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn flags(&self) -> MountFlags {
        MountFlags::from(self.flags.load(Ordering::Acquire))
    }

    pub fn super_block(&self) -> &Arc<SuperBlock> {
        &self.super_block
    }

    /// 该挂载对应的设备号（`st_dev`）。
    pub fn device_id(&self) -> u64 {
        self.super_block.device_id
    }

    pub fn fs(&self) -> &Arc<dyn FileSystem> {
        &self.super_block.fs
    }

    /// 当前经此挂载打开的文件数。
    pub fn open_files(&self) -> usize {
        self.open_files.load(Ordering::Acquire)
    }

    fn check_writable(&self) -> FsResult<()> {
        if self.flags().read_only() {
            return Err(FsError::ReadOnly);
        }
        Ok(())
    }

    /// 本挂载路径是否严格位于 `ancestor` 之下（不含相等）。
    fn is_strictly_under(&self, ancestor: &[String]) -> bool {
        self.components.len() > ancestor.len() && self.components.starts_with(ancestor)
    }
}

impl Debug for Mount {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Mount")
            .field("path", &self.path)
            .field("source", &self.source)
            .field("fs_type", &self.fs().fs_type())
            .field("flags", &self.flags())
            .field("open_files", &self.open_files())
            .finish()
    }
}

/// 打开文件对挂载的计数引用：创建 / 克隆时加一，析构时减一。
struct MountRef(Arc<Mount>);

impl MountRef {
    fn new(mount: Arc<Mount>) -> Self {
        mount.open_files.fetch_add(1, Ordering::AcqRel);
        Self(mount)
    }
}

impl Clone for MountRef {
    fn clone(&self) -> Self {
        Self::new(self.0.clone())
    }
}

impl Drop for MountRef {
    fn drop(&mut self) {
        self.0.open_files.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 挂载信息快照（对应 `/proc/mounts` 的一行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountInfo {
    pub source: String,
    pub path: String,
    pub fs_type: String,
    pub read_only: bool,
}

/// 目录读取包装：先遍历底层目录，再补出「直接挂在该目录下、但底层目录中
/// 并不存在」的挂载点（虚拟挂载点）。
struct MountDirOps {
    inner: Arc<dyn FileOps>,
    mount_points: Vec<DirEntry>,
    state: RwLock<MergeState>,
}

#[derive(Default)]
struct MergeState {
    seen: BTreeSet<String>,
    inner_done: bool,
    cursor: usize,
}

impl FileOps for MountDirOps {
    fn read(&self, buf: &mut [u8]) -> FsResult<usize> {
        self.inner.read(buf)
    }

    fn write(&self, buf: &[u8]) -> FsResult<usize> {
        self.inner.write(buf)
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> FsResult<usize> {
        self.inner.read_at(buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> FsResult<usize> {
        self.inner.write_at(buf, offset)
    }

    fn seek(&self, current: u64, offset: i64, whence: Whence) -> FsResult<i64> {
        self.inner.seek(current, offset, whence)
    }

    fn ioctl(&self, command: u32, arg: u64) -> FsResult<u64> {
        self.inner.ioctl(command, arg)
    }

    fn stat(&self) -> FsResult<Stat> {
        self.inner.stat()
    }

    fn read_dir(&self) -> FsResult<Option<DirEntry>> {
        let mut state = self.state.write();
        if !state.inner_done {
            match self.inner.read_dir()? {
                Some(entry) => {
                    state.seen.insert(entry.name.clone());
                    return Ok(Some(entry));
                }
                None => state.inner_done = true,
            }
        }
        while let Some(entry) = self.mount_points.get(state.cursor) {
            state.cursor += 1;
            if !state.seen.contains(&entry.name) {
                return Ok(Some(entry.clone()));
            }
        }
        Ok(None)
    }
}

/// 内核统一文件系统入口：基于全局挂载表做路径前缀分发。
///
/// 挂载表按规范化后的挂载路径字符串索引：根挂载 `/` 对应键 `"/"`。路径解析
/// 时先做词法规范化（去掉 `.`、按分量回退 `..`，`/..` 仍为 `/`），再在所有
/// 挂载中选出分量前缀最长的一个，把剩余分量交给其 [`SuperBlock`] 的
/// [`FileSystem`]。按分量比较保证 `/dev` 不会匹配 `/devx`。
///
/// 挂载语义：
/// - 挂载点若在父文件系统中存在，必须是目录（否则 `ENOTDIR`）；若不存在，
///   其父目录必须存在，此时作为虚拟挂载点，由父目录 `read_dir` 补出目录项；
/// - 同一路径只能挂载一次（`EBUSY`）；
/// - 卸载时若有子挂载或仍有打开的文件，返回 `EBUSY`；
/// - 删除 / 重命名挂载点返回 `EBUSY`，跨挂载的 `rename` / `link` 返回 `EXDEV`；
/// - 只读挂载上的修改操作返回 `EROFS`。
///
/// 局限：符号链接只在各文件系统内部解析，不会跨越挂载点。
/// 无底层设备的虚拟文件系统匿名设备号（`major = 0`）分配器接口。
///
/// 内核侧可通过 [`Vfs::with_anon_dev_alloc`] 注入由 `DeviceManager` 统一管理的
/// `major = 0` 分配器；未注入时 [`Vfs`] 回退到内置的 [`IdAllocator`] 分配器（便于
/// 宿主机单元测试独立使用 `goethite-fs`）。
pub trait AnonDeviceAllocator: Send + Sync {
    /// 分配一个非零匿名设备号（`major = 0`）；空间耗尽时返回 `None`。
    fn alloc(&self) -> Option<u64>;

    /// 归还由 [`alloc`](Self::alloc) 分配的匿名设备号。
    fn dealloc(&self, device_id: u64);
}

pub struct Vfs {
    mounts: RwLock<BTreeMap<String, Arc<Mount>>>,
    fs_types: RwLock<BTreeMap<String, FsFactory>>,
    /// 外部注入的匿名设备号分配器（内核侧对接 `DeviceManager` 的 `major = 0`）。
    anon_device_allocator: Option<&'static dyn AnonDeviceAllocator>,
    /// 未注入外部分配器时的回退分配器（`major = 0`，`minor ∈ 1..ANON_DEVICE_END`）。
    anon_devices: RwLock<Option<IdAllocator<u64, 0>>>,
}

impl Vfs {
    /// 创建一个空的 VFS（使用内置回退匿名设备号分配器）。
    pub const fn new() -> Self {
        Self {
            mounts: RwLock::new(BTreeMap::new()),
            fs_types: RwLock::new(BTreeMap::new()),
            anon_device_allocator: None,
            anon_devices: RwLock::new(None),
        }
    }

    /// 创建一个空的 VFS，并注入外部匿名设备号分配器（例如内核的 `DeviceManager`）。
    pub const fn with_anon_device_allocator(allocator: &'static dyn AnonDeviceAllocator) -> Self {
        Self {
            mounts: RwLock::new(BTreeMap::new()),
            fs_types: RwLock::new(BTreeMap::new()),
            anon_device_allocator: Some(allocator),
            anon_devices: RwLock::new(None),
        }
    }

    fn alloc_anon_device(&self) -> FsResult<u64> {
        if let Some(allocator) = self.anon_device_allocator {
            return allocator.alloc().ok_or(FsError::NoSpace);
        }
        let mut guard = self.anon_devices.write();
        let allocator = guard.get_or_insert_with(|| {
            IdAllocator::from_range(1..ANON_DEVICE_END).expect("anon dev range must be valid")
        });
        allocator.alloc().ok_or(FsError::NoSpace)
    }

    fn dealloc_anon_device(&self, device_id: u64) {
        if let Some(allocator) = self.anon_device_allocator {
            allocator.dealloc(device_id);
            return;
        }
        if let Some(allocator) = self.anon_devices.write().as_mut() {
            let _ = allocator.dealloc(device_id);
        }
    }

    // ===== 文件系统类型注册 =====

    /// 以类型名注册文件系统构造函数；同名重复注册返回 `EEXIST`。
    pub fn register_fs_type(&self, name: &str, factory: FsFactory) -> FsResult<()> {
        let mut types = self.fs_types.write();
        if types.contains_key(name) {
            return Err(FsError::AlreadyExists);
        }
        types.insert(String::from(name), factory);
        Ok(())
    }

    /// 已注册的文件系统类型名（按字典序）。
    pub fn fs_types(&self) -> Vec<String> {
        self.fs_types.read().keys().cloned().collect()
    }

    // ===== 挂载 / 卸载 =====

    /// 把文件系统以默认参数（可读写、来源 `"none"`）挂载到 `path`。
    pub fn mount(&self, path: &Path, fs: Arc<dyn FileSystem>) -> FsResult<()> {
        self.mount_with(path, fs, "none", MountFlags::new())
    }

    /// 按已注册的类型名创建文件系统并挂载（未注册的类型返回 `ENODEV`）。
    pub fn mount_type(
        &self,
        source: &str,
        target: &Path,
        fs_type: &str,
        flags: MountFlags,
    ) -> FsResult<()> {
        let factory = *self.fs_types.read().get(fs_type).ok_or(FsError::NoDevice)?;
        let fs = factory(source)?;
        self.mount_with(target, fs, source, flags)
    }

    /// 把文件系统挂载到 `path`，指定挂载源与挂载标志。
    ///
    /// # Errors
    ///
    /// - `EINVAL`：路径不是绝对路径；
    /// - `EBUSY`：该路径已有挂载；
    /// - `ENOTDIR`：挂载点存在但不是目录，或文件系统根不是目录；
    /// - `ENOENT`：挂载点与其父目录都不存在；
    /// - 读取文件系统根目录元数据时的错误。
    pub fn mount_with(
        &self,
        path: &Path,
        fs: Arc<dyn FileSystem>,
        source: &str,
        flags: MountFlags,
    ) -> FsResult<()> {
        let components = Self::normalize(path)?;
        let key = Self::key(&components);
        if self.mounts.read().contains_key(&key) {
            return Err(FsError::Busy);
        }
        self.check_mount_point(&components)?;

        let stat = fs.stat(&Path::from("/"))?;
        if stat.mode.file_type() != FileType::DIRECTORY {
            return Err(FsError::NotDirectory);
        }

        let mut stored_flags = flags;
        stored_flags.set_remount(false);
        let root = Self::root_dir_entry(&key, &stat);
        let (device_id, is_anon_device) = match fs.device_id() {
            Some(device_id) => (device_id, false),
            None => (self.alloc_anon_device()?, true),
        };
        let super_block = Arc::new(SuperBlock {
            device_id,
            fs,
            root,
        });
        let mount = Arc::new(Mount {
            path: key.clone(),
            components,
            source: String::from(source),
            flags: AtomicU32::new(stored_flags.into()),
            super_block,
            is_anon_device,
            open_files: AtomicUsize::new(0),
        });

        let mut mounts = self.mounts.write();
        // 校验期间未持写锁，插入前再确认一次。
        if mounts.contains_key(&key) {
            drop(mounts);
            if is_anon_device {
                self.dealloc_anon_device(device_id);
            }
            return Err(FsError::Busy);
        }
        mounts.insert(key, mount);
        Ok(())
    }

    /// 修改已有挂载点的标志（如在只读与可读写之间切换）。
    ///
    /// 切换到只读模式前会先对该文件系统执行 `sync`。`path` 不是挂载点返回 `EINVAL`。
    pub fn remount(&self, path: &Path, mut flags: MountFlags) -> FsResult<()> {
        let components = Self::normalize(path)?;
        let key = Self::key(&components);
        let mount = self
            .mounts
            .read()
            .get(&key)
            .cloned()
            .ok_or(FsError::InvalidArgument)?;
        if flags.read_only() {
            mount.fs().sync()?;
        }
        flags.set_remount(false);
        mount.flags.store(flags.into(), Ordering::Release);
        Ok(())
    }

    /// 卸载 `path` 上的挂载。
    ///
    /// 卸载前先同步该文件系统。`path` 不是挂载点返回 `EINVAL`；存在子挂载
    /// 或仍有经该挂载打开的文件时返回 `EBUSY`。
    pub fn unmount(&self, path: &Path) -> FsResult<()> {
        let components = Self::normalize(path)?;
        let key = Self::key(&components);

        let mount = self
            .mounts
            .read()
            .get(&key)
            .cloned()
            .ok_or(FsError::InvalidArgument)?;
        self.check_unmountable(&mount)?;
        mount.fs().sync()?;

        let mut mounts = self.mounts.write();
        match mounts.get(&key) {
            Some(current) if Arc::ptr_eq(current, &mount) => {}
            _ => return Err(FsError::InvalidArgument),
        }
        // 同步期间未持锁，重新确认忙状态。
        if mounts.values().any(|m| m.is_strictly_under(&components)) || mount.open_files() > 0 {
            return Err(FsError::Busy);
        }
        mounts.remove(&key);
        drop(mounts);
        if mount.is_anon_device {
            self.dealloc_anon_device(mount.super_block.device_id);
        }
        Ok(())
    }

    fn check_unmountable(&self, mount: &Mount) -> FsResult<()> {
        let mounts = self.mounts.read();
        if mounts
            .values()
            .any(|m| m.is_strictly_under(&mount.components))
        {
            return Err(FsError::Busy);
        }
        if mount.open_files() > 0 {
            return Err(FsError::Busy);
        }
        Ok(())
    }

    /// 当前所有挂载的信息（按挂载路径字典序，父挂载先于子挂载）。
    pub fn mounts(&self) -> Vec<MountInfo> {
        self.mounts
            .read()
            .values()
            .map(|m| MountInfo {
                source: m.source.clone(),
                path: m.path.clone(),
                fs_type: String::from(m.fs().fs_type()),
                read_only: m.flags().read_only(),
            })
            .collect()
    }

    /// 查找 `path` 所在的挂载及其在该文件系统内的路径。
    pub fn lookup_mount(&self, path: &Path) -> FsResult<(Arc<Mount>, PathBuf)> {
        let components = Self::normalize(path)?;
        self.resolve(&components)
    }

    /// 校验挂载点：存在则必须是目录；不存在则要求父目录存在（虚拟挂载点）。
    fn check_mount_point(&self, components: &[String]) -> FsResult<()> {
        let Some((_, parent)) = components.split_last() else {
            return Ok(()); // 根挂载：无需父文件系统。
        };
        match self.stat_components(components) {
            Ok(stat) if stat.mode.file_type() == FileType::DIRECTORY => Ok(()),
            Ok(_) => Err(FsError::NotDirectory),
            Err(FsError::NotFound) => match self.stat_components(parent) {
                Ok(stat) if stat.mode.file_type() == FileType::DIRECTORY => Ok(()),
                Ok(_) => Err(FsError::NotDirectory),
                // 父路径上还没有任何文件系统（如尚未挂载根）：允许先挂子树。
                Err(FsError::NotFound) if self.covering_mount(parent).is_none() => Ok(()),
                Err(err) => Err(err),
            },
            Err(err) => Err(err),
        }
    }

    fn stat_components(&self, components: &[String]) -> FsResult<Stat> {
        let (mount, relative) = self.resolve(components)?;
        let mut stat = mount.fs().stat(&relative)?;
        if stat.device_id == 0 {
            stat.device_id = mount.super_block.device_id;
        }
        Ok(stat)
    }

    // ===== 路径解析 =====

    /// 词法规范化绝对路径为分量列表：跳过空段与 `.`，`..` 回退一级
    /// （根目录的 `..` 仍是根目录）。
    fn normalize(path: &Path) -> FsResult<Vec<String>> {
        if !path.is_absolute() {
            return Err(FsError::InvalidArgument);
        }
        let mut components: Vec<String> = Vec::new();
        for part in path.as_str().split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    components.pop();
                }
                name => components.push(String::from(name)),
            }
        }
        Ok(components)
    }

    /// 分量列表 → 挂载表键（`[]` → `"/"`、`["a", "b"]` → `"/a/b"`）。
    fn key(components: &[String]) -> String {
        let path = Self::relative_path(components);
        path.into_string()
    }

    fn root_dir_entry(path: &str, stat: &Stat) -> Arc<Dentry> {
        let name = if path == "/" {
            "/"
        } else {
            path.rsplit('/').next().unwrap_or(path)
        };
        Arc::new(Dentry {
            name: String::from(name),
            inode: Arc::new(Inode {
                inode_id: stat.inode_id,
                mode: stat.mode,
                uid: stat.uid,
                gid: stat.gid,
                size: stat.size,
                modified_time: stat.modified_time,
                link_count: stat.link_count,
                super_block: Weak::new(),
                dentries: Vec::new(),
            }),
            parent: Weak::new(),
            children: BTreeMap::new(),
        })
    }

    /// 选出覆盖 `components` 的最长前缀挂载。
    fn covering_mount(&self, components: &[String]) -> Option<Arc<Mount>> {
        self.mounts
            .read()
            .values()
            .filter(|m| components.starts_with(&m.components))
            .max_by_key(|m| m.components.len())
            .cloned()
    }

    /// 解析规范化路径，返回最长匹配挂载和文件系统内路径。
    fn resolve(&self, components: &[String]) -> FsResult<(Arc<Mount>, PathBuf)> {
        let mount = self.covering_mount(components).ok_or(FsError::NotFound)?;
        let relative = Self::relative_path(&components[mount.components.len()..]);
        Ok((mount, relative))
    }

    /// `components` 恰好是某个挂载点时返回该挂载。
    fn mount_at(&self, components: &[String]) -> Option<Arc<Mount>> {
        self.mounts.read().get(&Self::key(components)).cloned()
    }

    /// 是否存在严格位于 `components` 之下的挂载。
    fn has_mounts_under(&self, components: &[String]) -> bool {
        self.mounts
            .read()
            .values()
            .any(|m| m.is_strictly_under(components))
    }

    /// 直接挂在目录 `components` 下的挂载点，作为目录项返回。
    fn child_mount_entries(&self, components: &[String]) -> Vec<DirEntry> {
        self.mounts
            .read()
            .values()
            .filter(|m| {
                m.components.len() == components.len() + 1 && m.is_strictly_under(components)
            })
            .map(|m| DirEntry {
                inode_id: m.super_block.root.inode.inode_id,
                name: m.components.last().cloned().unwrap_or_default(),
                file_type: FileType::DIRECTORY,
            })
            .collect()
    }

    /// 把挂载点之后的剩余分量拼回文件系统内路径（`/` 开头；剩余为空
    /// 即挂载点自身，对应文件系统根目录）。
    fn relative_path(rest: &[String]) -> PathBuf {
        let mut path = String::new();
        for component in rest {
            path.push('/');
            path.push_str(component);
        }
        if path.is_empty() {
            path.push('/');
        }
        PathBuf::from(path)
    }

    /// 两个路径属于同一挂载时，返回该挂载与两个文件系统内路径，否则 `EXDEV`。
    fn same_mount(
        &self,
        old: &[String],
        new: &[String],
    ) -> FsResult<(Arc<Mount>, PathBuf, PathBuf)> {
        let (old_mount, old_path) = self.resolve(old)?;
        let (new_mount, new_path) = self.resolve(new)?;
        if !Arc::ptr_eq(&old_mount, &new_mount) {
            return Err(FsError::CrossDevice);
        }
        Ok((old_mount, old_path, new_path))
    }
}

impl Default for Vfs {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystem for Vfs {
    fn open(&self, path: &Path, flags: OpenFlags, mode: FileMode) -> FsResult<File> {
        let components = Self::normalize(path)?;
        let (mount, relative) = self.resolve(&components)?;
        if flags.can_write() || flags.create() || flags.truncate() {
            mount.check_writable()?;
        }

        let mut file = mount.fs().open(&relative, flags, mode)?;
        if file.dentry.inode.mode.file_type() == FileType::DIRECTORY {
            let mount_points = self.child_mount_entries(&components);
            if !mount_points.is_empty() {
                file.ops = Arc::new(MountDirOps {
                    inner: file.ops.clone(),
                    mount_points,
                    state: RwLock::new(MergeState::default()),
                });
            }
        }
        file.mount = Some(MountRef::new(mount));
        Ok(file)
    }

    fn stat(&self, path: &Path) -> FsResult<Stat> {
        let components = Self::normalize(path)?;
        self.stat_components(&components)
    }

    fn create_dir(&self, path: &Path, mode: FileMode) -> FsResult<()> {
        let components = Self::normalize(path)?;
        if self.mount_at(&components).is_some() {
            return Err(FsError::AlreadyExists);
        }
        let (mount, relative) = self.resolve(&components)?;
        mount.check_writable()?;
        mount.fs().create_dir(&relative, mode)
    }

    fn unlink(&self, path: &Path) -> FsResult<()> {
        let components = Self::normalize(path)?;
        if self.mount_at(&components).is_some() {
            return Err(FsError::Busy);
        }
        let (mount, relative) = self.resolve(&components)?;
        mount.check_writable()?;
        mount.fs().unlink(&relative)
    }

    fn remove_dir(&self, path: &Path) -> FsResult<()> {
        let components = Self::normalize(path)?;
        if self.mount_at(&components).is_some() {
            return Err(FsError::Busy);
        }
        let (mount, relative) = self.resolve(&components)?;
        mount.check_writable()?;
        mount.fs().remove_dir(&relative)
    }

    fn rename(&self, old: &Path, new: &Path) -> FsResult<()> {
        let old = Self::normalize(old)?;
        let new = Self::normalize(new)?;
        // 挂载表以路径为键：挂载点自身及其祖先目录都不能被移动。
        if self.mount_at(&old).is_some()
            || self.mount_at(&new).is_some()
            || self.has_mounts_under(&old)
        {
            return Err(FsError::Busy);
        }
        let (mount, old_path, new_path) = self.same_mount(&old, &new)?;
        mount.check_writable()?;
        mount.fs().rename(&old_path, &new_path)
    }

    fn link(&self, old: &Path, new: &Path) -> FsResult<()> {
        let old = Self::normalize(old)?;
        let new = Self::normalize(new)?;
        if self.mount_at(&new).is_some() {
            return Err(FsError::AlreadyExists);
        }
        let (mount, old_path, new_path) = self.same_mount(&old, &new)?;
        mount.check_writable()?;
        mount.fs().link(&old_path, &new_path)
    }

    fn symlink(&self, target: &str, link_path: &Path) -> FsResult<()> {
        let components = Self::normalize(link_path)?;
        if self.mount_at(&components).is_some() {
            return Err(FsError::AlreadyExists);
        }
        let (mount, relative) = self.resolve(&components)?;
        mount.check_writable()?;
        mount.fs().symlink(target, &relative)
    }

    fn read_link(&self, path: &Path) -> FsResult<PathBuf> {
        let components = Self::normalize(path)?;
        let (mount, relative) = self.resolve(&components)?;
        mount.fs().read_link(&relative)
    }

    fn sync(&self) -> FsResult<()> {
        let mounts: Vec<Arc<Mount>> = self.mounts.read().values().cloned().collect();
        for mount in mounts {
            mount.fs().sync()?;
        }
        Ok(())
    }

    fn fs_type(&self) -> &str {
        "vfs"
    }
}
