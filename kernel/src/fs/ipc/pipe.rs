//! `PipeFs` 虚拟文件系统实现。

#[allow(unused_imports)]
use super::*;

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
