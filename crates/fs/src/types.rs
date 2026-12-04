//! 文件系统通用类型：文件类型与 mode 位，与 POSIX 布局一致。
//!
//! 与具体文件系统无关，供内核各模块与具体文件系统（如 minix）共用。

#![allow(unused)]

pub use goethite_config::FILE_TYPE_MASK;
use goethite_macros::{bits, numeric};

// 文件 mode 位，布局与 Unix `st_mode` 一致：
//
// ```text
// 15..12      11      10     9    8 7 6   5 4 3   2 1 0
// 文件类型  setuid setgid sticky  属主    属组    其他
//                                rwx     rwx     rwx
// ```
bits! {
    pub type FileMode : u16 {
        // 文件类型位（bits 15..12），取值见下方 `FileType` 枚举。
        file_type: FileType : 12 => 15,

        // 特殊权限位。
        setuid: 11,
        setgid: 10,
        sticky: 9,

        // 属主（owner）rwx 权限位。
        user_execute: 6,
        user_write: 7,
        user_read: 8,
        user: 6 => 8,

        // 属组（group）rwx 权限位。
        group_execute: 3,
        group_write: 4,
        group_read: 5,
        group: 3 => 5,

        // 其他用户（other）rwx 权限位。
        other_execute: 0,
        other_write: 1,
        other_read: 2,
        other: 0 => 2,
    }
}

/// 文件类型（mode 高 4 位，bits 15..12 的取值），与 POSIX `S_IF*` 一致。
numeric! {
    pub enum FileType : u16 {
        FIFO = 0o1,      // 命名管道  S_IFIFO
        CHAR = 0o2,      // 字符设备  S_IFCHR
        DIRECTORY = 0o4, // 目录      S_IFDIR
        BLOCK = 0o6,     // 块设备    S_IFBLK
        REGULAR = 0o10,  // 普通文件  S_IFREG
        SYMLINK = 0o12,  // 符号链接  S_IFLNK
        SOCKET = 0o14,   // 套接字    S_IFSOCK
    }
}

/// POSIX 自主访问控制（DAC）权限请求。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccessRequest {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}

impl AccessRequest {
    pub const EXECUTE: Self = Self {
        read: false,
        write: false,
        execute: true,
    };
    pub const READ: Self = Self {
        read: true,
        write: false,
        execute: false,
    };
    pub const READ_WRITE: Self = Self {
        read: true,
        write: true,
        execute: false,
    };
    pub const WRITE: Self = Self {
        read: false,
        write: true,
        execute: false,
    };
    pub const WRITE_EXECUTE: Self = Self {
        read: false,
        write: true,
        execute: true,
    };
}

impl FileMode {
    /// 按 POSIX DAC 规则校验 `(euid, egid)` 对属主为 `(file_uid, file_gid)` 的文件是否具备 `request` 权限。
    ///
    /// - `euid == 0`（超级用户 `root`）绕过 rwx DAC 检查；
    /// - 否则按「属主 → 属组 → 其他」严格匹配（命中较高优先级类别后不回退到低优先级类别）。
    pub fn check_access(
        self,
        file_uid: u32,
        file_gid: u32,
        euid: u32,
        egid: u32,
        request: AccessRequest,
    ) -> bool {
        if euid == 0 {
            return true;
        }
        let (r, w, x) = if euid == file_uid {
            (self.user_read(), self.user_write(), self.user_execute())
        } else if egid == file_gid {
            (self.group_read(), self.group_write(), self.group_execute())
        } else {
            (self.other_read(), self.other_write(), self.other_execute())
        };
        (!request.read || r) && (!request.write || w) && (!request.execute || x)
    }
}
