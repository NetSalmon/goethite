pub use goethite_abi::{IPC_PRIVATE, IpcFlags, IpcPermissions};

use crate::proc::credential::Credential;

pub mod message;
pub mod pipe;
pub mod semaphore;
pub mod shared_memory;

/// 内核态对 [`IpcPermissions`] 的凭据与权限校验扩展。
pub trait IpcPermissionsExt {
    /// 以调用者当前有效凭据与权限模式构造 [`IpcPermissions`]（仅保留低 9 位）。
    fn from_credential(key: usize, cred: &Credential, mode: u16) -> Self;

    /// 校验调用者是否拥有对本 IPC 对象执行管理操作（`IPC_SET` / `IPC_RMID`）的权限。
    ///
    /// 特权进程（`euid == 0`）、对象属主或创建者均拥有管理权。
    fn can_admin(&self, cred: &Credential) -> bool;

    /// 按 Linux `ipcperms` 规则校验调用者是否满足 `requested_mode` 中的读写权限要求。
    ///
    /// - 特权进程（`euid == 0`）直接放行；
    /// - 否则按属主（`uid` / `cuid`）→ 属组（`gid` / `cgid`）→ 其他用户的顺序选取对应 3 位权限；
    /// - System V IPC 忽略执行位（仅校验读 `0o4` 与写 `0o2`）。
    fn check_mode(&self, cred: &Credential, requested_mode: u16) -> bool;

    /// 校验调用者是否具有读权限（`0o4`）。
    fn can_read(&self, cred: &Credential) -> bool {
        self.check_mode(cred, 0o444)
    }

    /// 校验调用者是否具有写/修改权限（`0o2`）。
    fn can_write(&self, cred: &Credential) -> bool {
        self.check_mode(cred, 0o222)
    }
}

impl IpcPermissionsExt for IpcPermissions {
    fn from_credential(key: usize, cred: &Credential, mode: u16) -> Self {
        Self {
            key,
            uid: cred.effective_uid.0,
            gid: cred.effective_gid.0,
            creator_uid: cred.effective_uid.0,
            creator_gid: cred.effective_gid.0,
            mode: mode & 0o777,
        }
    }

    #[inline]
    fn can_admin(&self, cred: &Credential) -> bool {
        cred.is_root()
            || cred.effective_uid.0 == self.uid
            || cred.effective_uid.0 == self.creator_uid
    }

    fn check_mode(&self, cred: &Credential, requested_mode: u16) -> bool {
        if cred.is_root() {
            return true;
        }
        let requested = ((requested_mode >> 6) | (requested_mode >> 3) | requested_mode) & 0o6;
        if requested == 0 {
            return true;
        }
        let granted =
            if cred.effective_uid.0 == self.uid || cred.effective_uid.0 == self.creator_uid {
                self.mode >> 6
            } else if cred.effective_gid.0 == self.gid || cred.effective_gid.0 == self.creator_gid {
                self.mode >> 3
            } else {
                self.mode
            };
        (requested & !granted) == 0
    }
}
