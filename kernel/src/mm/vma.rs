//! 进程虚拟内存区域（VMA）与内存集合（[`MemorySet`]）。
//!
//! [`MemorySet`] 把一个进程的内存抽象为两层：
//!
//! - **虚拟布局**：一个按虚拟地址抽象的 [`Vma`] 列表，描述进程期望看到的地址范围、
//!   权限、共享语义与类型（代码/数据/BSS/栈/堆/mmap/共享内存）。这是进程内存的「第一公民」。
//! - **活动页表**：由 [`crate::mm::address_space::AddressSpaceManager`] 集中管理的
//!   [`crate::mm::address_space::AddressSpace`]。`MemorySet` **不直接持有**页表，只保存进程
//!   id（[`TaskGroupId`]），所有映射 / 切换操作都经由管理器委托。
//!
//! 与「直接把物理 [`Region`] · 页表塞进 `MemorySet`」的设计不同，这里物理后备帧是每个
//! [`Vma`] 的属性（[`Vma::backing`]），并记录每块物理帧被映射到的虚拟地址
//! （[`MappedRegion::vaddr`]）。

use alloc::{sync::Arc, vec::Vec};
use core::{ptr, slice};

use goethite_abi::{
    MemoryMapFlags, MemoryProtection, PosixErrno, SharedMemoryAttachFlags, SyscallResult,
};
use goethite_config::{
    BUDDY_MAX_ORDER, PAGE_SIZE, USER_ADDR_MAX, USER_MMAP_END, USER_MMAP_START, align_up,
};
use goethite_riscv64::addr::{PhysicalAddr, VirtualAddr};

use crate::{
    fs::FileDescriptor,
    ipc::shared_memory::SharedMemoryId,
    mm::{
        address_space::{ADDRESS_SPACE_MANAGER, AddressSpaceError, AddressSpaceManager},
        buddy::order_size,
        object::AllocError,
        page_table::PageTableEntryFlags,
        region::Region,
    },
    proc::{TaskGroupId, alloc_task_group_id, dealloc_task_group_id},
};

/// 一个虚拟内存区域的类型，决定其后备帧来源与增长行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmaKind {
    /// 代码段：可执行，来自 ELF 文件。
    Text,
    /// 数据段：可读写，来自 ELF 文件或匿名内存。
    Data,
    /// BSS：零填充匿名内存。
    Bss,
    /// 栈：向低地址增长。
    Stack,
    /// 堆：由 `brk` 控制向高地址增长。
    Heap,
    /// 匿名或文件内存映射（`mmap`）。
    Mmap,
    /// System V 共享内存段附着（`shmat`）。
    SharedMemory(SharedMemoryId),
}

/// 虚拟内存区域的共享语义（对应 `MAP_PRIVATE` / `MAP_SHARED`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MappingSharing {
    /// 私有映射：`fork` 时可写页按写时复制（COW）隔离，修改不回写底层文件。
    #[default]
    Private,
    /// 共享映射：`fork` 后父子进程继续共享同一物理帧，文件映射修改可回写到底层文件。
    Shared,
}

/// 一个已映射的物理块：物理帧 + 它被映射到的虚拟地址起点。
///
/// 使用 [`Arc<Region>`] 持有后备物理块，使 `fork` 后的父子进程在写时复制（COW）
/// 或共享映射期间安全共享同一物理帧，引用计数归零时自动归还伙伴系统。
#[derive(Clone)]
pub struct MappedRegion {
    /// 物理帧的共享 RAII 句柄，最后一个引用析构时归还伙伴系统。
    pub region: Arc<Region>,
    /// 该物理块被映射到的虚拟地址起点（页对齐）。
    pub vaddr: VirtualAddr,
}

/// 虚拟内存区域描述符——进程内存布局的第一公民。
///
/// `len` 是**保留的虚拟跨度**（页对齐）；`backing` 是其中真正分配并映射了的物理块，
/// 因而缺页处理可以在保留跨度内按需把某一个物理块映射进来（见 [`MemorySet::handle_page_fault`]）。
#[derive(Clone)]
pub struct Vma {
    /// 起始虚拟地址。
    pub vaddr: VirtualAddr,
    /// 保留的虚拟跨度（字节，页对齐）。
    pub len: usize,
    /// 区域权限（仅使用 `r/w/x/u` 位）。
    pub perms: PageTableEntryFlags,
    /// 区域类型。
    pub kind: VmaKind,
    /// 私有 / 共享语义。
    pub sharing: MappingSharing,
    /// 文件映射关联的打开文件句柄；匿名与共享内存区域为 `None`。
    pub file: Option<FileDescriptor>,
    /// 文件来源段在文件内的偏移；匿名区域为 0。
    pub file_offset: usize,
    /// 已分配并映射到本区域的后备物理块。
    pub backing: Vec<MappedRegion>,
}

impl Vma {
    /// 区域起始虚拟地址（`usize` 形式）。
    #[inline]
    pub fn start(&self) -> usize {
        usize::from(self.vaddr)
    }

    /// 区域结束虚拟地址（`usize` 形式，不包含）。
    #[inline]
    pub fn end(&self) -> usize {
        self.start() + self.len
    }

    /// 判断 `addr`（`usize` 形式）是否落在本区域保留跨度内。
    #[inline]
    pub fn covers(&self, addr: usize) -> bool {
        self.start() <= addr && addr < self.end()
    }

    /// 判断本区域是否为共享映射（`MAP_SHARED` 或 System V 共享内存）。
    #[inline]
    pub fn is_shared(&self) -> bool {
        self.sharing == MappingSharing::Shared
    }

    /// 判断某个页（`usize` 形式）是否已被某个 `backing` 块映射。
    #[inline]
    pub fn is_mapped(&self, page: usize) -> bool {
        self.backing.iter().any(|mr| {
            let s = usize::from(mr.vaddr);
            let e = s + mr.region.byte_size();
            s <= page && page < e
        })
    }

    /// 在 `backing` 中查找虚拟页 `page` 对应的物理页起始地址与引用计数。
    fn backing_page_info(&self, page: usize) -> Option<(PhysicalAddr, usize)> {
        for mr in &self.backing {
            let s = usize::from(mr.vaddr);
            let e = s + mr.region.byte_size();
            if s <= page && page < e {
                let pa = mr.region.physical_addr().add::<u8>(page - s);
                return Some((pa, Arc::strong_count(&mr.region)));
            }
        }
        None
    }
}

