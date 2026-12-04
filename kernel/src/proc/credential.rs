use goethite_id_alloc::Id;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credential {
    pub uid: Uid,
    pub gid: Gid,
    pub effective_uid: Uid,
    pub effective_gid: Gid,
    pub saved_uid: Uid,
    pub saved_gid: Gid,
}

impl Credential {
    /// 构造超级用户（`root`）凭据：`ruid = euid = suid = 0`，`rgid = egid = sgid = 0`。
    pub const fn root() -> Self {
        Self {
            uid: Uid::ROOT,
            gid: Gid::ROOT,
            effective_uid: Uid::ROOT,
            effective_gid: Gid::ROOT,
            saved_uid: Uid::ROOT,
            saved_gid: Gid::ROOT,
        }
    }

    /// 当前有效身份是否为超级用户（`euid == 0`）。
    #[inline]
    pub const fn is_root(&self) -> bool {
        self.effective_uid.0 == Uid::ROOT.0
    }

    /// POSIX / Linux `setuid(2)` 语义。
    pub fn set_uid(&mut self, uid: Uid) -> goethite_abi::SyscallResult<()> {
        if self.is_root() {
            self.uid = uid;
            self.effective_uid = uid;
            self.saved_uid = uid;
            Ok(())
        } else if uid == self.uid || uid == self.effective_uid || uid == self.saved_uid {
            self.effective_uid = uid;
            Ok(())
        } else {
            Err(goethite_abi::PosixErrno::EPERM)
        }
    }

    /// POSIX `seteuid(2)` 语义。
    pub fn set_effective_uid(&mut self, euid: Uid) -> goethite_abi::SyscallResult<()> {
        if self.is_root()
            || euid == self.uid
            || euid == self.effective_uid
            || euid == self.saved_uid
        {
            self.effective_uid = euid;
            Ok(())
        } else {
            Err(goethite_abi::PosixErrno::EPERM)
        }
    }

    /// POSIX / Linux `setgid(2)` 语义。
    pub fn set_gid(&mut self, gid: Gid) -> goethite_abi::SyscallResult<()> {
        if self.is_root() {
            self.gid = gid;
            self.effective_gid = gid;
            self.saved_gid = gid;
            Ok(())
        } else if gid == self.gid || gid == self.effective_gid || gid == self.saved_gid {
            self.effective_gid = gid;
            Ok(())
        } else {
            Err(goethite_abi::PosixErrno::EPERM)
        }
    }

    /// POSIX `setegid(2)` 语义。
    pub fn set_effective_gid(&mut self, egid: Gid) -> goethite_abi::SyscallResult<()> {
        if self.is_root()
            || egid == self.gid
            || egid == self.effective_gid
            || egid == self.saved_gid
        {
            self.effective_gid = egid;
            Ok(())
        } else {
            Err(goethite_abi::PosixErrno::EPERM)
        }
    }

    /// POSIX / Linux `setreuid(2)` 语义（`None` 表示保持不变）。
    pub fn set_re_uid(
        &mut self,
        ruid: Option<Uid>,
        euid: Option<Uid>,
    ) -> goethite_abi::SyscallResult<()> {
        if !self.is_root() {
            if let Some(r) = ruid
                && r != self.uid
                && r != self.effective_uid
            {
                return Err(goethite_abi::PosixErrno::EPERM);
            }
            if let Some(e) = euid
                && e != self.uid
                && e != self.effective_uid
                && e != self.saved_uid
            {
                return Err(goethite_abi::PosixErrno::EPERM);
            }
        }

        let old_ruid = self.uid;
        let new_ruid = ruid.unwrap_or(self.uid);
        let new_euid = euid.unwrap_or(self.effective_uid);

        if ruid.is_some() || (euid.is_some() && new_euid != old_ruid) {
            self.saved_uid = new_euid;
        }
        self.uid = new_ruid;
        self.effective_uid = new_euid;
        Ok(())
    }

