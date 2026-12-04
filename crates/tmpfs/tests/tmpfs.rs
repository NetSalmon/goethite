use std::sync::Arc;

use goethite_fs::{
    FileSystem, FsError, MountFlags, MountInfo, OpenFlags, Path, PathBuf, Vfs, Whence,
    types::{FileMode, FileType},
    vfs::AccessMode,
};
use goethite_tmpfs::TmpFs;

fn mode_file() -> FileMode {
    FileMode::from(0o100644u16)
}

fn mode_dir() -> FileMode {
    FileMode::from(0o040755u16)
}

fn create_rw() -> OpenFlags {
    OpenFlags::builder()
        .set_access_mode(AccessMode::READ_WRITE)
        .set_create(true)
        .build()
}

fn read_all(file: &goethite_fs::vfs::File) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        let n = file.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    out
}

fn read_dir_names(fs: &dyn FileSystem, path: &str) -> Vec<String> {
    let dir = fs
        .open(&Path::new(path), OpenFlags::read_only(), FileMode::from(0))
        .unwrap();
    let mut names = Vec::new();
    while let Some(entry) = dir.read_dir().unwrap() {
        names.push(entry.name);
    }
    names
}

// ===== tmpfs 基础操作 =====

#[test]
fn tmpfs_create_write_read_seek_truncate_append() {
    let fs = TmpFs::new();

    // 不存在且未指定 O_CREAT -> NotFound
    assert_eq!(
        fs.open(
            &Path::new("/hello"),
            OpenFlags::read_only(),
            FileMode::from(0)
        )
        .unwrap_err(),
        FsError::NotFound
    );

    // O_CREAT | O_EXCL 创建文件
    let excl = OpenFlags::builder()
        .set_access_mode(AccessMode::READ_WRITE)
        .set_create(true)
        .set_exclusive(true)
        .build();
    let f = fs.open(&Path::new("/hello"), excl, mode_file()).unwrap();
    assert_eq!(
        fs.open(&Path::new("/hello"), excl, mode_file())
            .unwrap_err(),
        FsError::AlreadyExists
    );

    assert_eq!(f.write(b"hello").unwrap(), 5);
    assert_eq!(f.stat().unwrap().size, 5);
    assert_eq!(f.seek(0, Whence::START).unwrap(), 0);
    assert_eq!(read_all(&f), b"hello");

    // 稀疏写（偏移超过文件尾自动零填充）
    assert_eq!(f.write_at(b"!", 8).unwrap(), 1);
    assert_eq!(f.stat().unwrap().size, 9);
    assert_eq!(f.seek(0, Whence::START).unwrap(), 0);
    assert_eq!(read_all(&f), b"hello\0\0\0!");

    // O_APPEND 总是写到文件末尾
    let append_flags = OpenFlags::builder()
        .set_access_mode(AccessMode::WRITE_ONLY)
        .set_append(true)
        .build();
    let fa = fs
        .open(&Path::new("/hello"), append_flags, FileMode::from(0))
        .unwrap();
    assert_eq!(fa.read(&mut [0u8; 4]), Err(FsError::PermissionDenied));
    assert_eq!(fa.write(b"end").unwrap(), 3);
    assert_eq!(fa.offset(), 12);

    // O_TRUNC 截断
    let trunc_flags = OpenFlags::builder()
        .set_access_mode(AccessMode::WRITE_ONLY)
        .set_truncate(true)
        .build();
    let ft = fs
        .open(&Path::new("/hello"), trunc_flags, FileMode::from(0))
        .unwrap();
    assert_eq!(ft.stat().unwrap().size, 0);
    assert_eq!(fs.used_bytes(), 0);

    // 只读打开不能写，且 O_DIRECTORY 打开普通文件报错
    let ro = fs
        .open(
            &Path::new("/hello"),
            OpenFlags::read_only(),
            FileMode::from(0),
        )
        .unwrap();
    assert_eq!(ro.write(b"x"), Err(FsError::PermissionDenied));
    let dir_flags = OpenFlags::builder()
        .set_access_mode(AccessMode::READ_ONLY)
        .set_directory(true)
        .build();
    assert_eq!(
        fs.open(&Path::new("/hello"), dir_flags, FileMode::from(0))
            .unwrap_err(),
        FsError::NotDirectory
    );
}