/// 一段待加载的段描述符：从 ELF 的 program header 解析而来，仅描述**虚拟布局**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadSegment {
    /// 段在内存中的虚拟地址（页对齐）。
    pub vaddr: VirtualAddr,
    /// 段在该虚拟地址的字节长度（页对齐）。
    pub mem_size: usize,
    /// 段在文件中的偏移（无文件内容的段为 0）。
    pub file_offset: usize,
    /// 段权限。
    pub perms: PageTableEntryFlags,
    /// 段类型（决定内容填充方式）。
    pub kind: VmaKind,
}

/// [`MemorySet`] 操作可能出现的错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MemorySetError {
    /// 底层分配失败。
    #[error(transparent)]
    Alloc(AllocError),
    /// 地址空间管理器操作失败（如引用了不存在的 [`TaskGroupId`]）。
    #[error(transparent)]
    AddressSpace(AddressSpaceError),
    /// 进程 id（tgid）已用尽。
    #[error("task group id exhausted")]
    IdExhausted,
    /// 虚拟地址未被任何 VMA 覆盖（非法访问）。
    #[error("virtual address is not mapped by any vma")]
    Unmapped,
}

impl From<AllocError> for MemorySetError {
    fn from(e: AllocError) -> Self {
        MemorySetError::Alloc(e)
    }
}

impl From<AddressSpaceError> for MemorySetError {
    fn from(e: AddressSpaceError) -> Self {
        MemorySetError::AddressSpace(e)
    }
}

/// 将用户态 [`MemoryProtection`] 转换为 Sv39 叶页表项权限位。
///
/// - `PROT_NONE`（`R=0, W=0, X=0`）返回 `None`：在 Sv39 中全零 RWX 的有效叶项会被硬件解释为
///   非叶页表指针，因此 `PROT_NONE` 必须以无效项（未映射）表示，同时保留 VMA 与后备页。
/// - 仅写（`W=1, R=0`）在 Sv39 中属保留编码，按 Linux RISC-V 惯例自动附加 `R=1`。
fn prot_to_pte_flags(prot: MemoryProtection) -> Option<PageTableEntryFlags> {
    if !prot.read() && !prot.write() && !prot.execute() {
        return None;
    }
    Some(
        PageTableEntryFlags::builder()
            .set_readable(prot.read() || prot.write())
            .set_writable(prot.write())
            .set_executable(prot.execute())
            .set_user(true)
            .set_accessed(true)
            .set_dirty(prot.write())
            .build(),
    )
}

/// 构造用于存储在 [`Vma::perms`] 中的逻辑权限位（`PROT_NONE` 时保留 `U=1, R=W=X=0`）。
fn prot_to_vma_perms(prot: MemoryProtection) -> PageTableEntryFlags {
    PageTableEntryFlags::builder()
        .set_readable(prot.read())
        .set_writable(prot.write())
        .set_executable(prot.execute())
        .set_user(true)
        .set_accessed(true)
        .set_dirty(prot.write())
        .build()
}

/// 筛选出与虚拟区间 `[start, end)` 存在重叠的 [`MappedRegion`] 列表。
fn slice_backing(backing: &[MappedRegion], start: usize, end: usize) -> Vec<MappedRegion> {
    backing
        .iter()
        .filter(|mr| {
            let s = usize::from(mr.vaddr);
            let e = s + mr.region.byte_size();
            s < end && start < e
        })
        .cloned()
        .collect()
}

/// 将共享文件映射 VMA 中落在 `[start, end)` 内的已映射页回写到底层文件。
fn sync_vma_range(vma: &Vma, start: usize, end: usize) -> SyscallResult<()> {
    if vma.sharing != MappingSharing::Shared {
        return Ok(());
    }
    let Some(file) = vma.file.as_ref() else {
        return Ok(());
    };
    if !file.flags().can_write() {
        return Ok(());
    }

    let vma_start = vma.start();
    for mr in &vma.backing {
        let mr_start = usize::from(mr.vaddr);
        let mr_end = mr_start + mr.region.byte_size();
        let s = mr_start.max(start);
        let e = mr_end.min(end);
        if s >= e {
            continue;
        }
        let file_off = vma.file_offset + (s - vma_start);
        // SAFETY: `mr.region` 在持有 `vma` 引用期间有效，且 `[s - mr_start, e - mr_start)` 位于其范围内。
        let bytes =
            unsafe { slice::from_raw_parts(mr.region.as_ptr::<u8>().add(s - mr_start), e - s) };
        file.write_at(bytes, file_off as u64)
            .map_err(|err| PosixErrno::from(err.errno() as i64))?;
    }
    Ok(())
}

/// 进程虚拟内存集合：虚拟布局（[`Vma`] 列表）+ 进程 id 下的集中管理地址空间。
pub struct MemorySet {
    /// 按虚拟地址抽象的 VMA 列表，权威描述进程虚拟布局。
    pub vmas: Vec<Vma>,
    /// 本进程的线程组 id（tgid）：也是集中管理器中该进程地址空间的索引。
    pub task_group_id: TaskGroupId,
}

impl MemorySet {
    /// 创建一个新进程的内存集合：分配一个进程 id（tgid），并在地址空间管理器中
    /// 为其关联一个新的空地址空间。
    pub fn try_new() -> Result<Self, MemorySetError> {
        let task_group_id = alloc_task_group_id().ok_or(MemorySetError::IdExhausted)?;
        if let Err(e) = ADDRESS_SPACE_MANAGER.write().alloc(task_group_id) {
            dealloc_task_group_id(task_group_id);
            return Err(MemorySetError::AddressSpace(e));
        }
        Ok(Self {
            vmas: Vec::new(),
            task_group_id,
        })
    }

    /// 由一段加载段描述符构建内存集合。
    ///
    /// 每段都会被分配物理帧、映射进页表并登记为对应的 [`Vma`]。
    pub fn with_segments(segments: &[LoadSegment]) -> Result<Self, MemorySetError> {
        let mut ms = MemorySet::try_new()?;
        for seg in segments {
            ms.add_vma(
                seg.vaddr,
                seg.mem_size,
                seg.perms,
                seg.kind,
                seg.file_offset,
            )?;
        }
        Ok(ms)
    }

