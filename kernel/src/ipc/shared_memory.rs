//! System V 共享内存（`shmget` / `shmat` / `shmdt` / `shmctl`）。
//!
//! # 设计说明
//!
//! - 全局状态统一收敛到 [`SharedMemoryTable`]，使用 [`DashMap`] 分片并发存储 `key_map`
//!   与 `segments`，并以独立自旋锁保护 `id_alloc`；创建路径严格遵守 `key_map -> id_alloc / segments`
//!   锁序，删除路径使用 `Entry` + `remove_if` 消除 TOCTOU 与 ABA 竞态。
//! - 每个共享内存段（[`SharedMemorySegment`]）按 4 KiB 物理页持有 `Vec<Arc<Region>>` 并清零初始化；
//!   `shmat` 将同一批 `Arc<Region>` 以 `MappingSharing::Shared` 映射进进程 [`MemorySet`]，
//!   跨进程读写零拷贝实时可见，且在 `fork` 后仍保持共享（不触发 COW）。
//! - 遵循 Linux 延迟回收语义：`shmctl(IPC_RMID)` 立即解除 `key_map` 映射并标记待销毁；
//!   若当前 `attach_count == 0` 则立即回收物理帧与 ID，否则等待最后一个进程 `shmdt` /
//!   `munmap` / `execve` / 退出时自动回收。

use alloc::{sync::Arc, vec::Vec};
use core::ptr;

use goethite_abi::{PosixErrno, SyscallResult};
pub use goethite_abi::{SharedMemoryAttachFlags, SharedMemoryStat};
use goethite_config::{PAGE_SIZE, align_up};
use goethite_dashmap::{DashMap, Entry};
use goethite_id_alloc::IdAlloc;
use goethite_macros::{Id, lazy};
use goethite_riscv64::registers::csr::Time;
use goethite_sync::SpinLock;

use crate::{
    ipc::{IPC_PRIVATE, IpcFlags, IpcPermissions, IpcPermissionsExt},
    mm::region::Region,
    proc::{
        CURRENT_TASK,
        credential::{Credential, Gid, Uid},
        schedule::SCHEDULER,
    },
};

/// 系统允许同时存在的最大共享内存段数量（对应 Linux `SHMMNI`）。
pub const MAX_SHARED_SEGMENTS: usize = 1024;

/// 单个共享内存段允许的最小字节数（对应 Linux `SHMMIN`）。
pub const MIN_SEGMENT_SIZE: usize = 1;

/// 单个共享内存段允许的最大字节数（对应 Linux `SHMMAX`，默认 32 MiB）。
pub const MAX_SEGMENT_SIZE: usize = 32 * 1024 * 1024;

/// 共享内存段标识符（对应 System V `shmid`）。
#[derive(Id)]
pub struct SharedMemoryId(pub usize);

impl SharedMemoryId {
    /// 返回底层整数 ID。
    #[inline]
    pub const fn into_usize(self) -> usize {
        self.0
    }
}

/// `shmctl(IPC_SET)` 可修改的属性集合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedMemoryAttrs {
    /// 新属主 UID。
    pub uid: Uid,
    /// 新属组 GID。
    pub gid: Gid,
    /// 新权限位（仅取低 9 位 `0o777`）。
    pub mode: u16,
}

impl From<&SharedMemoryStat> for SharedMemoryAttrs {
    #[inline]
    fn from(ds: &SharedMemoryStat) -> Self {
        Self {
            uid: Uid(ds.permissions.uid),
            gid: Gid(ds.permissions.gid),
            mode: ds.permissions.mode,
        }
    }
}

/// `shmctl` 控制命令。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedMemoryCommand {
    /// 读取段状态快照（对应 `IPC_STAT`）。
    Stat,
    /// 修改段属主与权限（对应 `IPC_SET`）。
    Set(SharedMemoryAttrs),
    /// 标记删除共享内存段；待所有附着分离后回收 ID 与物理帧（对应 `IPC_RMID`）。
    Remove,
}

/// 单个 System V 共享内存段实例。
pub struct SharedMemorySegment {
    /// 按 4 KiB 分配并已清零的物理帧列表，由所有附着进程共享。
    pages: Vec<Arc<Region>>,
    /// 元数据与统计信息（`shmid_ds`）。
    meta: SharedMemoryStat,
    /// 是否已收到 `IPC_RMID` 标记待销毁。
    marked_for_removal: bool,
}

