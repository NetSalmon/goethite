#![no_std]

//! 内存临时文件系统（tmpfs）。
//!
//! [`TmpFs`] 实现 [`goethite_fs::vfs::FileSystem`]，将目录树与文件内容完全保存
//! 在内核堆内存中，支持普通文件读写与截断、稀疏写零填充、目录增删与遍历、
//! 硬链接、符号链接（带环检测）、同文件系统重命名以及可选容量上限。
//!
//! 本 crate 不依赖标准库，只依赖 `alloc`。

extern crate alloc;

mod inode;

use alloc::{
    collections::VecDeque,
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicU64, Ordering};

use goethite_config::{MAX_SYMLINK_HOPS, PATH_SEPARATOR};
use goethite_fs::{
    error::{FsError, FsResult},
    path::{Path, PathBuf},
    types::{FileMode, FileType},
    vfs::{File, FileSystem, OpenFlags, Stat, file_ops::FileOps},
};
use goethite_sync::RwLock;

use crate::inode::{NodeKind, Quota, TmpDirOps, TmpFileOps, TmpInode};

/// 根目录固定 inode 号；新建节点从 2 起单调递增。
const ROOT_INODE_ID: u64 = 1;

/// 内存临时文件系统。
pub struct TmpFs {
    root: Arc<TmpInode>,
    next_inode_id: AtomicU64,
    quota: Arc<Quota>,
    /// 保护目录树结构变更与路径查找（写操作独占，读查找共享）。
    tree_lock: RwLock<()>,
}

impl TmpFs {
    /// 创建一个不限制容量的 tmpfs 实例。
    pub fn new() -> Self {
        Self::create(None)
    }