    /// 在虚拟地址 `vaddr` 起新增一段跨度为 `len` 的区域：分配物理帧、映射进页表，
    /// 并登记一个 [`Vma`]。
    ///
    /// 物理帧按 2 的幂次块贪心分配（不超过 `BUDDY_MAX_ORDER`），并记录每块映射到的
    /// 虚拟地址。任何一次分配失败都会回滚已映射部分。
    ///
    /// 内容填充（零 / 文件字节）由调用方决定，本方法只负责映射与登记。
    pub fn add_vma(
        &mut self,
        vaddr: VirtualAddr,
        len: usize,
        perms: PageTableEntryFlags,
        kind: VmaKind,
        file_offset: usize,
    ) -> Result<(), MemorySetError> {
        let total = align_up(len.max(1), PAGE_SIZE);
        let backing = self.alloc_and_map(vaddr, total, perms)?;
        self.vmas.push(Vma {
            vaddr,
            len: total,
            perms,
            kind,
            sharing: MappingSharing::Private,
            file: None,
            file_offset,
            backing,
        });
        Ok(())
    }

    /// 分配一段零填充的匿名内存（BSS、栈、堆、匿名 `mmap` 的内部辅助）。
    pub fn add_anonymous_vma(
        &mut self,
        vaddr: VirtualAddr,
        len: usize,
        perms: PageTableEntryFlags,
        kind: VmaKind,
    ) -> Result<(), MemorySetError> {
        self.add_vma(vaddr, len, perms, kind, 0)
    }

    /// 判断虚拟地址区间 `[start, end)` 是否与现有任意 VMA 重叠。
    pub fn has_overlap(&self, start: usize, end: usize) -> bool {
        self.vmas.iter().any(|v| v.start() < end && start < v.end())
    }

    /// 判断虚拟地址区间 `[start, end)` 是否被现有 VMA 连续完整覆盖。
    fn is_fully_covered(&self, start: usize, end: usize) -> bool {
        let mut ranges: Vec<(usize, usize)> = self
            .vmas
            .iter()
            .filter_map(|v| {
                let s = v.start().max(start);
                let e = v.end().min(end);
                (s < e).then_some((s, e))
            })
            .collect();
        ranges.sort_unstable_by_key(|&(s, _)| s);

        let mut cursor = start;
        for (s, e) in ranges {
            if s > cursor {
                return false;
            }
            if e > cursor {
                cursor = e;
                if cursor >= end {
                    return true;
                }
            }
        }
        cursor >= end
    }

    /// 在用户态地址空间中寻找一段长度为 `len`（页对齐）的空闲虚拟地址区间。
    ///
    /// 若 `hint` 为 `Some(addr)` 且该提示位置合法且无重叠，则优先满足提示地址；
    /// 否则在 `[USER_MMAP_START, USER_MMAP_END)` 区间内从低到高查找首个可用空隙。
    pub fn find_free_range(&self, hint: Option<usize>, len: usize) -> Option<VirtualAddr> {
        if len == 0 || !len.is_multiple_of(PAGE_SIZE) {
            return None;
        }

        if let Some(raw) = hint {
            let cand = raw & !(PAGE_SIZE - 1);
            if cand >= PAGE_SIZE
                && let Some(end) = cand.checked_add(len)
                && end <= USER_ADDR_MAX
                && !self.has_overlap(cand, end)
            {
                return Some(VirtualAddr::from(cand));
            }
        }

        let mut intervals: Vec<(usize, usize)> =
            self.vmas.iter().map(|v| (v.start(), v.end())).collect();
        intervals.sort_unstable_by_key(|&(s, _)| s);

        let mut cand = USER_MMAP_START;
        for (v_start, v_end) in intervals {
            if v_end <= cand {
                continue;
            }
            if let Some(end) = cand.checked_add(len)
                && end <= v_start
                && end <= USER_MMAP_END
            {
                return Some(VirtualAddr::from(cand));
            }
            if v_end > cand {
                cand = align_up(v_end, PAGE_SIZE);
            }
        }

        if let Some(end) = cand.checked_add(len)
            && end <= USER_MMAP_END
        {
            Some(VirtualAddr::from(cand))
        } else {
            None
        }
    }

    /// 将按 4 KiB 页组织的物理帧切片映射到 `start` 起点的虚拟地址，出错时自动回滚。
    fn map_pages_into_aspace(
        &mut self,
        start: usize,
        pages: &[Arc<Region>],
        pte_flags: Option<PageTableEntryFlags>,
    ) -> SyscallResult<Vec<MappedRegion>> {
        let mut backing = Vec::with_capacity(pages.len());

        if let Some(flags) = pte_flags {
            let mut mgr = ADDRESS_SPACE_MANAGER.write();
            for (idx, region) in pages.iter().enumerate() {
                let page_va = VirtualAddr::from(start + idx * PAGE_SIZE);
                let page_pa = region.physical_addr();
                if mgr
                    .map(self.task_group_id, page_va, page_pa, flags)
                    .is_err()
                {
                    for rollback_idx in 0..idx {
                        let rb_va = VirtualAddr::from(start + rollback_idx * PAGE_SIZE);
                        mgr.unmap(self.task_group_id, rb_va).ok();
                    }
                    return Err(PosixErrno::ENOMEM);
                }
                backing.push(MappedRegion {
                    region: Arc::clone(region),
                    vaddr: page_va,
                });
            }
            AddressSpaceManager::flush_tlb(None);
        } else {
            for (idx, region) in pages.iter().enumerate() {
                backing.push(MappedRegion {
                    region: Arc::clone(region),
                    vaddr: VirtualAddr::from(start + idx * PAGE_SIZE),
                });
            }
        }

        Ok(backing)
    }