#[test]
fn tmpfs_dirs_links_unlink_and_open_unlinked_file() {
    let fs = TmpFs::new();

    fs.create_dir(&Path::new("/dir"), mode_dir()).unwrap();
    assert_eq!(
        fs.create_dir(&Path::new("/dir"), mode_dir()),
        Err(FsError::AlreadyExists)
    );
    assert_eq!(fs.stat(&Path::new("/")).unwrap().link_count, 3);

    let f = fs
        .open(&Path::new("/dir/a.txt"), create_rw(), mode_file())
        .unwrap();
    f.write(b"payload").unwrap();

    // 硬链接共享底层数据与 inode
    fs.link(&Path::new("/dir/a.txt"), &Path::new("/b.txt"))
        .unwrap();
    assert_eq!(fs.stat(&Path::new("/dir/a.txt")).unwrap().link_count, 2);
    assert_eq!(
        fs.stat(&Path::new("/dir/a.txt")).unwrap().inode_id,
        fs.stat(&Path::new("/b.txt")).unwrap().inode_id
    );
    assert_eq!(
        fs.link(&Path::new("/dir"), &Path::new("/dir_link")),
        Err(FsError::PermissionDenied)
    );

    // 目录遍历含 `.` 与 `..`
    assert_eq!(read_dir_names(&fs, "/dir"), vec![".", "..", "a.txt"]);

    // 非空目录不能 rmdir；目录不能 unlink
    assert_eq!(fs.remove_dir(&Path::new("/dir")), Err(FsError::NotEmpty));
    assert_eq!(fs.unlink(&Path::new("/dir")), Err(FsError::IsDirectory));

    // 删除两个硬链接后，已打开的句柄仍可读，且数据直到句柄释放才回收
    fs.unlink(&Path::new("/dir/a.txt")).unwrap();
    assert_eq!(fs.stat(&Path::new("/b.txt")).unwrap().link_count, 1);
    fs.unlink(&Path::new("/b.txt")).unwrap();
    assert_eq!(
        fs.stat(&Path::new("/b.txt")).unwrap_err(),
        FsError::NotFound
    );

    assert_eq!(f.seek(0, Whence::START).unwrap(), 0);
    assert_eq!(read_all(&f), b"payload");
    assert_eq!(fs.used_bytes(), 7);
    drop(f);
    assert_eq!(fs.used_bytes(), 0);

    // 现在目录为空，可以 rmdir
    fs.remove_dir(&Path::new("/dir")).unwrap();
    assert_eq!(fs.stat(&Path::new("/")).unwrap().link_count, 2);
}

#[test]
fn tmpfs_symlinks_and_loop_detection() {
    let fs = TmpFs::new();
    fs.create_dir(&Path::new("/d"), mode_dir()).unwrap();
    let f = fs
        .open(&Path::new("/d/target"), create_rw(), mode_file())
        .unwrap();
    f.write(b"symlink-ok").unwrap();
    drop(f);

    // 相对符号链接与绝对符号链接
    fs.symlink("d/target", &Path::new("/rel_link")).unwrap();
    fs.symlink("/d/target", &Path::new("/abs_link")).unwrap();
    assert_eq!(
        fs.read_link(&Path::new("/rel_link")).unwrap(),
        PathBuf::from("d/target")
    );
    assert_eq!(
        fs.read_link(&Path::new("/d/target")),
        Err(FsError::InvalidArgument)
    );

    let f1 = fs
        .open(
            &Path::new("/rel_link"),
            OpenFlags::read_only(),
            FileMode::from(0),
        )
        .unwrap();
    assert_eq!(read_all(&f1), b"symlink-ok");
    let f2 = fs
        .open(
            &Path::new("/abs_link"),
            OpenFlags::read_only(),
            FileMode::from(0),
        )
        .unwrap();
    assert_eq!(read_all(&f2), b"symlink-ok");

    // 符号链接环检测 -> ELOOP
    fs.symlink("/loop_b", &Path::new("/loop_a")).unwrap();
    fs.symlink("/loop_a", &Path::new("/loop_b")).unwrap();
    assert_eq!(
        fs.stat(&Path::new("/loop_a")).unwrap_err(),
        FsError::TooManyLinks
    );
    // 删除符号链接本身而非目标
    fs.unlink(&Path::new("/rel_link")).unwrap();
    assert_eq!(fs.stat(&Path::new("/d/target")).unwrap().size, 10);
}