impl SharedMemorySegment {
    /// 创建并清零一个字节大小为 `size` 的共享内存段。
    ///
    /// - `size` 不在 `[MIN_SEGMENT_SIZE, MAX_SEGMENT_SIZE]` 内时返回 `EINVAL`；
    /// - 物理页不足时返回 `ENOMEM`（已分配页通过 RAII 自动归还）。
    pub fn try_new(
        key: usize,
        size: usize,
        cred: &Credential,
        mode: u16,
        pid: usize,
        now: u64,
    ) -> SyscallResult<Self> {
        if !(MIN_SEGMENT_SIZE..=MAX_SEGMENT_SIZE).contains(&size) {
            return Err(PosixErrno::EINVAL);
        }

        let aligned_size = align_up(size, PAGE_SIZE);
        let page_count = aligned_size / PAGE_SIZE;
        let mut pages = Vec::with_capacity(page_count);

        for _ in 0..page_count {
            let region = Region::try_new(0).ok_or(PosixErrno::ENOMEM)?;
            // SAFETY: 刚从伙伴系统分配的独占 4 KiB 物理页，清零以避免泄漏旧内核/进程数据。
            unsafe {
                ptr::write_bytes(region.as_mut_ptr::<u8>(), 0, PAGE_SIZE);
            }
            pages.push(Arc::new(region));
        }

        Ok(Self {
            pages,
            meta: SharedMemoryStat {
                permissions: IpcPermissions::from_credential(key, cred, mode),
                segment_size: size,
                last_attach_time: 0,
                last_detach_time: 0,
                change_time: now,
                creator_pid: pid,
                last_op_pid: 0,
                attach_count: 0,
            },
            marked_for_removal: false,
        })
    }

    /// 返回当前段的元数据快照。
    #[inline]
    pub const fn stat(&self) -> SharedMemoryStat {
        self.meta
    }

    /// 返回用户请求的段字节大小（`shm_segsz`）。
    #[inline]
    pub const fn size(&self) -> usize {
        self.meta.segment_size
    }

    /// 返回页对齐后的实际映射字节大小。
    #[inline]
    pub fn mapped_size(&self) -> usize {
        self.pages.len() * PAGE_SIZE
    }

    /// 返回段包含的 4 KiB 物理页数。
    #[inline]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// 返回底层物理页句柄切片。
    #[inline]
    pub fn pages(&self) -> &[Arc<Region>] {
        &self.pages
    }

    /// 返回该段是否已被 `IPC_RMID` 标记待销毁。
    #[inline]
    pub const fn is_marked_for_removal(&self) -> bool {
        self.marked_for_removal
    }

    /// 从段内指定字节偏移读取数据到 `buf`，返回实际读取的字节数（到达段尾返回 `0`）。
    pub fn read_at(&self, offset: usize, buf: &mut [u8]) -> usize {
        if offset >= self.meta.segment_size || buf.is_empty() {
            return 0;
        }
        let max_len = (self.meta.segment_size - offset).min(buf.len());
        let mut done = 0;
        while done < max_len {
            let pos = offset + done;
            let page_idx = pos / PAGE_SIZE;
            let in_page = pos % PAGE_SIZE;
            let chunk = (PAGE_SIZE - in_page).min(max_len - done);
            // SAFETY: `pos < self.meta.segment_size <= self.pages.len() * PAGE_SIZE`，
            // 且 `[in_page, in_page + chunk)` 位于该 4 KiB 物理页内。
            unsafe {
                let src = self.pages[page_idx].as_ptr::<u8>().add(in_page);
                ptr::copy_nonoverlapping(src, buf.as_mut_ptr().add(done), chunk);
            }
            done += chunk;
        }
        done
    }