    /// 执行 `mmap`：在当前地址空间创建匿名或文件后备映射。
    ///
    /// 返回 `(映射起始虚拟地址, 因 MAP_FIXED 覆盖而被分离的共享内存 ID 列表)`。
    #[allow(clippy::too_many_arguments)]
    pub fn memory_map(
        &mut self,
        addr: Option<usize>,
        len: usize,
        prot: MemoryProtection,
        flags: MemoryMapFlags,
        file: Option<FileDescriptor>,
        offset: usize,
    ) -> SyscallResult<(usize, Vec<SharedMemoryId>)> {
        if len == 0 || !offset.is_multiple_of(PAGE_SIZE) {
            return Err(PosixErrno::EINVAL);
        }
        // `MAP_SHARED` 与 `MAP_PRIVATE` 必须恰好置位其一。
        if flags.shared() == flags.private() {
            return Err(PosixErrno::EINVAL);
        }

        let sharing = if flags.shared() {
            MappingSharing::Shared
        } else {
            MappingSharing::Private
        };

        let file_desc = if flags.anonymous() {
            if offset != 0 {
                return Err(PosixErrno::EINVAL);
            }
            None
        } else {
            let desc = file.ok_or(PosixErrno::EBADF)?;
            if !desc.flags().can_read() {
                return Err(PosixErrno::EACCES);
            }
            if sharing == MappingSharing::Shared && prot.write() && !desc.flags().can_write() {
                return Err(PosixErrno::EACCES);
            }
            Some(desc)
        };

        let aligned_len = align_up(len, PAGE_SIZE);
        if aligned_len == 0 || aligned_len > USER_ADDR_MAX {
            return Err(PosixErrno::ENOMEM);
        }

        let target_va = if flags.fixed() || flags.fixed_no_replace() {
            let raw = addr.ok_or(PosixErrno::EINVAL)?;
            if raw < PAGE_SIZE || !raw.is_multiple_of(PAGE_SIZE) {
                return Err(PosixErrno::EINVAL);
            }
            let end = raw.checked_add(aligned_len).ok_or(PosixErrno::ENOMEM)?;
            if end > USER_ADDR_MAX {
                return Err(PosixErrno::ENOMEM);
            }
            if flags.fixed_no_replace() && self.has_overlap(raw, end) {
                return Err(PosixErrno::EEXIST);
            }
            raw
        } else {
            usize::from(
                self.find_free_range(addr, aligned_len)
                    .ok_or(PosixErrno::ENOMEM)?,
            )
        };

        let page_count = aligned_len / PAGE_SIZE;
        let mut pages = Vec::with_capacity(page_count);
        for page_idx in 0..page_count {
            let region = Region::try_new(0).ok_or(PosixErrno::ENOMEM)?;
            // SAFETY: 新分配的独占 4 KiB 页，先清零再按需读入文件内容。
            unsafe {
                ptr::write_bytes(region.as_mut_ptr::<u8>(), 0, PAGE_SIZE);
            }
            if let Some(desc) = file_desc.as_ref() {
                let file_pos = offset
                    .checked_add(page_idx * PAGE_SIZE)
                    .ok_or(PosixErrno::EOVERFLOW)?;
                // SAFETY: `region` 刚分配且独占，按页大小切片写入文件内容。
                let page_buf =
                    unsafe { slice::from_raw_parts_mut(region.as_mut_ptr::<u8>(), PAGE_SIZE) };
                let mut filled = 0;
                while filled < PAGE_SIZE {
                    let n = desc
                        .read_at(&mut page_buf[filled..], (file_pos + filled) as u64)
                        .map_err(|err| PosixErrno::from(err.errno() as i64))?;
                    if n == 0 {
                        break;
                    }
                    filled += n;
                }
            }
            pages.push(Arc::new(region));
        }

        let detached_shms = if flags.fixed() && !flags.fixed_no_replace() {
            self.unmap_range_inner(target_va, aligned_len)
        } else {
            Vec::new()
        };

        let pte_flags = prot_to_pte_flags(prot);
        let backing = self.map_pages_into_aspace(target_va, &pages, pte_flags)?;

        self.vmas.push(Vma {
            vaddr: VirtualAddr::from(target_va),
            len: aligned_len,
            perms: prot_to_vma_perms(prot),
            kind: VmaKind::Mmap,
            sharing,
            file: file_desc,
            file_offset: offset,
            backing,
        });

        Ok((target_va, detached_shms))
    }

    /// 将 System V 共享内存段的物理页附着到当前地址空间（对应 `shmat(2)`）。
    ///
    /// 返回 `(映射起始虚拟地址, 因 SHM_REMAP 覆盖而被分离的旧共享内存 ID 列表)`。
    pub fn attach_shared_memory(
        &mut self,
        id: SharedMemoryId,
        addr: Option<usize>,
        flags: SharedMemoryAttachFlags,
        pages: Vec<Arc<Region>>,
    ) -> SyscallResult<(usize, Vec<SharedMemoryId>)> {
        let mapped_len = pages
            .len()
            .checked_mul(PAGE_SIZE)
            .ok_or(PosixErrno::ENOMEM)?;
        if mapped_len == 0 {
            return Err(PosixErrno::EINVAL);
        }

        let target_va = match addr {
            None => {
                if flags.remap() {
                    return Err(PosixErrno::EINVAL);
                }
                usize::from(
                    self.find_free_range(None, mapped_len)
                        .ok_or(PosixErrno::ENOMEM)?,
                )
            }
            Some(raw) => {
                let va = if flags.round_down() {
                    raw & !(PAGE_SIZE - 1)
                } else {
                    if !raw.is_multiple_of(PAGE_SIZE) {
                        return Err(PosixErrno::EINVAL);
                    }
                    raw
                };
                if va < PAGE_SIZE {
                    return Err(PosixErrno::EINVAL);
                }
                let end = va.checked_add(mapped_len).ok_or(PosixErrno::ENOMEM)?;
                if end > USER_ADDR_MAX {
                    return Err(PosixErrno::ENOMEM);
                }
                if !flags.remap() && self.has_overlap(va, end) {
                    return Err(PosixErrno::EINVAL);
                }
                va
            }
        };

        let detached_shms = if flags.remap() {
            self.unmap_range_inner(target_va, mapped_len)
        } else {
            Vec::new()
        };

        let perms = PageTableEntryFlags::builder()
            .set_readable(true)
            .set_writable(!flags.read_only())
            .set_executable(flags.exec())
            .set_user(true)
            .set_accessed(true)
            .set_dirty(!flags.read_only())
            .build();

        let backing = self.map_pages_into_aspace(target_va, &pages, Some(perms))?;

        self.vmas.push(Vma {
            vaddr: VirtualAddr::from(target_va),
            len: mapped_len,
            perms,
            kind: VmaKind::SharedMemory(id),
            sharing: MappingSharing::Shared,
            file: None,
            file_offset: 0,
            backing,
        });

        Ok((target_va, detached_shms))
    }

