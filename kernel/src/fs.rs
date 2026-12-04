//! 文件系统子系统。
//!
//! 把 `goethite-fs` 的 VFS 与 `goethite-minix` 的 MINIX v1 驱动接入内核：
//!
//! - [`BlockDeviceAdapter`]：把内核块设备（[`crate::device::Device`]）适配为文件系统层
//!   的 [`BlockDevice`]，使 MINIX 驱动无需感知设备管理器的内部结构；
//! - [`VFS`]：全内核唯一的挂载表，按路径前缀把请求分发到各文件系统；
//! - [`init`]：从 [`DEVICE_MANAGER`] 取出第一台块设备，识别 MINIX v1 并挂载到
//!   根目录 `/`。
//!
//! 挂载完成后即可通过 [`VFS`] 按路径打开 / 读写文件，例如读取根目录下的
//! `hello` 文件。

pub mod device;
pub mod ipc;

use alloc::{sync::Arc, vec, vec::Vec};
use core::ops::Deref;

use goethite_fs::{
    device::{BlockDevice, IoError, IoResult},
    error::{FsError, FsResult},
    path::Path,
    types::{FileMode, FileType},
    vfs::{AnonDeviceAllocator, File, FileSystem, MountFlags, OpenFlags, Stat, Vfs},
};
use goethite_minix::{MinixFs, MinixVfs};
use goethite_sync::RwLock;
use goethite_tmpfs::TmpFs;

use crate::{
    device::{DEVICE_MANAGER, DeviceNode, desc::DeviceId},
    error::{KernelError, KernelResult},
};

/// 打开的文件描述符项，包装 VFS [`File`] 句柄。
#[derive(Debug, Clone)]
pub struct FileDescriptor {
    pub file: File,
}

impl FileDescriptor {
    /// 由已打开的 VFS [`File`] 构造文件描述符项。
    pub fn new(file: File) -> Self {
        Self { file }
    }

    /// 经全局 [`VFS`] 打开路径并构造 [`FileDescriptor`]。
    pub fn open(path: &str, flags: OpenFlags, mode: FileMode) -> FsResult<Self> {
        let file = VFS.open(&Path::new(path), flags, mode)?;
        Ok(Self { file })
    }

    pub fn read(&self, buf: &mut [u8]) -> FsResult<usize> {
        self.file.read(buf)
    }

    pub fn write(&self, buf: &[u8]) -> FsResult<usize> {
        self.file.write(buf)
    }

    pub fn stat(&self) -> FsResult<Stat> {
        self.file.stat()
    }
}

impl Deref for FileDescriptor {
    type Target = File;

    fn deref(&self) -> &Self::Target {
        &self.file
    }
}

/// 构造预填标准 I/O（fd 0 = `/dev/stdin`、fd 1 = `/dev/stdout`、fd 2 = `/dev/stderr`）的
/// 进程文件描述符表。
pub fn default_stdio() -> FsResult<Vec<Option<FileDescriptor>>> {
    let stdin = FileDescriptor::open("/dev/stdin", OpenFlags::read_only(), FileMode::from(0))?;
    let stdout = FileDescriptor::open("/dev/stdout", OpenFlags::write_only(), FileMode::from(0))?;
    let stderr = FileDescriptor::open("/dev/stderr", OpenFlags::write_only(), FileMode::from(0))?;
    Ok(vec![Some(stdin), Some(stdout), Some(stderr)])
}

/// 对接全局 [`DEVICE_MANAGER`] 的匿名设备号（`major = 0`）分配器。
struct KernelAnonDeviceAllocator;

impl AnonDeviceAllocator for KernelAnonDeviceAllocator {
    fn alloc(&self) -> Option<u64> {
        DEVICE_MANAGER
            .write()
            .alloc_anonymous_device()
            .ok()
            .map(|id| *id as u64)
    }

    fn dealloc(&self, dev: u64) {
        let _ = DEVICE_MANAGER
            .write()
            .dealloc_anonymous_device(DeviceId::from(dev as usize));
    }
}

static KERNEL_ANON_DEVICE_ALLOCATOR: KernelAnonDeviceAllocator = KernelAnonDeviceAllocator;

/// 内核全局 VFS：所有挂载点与路径分发的中枢。
///
/// 以 `const` 构造（内部读写锁懒保护挂载表），无底层设备的虚拟文件系统由
/// [`DEVICE_MANAGER`] 统一分配 `major = 0` 的匿名设备号；首次 [`init`] 时挂载根文件系统。
pub static VFS: Vfs = Vfs::with_anon_device_allocator(&KERNEL_ANON_DEVICE_ALLOCATOR);