    /// 创建一个带数据字节数上限的 tmpfs 实例；写入超出上限时返回 [`FsError::NoSpace`]。
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self::create(Some(max_bytes))
    }

    fn create(max_bytes: Option<usize>) -> Self {
        let quota = Arc::new(Quota::new(max_bytes));
        let root_mode = FileMode::builder()
            .set_file_type(FileType::DIRECTORY)
            .set_user(0o7)
            .set_group(0o7)
            .set_other(0o7)
            .set_sticky(true)
            .build();
        let root = TmpInode::new_directory(ROOT_INODE_ID, root_mode, Weak::new(), quota.clone());
        // 根目录的 `..` 指向自身。
        if let NodeKind::Directory { parent, .. } = &mut root.inner.write().kind {
            *parent = Arc::downgrade(&root);
        }
        Self {
            root,
            next_inode_id: AtomicU64::new(ROOT_INODE_ID + 1),
            quota,
            tree_lock: RwLock::new(()),
        }
    }

    /// 当前所有普通文件占用的数据字节数（包含已 unlink 但仍被打开的文件）。
    pub fn used_bytes(&self) -> usize {
        self.quota.used_bytes()
    }

    /// 配置的数据容量上限（`None` 表示不限制）。
    pub fn max_bytes(&self) -> Option<usize> {
        self.quota.max_bytes()
    }

    fn alloc_inode_id(&self) -> u64 {
        self.next_inode_id.fetch_add(1, Ordering::Relaxed)
    }

    /// 在已持有 `tree_lock`（读或写）时解析路径，返回目标 inode。
    ///
    /// `follow_final` 控制最后一个分量是符号链接时是否继续解引用。
    fn resolve_node(&self, path: &Path, follow_final: bool) -> FsResult<Arc<TmpInode>> {
        if !path.is_absolute() {
            return Err(FsError::InvalidArgument);
        }
        let mut queue: VecDeque<String> = path
            .as_str()
            .split(PATH_SEPARATOR)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();

        let mut cur = self.root.clone();
        let mut hops = 0usize;

        while let Some(part) = queue.pop_front() {
            match part.as_str() {
                "." => {
                    if cur.file_type() != FileType::DIRECTORY {
                        return Err(FsError::NotDirectory);
                    }
                }
                ".." => {
                    cur = cur.parent_or_self()?;
                }
                name => {
                    let next = cur.lookup(name)?.ok_or(FsError::NotFound)?;
                    let is_last = queue.is_empty();
                    if next.file_type() == FileType::SYMLINK && (!is_last || follow_final) {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(FsError::TooManyLinks);
                        }
                        let target = {
                            let inner = next.inner.read();
                            match &inner.kind {
                                NodeKind::Symlink(t) => t.clone(),
                                _ => unreachable!(),
                            }
                        };
                        if target.starts_with(PATH_SEPARATOR) {
                            cur = self.root.clone();
                        }
                        for seg in target.split('/').filter(|s| !s.is_empty()).rev() {
                            queue.push_front(String::from(seg));
                        }
                        continue;
                    }
                    cur = next;
                }
            }
        }
        Ok(cur)
    }

    /// 在已持有 `tree_lock` 时解析父目录与最终文件名。
    ///
    /// 仅支持非空、非 `.`、非 `..` 的最终分量；路径为 `/` 时返回 `Ok(None)`。
    fn resolve_parent(&self, path: &Path) -> FsResult<Option<(Arc<TmpInode>, String)>> {
        if !path.is_absolute() {
            return Err(FsError::InvalidArgument);
        }
        let parts: Vec<&str> = path
            .as_str()
            .split(PATH_SEPARATOR)
            .filter(|s| !s.is_empty())
            .collect();
        let Some((&last, parent_parts)) = parts.split_last() else {
            return Ok(None);
        };
        if last == "." || last == ".." {
            return Err(FsError::InvalidArgument);
        }

        let mut parent_path = String::new();
        for part in parent_parts {
            parent_path.push('/');
            parent_path.push_str(part);
        }
        if parent_path.is_empty() {
            parent_path.push('/');
        }
        let parent = self.resolve_node(&Path::new(parent_path), true)?;
        if parent.file_type() != FileType::DIRECTORY {
            return Err(FsError::NotDirectory);
        }
        Ok(Some((parent, String::from(last))))
    }

    /// 判断 `dir` 是否与 `ancestor` 相同或位于其子树内（用于阻止目录移入自身）。
    fn is_same_or_descendant(&self, dir: &Arc<TmpInode>, ancestor: &Arc<TmpInode>) -> bool {
        let mut cur = dir.clone();
        loop {
            if Arc::ptr_eq(&cur, ancestor) {
                return true;
            }
            if Arc::ptr_eq(&cur, &self.root) {
                return false;
            }
            match cur.parent_or_self() {
                Ok(parent) if !Arc::ptr_eq(&parent, &cur) => cur = parent,
                _ => return false,
            }
        }
    }

    fn open_inode(inode: Arc<TmpInode>, name: &str, flags: OpenFlags) -> FsResult<File> {
        let stat = inode.stat();
        match stat.mode.file_type() {
            FileType::DIRECTORY => {
                if flags.can_write() || flags.truncate() {
                    return Err(FsError::IsDirectory);
                }
                let ops: Arc<dyn FileOps> = Arc::new(TmpDirOps::snapshot(inode)?);
                Ok(File::from_ops(name, stat.inode_id, stat.mode, ops, flags))
            }
            FileType::REGULAR => {
                if flags.directory() {
                    return Err(FsError::NotDirectory);
                }
                if flags.truncate() {
                    if !flags.can_write() {
                        return Err(FsError::PermissionDenied);
                    }
                    inode.truncate()?;
                }
                let ops: Arc<dyn FileOps> = Arc::new(TmpFileOps::new(inode, flags));
                Ok(File::from_ops(name, stat.inode_id, stat.mode, ops, flags))
            }
            _ => Err(FsError::Unsupported),
        }
    }
}

impl Default for TmpFs {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystem for TmpFs {
    fn open(&self, path: &Path, flags: OpenFlags, mode: FileMode) -> FsResult<File> {
        let name = path.file_name().unwrap_or("/");

        if !flags.create() {
            let _guard = self.tree_lock.read();
            let inode = self.resolve_node(path, true)?;
            return Self::open_inode(inode, name, flags);
        }

        let _guard = self.tree_lock.write();
        let Some((parent, file_name)) = self.resolve_parent(path)? else {
            // 路径为根目录 `/`
            if flags.exclusive() {
                return Err(FsError::AlreadyExists);
            }
            return Self::open_inode(self.root.clone(), "/", flags);
        };

        if let Some(existing) = parent.lookup(&file_name)? {
            if flags.exclusive() {
                return Err(FsError::AlreadyExists);
            }
            // 若是符号链接，按完整路径重新解引用。
            let target = if existing.file_type() == FileType::SYMLINK {
                self.resolve_node(path, true)?
            } else {
                existing
            };
            return Self::open_inode(target, &file_name, flags);
        }

        if flags.directory() {
            return Err(FsError::NotDirectory);
        }

        let inode = TmpInode::new_regular(self.alloc_inode_id(), mode, self.quota.clone());
        {
            let mut parent_inner = parent.inner.write();
            let NodeKind::Directory { entries, .. } = &mut parent_inner.kind else {
                return Err(FsError::NotDirectory);
            };
            entries.insert(file_name.clone(), inode.clone());
        }
        Self::open_inode(inode, &file_name, flags)
    }