    /// 向段内指定字节偏移写入 `buf`，返回实际写入的字节数（超出段尾部分截断）。
    pub fn write_at(&mut self, offset: usize, buf: &[u8], now: u64) -> usize {
        if offset >= self.meta.segment_size || buf.is_empty() {
            return 0;
        }
        let max_len = (self.meta.segment_size - offset).min(buf.len());
        let mut done = 0;
        while done < max_len {
            let pos = offset + done;
            let page_idx = pos / PAGE_SIZE;
            let in_page = pos % PAGE_SIZE;
            let chunk = (PAGE_SIZE - in_page).min(max_len - done);
            // SAFETY: `pos < self.meta.segment_size <= self.pages.len() * PAGE_SIZE`，
            // 且 `[in_page, in_page + chunk)` 位于该 4 KiB 物理页内。
            unsafe {
                let dst = self.pages[page_idx].as_mut_ptr::<u8>().add(in_page);
                ptr::copy_nonoverlapping(buf.as_ptr().add(done), dst, chunk);
            }
            done += chunk;
        }
        self.meta.change_time = now;
        done
    }

    /// 将整段内容清零（供 `O_TRUNC` 使用）。
    pub fn zero_all(&mut self, now: u64) {
        for page in &self.pages {
            // SAFETY: `page` 为有效的 4 KiB 物理页。
            unsafe {
                ptr::write_bytes(page.as_mut_ptr::<u8>(), 0, PAGE_SIZE);
            }
        }
        self.meta.change_time = now;
    }
}

/// 全局共享内存段注册表，统一管理 ID 分配、键映射与段实例。
pub struct SharedMemoryTable {
    id_alloc: SpinLock<IdAlloc<SharedMemoryId>>,
    key_map: DashMap<usize, SharedMemoryId>,
    segments: DashMap<SharedMemoryId, SharedMemorySegment>,
}

impl SharedMemoryTable {
    /// 创建空共享内存注册表，ID 分配范围为 `[0, MAX_SHARED_SEGMENTS)`。
    pub fn new() -> Self {
        let id_alloc = IdAlloc::from_range(SharedMemoryId(0)..SharedMemoryId(MAX_SHARED_SEGMENTS))
            .expect("shared memory id range must be valid");
        Self {
            id_alloc: SpinLock::new(id_alloc),
            key_map: DashMap::new(),
            segments: DashMap::new(),
        }
    }

    /// 当前已存在（含待回收）的共享内存段总数。
    #[inline]
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    /// 当前是否没有任何共享内存段。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// 判断给定 [`SharedMemoryId`] 是否存在。
    #[inline]
    pub fn contains(&self, id: SharedMemoryId) -> bool {
        self.segments.contains_key(&id)
    }

    /// 获取或创建共享内存段（对应 `shmget(2)`）。
    ///
    /// - `key == IPC_PRIVATE`：总是创建新的私有共享内存段，不注册到 `key_map`；
    /// - `key` 已存在：
    ///   - 同时置位 `IPC_CREAT` 与 `IPC_EXCL` 时返回 `EEXIST`；
    ///   - 若 `size > 现有段大小` 返回 `EINVAL`（`size == 0` 表示沿用原大小）；
    ///   - 校验调用者是否满足 `flags.mode()` 请求的读写权限，否则返回 `EACCES`；
    /// - `key` 不存在：
    ///   - 未置位 `IPC_CREAT` 时返回 `ENOENT`；
    ///   - `size` 越界返回 `EINVAL`，ID 耗尽返回 `ENOSPC`，内存不足返回 `ENOMEM`。
    pub fn get(
        &self,
        key: usize,
        size: usize,
        flags: IpcFlags,
        cred: &Credential,
        pid: usize,
        now: u64,
    ) -> SyscallResult<SharedMemoryId> {
        let mode = flags.mode() as u16;

        if key == IPC_PRIVATE {
            if !(MIN_SEGMENT_SIZE..=MAX_SEGMENT_SIZE).contains(&size) {
                return Err(PosixErrno::EINVAL);
            }
            let id = self.id_alloc.lock().alloc().ok_or(PosixErrno::ENOSPC)?;
            let segment =
                match SharedMemorySegment::try_new(IPC_PRIVATE, size, cred, mode, pid, now) {
                    Ok(seg) => seg,
                    Err(err) => {
                        let _ = self.id_alloc.lock().dealloc(id);
                        return Err(err);
                    }
                };
            self.segments.insert(id, segment);
            return Ok(id);
        }

        match self.key_map.entry(key) {
            Entry::Occupied(occ) => {
                if flags.create() && flags.exclusive() {
                    return Err(PosixErrno::EEXIST);
                }
                let id = *occ.get();
                drop(occ);
                let segment = self.segments.get(&id).ok_or(PosixErrno::ENOENT)?;
                if size > segment.size() {
                    return Err(PosixErrno::EINVAL);
                }
                if !segment.meta.permissions.check_mode(cred, mode) {
                    return Err(PosixErrno::EACCES);
                }
                Ok(id)
            }
            Entry::Vacant(vac) => {
                if !flags.create() {
                    return Err(PosixErrno::ENOENT);
                }
                if !(MIN_SEGMENT_SIZE..=MAX_SEGMENT_SIZE).contains(&size) {
                    return Err(PosixErrno::EINVAL);
                }
                let id = self.id_alloc.lock().alloc().ok_or(PosixErrno::ENOSPC)?;
                let segment = match SharedMemorySegment::try_new(key, size, cred, mode, pid, now) {
                    Ok(seg) => seg,
                    Err(err) => {
                        let _ = self.id_alloc.lock().dealloc(id);
                        return Err(err);
                    }
                };
                self.segments.insert(id, segment);
                vac.insert(id);
                Ok(id)
            }
        }
    }

