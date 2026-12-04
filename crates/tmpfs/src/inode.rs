//! tmpfs 内存 inode 与文件 / 目录操作实现。

use alloc::{
    collections::BTreeMap,
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicUsize, Ordering};

use goethite_fs::{
    device::Whence,
    error::{FsError, FsResult},
    types::{FileMode, FileType},
    vfs::{DirEntry, OpenFlags, Stat, file_ops::FileOps},
};
use goethite_sync::{RwLock, SpinLock};

/// tmpfs 容量配额：统计所有普通文件数据占用的字节数，可选上限。
pub(crate) struct Quota {
    max_bytes: Option<usize>,
    used_bytes: SpinLock<usize>,
}

impl Quota {
    pub(crate) fn new(max_bytes: Option<usize>) -> Self {
        Self {
            max_bytes,
            used_bytes: SpinLock::new(0),
        }
    }

    /// 尝试预留 `delta` 字节；超过上限返回 [`FsError::NoSpace`]。
    pub(crate) fn try_reserve(&self, delta: usize) -> FsResult<()> {
        if delta == 0 {
            return Ok(());
        }
        let mut used = self.used_bytes.lock();
        let next = used.checked_add(delta).ok_or(FsError::NoSpace)?;
        if let Some(limit) = self.max_bytes
            && next > limit
        {
            return Err(FsError::NoSpace);
        }
        *used = next;
        Ok(())
    }

    /// 归还 `delta` 字节。
    pub(crate) fn release(&self, delta: usize) {
        if delta == 0 {
            return;
        }
        let mut used = self.used_bytes.lock();
        *used = used.saturating_sub(delta);
    }

    pub(crate) fn used_bytes(&self) -> usize {
        *self.used_bytes.lock()
    }

    pub(crate) fn max_bytes(&self) -> Option<usize> {
        self.max_bytes
    }
}

/// 内存节点负载。
pub(crate) enum NodeKind {
    Regular(Vec<u8>),
    Directory {
        parent: Weak<TmpInode>,
        entries: BTreeMap<String, Arc<TmpInode>>,
    },
    Symlink(String),
}

pub(crate) struct InodeInner {
    pub(crate) mode: FileMode,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) modified_time: i64,
    pub(crate) link_count: u32,
    pub(crate) kind: NodeKind,
}

/// tmpfs 内存 inode。
///
/// 当最后一个指向本 inode 的引用（目录项与所有已打开文件）都释放后，
/// `Drop` 自动向 [`Quota`] 归还该文件占用的数据字节数。
pub(crate) struct TmpInode {
    pub(crate) inode_id: u64,
    pub(crate) quota: Arc<Quota>,
    pub(crate) inner: RwLock<InodeInner>,
}

impl TmpInode {
    pub(crate) fn new_regular(inode_id: u64, mut mode: FileMode, quota: Arc<Quota>) -> Arc<Self> {
        mode.set_file_type(FileType::REGULAR);
        Arc::new(Self {
            inode_id,
            quota,
            inner: RwLock::new(InodeInner {
                mode,
                uid: 0,
                gid: 0,
                modified_time: 0,
                link_count: 1,
                kind: NodeKind::Regular(Vec::new()),
            }),
        })
    }

    pub(crate) fn new_directory(
        inode_id: u64,
        mut mode: FileMode,
        parent: Weak<TmpInode>,
        quota: Arc<Quota>,
    ) -> Arc<Self> {
        mode.set_file_type(FileType::DIRECTORY);
        Arc::new(Self {
            inode_id,
            quota,
            inner: RwLock::new(InodeInner {
                mode,
                uid: 0,
                gid: 0,
                modified_time: 0,
                link_count: 2,
                kind: NodeKind::Directory {
                    parent,
                    entries: BTreeMap::new(),
                },
            }),
        })
    }

    pub(crate) fn new_symlink(inode_id: u64, target: String, quota: Arc<Quota>) -> Arc<Self> {
        let mode = FileMode::builder()
            .set_file_type(FileType::SYMLINK)
            .set_user(0o7)
            .set_group(0o7)
            .set_other(0o7)
            .build();
        Arc::new(Self {
            inode_id,
            quota,
            inner: RwLock::new(InodeInner {
                mode,
                uid: 0,
                gid: 0,
                modified_time: 0,
                link_count: 1,
                kind: NodeKind::Symlink(target),
            }),
        })
    }

    pub(crate) fn file_type(&self) -> FileType {
        self.inner.read().mode.file_type()
    }

    pub(crate) fn stat(&self) -> Stat {
        let inner = self.inner.read();
        let size = match &inner.kind {
            NodeKind::Regular(data) => data.len() as u64,
            NodeKind::Directory { entries, .. } => entries.len() as u64,
            NodeKind::Symlink(target) => target.len() as u64,
        };
        Stat {
            device_id: 0,
            inode_id: self.inode_id,
            mode: inner.mode,
            size,
            link_count: inner.link_count,
            modified_time: inner.modified_time,
            uid: inner.uid,
            gid: inner.gid,
        }
    }

    /// 截断普通文件为零并归还容量配额。
    pub(crate) fn truncate(&self) -> FsResult<()> {
        let mut inner = self.inner.write();
        match &mut inner.kind {
            NodeKind::Regular(data) => {
                let freed = data.len();
                data.clear();
                self.quota.release(freed);
                Ok(())
            }
            NodeKind::Directory { .. } => Err(FsError::IsDirectory),
            NodeKind::Symlink(_) => Err(FsError::InvalidArgument),
        }
    }