    /// 将起始虚拟地址为 `addr` 的共享内存段从当前地址空间分离（对应 `shmdt(2)`）。
    pub fn detach_shared_memory(&mut self, addr: usize) -> SyscallResult<SharedMemoryId> {
        let Some(idx) = self
            .vmas
            .iter()
            .position(|v| v.start() == addr && matches!(v.kind, VmaKind::SharedMemory(_)))
        else {
            return Err(PosixErrno::EINVAL);
        };

        let vma = self.vmas.swap_remove(idx);
        let VmaKind::SharedMemory(id) = vma.kind else {
            unreachable!();
        };

        {
            let mut mgr = ADDRESS_SPACE_MANAGER.write();
            for page in (vma.start()..vma.end()).step_by(PAGE_SIZE) {
                mgr.unmap(self.task_group_id, VirtualAddr::from(page)).ok();
            }
        }
        AddressSpaceManager::flush_tlb(None);
        Ok(id)
    }

    /// 解除虚拟区间 `[start, start + len)` 的映射（对应 `munmap(2)`）。
    ///
    /// 返回本次解除中完全卸载的 System V 共享内存段 ID 列表，由调用方在释放本锁后
    /// 通知 [`crate::ipc::shared_memory::on_detach`]。
    pub fn unmap_range(&mut self, start: usize, len: usize) -> SyscallResult<Vec<SharedMemoryId>> {
        if !start.is_multiple_of(PAGE_SIZE) || len == 0 {
            return Err(PosixErrno::EINVAL);
        }
        let aligned_len = align_up(len, PAGE_SIZE);
        if aligned_len == 0 {
            return Err(PosixErrno::EINVAL);
        }
        let end = start.checked_add(aligned_len).ok_or(PosixErrno::EINVAL)?;
        if end > USER_ADDR_MAX {
            return Err(PosixErrno::EINVAL);
        }
        Ok(self.unmap_range_inner(start, aligned_len))
    }

    /// 内部解除映射实现：裁剪 / 拆分受影响的 VMA、回写共享文件、清除页表并刷新 TLB。
    fn unmap_range_inner(&mut self, start: usize, aligned_len: usize) -> Vec<SharedMemoryId> {
        let end = start + aligned_len;
        let old_vmas = core::mem::take(&mut self.vmas);
        let mut new_vmas = Vec::with_capacity(old_vmas.len());
        let mut detached_shms = Vec::new();
        let mut unmapped_any = false;

        for vma in old_vmas {
            let v_start = vma.start();
            let v_end = vma.end();

            if v_end <= start || v_start >= end {
                new_vmas.push(vma);
                continue;
            }

            let ov_start = v_start.max(start);
            let ov_end = v_end.min(end);
            let _ = sync_vma_range(&vma, ov_start, ov_end);

            {
                let mut mgr = ADDRESS_SPACE_MANAGER.write();
                for page in (ov_start..ov_end).step_by(PAGE_SIZE) {
                    mgr.unmap(self.task_group_id, VirtualAddr::from(page)).ok();
                }
            }
            unmapped_any = true;

            if start <= v_start && end >= v_end {
                // 完整卸载整个 VMA。
                if let VmaKind::SharedMemory(id) = vma.kind {
                    detached_shms.push(id);
                }
            } else if start <= v_start {
                // 裁剪左半段，保留 `[end, v_end)`。
                let delta = end - v_start;
                new_vmas.push(Vma {
                    vaddr: VirtualAddr::from(end),
                    len: v_end - end,
                    perms: vma.perms,
                    kind: vma.kind,
                    sharing: vma.sharing,
                    file: vma.file,
                    file_offset: vma.file_offset + delta,
                    backing: slice_backing(&vma.backing, end, v_end),
                });
            } else if end >= v_end {
                // 裁剪右半段，保留 `[v_start, start)`。
                new_vmas.push(Vma {
                    vaddr: vma.vaddr,
                    len: start - v_start,
                    perms: vma.perms,
                    kind: vma.kind,
                    sharing: vma.sharing,
                    file: vma.file,
                    file_offset: vma.file_offset,
                    backing: slice_backing(&vma.backing, v_start, start),
                });
            } else {
                // 挖空中间段，拆分为 `[v_start, start)` 与 `[end, v_end)` 两段。
                if let VmaKind::SharedMemory(id) = vma.kind {
                    crate::ipc::shared_memory::on_fork_attach(id);
                }
                let right_delta = end - v_start;
                new_vmas.push(Vma {
                    vaddr: vma.vaddr,
                    len: start - v_start,
                    perms: vma.perms,
                    kind: vma.kind,
                    sharing: vma.sharing,
                    file: vma.file.clone(),
                    file_offset: vma.file_offset,
                    backing: slice_backing(&vma.backing, v_start, start),
                });
                new_vmas.push(Vma {
                    vaddr: VirtualAddr::from(end),
                    len: v_end - end,
                    perms: vma.perms,
                    kind: vma.kind,
                    sharing: vma.sharing,
                    file: vma.file,
                    file_offset: vma.file_offset + right_delta,
                    backing: slice_backing(&vma.backing, end, v_end),
                });
            }
        }

        self.vmas = new_vmas;
        if unmapped_any {
            AddressSpaceManager::flush_tlb(None);
        }
        detached_shms
    }