    fn stat(&self, path: &Path) -> FsResult<Stat> {
        let _guard = self.tree_lock.read();
        let inode = self.resolve_node(path, true)?;
        Ok(inode.stat())
    }

    fn create_dir(&self, path: &Path, mode: FileMode) -> FsResult<()> {
        let _guard = self.tree_lock.write();
        let Some((parent, name)) = self.resolve_parent(path)? else {
            return Err(FsError::AlreadyExists);
        };

        let mut parent_inner = parent.inner.write();
        let NodeKind::Directory { entries, .. } = &mut parent_inner.kind else {
            return Err(FsError::NotDirectory);
        };
        if entries.contains_key(&name) {
            return Err(FsError::AlreadyExists);
        }
        let dir = TmpInode::new_directory(
            self.alloc_inode_id(),
            mode,
            Arc::downgrade(&parent),
            self.quota.clone(),
        );
        entries.insert(name, dir);
        parent_inner.link_count += 1;
        Ok(())
    }

    fn unlink(&self, path: &Path) -> FsResult<()> {
        let _guard = self.tree_lock.write();
        let Some((parent, name)) = self.resolve_parent(path)? else {
            return Err(FsError::IsDirectory);
        };

        let mut parent_inner = parent.inner.write();
        let NodeKind::Directory { entries, .. } = &mut parent_inner.kind else {
            return Err(FsError::NotDirectory);
        };
        let target = entries.get(&name).ok_or(FsError::NotFound)?;
        if target.file_type() == FileType::DIRECTORY {
            return Err(FsError::IsDirectory);
        }
        let removed = entries.remove(&name).ok_or(FsError::NotFound)?;
        let mut target_inner = removed.inner.write();
        target_inner.link_count = target_inner.link_count.saturating_sub(1);
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> FsResult<()> {
        let _guard = self.tree_lock.write();
        let Some((parent, name)) = self.resolve_parent(path)? else {
            return Err(FsError::Busy);
        };

        let mut parent_inner = parent.inner.write();
        let NodeKind::Directory { entries, .. } = &mut parent_inner.kind else {
            return Err(FsError::NotDirectory);
        };
        let target = entries.get(&name).ok_or(FsError::NotFound)?;
        {
            let target_inner = target.inner.read();
            let NodeKind::Directory {
                entries: child_entries,
                ..
            } = &target_inner.kind
            else {
                return Err(FsError::NotDirectory);
            };
            if !child_entries.is_empty() {
                return Err(FsError::NotEmpty);
            }
        }
        let removed = entries.remove(&name).ok_or(FsError::NotFound)?;
        parent_inner.link_count = parent_inner.link_count.saturating_sub(1);
        removed.inner.write().link_count = 0;
        Ok(())
    }

    fn rename(&self, old: &Path, new: &Path) -> FsResult<()> {
        let _guard = self.tree_lock.write();
        let Some((old_parent, old_name)) = self.resolve_parent(old)? else {
            return Err(FsError::Busy);
        };
        let Some((new_parent, new_name)) = self.resolve_parent(new)? else {
            return Err(FsError::Busy);
        };

        let src = old_parent.lookup(&old_name)?.ok_or(FsError::NotFound)?;
        let same_parent = Arc::ptr_eq(&old_parent, &new_parent);
        if same_parent && old_name == new_name {
            return Ok(());
        }

        let src_is_dir = src.file_type() == FileType::DIRECTORY;
        if src_is_dir && self.is_same_or_descendant(&new_parent, &src) {
            return Err(FsError::InvalidArgument);
        }

        // 若目标已存在，校验覆盖兼容性。
        if let Some(dst) = new_parent.lookup(&new_name)? {
            if Arc::ptr_eq(&src, &dst) {
                return Ok(());
            }
            let dst_is_dir = dst.file_type() == FileType::DIRECTORY;
            if src_is_dir && !dst_is_dir {
                return Err(FsError::NotDirectory);
            }
            if !src_is_dir && dst_is_dir {
                return Err(FsError::IsDirectory);
            }
            if dst_is_dir {
                let dst_inner = dst.inner.read();
                if let NodeKind::Directory { entries, .. } = &dst_inner.kind
                    && !entries.is_empty()
                {
                    return Err(FsError::NotEmpty);
                }
            }
        }

        // 先从旧父目录移除。
        {
            let mut old_inner = old_parent.inner.write();
            let NodeKind::Directory { entries, .. } = &mut old_inner.kind else {
                return Err(FsError::NotDirectory);
            };
            entries.remove(&old_name);
            if src_is_dir && !same_parent {
                old_inner.link_count = old_inner.link_count.saturating_sub(1);
            }
        }

        // 再插入新父目录，并更新被覆盖目标与目录父指针。
        let replaced = {
            let mut new_inner = new_parent.inner.write();
            let NodeKind::Directory { entries, .. } = &mut new_inner.kind else {
                return Err(FsError::NotDirectory);
            };
            let prev = entries.insert(new_name, src.clone());
            if src_is_dir && !same_parent {
                if prev.is_none() {
                    new_inner.link_count += 1;
                }
            } else if prev
                .as_ref()
                .is_some_and(|p| p.file_type() == FileType::DIRECTORY)
            {
                new_inner.link_count = new_inner.link_count.saturating_sub(1);
            }
            prev
        };

        if let Some(prev) = replaced {
            let mut prev_inner = prev.inner.write();
            if prev_inner.mode.file_type() == FileType::DIRECTORY {
                prev_inner.link_count = 0;
            } else {
                prev_inner.link_count = prev_inner.link_count.saturating_sub(1);
            }
        }

        if src_is_dir && !same_parent {
            let mut src_inner = src.inner.write();
            if let NodeKind::Directory { parent, .. } = &mut src_inner.kind {
                *parent = Arc::downgrade(&new_parent);
            }
        }

        Ok(())
    }

    fn link(&self, old: &Path, new: &Path) -> FsResult<()> {
        let _guard = self.tree_lock.write();
        let target = self.resolve_node(old, false)?;
        if target.file_type() == FileType::DIRECTORY {
            return Err(FsError::PermissionDenied);
        }
        let Some((parent, name)) = self.resolve_parent(new)? else {
            return Err(FsError::AlreadyExists);
        };

        let mut parent_inner = parent.inner.write();
        let NodeKind::Directory { entries, .. } = &mut parent_inner.kind else {
            return Err(FsError::NotDirectory);
        };
        if entries.contains_key(&name) {
            return Err(FsError::AlreadyExists);
        }
        entries.insert(name, target.clone());
        target.inner.write().link_count += 1;
        Ok(())
    }

    fn symlink(&self, target: &str, link_path: &Path) -> FsResult<()> {
        let _guard = self.tree_lock.write();
        let Some((parent, name)) = self.resolve_parent(link_path)? else {
            return Err(FsError::AlreadyExists);
        };

        let mut parent_inner = parent.inner.write();
        let NodeKind::Directory { entries, .. } = &mut parent_inner.kind else {
            return Err(FsError::NotDirectory);
        };
        if entries.contains_key(&name) {
            return Err(FsError::AlreadyExists);
        }
        let link = TmpInode::new_symlink(
            self.alloc_inode_id(),
            String::from(target),
            self.quota.clone(),
        );
        entries.insert(name, link);
        Ok(())
    }

    fn read_link(&self, path: &Path) -> FsResult<PathBuf> {
        let _guard = self.tree_lock.read();
        let inode = self.resolve_node(path, false)?;
        let inner = inode.inner.read();
        match &inner.kind {
            NodeKind::Symlink(target) => Ok(PathBuf::from(target.as_str())),
            _ => Err(FsError::InvalidArgument),
        }
    }

    fn sync(&self) -> FsResult<()> {
        Ok(())
    }

    fn fs_type(&self) -> &str {
        "tmpfs"
    }
}