    /// 校验附着权限、增加附着计数并返回待映射的物理页句柄列表。
    ///
    /// 调用方若后续映射地址空间失败，须调用 [`on_detach`](Self::on_detach) 回滚计数。
    pub fn prepare_attach(
        &self,
        id: SharedMemoryId,
        flags: SharedMemoryAttachFlags,
        cred: &Credential,
        pid: usize,
        now: u64,
    ) -> SyscallResult<Vec<Arc<Region>>> {
        let mut segment = self.segments.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
        let allowed = if flags.read_only() {
            segment.meta.permissions.can_read(cred)
        } else {
            segment.meta.permissions.can_read(cred) && segment.meta.permissions.can_write(cred)
        };
        if !allowed {
            return Err(PosixErrno::EACCES);
        }

        let pages = segment.pages.clone();
        segment.meta.attach_count = segment.meta.attach_count.saturating_add(1);
        segment.meta.last_attach_time = now;
        segment.meta.last_op_pid = pid;
        Ok(pages)
    }

    /// 记录一次由 `fork` 继承或 VMA 拆分产生的新附着引用（仅递增 `attach_count`）。
    pub fn on_fork_attach(&self, id: SharedMemoryId) {
        if let Some(mut segment) = self.segments.get_mut(&id) {
            segment.meta.attach_count = segment.meta.attach_count.saturating_add(1);
        }
    }

    /// 记录一次分离（`shmdt` / `munmap` / `execve` / 进程退出）；若段已被 `IPC_RMID`
    /// 标记且附着计数归零，则立即销毁段并归还 ID。
    pub fn on_detach(&self, id: SharedMemoryId, pid: usize, now: u64) {
        let should_dealloc = match self.segments.entry(id) {
            Entry::Occupied(mut occ) => {
                let seg = occ.get_mut();
                seg.meta.attach_count = seg.meta.attach_count.saturating_sub(1);
                seg.meta.last_detach_time = now;
                seg.meta.last_op_pid = pid;
                if seg.marked_for_removal && seg.meta.attach_count == 0 {
                    occ.remove();
                    true
                } else {
                    false
                }
            }
            Entry::Vacant(_) => false,
        };
        if should_dealloc {
            let _ = self.id_alloc.lock().dealloc(id);
        }
    }

    /// 从指定共享内存段的 `offset` 处读取字节到 `buf`（供 VFS `shmfs` 使用）。
    pub fn read_at(
        &self,
        id: SharedMemoryId,
        offset: usize,
        buf: &mut [u8],
        cred: &Credential,
    ) -> SyscallResult<usize> {
        let segment = self.segments.get(&id).ok_or(PosixErrno::EINVAL)?;
        if !segment.meta.permissions.can_read(cred) {
            return Err(PosixErrno::EACCES);
        }
        Ok(segment.read_at(offset, buf))
    }