    /// 修改虚拟区间 `[start, start + len)` 的页访问权限（对应 `mprotect(2)`）。
    pub fn protect_range(
        &mut self,
        start: usize,
        len: usize,
        prot: MemoryProtection,
    ) -> SyscallResult<()> {
        if !start.is_multiple_of(PAGE_SIZE) {
            return Err(PosixErrno::EINVAL);
        }
        if len == 0 {
            return Ok(());
        }
        let aligned_len = align_up(len, PAGE_SIZE);
        if aligned_len == 0 {
            return Err(PosixErrno::ENOMEM);
        }
        let end = start.checked_add(aligned_len).ok_or(PosixErrno::ENOMEM)?;
        if end > USER_ADDR_MAX || !self.is_fully_covered(start, end) {
            return Err(PosixErrno::ENOMEM);
        }

        // 若将共享文件映射升级为可写，底层文件必须以可写模式打开。
        if prot.write() {
            for vma in &self.vmas {
                if vma.start() < end
                    && start < vma.end()
                    && vma.sharing == MappingSharing::Shared
                    && let Some(file) = vma.file.as_ref()
                    && !file.flags().can_write()
                {
                    return Err(PosixErrno::EACCES);
                }
            }
        }

        // 按 `[start, end)` 边界拆分部分重叠的 VMA。
        let old_vmas = core::mem::take(&mut self.vmas);
        let mut split_vmas = Vec::with_capacity(old_vmas.len() + 2);
        for vma in old_vmas {
            let v_start = vma.start();
            let v_end = vma.end();
            if v_end <= start || v_start >= end || (start <= v_start && v_end <= end) {
                split_vmas.push(vma);
                continue;
            }

            let mut pieces: Vec<(usize, usize)> = Vec::with_capacity(3);
            if v_start < start {
                pieces.push((v_start, start));
            }
            pieces.push((v_start.max(start), v_end.min(end)));
            if end < v_end {
                pieces.push((end, v_end));
            }

            if let VmaKind::SharedMemory(id) = vma.kind {
                for _ in 1..pieces.len() {
                    crate::ipc::shared_memory::on_fork_attach(id);
                }
            }

            for (p_start, p_end) in pieces {
                split_vmas.push(Vma {
                    vaddr: VirtualAddr::from(p_start),
                    len: p_end - p_start,
                    perms: vma.perms,
                    kind: vma.kind,
                    sharing: vma.sharing,
                    file: vma.file.clone(),
                    file_offset: vma.file_offset + (p_start - v_start),
                    backing: slice_backing(&vma.backing, p_start, p_end),
                });
            }
        }
        self.vmas = split_vmas;

        let new_vma_perms = prot_to_vma_perms(prot);
        let new_pte_flags = prot_to_pte_flags(prot);

        let mut mgr = ADDRESS_SPACE_MANAGER.write();
        for vma in &mut self.vmas {
            if vma.start() < start || vma.end() > end {
                continue;
            }
            vma.perms = new_vma_perms;

            for page in (vma.start()..vma.end()).step_by(PAGE_SIZE) {
                let page_va = VirtualAddr::from(page);
                let Some(mut flags) = new_pte_flags else {
                    // `PROT_NONE`：硬件页表项置为无效，保留 VMA 与后备页。
                    mgr.unmap(self.task_group_id, page_va).ok();
                    continue;
                };

                let existing_cow = mgr
                    .user(self.task_group_id)
                    .and_then(|aspace| aspace.pte(page_va))
                    .is_some_and(|pte| pte.valid() && pte.cow());

                if vma.sharing == MappingSharing::Private && flags.writable() {
                    let shared_frame = vma
                        .backing_page_info(page)
                        .is_some_and(|(_, refcnt)| refcnt > 1);
                    if existing_cow || shared_frame {
                        flags.set_writable(false);
                        flags.set_cow(true);
                    }
                }

                let updated = mgr
                    .protect(self.task_group_id, page_va, flags)
                    .unwrap_or(false);
                if !updated && let Some((page_pa, _)) = vma.backing_page_info(page) {
                    mgr.map(self.task_group_id, page_va, page_pa, flags)
                        .map_err(|_| PosixErrno::ENOMEM)?;
                }
            }
        }
        drop(mgr);
        AddressSpaceManager::flush_tlb(None);
        Ok(())
    }

    /// 将虚拟区间 `[start, start + len)` 中的共享文件映射回写到底层文件（对应 `msync(2)`）。
    pub fn sync_range(&self, start: usize, len: usize) -> SyscallResult<()> {
        if !start.is_multiple_of(PAGE_SIZE) {
            return Err(PosixErrno::EINVAL);
        }
        if len == 0 {
            return Ok(());
        }
        let aligned_len = align_up(len, PAGE_SIZE);
        if aligned_len == 0 {
            return Err(PosixErrno::ENOMEM);
        }
        let end = start.checked_add(aligned_len).ok_or(PosixErrno::ENOMEM)?;
        if end > USER_ADDR_MAX || !self.is_fully_covered(start, end) {
            return Err(PosixErrno::ENOMEM);
        }

        for vma in &self.vmas {
            if vma.start() < end && start < vma.end() {
                sync_vma_range(vma, vma.start().max(start), vma.end().min(end))?;
            }
        }
        Ok(())
    }