#[test]
fn tmpfs_rename_semantics() {
    let fs = TmpFs::new();
    fs.create_dir(&Path::new("/a"), mode_dir()).unwrap();
    fs.create_dir(&Path::new("/b"), mode_dir()).unwrap();

    let f = fs
        .open(&Path::new("/a/file"), create_rw(), mode_file())
        .unwrap();
    f.write(b"v1").unwrap();
    drop(f);

    // 跨目录重命名文件，并覆盖目标文件
    let f2 = fs
        .open(&Path::new("/b/dst"), create_rw(), mode_file())
        .unwrap();
    f2.write(b"old-content").unwrap();
    drop(f2);
    assert_eq!(fs.used_bytes(), 13);

    fs.rename(&Path::new("/a/file"), &Path::new("/b/dst"))
        .unwrap();
    assert_eq!(fs.used_bytes(), 2);
    assert_eq!(
        fs.stat(&Path::new("/a/file")).unwrap_err(),
        FsError::NotFound
    );

    // 目录不能覆盖非空目录，也不能移入自身子树
    fs.create_dir(&Path::new("/a/sub"), mode_dir()).unwrap();
    assert_eq!(
        fs.rename(&Path::new("/a"), &Path::new("/b")),
        Err(FsError::NotEmpty)
    );
    assert_eq!(
        fs.rename(&Path::new("/a"), &Path::new("/a/sub/self")),
        Err(FsError::InvalidArgument)
    );

    // 移动目录会更新父目录引用计数与 `..`
    fs.rename(&Path::new("/a/sub"), &Path::new("/b/sub"))
        .unwrap();
    assert_eq!(fs.stat(&Path::new("/a")).unwrap().link_count, 2);
    assert_eq!(fs.stat(&Path::new("/b")).unwrap().link_count, 3);
    assert_eq!(
        fs.stat(&Path::new("/b/sub/..")).unwrap().inode_id,
        fs.stat(&Path::new("/b")).unwrap().inode_id
    );
}

#[test]
fn tmpfs_quota_limit() {
    let fs = TmpFs::with_max_bytes(16);
    assert_eq!(fs.max_bytes(), Some(16));

    let f = fs.open(&Path::new("/a"), create_rw(), mode_file()).unwrap();
    assert_eq!(f.write(&[1u8; 10]).unwrap(), 10);
    assert_eq!(fs.used_bytes(), 10);
    assert_eq!(f.write(&[2u8; 10]), Err(FsError::NoSpace));
    assert_eq!(fs.used_bytes(), 10);

    // 覆盖已有区间不额外消耗配额
    assert_eq!(f.write_at(&[3u8; 10], 0).unwrap(), 10);
    assert_eq!(fs.used_bytes(), 10);
    assert_eq!(f.write_at(&[4u8; 6], 10).unwrap(), 6);
    assert_eq!(fs.used_bytes(), 16);
}

// ===== VFS 挂载集成测试 =====