    /// 向指定共享内存段的 `offset` 处写入 `buf`（供 VFS `shmfs` 使用）。
    pub fn write_at(
        &self,
        id: SharedMemoryId,
        offset: usize,
        buf: &[u8],
        cred: &Credential,
        now: u64,
    ) -> SyscallResult<usize> {
        let mut segment = self.segments.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
        if !segment.meta.permissions.can_write(cred) {
            return Err(PosixErrno::EACCES);
        }
        Ok(segment.write_at(offset, buf, now))
    }

    /// 将指定共享内存段清零（供 VFS `shmfs` 的 `O_TRUNC` 使用）。
    pub fn zero_all(&self, id: SharedMemoryId, cred: &Credential, now: u64) -> SyscallResult<()> {
        let mut segment = self.segments.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
        if !segment.meta.permissions.can_write(cred) {
            return Err(PosixErrno::EACCES);
        }
        segment.zero_all(now);
        Ok(())
    }

    /// 对指定共享内存段执行控制操作（对应 `shmctl(2)`）。
    ///
    /// - [`SharedMemoryCommand::Stat`]：需要读权限，返回 `Ok(Some(SharedMemoryStat))`；
    /// - [`SharedMemoryCommand::Set`]：需要属主/创建者或 `root` 权限，返回 `Ok(None)`；
    /// - [`SharedMemoryCommand::Remove`]：需要属主/创建者或 `root` 权限，解除键映射并标记销毁，
    ///   若当前无附着则立即回收，返回 `Ok(None)`。
    pub fn control(
        &self,
        id: SharedMemoryId,
        cmd: SharedMemoryCommand,
        cred: &Credential,
        now: u64,
    ) -> SyscallResult<Option<SharedMemoryStat>> {
        match cmd {
            SharedMemoryCommand::Stat => {
                let segment = self.segments.get(&id).ok_or(PosixErrno::EINVAL)?;
                if !segment.meta.permissions.can_read(cred) {
                    return Err(PosixErrno::EACCES);
                }
                Ok(Some(segment.stat()))
            }
            SharedMemoryCommand::Set(attr) => {
                let mut segment = self.segments.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
                if !segment.meta.permissions.can_admin(cred) {
                    return Err(PosixErrno::EPERM);
                }
                segment.meta.permissions.uid = attr.uid.0;
                segment.meta.permissions.gid = attr.gid.0;
                segment.meta.permissions.mode = attr.mode & 0o777;
                segment.meta.change_time = now;
                Ok(None)
            }
            SharedMemoryCommand::Remove => {
                let (key_to_remove, should_dealloc) = match self.segments.entry(id) {
                    Entry::Vacant(_) => return Err(PosixErrno::EINVAL),
                    Entry::Occupied(mut occ) => {
                        if !occ.get().meta.permissions.can_admin(cred) {
                            return Err(PosixErrno::EPERM);
                        }
                        let seg = occ.get_mut();
                        let old_key = seg.meta.permissions.key;
                        seg.meta.permissions.key = IPC_PRIVATE;
                        seg.marked_for_removal = true;
                        seg.meta.change_time = now;
                        if seg.meta.attach_count == 0 {
                            occ.remove();
                            (old_key, true)
                        } else {
                            (old_key, false)
                        }
                    }
                };
                if key_to_remove != IPC_PRIVATE {
                    self.key_map
                        .remove_if(&key_to_remove, |_, &mapped_id| mapped_id == id);
                }
                if should_dealloc {
                    let _ = self.id_alloc.lock().dealloc(id);
                }
                Ok(None)
            }
        }
    }
}

impl Default for SharedMemoryTable {
    fn default() -> Self {
        Self::new()
    }
}

/// 内核全局共享内存段注册表。
#[lazy]
pub static SHARED_MEMORIES: SharedMemoryTable = SharedMemoryTable::new();

/// 获取当前调用者的凭据与进程 ID（`tgid`）。
///
/// 在无用户任务上下文的纯内核调用路径中回退为 `(Credential::root(), 0)`。
fn current_caller() -> (Credential, usize) {
    if let Some(tid) = *CURRENT_TASK.current()
        && let Some(task) = SCHEDULER.lock().task(tid)
    {
        return (task.credential, task.task_group_id.0);
    }
    (Credential::root(), 0)
}