    /// POSIX / Linux `setregid(2)` 语义（`None` 表示保持不变）。
    pub fn set_re_gid(
        &mut self,
        rgid: Option<Gid>,
        egid: Option<Gid>,
    ) -> goethite_abi::SyscallResult<()> {
        if !self.is_root() {
            if let Some(r) = rgid
                && r != self.gid
                && r != self.effective_gid
            {
                return Err(goethite_abi::PosixErrno::EPERM);
            }
            if let Some(e) = egid
                && e != self.gid
                && e != self.effective_gid
                && e != self.saved_gid
            {
                return Err(goethite_abi::PosixErrno::EPERM);
            }
        }

        let old_rgid = self.gid;
        let new_rgid = rgid.unwrap_or(self.gid);
        let new_egid = egid.unwrap_or(self.effective_gid);

        if rgid.is_some() || (egid.is_some() && new_egid != old_rgid) {
            self.saved_gid = new_egid;
        }
        self.gid = new_rgid;
        self.effective_gid = new_egid;
        Ok(())
    }

    /// Linux `setresuid(2)` 语义（`None` 表示保持不变）。
    pub fn set_res_uid(
        &mut self,
        ruid: Option<Uid>,
        euid: Option<Uid>,
        suid: Option<Uid>,
    ) -> goethite_abi::SyscallResult<()> {
        if !self.is_root() {
            let allowed =
                |id: Uid| id == self.uid || id == self.effective_uid || id == self.saved_uid;
            for candidate in [ruid, euid, suid].into_iter().flatten() {
                if !allowed(candidate) {
                    return Err(goethite_abi::PosixErrno::EPERM);
                }
            }
        }

        if let Some(r) = ruid {
            self.uid = r;
        }
        if let Some(e) = euid {
            self.effective_uid = e;
        }
        if let Some(s) = suid {
            self.saved_uid = s;
        }
        Ok(())
    }

    /// Linux `setresgid(2)` 语义（`None` 表示保持不变）。
    pub fn set_res_gid(
        &mut self,
        rgid: Option<Gid>,
        egid: Option<Gid>,
        sgid: Option<Gid>,
    ) -> goethite_abi::SyscallResult<()> {
        if !self.is_root() {
            let allowed =
                |id: Gid| id == self.gid || id == self.effective_gid || id == self.saved_gid;
            for candidate in [rgid, egid, sgid].into_iter().flatten() {
                if !allowed(candidate) {
                    return Err(goethite_abi::PosixErrno::EPERM);
                }
            }
        }

        if let Some(r) = rgid {
            self.gid = r;
        }
        if let Some(e) = egid {
            self.effective_gid = e;
        }
        if let Some(s) = sgid {
            self.saved_gid = s;
        }
        Ok(())
    }

    /// `execve` 成功后根据可执行文件的 `setuid`/`setgid` 位更新有效与保存凭据。
    pub fn apply_exec(&mut self, mode: goethite_fs::types::FileMode, file_uid: u32, file_gid: u32) {
        if mode.setuid() {
            self.effective_uid = Uid(file_uid);
        }
        if mode.setgid() {
            self.effective_gid = Gid(file_gid);
        }
        self.saved_uid = self.effective_uid;
        self.saved_gid = self.effective_gid;
    }

    /// 校验当前凭据是否有权管理/回收目标任务（`root` 或同属同一用户）。
    #[inline]
    pub fn can_access_task(&self, target: &Self) -> bool {
        self.is_root()
            || self.uid == target.uid
            || self.effective_uid == target.uid
            || self.uid == target.saved_uid
            || self.effective_uid == target.saved_uid
    }
}

/// 用户组 ID（GID），`Gid(0)` 为超级用户组 `root`。
#[derive(Id)]
pub struct Gid(pub u32);

impl Gid {
    /// 超级用户组（`root`）的 GID。
    pub const ROOT: Self = Self(0);
}

#[derive(Id)]
pub struct Uid(pub u32);

impl Uid {
    pub(crate) const ROOT: Uid = Uid(0);
}
