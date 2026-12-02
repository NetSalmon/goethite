#![allow(unused)]
//! MINIX V1 磁盘结构：超级块、磁盘 inode、目录项与魔数。
//!
//! 磁盘布局与 Linux `minix` 文件系统 v1 一致：超级块位于偏移 1024，
//! 文件名长度由魔数 `0x137F`（14 字节）/ `0x138F`（30 字节）决定。
//! 文件类型与 mode 位见 [`goethite_fs::types`]。

use core::fmt::{Debug, Display, Formatter, Write};

use goethite_fs::types::{FILE_TYPE_MASK, FileMode, FileType};
use goethite_macros::numeric;

#[repr(transparent)]
#[derive(Clone)]
pub struct MinixString<const N: usize>(pub [u8; N]);

impl<const N: usize> Debug for MinixString<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::result::Result<(), core::fmt::Error> {
        f.write_char('"')?;
        for i in self.0 {
            match i {
                0 => break,
                i if i.is_ascii() => f.write_char(i as char)?,
                _ => continue,
            }
        }
        f.write_char('"')
    }
}

impl<const N: usize> Display for MinixString<N> {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        for i in self.0 {
            match i {
                0 => break,
                i if i.is_ascii() => f.write_char(i as char)?,
                _ => continue,
            }
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Debug, Clone)]
pub struct DiskInode {
    pub mode: FileMode,     // 文件类型和 RWX 访问控制位
    pub uid: u16,           // 文件属主的用户 ID
    pub size: u32,          // 文件大小, 以 byte 计数
    pub modified_time: u32, // 自从 1970.1.1 以来的秒数
    pub gid: u8,            // 文件属主 所属的组
    pub link_count: u8,     // 该节点被多少个目录所链接

    /*
     * zones[0] - zones[6] 分别指向 7 个直接块
     * zones[7] 指向间接块
     * zones[8] 指向双重间接块
     */
    pub zones: [u16; 9],
}

#[repr(C)]
#[derive(Debug, Clone)]
pub struct RawDirEntry<const N: usize> {
    pub inode: u16,
    pub name: MinixString<N>,
}

pub type DirEntryV1Len14 = RawDirEntry<14>;
pub type DirEntryV1Len30 = RawDirEntry<30>;

#[repr(C)]
#[derive(Debug, Clone)]
pub struct DiskSuperBlock {
    pub inode_count: u16,         // number of inodes
    pub zone_count: u16,          // number of zones
    pub inode_bitmap_blocks: u16, // i 节点位图 占用块的数目
    pub zone_bitmap_blocks: u16,  // 数据块位图 占用的块的数目
    pub first_data_zone: u16,     // 第一个 数据块 的块号
    pub log_zone_size: u16,       // 一个虚拟块的大小 = 1024 << log_zone_size

    pub max_size: u32,       // 能存放的最大文件大小(以 byte 计数)
    pub magic: MinixFsMagic, // magic number
    pub state: u16,
}

impl DiskSuperBlock {
    #[inline]
    pub fn zone_size(&self) -> usize {
        1024 << self.log_zone_size
    }

    #[inline]
    pub fn inode_table_offset(&self) -> usize {
        (2 + self.inode_bitmap_blocks + self.zone_bitmap_blocks) as usize * self.zone_size()
    }
}

#[repr(C)]
#[derive(Debug, Clone)]
pub struct Inode {
    pub device_id: u16, // i 节点所在的磁盘
    pub inode_id: u16,  // i 节点号码
    pub ref_count: u16, // 内存引用计数
    pub flags: u16,
    pub access_time: u16,
    pub change_time: u16,
    pub mode: FileMode,
    pub uid: u16,
    pub size: u32,
    pub modified_time: u32,
    pub gid: u8,
    pub link_count: u8,
    pub zones: [u16; 9],
}

numeric! {
    pub enum MinixFsMagic : u16 {
        V1_14 = 0x137F,     // MINIX_SUPER_MAGIC, NAME_LEN 14
        V1_30 = 0x138F,     // MINIX_SUPER_MAGIC2, NAME_LEN 30
    }
}