    /// 目录的父目录（根目录返回自身）；非目录返回 [`FsError::NotDirectory`]。
    pub(crate) fn parent_or_self(self: &Arc<Self>) -> FsResult<Arc<Self>> {
        let inner = self.inner.read();
        match &inner.kind {
            NodeKind::Directory { parent, .. } => {
                Ok(parent.upgrade().unwrap_or_else(|| self.clone()))
            }
            _ => Err(FsError::NotDirectory),
        }
    }

    /// 在目录中查找直接子项；非目录返回 [`FsError::NotDirectory`]。
    pub(crate) fn lookup(&self, name: &str) -> FsResult<Option<Arc<Self>>> {
        let inner = self.inner.read();
        match &inner.kind {
            NodeKind::Directory { entries, .. } => Ok(entries.get(name).cloned()),
            _ => Err(FsError::NotDirectory),
        }
    }
}

impl Drop for TmpInode {
    fn drop(&mut self) {
        let inner = self.inner.write();
        if let NodeKind::Regular(data) = &inner.kind {
            self.quota.release(data.len());
        }
    }
}

/// 普通文件的打开句柄操作。
pub(crate) struct TmpFileOps {
    inode: Arc<TmpInode>,
    flags: OpenFlags,
}

impl TmpFileOps {
    pub(crate) fn new(inode: Arc<TmpInode>, flags: OpenFlags) -> Self {
        Self { inode, flags }
    }
}

impl FileOps for TmpFileOps {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> FsResult<usize> {
        if !self.flags.can_read() {
            return Err(FsError::PermissionDenied);
        }
        let inner = self.inode.inner.read();
        let NodeKind::Regular(data) = &inner.kind else {
            return Err(FsError::IsDirectory);
        };
        let offset = usize::try_from(offset).map_err(|_| FsError::InvalidArgument)?;
        if offset >= data.len() || buf.is_empty() {
            return Ok(0);
        }
        let n = (data.len() - offset).min(buf.len());
        buf[..n].copy_from_slice(&data[offset..offset + n]);
        Ok(n)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> FsResult<usize> {
        if !self.flags.can_write() {
            return Err(FsError::PermissionDenied);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let offset = usize::try_from(offset).map_err(|_| FsError::InvalidArgument)?;
        let end = offset
            .checked_add(buf.len())
            .ok_or(FsError::InvalidArgument)?;

        let mut inner = self.inode.inner.write();
        let NodeKind::Regular(data) = &mut inner.kind else {
            return Err(FsError::IsDirectory);
        };
        if end > data.len() {
            self.inode.quota.try_reserve(end - data.len())?;
            data.resize(end, 0);
        }
        data[offset..end].copy_from_slice(buf);
        Ok(buf.len())
    }

    fn seek(&self, current: u64, offset: i64, whence: Whence) -> FsResult<i64> {
        let size = {
            let inner = self.inode.inner.read();
            let NodeKind::Regular(data) = &inner.kind else {
                return Err(FsError::IsDirectory);
            };
            i64::try_from(data.len()).map_err(|_| FsError::InvalidArgument)?
        };
        let base = match whence {
            Whence::START => 0i64,
            Whence::CURRENT => i64::try_from(current).map_err(|_| FsError::InvalidArgument)?,
            Whence::END => size,
            _ => return Err(FsError::InvalidArgument),
        };
        let target = base.checked_add(offset).ok_or(FsError::InvalidArgument)?;
        if target < 0 {
            return Err(FsError::InvalidArgument);
        }
        Ok(target)
    }

    fn stat(&self) -> FsResult<Stat> {
        Ok(self.inode.stat())
    }
}

/// 目录文件的打开句柄操作：打开时拍摄目录项快照（含 `.` 和 `..`）。
pub(crate) struct TmpDirOps {
    inode: Arc<TmpInode>,
    entries: Vec<DirEntry>,
    cursor: AtomicUsize,
}

impl TmpDirOps {
    pub(crate) fn snapshot(inode: Arc<TmpInode>) -> FsResult<Self> {
        let (parent_ino, children) = {
            let inner = inode.inner.read();
            let NodeKind::Directory { parent, entries } = &inner.kind else {
                return Err(FsError::NotDirectory);
            };
            let parent_ino = parent.upgrade().map_or(inode.inode_id, |p| p.inode_id);
            let children: Vec<(String, Arc<TmpInode>)> = entries
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (parent_ino, children)
        };

        let mut list = Vec::with_capacity(children.len() + 2);
        list.push(DirEntry {
            inode_id: inode.inode_id,
            name: String::from("."),
            file_type: FileType::DIRECTORY,
        });
        list.push(DirEntry {
            inode_id: parent_ino,
            name: String::from(".."),
            file_type: FileType::DIRECTORY,
        });
        for (name, child) in children {
            list.push(DirEntry {
                inode_id: child.inode_id,
                name,
                file_type: child.file_type(),
            });
        }

        Ok(Self {
            inode,
            entries: list,
            cursor: AtomicUsize::new(0),
        })
    }
}

impl FileOps for TmpDirOps {
    fn read_at(&self, _buf: &mut [u8], _offset: u64) -> FsResult<usize> {
        Err(FsError::IsDirectory)
    }

    fn write_at(&self, _buf: &[u8], _offset: u64) -> FsResult<usize> {
        Err(FsError::IsDirectory)
    }

    fn stat(&self) -> FsResult<Stat> {
        Ok(self.inode.stat())
    }

    fn read_dir(&self) -> FsResult<Option<DirEntry>> {
        let idx = self.cursor.fetch_add(1, Ordering::Relaxed);
        Ok(self.entries.get(idx).cloned())
    }
}