#[test]
fn vfs_mount_hierarchy_virtual_mountpoints_and_normalization() {
    let vfs = Vfs::new();
    vfs.register_fs_type("tmpfs", |_| Ok(Arc::new(TmpFs::new())))
        .unwrap();

    // 挂载根 tmpfs
    vfs.mount_type("root", &Path::new("/"), "tmpfs", MountFlags::new())
        .unwrap();

    // 创建普通文件 `/reg`，在其上挂载必须返回 NotDir
    let reg = vfs
        .open(&Path::new("/reg"), create_rw(), mode_file())
        .unwrap();
    drop(reg);
    assert_eq!(
        vfs.mount_type("x", &Path::new("/reg"), "tmpfs", MountFlags::new()),
        Err(FsError::NotDirectory)
    );
    // 父目录不存在时挂载必须返回 NotFound
    assert_eq!(
        vfs.mount_type("x", &Path::new("/no_such/mnt"), "tmpfs", MountFlags::new()),
        Err(FsError::NotFound)
    );

    // 虚拟挂载点：`/tmp` 在根中并不存在，但父目录 `/` 存在
    vfs.mount_type("tmpfs", &Path::new("/tmp"), "tmpfs", MountFlags::new())
        .unwrap();
    // 真实挂载点：`/real` 预先创建
    vfs.create_dir(&Path::new("/real"), mode_dir()).unwrap();
    vfs.mount_type("tmpfs", &Path::new("/real"), "tmpfs", MountFlags::new())
        .unwrap();

    // 根目录 read_dir 应包含真实挂载点（不重复）与虚拟挂载点
    let root_entries = read_dir_names(&vfs, "/");
    assert!(root_entries.contains(&String::from("real")));
    assert!(root_entries.contains(&String::from("tmp")));
    assert_eq!(
        root_entries.iter().filter(|n| n.as_str() == "real").count(),
        1
    );

    // 分量前缀匹配：`/tmpx` 落在 `/` 而非 `/tmp`
    let f_root = vfs
        .open(&Path::new("/tmpx"), create_rw(), mode_file())
        .unwrap();
    assert_eq!(f_root.mount().unwrap().path(), "/");
    drop(f_root);

    // `..` 跨越挂载边界：`/tmp/../tmpx` 应解析到 `/` 上的 `/tmpx`
    let (m, rel) = vfs.lookup_mount(&Path::new("/tmp/../tmpx")).unwrap();
    assert_eq!(m.path(), "/");
    assert_eq!(rel.as_str(), "/tmpx");
    assert_eq!(
        vfs.stat(&Path::new("/tmp/../tmpx"))
            .unwrap()
            .mode
            .file_type(),
        FileType::REGULAR
    );

    // 嵌套子挂载 `/tmp/sub`
    vfs.create_dir(&Path::new("/tmp/sub"), mode_dir()).unwrap();
    vfs.mount_type("sub", &Path::new("/tmp/sub"), "tmpfs", MountFlags::new())
        .unwrap();

    // 挂载点自身及其祖先不能删除或重命名
    assert_eq!(vfs.remove_dir(&Path::new("/tmp")), Err(FsError::Busy));
    assert_eq!(vfs.unlink(&Path::new("/tmp")), Err(FsError::Busy));
    assert_eq!(
        vfs.rename(&Path::new("/tmp"), &Path::new("/tmp2")),
        Err(FsError::Busy)
    );
    assert_eq!(
        vfs.rename(&Path::new("/real"), &Path::new("/real2")),
        Err(FsError::Busy)
    );

    // 跨挂载 rename / link 返回 CrossDevice
    let f_tmp = vfs
        .open(&Path::new("/tmp/f"), create_rw(), mode_file())
        .unwrap();
    f_tmp.write(b"in-tmp").unwrap();
    assert_eq!(
        vfs.rename(&Path::new("/tmp/f"), &Path::new("/f_root")),
        Err(FsError::CrossDevice)
    );
    assert_eq!(
        vfs.link(&Path::new("/tmp/f"), &Path::new("/f_root")),
        Err(FsError::CrossDevice)
    );

    // 存在子挂载或打开文件时不能卸载
    assert_eq!(vfs.unmount(&Path::new("/tmp")), Err(FsError::Busy));
    vfs.unmount(&Path::new("/tmp/sub")).unwrap();
    // 仍有 f_tmp 打开，仍然 Busy
    assert_eq!(vfs.unmount(&Path::new("/tmp")), Err(FsError::Busy));
    drop(f_tmp);
    vfs.unmount(&Path::new("/tmp")).unwrap();

    // 挂载表快照验证
    assert_eq!(
        vfs.mounts(),
        vec![
            MountInfo {
                source: String::from("root"),
                path: String::from("/"),
                fs_type: String::from("tmpfs"),
                read_only: false,
            },
            MountInfo {
                source: String::from("tmpfs"),
                path: String::from("/real"),
                fs_type: String::from("tmpfs"),
                read_only: false,
            },
        ]
    );
}

#[test]
fn vfs_readonly_mount_and_remount() {
    let vfs = Vfs::new();
    let root = Arc::new(TmpFs::new());
    vfs.mount(&Path::new("/"), root).unwrap();

    let f = vfs
        .open(&Path::new("/note"), create_rw(), mode_file())
        .unwrap();
    f.write(b"immutable").unwrap();
    drop(f);

    let ro = MountFlags::builder().set_read_only(true).build();
    vfs.remount(&Path::new("/"), ro).unwrap();

    // 只读状态下可读、不可写或修改元数据
    let f = vfs
        .open(
            &Path::new("/note"),
            OpenFlags::read_only(),
            FileMode::from(0),
        )
        .unwrap();
    assert_eq!(read_all(&f), b"immutable");
    drop(f);

    assert_eq!(
        vfs.open(&Path::new("/new"), create_rw(), mode_file())
            .unwrap_err(),
        FsError::ReadOnly
    );
    assert_eq!(
        vfs.create_dir(&Path::new("/d"), mode_dir()),
        Err(FsError::ReadOnly)
    );
    assert_eq!(vfs.unlink(&Path::new("/note")), Err(FsError::ReadOnly));
    assert_eq!(
        vfs.rename(&Path::new("/note"), &Path::new("/note2")),
        Err(FsError::ReadOnly)
    );
    assert_eq!(
        vfs.symlink("/note", &Path::new("/ln")),
        Err(FsError::ReadOnly)
    );

    // 重新挂载为可读写后恢复写入
    vfs.remount(&Path::new("/"), MountFlags::new()).unwrap();
    vfs.create_dir(&Path::new("/d"), mode_dir()).unwrap();
}