    /// 按 2 的幂次块贪心分配并映射 `span` 字节的物理帧，返回登记好的后备块列表。
    ///
    /// 任何一次分配失败都会先把已映射的块 `unmap` 掉再返回错误，避免页表残留指向
    /// 已归还帧的指针。映射操作经由 [`ADDRESS_SPACE_MANAGER`] 委托给对应地址空间。
    fn alloc_and_map(
        &mut self,
        mut vaddr: VirtualAddr,
        span: usize,
        perms: PageTableEntryFlags,
    ) -> Result<Vec<MappedRegion>, MemorySetError> {
        let total = align_up(span.max(1), PAGE_SIZE);
        let mut remaining = total;
        let mut backing: Vec<MappedRegion> = Vec::new();

        let mut mgr = ADDRESS_SPACE_MANAGER.write();

        while remaining > 0 {
            let pages = remaining / PAGE_SIZE;
            // 最大的 2 的幂块：页数不超过剩余，且受伙伴系统最大阶限制。
            let order = (pages.ilog2() as usize).min(BUDDY_MAX_ORDER - 1);
            let block = order_size(order);

            let region = match Region::try_new(order) {
                Some(r) => Arc::new(r),
                None => {
                    for mr in &backing {
                        for off in (0..mr.region.byte_size()).step_by(PAGE_SIZE) {
                            mgr.unmap(self.task_group_id, mr.vaddr.add::<u8>(off)).ok();
                        }
                    }
                    return Err(MemorySetError::Alloc(AllocError::OutOfMemory));
                }
            };
            let pa = region.physical_addr();

            let mut mapped_bytes = 0usize;
            while mapped_bytes < block {
                let page_va = vaddr.add::<u8>(mapped_bytes);
                let page_pa = pa.add::<u8>(mapped_bytes);
                if let Err(e) = mgr.map(self.task_group_id, page_va, page_pa, perms) {
                    for off in (0..mapped_bytes).step_by(PAGE_SIZE) {
                        mgr.unmap(self.task_group_id, vaddr.add::<u8>(off)).ok();
                    }
                    for mr in &backing {
                        for off in (0..mr.region.byte_size()).step_by(PAGE_SIZE) {
                            mgr.unmap(self.task_group_id, mr.vaddr.add::<u8>(off)).ok();
                        }
                    }
                    return Err(MemorySetError::AddressSpace(e));
                }
                mapped_bytes += PAGE_SIZE;
            }

            backing.push(MappedRegion { region, vaddr });
            vaddr = vaddr.add::<u8>(block);
            remaining -= block;
        }

        Ok(backing)
    }

    /// 定位覆盖某个虚拟地址的 [`Vma`]。
    pub fn find_vma(&self, addr: VirtualAddr) -> Option<&Vma> {
        let a = usize::from(addr);
        self.vmas.iter().find(|v| v.covers(a))
    }

    /// 处理一次缺页：优先处理栈向低地址增长，随后在覆盖该地址的 VMA 内按需映射缺失页。
    ///
    /// 对于已映射的页直接返回（权限类缺页由上层另行判定）；对未被任何 VMA 覆盖的
    /// 地址返回 [`MemorySetError::Unmapped`]。
    pub fn handle_page_fault(&mut self, fault_addr: VirtualAddr) -> Result<(), MemorySetError> {
        let fault = usize::from(fault_addr);
        let page = align_up(fault, PAGE_SIZE);

        // 栈向低地址增长：地址落在栈起点之下时，先扩展栈 VMA。
        if let Some(sidx) = self.vmas.iter().position(|v| v.kind == VmaKind::Stack) {
            let sstart = usize::from(self.vmas[sidx].vaddr);
            if page < sstart {
                self.grow_stack(VirtualAddr::from(page))?;
            }
        }

        let idx = match self.vmas.iter().position(|v| v.covers(page)) {
            Some(i) => i,
            None => return Err(MemorySetError::Unmapped),
        };

        let va = VirtualAddr::from(page);
        if self.vmas[idx].is_mapped(page) {
            return Ok(());
        }
        self.map_page_to(idx, va)?;
        Ok(())
    }

    /// 把单个缺失页分配并映射到指定 VMA，并登记进其 `backing`。
    fn map_page_to(&mut self, idx: usize, page: VirtualAddr) -> Result<(), MemorySetError> {
        let perms = self.vmas[idx].perms;
        let mut new_backing = self.alloc_and_map(page, PAGE_SIZE, perms)?;
        self.vmas[idx].backing.append(&mut new_backing);
        Ok(())
    }

    /// 扩展栈：把栈 VMA 的起点下移到 `new_start`，并映射新增的披露范围。
    pub fn grow_stack(&mut self, new_start: VirtualAddr) -> Result<(), MemorySetError> {
        let idx = self
            .vmas
            .iter()
            .position(|v| v.kind == VmaKind::Stack)
            .ok_or(MemorySetError::Unmapped)?;

        let cur_start = usize::from(self.vmas[idx].vaddr);
        let new_start_u = usize::from(new_start);
        if new_start_u >= cur_start {
            return Ok(());
        }

        let growth = cur_start - new_start_u;
        let perms = self.vmas[idx].perms;
        let mut new_backing = self.alloc_and_map(new_start, growth, perms)?;

        let vma = &mut self.vmas[idx];
        vma.vaddr = new_start;
        vma.len += growth;
        vma.backing.append(&mut new_backing);
        Ok(())
    }

    /// 扩展堆：把堆 VMA 的末端上移到 `new_brk`，并映射新增范围。
    ///
    /// 只支持增长；收缩（释放多出的帧）留给调用方在确定不再需要时自行 `unmap` 处理。
    pub fn set_heap_break(&mut self, new_brk: VirtualAddr) -> Result<(), MemorySetError> {
        let idx = self
            .vmas
            .iter()
            .position(|v| v.kind == VmaKind::Heap)
            .ok_or(MemorySetError::Unmapped)?;

        let cur_end = usize::from(self.vmas[idx].vaddr) + self.vmas[idx].len;
        let new_end = usize::from(new_brk);
        if new_end <= cur_end {
            return Ok(());
        }

        let growth = align_up(new_end - cur_end, PAGE_SIZE);
        let map_va = VirtualAddr::from(cur_end);
        let perms = self.vmas[idx].perms;
        let mut new_backing = self.alloc_and_map(map_va, growth, perms)?;

        let vma = &mut self.vmas[idx];
        vma.len += growth;
        vma.backing.append(&mut new_backing);
        Ok(())
    }

    /// 获取本进程地址空间对应的 SATP 寄存器值。
    pub fn satp(&self) -> u64 {
        ADDRESS_SPACE_MANAGER
            .read()
            .satp(self.task_group_id)
            .expect("tgid address space must exist")
    }

    /// 经由地址空间管理器激活本进程的地址空间（写入 SATP 并刷新 TLB）。
    ///
    /// # Safety
    ///
    /// 调用方需保证处理好切换地址空间带来的地址冲突风险。
    pub unsafe fn activate(&self) -> Result<(), MemorySetError> {
        unsafe { ADDRESS_SPACE_MANAGER.read().activate(self.task_group_id) }?;
        Ok(())
    }

