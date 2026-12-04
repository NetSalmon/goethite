//! `MessageQueueFs` 虚拟文件系统实现。

#[allow(unused_imports)]
use super::*;
use crate::ipc::message;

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
        let ds = message::control(id, MessageQueueCommand::Stat)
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
        let msg = message::receive(self.id, buf.len(), 0, msg_flags).map_err(errno_to_fs_error)?;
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
        message::send(self.id, msg, msg_flags).map_err(errno_to_fs_error)?;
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
                let id = message::open(IPC_PRIVATE, ipc_flags).map_err(errno_to_fs_error)?;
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
        message::control(id, MessageQueueCommand::Remove).map_err(errno_to_fs_error)?;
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
