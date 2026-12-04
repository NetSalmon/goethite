//! `SharedMemoryFs` 虚拟文件系统实现。

#[allow(unused_imports)]
use super::*;
use crate::ipc::shared_memory;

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
        let ds = shared_memory::control(id, SharedMemoryCommand::Stat)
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
        shared_memory::read_at(self.id, off, buf).map_err(errno_to_fs_error)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> FsResult<usize> {
        if !self.flags.can_write() {
            return Err(FsError::PermissionDenied);
        }
        let off = usize::try_from(offset).map_err(|_| FsError::InvalidArgument)?;
        shared_memory::write_at(self.id, off, buf).map_err(errno_to_fs_error)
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
                let id = shared_memory::open(IPC_PRIVATE, DEFAULT_SHMFS_SIZE, ipc_flags)
                    .map_err(errno_to_fs_error)?;
                vac.insert(id);
                id
            }
        };

        if flags.truncate() && flags.can_write() {
            shared_memory::zero(id).map_err(errno_to_fs_error)?;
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
        shared_memory::control(id, SharedMemoryCommand::Remove).map_err(errno_to_fs_error)?;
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
