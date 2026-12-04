//! 用户 / 组凭据相关系统调用。

#[allow(unused_imports)]
use super::*;

pub(super) fn uid() -> SyscallResult<u32> {
    Ok(current_credential()?.uid.0)
}

pub(super) fn effective_uid() -> SyscallResult<u32> {
    Ok(current_credential()?.effective_uid.0)
}

pub(super) fn gid() -> SyscallResult<u32> {
    Ok(current_credential()?.gid.0)
}

pub(super) fn effective_gid() -> SyscallResult<u32> {
    Ok(current_credential()?.effective_gid.0)
}

pub(super) fn set_uid(uid: u32) -> SyscallResult<()> {
    update_credential(|cred| cred.set_uid(Uid(uid)))
}

pub(super) fn set_effective_uid(euid: u32) -> SyscallResult<()> {
    update_credential(|cred| cred.set_effective_uid(Uid(euid)))
}

pub(super) fn set_gid(gid: u32) -> SyscallResult<()> {
    update_credential(|cred| cred.set_gid(Gid(gid)))
}

pub(super) fn set_effective_gid(egid: u32) -> SyscallResult<()> {
    update_credential(|cred| cred.set_effective_gid(Gid(egid)))
}

pub(super) fn set_re_uid(ruid: u32, euid: u32) -> SyscallResult<()> {
    update_credential(|cred| cred.set_re_uid(parse_optional_uid(ruid), parse_optional_uid(euid)))
}

pub(super) fn set_re_gid(rgid: u32, egid: u32) -> SyscallResult<()> {
    update_credential(|cred| cred.set_re_gid(parse_optional_gid(rgid), parse_optional_gid(egid)))
}

pub(super) fn set_res_uid(ruid: u32, euid: u32, suid: u32) -> SyscallResult<()> {
    update_credential(|cred| {
        cred.set_res_uid(
            parse_optional_uid(ruid),
            parse_optional_uid(euid),
            parse_optional_uid(suid),
        )
    })
}

pub(super) fn set_res_gid(rgid: u32, egid: u32, sgid: u32) -> SyscallResult<()> {
    update_credential(|cred| {
        cred.set_res_gid(
            parse_optional_gid(rgid),
            parse_optional_gid(egid),
            parse_optional_gid(sgid),
        )
    })
}

pub(super) fn res_uid() -> SyscallResult<(u32, u32, u32)> {
    let cred = current_credential()?;
    Ok((cred.uid.0, cred.effective_uid.0, cred.saved_uid.0))
}

pub(super) fn res_gid() -> SyscallResult<(u32, u32, u32)> {
    let cred = current_credential()?;
    Ok((cred.gid.0, cred.effective_gid.0, cred.saved_gid.0))
}