/// 获取或创建 System V 共享内存段（对应 `shmget(2)`）。
pub fn open_segment(key: usize, size: usize, flags: IpcFlags) -> SyscallResult<SharedMemoryId> {
    let (cred, pid) = current_caller();
    let now = Time::read();
    SHARED_MEMORIES.get(key, size, flags, &cred, pid, now)
}

/// 将指定共享内存段附着到当前进程的地址空间（对应 `shmat(2)`）。
pub fn attach_segment(
    id: SharedMemoryId,
    addr: Option<usize>,
    flags: SharedMemoryAttachFlags,
) -> SyscallResult<usize> {
    let tid = (*CURRENT_TASK.current()).ok_or(PosixErrno::ESRCH)?;
    let (cred, pid, vm) = {
        let sched = SCHEDULER.lock();
        let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
        (
            task.credential,
            task.task_group_id.0,
            Arc::clone(&task.memory_set),
        )
    };

    let now = Time::read();
    let pages = SHARED_MEMORIES.prepare_attach(id, flags, &cred, pid, now)?;

    let attach_res = vm.lock().attach_shared_memory(id, addr, flags, pages);
    match attach_res {
        Ok((mapped_va, replaced_shms)) => {
            for old_id in replaced_shms {
                SHARED_MEMORIES.on_detach(old_id, pid, now);
            }
            Ok(mapped_va)
        }
        Err(errno) => {
            SHARED_MEMORIES.on_detach(id, pid, now);
            Err(errno)
        }
    }
}

/// 将起始虚拟地址为 `addr` 的共享内存段从当前进程地址空间分离（对应 `shmdt(2)`）。
pub fn detach_segment(addr: usize) -> SyscallResult<()> {
    let tid = (*CURRENT_TASK.current()).ok_or(PosixErrno::ESRCH)?;
    let (pid, vm) = {
        let sched = SCHEDULER.lock();
        let task = sched.task(tid).ok_or(PosixErrno::ESRCH)?;
        (task.task_group_id.0, Arc::clone(&task.memory_set))
    };

    let id = vm.lock().detach_shared_memory(addr)?;
    let now = Time::read();
    SHARED_MEMORIES.on_detach(id, pid, now);
    Ok(())
}

/// 对指定共享内存段执行控制操作（对应 `shmctl(2)`）。
pub fn control_segment(
    id: SharedMemoryId,
    cmd: SharedMemoryCommand,
) -> SyscallResult<Option<SharedMemoryStat>> {
    let (cred, _) = current_caller();
    let now = Time::read();
    SHARED_MEMORIES.control(id, cmd, &cred, now)
}

/// 从共享内存段指定偏移读取字节（供 VFS 封装层使用）。
pub fn read_segment_at(id: SharedMemoryId, offset: usize, buf: &mut [u8]) -> SyscallResult<usize> {
    let (cred, _) = current_caller();
    SHARED_MEMORIES.read_at(id, offset, buf, &cred)
}

/// 向共享内存段指定偏移写入字节（供 VFS 封装层使用）。
pub fn write_segment_at(id: SharedMemoryId, offset: usize, buf: &[u8]) -> SyscallResult<usize> {
    let (cred, _) = current_caller();
    let now = Time::read();
    SHARED_MEMORIES.write_at(id, offset, buf, &cred, now)
}

/// 将共享内存段内容清零（供 VFS `O_TRUNC` 使用）。
pub fn zero_segment(id: SharedMemoryId) -> SyscallResult<()> {
    let (cred, _) = current_caller();
    let now = Time::read();
    SHARED_MEMORIES.zero_all(id, &cred, now)
}

/// 供 VMA 子系统在 `fork` 继承或拆分共享内存 VMA 时递增附着计数。
#[inline]
pub(crate) fn on_fork_attach(id: SharedMemoryId) {
    SHARED_MEMORIES.on_fork_attach(id);
}

/// 供 VMA 子系统在 `munmap` / `execve` / 地址空间析构时递减附着计数并触发延迟回收。
#[inline]
pub(crate) fn on_detach(id: SharedMemoryId, pid: usize) {
    let now = Time::read();
    SHARED_MEMORIES.on_detach(id, pid, now);
}