/// 把内核块设备节点（[`crate::device::DeviceNode`]）适配为文件系统层的 [`BlockDevice`]。
///
/// 两者都以扇区为单位寻址（`read_at` / `write_at` 返回扇区数），适配器把
/// [`DeviceError`](crate::device::DeviceError) 映射为 [`IoError`]，并透传该块设备
/// 的实际 [`DeviceId`](crate::device::desc::DeviceId) 作为 `st_dev`。
struct BlockDeviceAdapter(Arc<DeviceNode>);

impl BlockDevice for BlockDeviceAdapter {
    fn read_at(&self, sector: usize, buf: &mut [u8]) -> IoResult<usize> {
        self.0
            .device
            .read_at(sector, buf)
            .map_err(|_| IoError::Request)
    }

    fn write_at(&self, sector: usize, buf: &[u8]) -> IoResult<usize> {
        self.0
            .device
            .write_at(sector, buf)
            .map_err(|_| IoError::Request)
    }

    fn device_id(&self) -> Option<u64> {
        Some(*self.0.id as u64)
    }
}

/// 向全局 [`VFS`] 注册内核内置的文件系统类型（`tmpfs`、`devfs`、`ipcfs`、`pipefs`、`mqueue`、`semfs`、`shmfs`）。
pub fn register_fs_types() {
    let _ = VFS.register_fs_type("tmpfs", |_| Ok(Arc::new(TmpFs::new())));
    let _ = VFS.register_fs_type("devfs", |_| Ok(Arc::new(device::DeviceFs::new())));
    let _ = VFS.register_fs_type("ipcfs", |_| Ok(Arc::new(ipc::IpcFs::new())));
    let _ = VFS.register_fs_type("pipefs", |_| Ok(Arc::new(ipc::PipeFs::new())));
    let _ = VFS.register_fs_type("mqueue", |_| Ok(Arc::new(ipc::MessageQueueFs::new())));
    let _ = VFS.register_fs_type("semfs", |_| Ok(Arc::new(ipc::SemaphoreFs::new())));
    let _ = VFS.register_fs_type("shmfs", |_| Ok(Arc::new(ipc::SharedMemoryFs::new())));
}

/// 初始化文件系统：注册内置文件系统类型、找到块设备、识别 MINIX v1 并挂载到根目录 `/`。
///
/// # Errors
///
/// - [`KernelError::NoBlockDevice`]：设备管理器中没有块设备。
/// - [`KernelError::FsIoError`]：读取超级块失败。
/// - [`KernelError::NotMinixFs`]：块设备上的 magic 不是 MINIX v1。
/// - [`KernelError::FsError`]：挂载失败（如根路径已被占用）。
pub fn init() -> KernelResult<()> {
    register_fs_types();
    let device = find_block_device().ok_or(KernelError::NoBlockDevice)?;
    let block = Arc::new(RwLock::new(BlockDeviceAdapter(device)));

    let minix = MinixFs::from_device(&block)?.ok_or(KernelError::NotMinixFs)?;

    let fs: Arc<dyn FileSystem> = Arc::new(MinixVfs::new(Arc::new(minix)));
    VFS.mount_with(&Path::new("/"), fs, "rootfs", MountFlags::new())?;

    Ok(())
}

/// 挂载设备文件系统（[`device::DeviceFs`]）到 `/dev`。
pub fn mount_devfs() -> KernelResult<()> {
    register_fs_types();
    match VFS.mount_type("devfs", &Path::new("/dev"), "devfs", MountFlags::new()) {
        Ok(()) => Ok(()),
        Err(FsError::Busy) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// 挂载内存临时文件系统（[`TmpFs`]）到 `/tmp`。
pub fn mount_tmpfs() -> KernelResult<()> {
    register_fs_types();
    match VFS.mount_type("tmpfs", &Path::new("/tmp"), "tmpfs", MountFlags::new()) {
        Ok(()) => Ok(()),
        Err(FsError::Busy) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// 挂载 IPC 虚拟文件系统（[`ipc::IpcFs`]）到 `/ipc`。
pub fn mount_ipcfs() -> KernelResult<()> {
    register_fs_types();
    match VFS.mount_type("ipcfs", &Path::new("/ipc"), "ipcfs", MountFlags::new()) {
        Ok(()) => Ok(()),
        Err(FsError::Busy) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// 读取文件全部内容。
///
/// 按路径经 [`VFS`] 打开文件并顺序读完；文件不存在等错误由 [`FsError`] 返回。
///
/// [`FsError`]: goethite_fs::error::FsError
pub fn read(path: &str) -> FsResult<Vec<u8>> {
    let file = VFS.open(&Path::new(path), OpenFlags::read_only(), FileMode::from(0))?;

    let mut data = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    Ok(data)
}

/// 从设备管理器中取出第一台块设备节点（`mode` 的文件类型为 [`FileType::BLOCK`]）。
fn find_block_device() -> Option<Arc<DeviceNode>> {
    DEVICE_MANAGER
        .read()
        .all()
        .into_iter()
        .find(|node| node.mode.file_type() == FileType::BLOCK)
}