    /// 为 `fork` 按写时复制（COW）克隆当前 [`MemorySet`]：
    ///
    /// - 分配新的 `tgid`，在 [`ADDRESS_SPACE_MANAGER`] 中通过 `fork_cow` 复制页表：
    ///   私有可写页在父子双方页表中均标记为 `W=0, COW=1`，共享映射（`MAP_SHARED` 与
    ///   System V 共享内存）保持原权限继续共享同一物理帧；
    /// - 克隆全部 [`Vma`]（其 `backing` 通过 `Arc<Region>` 增加物理帧引用计数），
    ///   并为每个被继承的共享内存段递增 `attach_count`。
    pub fn fork_cow(&mut self) -> Result<Self, MemorySetError> {
        let child_tgid = alloc_task_group_id().ok_or(MemorySetError::IdExhausted)?;
        let shared_ranges: Vec<(usize, usize)> = self
            .vmas
            .iter()
            .filter(|v| v.is_shared())
            .map(|v| (v.start(), v.end()))
            .collect();

        if let Err(e) =
            ADDRESS_SPACE_MANAGER
                .write()
                .fork_cow(self.task_group_id, child_tgid, |va| {
                    shared_ranges.iter().any(|&(s, e)| s <= va && va < e)
                })
        {
            dealloc_task_group_id(child_tgid);
            return Err(MemorySetError::AddressSpace(e));
        }

        let child_vmas = self.vmas.clone();
        for vma in &child_vmas {
            if let VmaKind::SharedMemory(id) = vma.kind {
                crate::ipc::shared_memory::on_fork_attach(id);
            }
        }

        Ok(Self {
            vmas: child_vmas,
            task_group_id: child_tgid,
        })
    }

    /// 尝试按写时复制（COW）处理发生在 `fault_addr` 的写缺页（`STORE_PAGE_FAULT`）。
    ///
    /// - 返回 `Ok(true)`：该页确为 COW 页，已完成就地提权或复制新页并更新页表与 TLB，
    ///   调用方可直接返回用户态重试写指令；
    /// - 返回 `Ok(false)`：该页不是 COW 页（真正的非法写访问或未映射地址）。
    pub fn handle_cow_fault(&mut self, fault_addr: VirtualAddr) -> Result<bool, MemorySetError> {
        let page = usize::from(fault_addr) & !(PAGE_SIZE - 1);
        let page_va = VirtualAddr::from(page);

        // 先检查页表项是否有效且带 COW 标志，并取出旧物理页号。
        let old_pa = {
            let mgr = ADDRESS_SPACE_MANAGER.read();
            let Some(aspace) = mgr.user(self.task_group_id) else {
                return Err(MemorySetError::AddressSpace(AddressSpaceError::NotFound));
            };
            let Some(pte) = aspace.pte(page_va) else {
                return Ok(false);
            };
            if !pte.valid() || !pte.cow() {
                return Ok(false);
            }
            let mut pa = PhysicalAddr::new();
            pa.set_ppn(pte.ppn() as usize);
            pa
        };

        let Some(vma) = self.vmas.iter_mut().find(|v| v.covers(page)) else {
            return Ok(false);
        };

        // 若该页恰好由独占的 4 KiB `Arc<Region>`（强引用计数为 1）承载，直接就地恢复写权限。
        let exact_idx = vma
            .backing
            .iter()
            .position(|mr| usize::from(mr.vaddr) == page && mr.region.byte_size() == PAGE_SIZE);
        if let Some(idx) = exact_idx
            && Arc::strong_count(&vma.backing[idx].region) == 1
        {
            ADDRESS_SPACE_MANAGER
                .write()
                .resolve_cow(self.task_group_id, page_va, None)?;
            return Ok(true);
        }

        // 否则分配新的 4 KiB 物理页，复制旧页内容，并重映射为独占可写页。
        let new_region =
            Arc::new(Region::try_new(0).ok_or(MemorySetError::Alloc(AllocError::OutOfMemory))?);
        let new_pa = new_region.physical_addr();
        unsafe {
            ptr::copy_nonoverlapping(
                old_pa.to_virtual_addr().as_ptr::<u8>(),
                new_region.as_mut_ptr::<u8>(),
                PAGE_SIZE,
            );
        }

        ADDRESS_SPACE_MANAGER
            .write()
            .resolve_cow(self.task_group_id, page_va, Some(new_pa))?;

        let mapped = MappedRegion {
            region: new_region,
            vaddr: page_va,
        };
        if let Some(idx) = exact_idx {
            vma.backing[idx] = mapped;
        } else {
            vma.backing.push(mapped);
        }

        Ok(true)
    }

    /// 用新加载的 `other` 原地替换当前 [`MemorySet`] 的地址空间与 VMA，保留原有的 `self.task_group_id`。
    ///
    /// 用于 `execve`：先回写旧共享文件映射并分离所有已附着的共享内存段，
    /// 再替换页表与 VMA，避免在任务存活期间释放原 `tgid` 导致后续复用冲突。
    pub fn replace_with(&mut self, mut other: MemorySet) {
        let old_vmas = core::mem::take(&mut self.vmas);
        let pid = self.task_group_id.0;
        for vma in &old_vmas {
            let _ = sync_vma_range(vma, vma.start(), vma.end());
            if let VmaKind::SharedMemory(id) = vma.kind {
                crate::ipc::shared_memory::on_detach(id, pid);
            }
        }
        ADDRESS_SPACE_MANAGER
            .write()
            .replace(self.task_group_id, other.task_group_id);
        self.vmas = core::mem::take(&mut other.vmas);
        dealloc_task_group_id(other.task_group_id);
        core::mem::forget(other);
    }
}

impl Drop for MemorySet {
    /// teardown：回写共享文件映射、分离已附着的共享内存段，并交给管理器释放本进程
    /// 地址空间的全部页表；`vmas` 随后析构，归还所有后备物理帧。
    fn drop(&mut self) {
        let pid = self.task_group_id.0;
        let mut detached_shms = Vec::new();
        for vma in &self.vmas {
            let _ = sync_vma_range(vma, vma.start(), vma.end());
            if let VmaKind::SharedMemory(id) = vma.kind {
                detached_shms.push(id);
            }
        }
        ADDRESS_SPACE_MANAGER.write().dealloc(self.task_group_id);
        dealloc_task_group_id(self.task_group_id);
        for id in detached_shms {
            crate::ipc::shared_memory::on_detach(id, pid);
        }
    }
}
