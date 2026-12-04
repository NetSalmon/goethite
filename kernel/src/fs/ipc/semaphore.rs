//! `SemaphoreFs` 虚拟文件系统实现。

#[allow(unused_imports)]
use super::*;
use crate::ipc::semaphore;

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
            semaphore::control(id, SemaphoreCommand::Stat).map_err(errno_to_fs_error)?
        else {
            return Err(FsError::Io);
        };
        let val = match semaphore::control(id, SemaphoreCommand::GetVal(0)) {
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
        semaphore::operate(self.id, &[op]).map_err(errno_to_fs_error)?;
        let val = match semaphore::control(self.id, SemaphoreCommand::GetVal(0))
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
        semaphore::operate(self.id, &[op]).map_err(errno_to_fs_error)?;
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
                let id = semaphore::open(IPC_PRIVATE, 1, ipc_flags).map_err(errno_to_fs_error)?;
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
        semaphore::control(id, SemaphoreCommand::Remove).map_err(errno_to_fs_error)?;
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
