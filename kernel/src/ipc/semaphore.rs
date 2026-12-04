//! System V 信号量集合（`semget` / `semop` / `semctl`）。
//!
//! # 设计说明
//!
//! - 全局状态统一收敛到 [`SemaphoreTable`]，使用 [`DashMap`] 分片并发存储 `key_map`
//!   与 `sets`，并以独立自旋锁保护 `id_alloc`；创建路径严格遵守 `key_map -> id_alloc / sets`
//!   锁序，删除路径使用 `Entry` + `remove_if` 消除 TOCTOU 与 ABA 竞态，不同信号量集合的
//!   操作互不阻塞。
//! - 每个信号量集合（[`SemaphoreSet`]）维护一组 [`Semaphore`]、[`SemaphoreStat`] 元数据
//!   以及按 `(pid, index)` 索引的 `SEM_UNDO` 调整表；`semop` 采用两阶段校验提交，保证整批
//!   操作严格满足全有或全无（all-or-nothing）原子性。
//! - 权限校验基于 [`IpcPermissions`] 与 [`Credential`]；由于当前调度器尚未接入阻塞等待队列，
//!   当信号量值不足（`delta < 0`）或未归零（`delta == 0`）时返回 `EAGAIN`。

use alloc::{collections::BTreeMap, vec, vec::Vec};

use goethite_abi::{PosixErrno, SyscallResult};
use goethite_dashmap::{DashMap, Entry};
use goethite_id_alloc::IdAlloc;
use goethite_macros::{Id, lazy};
use goethite_riscv64::registers::csr::Time;
use goethite_sync::SpinLock;

use crate::{
    ipc::{IPC_PRIVATE, IpcFlags, IpcPermissions, IpcPermissionsExt},
    proc::{
        CURRENT_TASK,
        credential::{Credential, Gid, Uid},
        schedule::SCHEDULER,
    },
};

/// 系统允许同时存在的最大信号量集合数量（对应 Linux `SEMMNI`）。
pub const MAX_SEMAPHORE_SETS: usize = 1024;

/// 单个信号量集合允许包含的最大信号量个数（对应 Linux `SEMMSL`）。
pub const MAX_SEMAPHORES_PER_SET: usize = 250;

/// 单次 `semop` 允许携带的最大操作数（对应 Linux `SEMOPM`）。
pub const MAX_SEMAPHORE_OPS: usize = 500;

/// 单个信号量允许的最大计数值（对应 Linux `SEMVMX`，即 `i16::MAX`）。
pub const MAX_SEMAPHORE_VALUE: u16 = i16::MAX as u16;

/// 信号量集合标识符（对应 System V `semid`）。
#[derive(Id)]
pub struct SemaphoreId(pub usize);

impl SemaphoreId {
    /// 返回底层整数 ID。
    #[inline]
    pub const fn into_usize(self) -> usize {
        self.0
    }
}

/// System V 信号量集合元数据与统计信息（对应 Linux `struct semid_ds`）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SemaphoreStat {
    /// 所有权与权限位（`ipc_perm`）。
    pub permissions: IpcPermissions,
    /// 最近一次成功 `semop` 的时间戳（`sem_otime`）。
    pub last_op_time: u64,
    /// 集合创建或最近一次 `IPC_SET` / `SETVAL` / `SETALL` 的时间戳（`sem_ctime`）。
    pub change_time: u64,
    /// 集合中的信号量个数（`sem_nsems`）。
    pub count: usize,
}

/// `semctl(IPC_SET)` 可修改的属性集合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemaphoreAttrs {
    /// 新属主 UID。
    pub uid: Uid,
    /// 新属组 GID。
    pub gid: Gid,
    /// 新权限位（仅取低 9 位 `0o777`）。
    pub mode: u16,
}

impl From<&SemaphoreStat> for SemaphoreAttrs {
    #[inline]
    fn from(ds: &SemaphoreStat) -> Self {
        Self {
            uid: Uid(ds.permissions.uid),
            gid: Gid(ds.permissions.gid),
            mode: ds.permissions.mode,
        }
    }
}

/// 单项信号量操作描述（对应 System V `struct sembuf`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemaphoreOp {
    /// 目标信号量在集合中的下标（0-based，`sem_num`）。
    pub index: usize,
    /// 增减量（`sem_op`）：
    /// - `> 0`：释放（加值）；
    /// - `< 0`：获取（减值，若当前值小于 `|delta|` 则无法完成）；
    /// - `== 0`：等待归零（仅当当前值为 0 时通过）。
    pub delta: i16,
    /// 是否非阻塞（对应 `IPC_NOWAIT`）。
    pub no_wait: bool,
    /// 是否在进程退出时自动回滚本次修改（对应 `SEM_UNDO`）。
    pub undo: bool,
}

impl SemaphoreOp {
    /// 构造一项通用信号量操作。
    #[inline]
    pub const fn new(index: usize, delta: i16) -> Self {
        Self {
            index,
            delta,
            no_wait: false,
            undo: false,
        }
    }

    /// 构造对第 `index` 个信号量的单次获取操作（P 操作，`delta = -1`）。
    #[inline]
    pub const fn acquire(index: usize) -> Self {
        Self::new(index, -1)
    }

    /// 构造对第 `index` 个信号量的单次释放操作（V 操作，`delta = +1`）。
    #[inline]
    pub const fn release(index: usize) -> Self {
        Self::new(index, 1)
    }

    /// 构造对第 `index` 个信号量的等零操作（`delta = 0`）。
    #[inline]
    pub const fn wait_zero(index: usize) -> Self {
        Self::new(index, 0)
    }

    /// 设置非阻塞标志（`IPC_NOWAIT`）。
    #[inline]
    pub const fn with_no_wait(mut self, no_wait: bool) -> Self {
        self.no_wait = no_wait;
        self
    }

    /// 设置退出回滚标志（`SEM_UNDO`）。
    #[inline]
    pub const fn with_undo(mut self, undo: bool) -> Self {
        self.undo = undo;
        self
    }
}

/// `semctl` 控制命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SemaphoreCommand {
    /// 读取集合状态快照（对应 `IPC_STAT`）。
    Stat,
    /// 修改集合属主与权限（对应 `IPC_SET`）。
    Set(SemaphoreAttrs),
    /// 删除信号量集合并释放其 ID 与键映射（对应 `IPC_RMID`）。
    Remove,
    /// 获取单个信号量的当前值（对应 `GETVAL`）。
    GetVal(usize),
    /// 设置单个信号量的值并清空该信号量的 `SEM_UNDO` 调整记录（对应 `SETVAL`）。
    SetVal { index: usize, value: u16 },
    /// 获取集合中全部信号量的当前值（对应 `GETALL`）。
    GetAll,
    /// 批量设置集合中全部信号量的值并清空所有 `SEM_UNDO` 调整记录（对应 `SETALL`）。
    SetAll(Vec<u16>),
    /// 获取最近一次操作指定信号量的进程 ID（对应 `GETPID`）。
    GetPid(usize),
    /// 获取等待指定信号量值增加的进程数（对应 `GETNCNT`）。
    GetWaitPositiveCount(usize),
    /// 获取等待指定信号量值归零的进程数（对应 `GETZCNT`）。
    GetWaitZeroCount(usize),
}

/// `semctl` 控制操作的返回结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SemaphoreControlResult {
    /// 无返回值（`IPC_SET` / `IPC_RMID` / `SETVAL` / `SETALL`）。
    Unit,
    /// 集合状态快照（`IPC_STAT`）。
    Stat(SemaphoreStat),
    /// 单个信号量的计数值（`GETVAL`）。
    Value(u16),
    /// 集合中全部信号量的计数值（`GETALL`）。
    Values(Vec<u16>),
    /// 进程 ID 或等待者计数（`GETPID` / `GETNCNT` / `GETZCNT`）。
    Count(usize),
}

/// 信号量集合中的单个信号量条目。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Semaphore {
    /// 当前信号量计数值（非负，上限为 [`MAX_SEMAPHORE_VALUE`]）。
    pub value: u16,
    /// 最近一次操作该信号量的进程 ID（`sempid`）。
    pub last_pid: usize,
    /// 当前等待该信号量值增加的进程数（`semncnt`）。
    pub wait_positive_count: usize,
    /// 当前等待该信号量值归零的进程数（`semzcnt`）。
    pub wait_zero_count: usize,
}

/// 单个 System V 信号量集合实例。
#[derive(Debug)]
pub struct SemaphoreSet {
    semaphores: Vec<Semaphore>,
    meta: SemaphoreStat,
    /// 按 `(pid, sem_index)` 记录的 `SEM_UNDO` 净调整量（`semadj`）。
    undo_entries: BTreeMap<(usize, usize), i32>,
}

impl SemaphoreSet {
    /// 创建包含 `count` 个初始值为 0 的信号量集合。
    pub fn new(key: usize, count: usize, cred: &Credential, mode: u16, now: u64) -> Self {
        Self {
            semaphores: vec![Semaphore::default(); count],
            meta: SemaphoreStat {
                permissions: IpcPermissions::from_credential(key, cred, mode),
                last_op_time: 0,
                change_time: now,
                count,
            },
            undo_entries: BTreeMap::new(),
        }
    }

    /// 返回当前信号量集合的元数据快照。
    #[inline]
    pub const fn stat(&self) -> SemaphoreStat {
        self.meta
    }

    /// 返回集合中的信号量个数。
    #[inline]
    pub fn len(&self) -> usize {
        self.semaphores.len()
    }

    /// 返回集合是否为空。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.semaphores.is_empty()
    }

    /// 获取指定下标信号量的快照。
    #[inline]
    pub fn get(&self, index: usize) -> Option<Semaphore> {
        self.semaphores.get(index).copied()
    }

    /// 原子执行一批信号量操作（对应 `semop(2)`）。
    ///
    /// 采用两阶段校验与提交：任意一项不满足条件或溢出时整体失败且不修改任何状态。
    ///
    /// 校验规则：
    /// - `ops` 为空返回 `EINVAL`，超过 [`MAX_SEMAPHORE_OPS`] 返回 `E2BIG`；
    /// - 任意 `op.index >= self.len()` 返回 `EFBIG`；
    /// - 释放后超过 [`MAX_SEMAPHORE_VALUE`] 或 `SEM_UNDO` 调整量越界返回 `ERANGE`；
    /// - 获取时余量不足或等零时值非零返回 `EAGAIN`。
    pub fn operate(&mut self, ops: &[SemaphoreOp], pid: usize, now: u64) -> SyscallResult<()> {
        if ops.is_empty() {
            return Err(PosixErrno::EINVAL);
        }
        if ops.len() > MAX_SEMAPHORE_OPS {
            return Err(PosixErrno::E2BIG);
        }
        for op in ops {
            if op.index >= self.semaphores.len() {
                return Err(PosixErrno::EFBIG);
            }
        }

        let mut values: Vec<u16> = self.semaphores.iter().map(|s| s.value).collect();
        let mut staged_undo: BTreeMap<usize, i32> = BTreeMap::new();

        for op in ops {
            if op.delta > 0 {
                let next = u32::from(values[op.index]) + (op.delta as u32);
                if next > u32::from(MAX_SEMAPHORE_VALUE) {
                    return Err(PosixErrno::ERANGE);
                }
                values[op.index] = next as u16;
            } else if op.delta < 0 {
                let need = op.delta.unsigned_abs();
                if values[op.index] < need {
                    return Err(PosixErrno::EAGAIN);
                }
                values[op.index] -= need;
            } else if values[op.index] != 0 {
                return Err(PosixErrno::EAGAIN);
            }

            if op.undo && op.delta != 0 {
                let current_adj = staged_undo.get(&op.index).copied().unwrap_or_else(|| {
                    self.undo_entries
                        .get(&(pid, op.index))
                        .copied()
                        .unwrap_or(0)
                });
                let next_adj = current_adj - i32::from(op.delta);
                if next_adj.unsigned_abs() > u32::from(MAX_SEMAPHORE_VALUE) {
                    return Err(PosixErrno::ERANGE);
                }
                staged_undo.insert(op.index, next_adj);
            }
        }

        for (sem, val) in self.semaphores.iter_mut().zip(values) {
            sem.value = val;
        }
        for op in ops {
            self.semaphores[op.index].last_pid = pid;
        }
        for (index, adj) in staged_undo {
            if adj == 0 {
                self.undo_entries.remove(&(pid, index));
            } else {
                self.undo_entries.insert((pid, index), adj);
            }
        }
        self.meta.last_op_time = now;
        Ok(())
    }

    /// 设置单个信号量的计数值并清空该信号量的所有 `SEM_UNDO` 调整记录。
    pub fn set_val(&mut self, index: usize, value: u16, pid: usize, now: u64) -> SyscallResult<()> {
        let sem = self.semaphores.get_mut(index).ok_or(PosixErrno::EINVAL)?;
        if value > MAX_SEMAPHORE_VALUE {
            return Err(PosixErrno::ERANGE);
        }
        sem.value = value;
        sem.last_pid = pid;
        self.undo_entries.retain(|&(_, idx), _| idx != index);
        self.meta.change_time = now;
        Ok(())
    }

    /// 批量设置集合内所有信号量的计数值并清空全部 `SEM_UNDO` 调整记录。
    pub fn set_all(&mut self, values: &[u16], pid: usize, now: u64) -> SyscallResult<()> {
        if values.len() != self.semaphores.len() {
            return Err(PosixErrno::EINVAL);
        }
        if values.iter().any(|&v| v > MAX_SEMAPHORE_VALUE) {
            return Err(PosixErrno::ERANGE);
        }
        for (sem, &val) in self.semaphores.iter_mut().zip(values) {
            sem.value = val;
            sem.last_pid = pid;
        }
        self.undo_entries.clear();
        self.meta.change_time = now;
        Ok(())
    }

    /// 进程退出时应用并清除其在本集合中的所有 `SEM_UNDO` 调整量。
    pub fn undo_process(&mut self, pid: usize, now: u64) {
        let adjustments: Vec<(usize, i32)> = self
            .undo_entries
            .range((pid, 0)..=(pid, usize::MAX))
            .map(|(&(_, idx), &adj)| (idx, adj))
            .collect();

        if adjustments.is_empty() {
            return;
        }

        for &(index, adj) in &adjustments {
            self.undo_entries.remove(&(pid, index));
            if let Some(sem) = self.semaphores.get_mut(index) {
                let adjusted =
                    (i32::from(sem.value) + adj).clamp(0, i32::from(MAX_SEMAPHORE_VALUE)) as u16;
                sem.value = adjusted;
                sem.last_pid = pid;
            }
        }
        self.meta.last_op_time = now;
    }
}

/// 全局信号量集合注册表，统一管理 ID 分配、键映射与集合实例。
pub struct SemaphoreTable {
    id_alloc: SpinLock<IdAlloc<SemaphoreId>>,
    key_map: DashMap<usize, SemaphoreId>,
    sets: DashMap<SemaphoreId, SemaphoreSet>,
}

impl SemaphoreTable {
    /// 创建空信号量注册表，ID 分配范围为 `[0, MAX_SEMAPHORE_SETS)`。
    pub fn new() -> Self {
        let id_alloc = IdAlloc::from_range(SemaphoreId(0)..SemaphoreId(MAX_SEMAPHORE_SETS))
            .expect("semaphore id range must be valid");
        Self {
            id_alloc: SpinLock::new(id_alloc),
            key_map: DashMap::new(),
            sets: DashMap::new(),
        }
    }

    /// 当前已创建的信号量集合总数。
    #[inline]
    pub fn len(&self) -> usize {
        self.sets.len()
    }

    /// 当前是否没有任何信号量集合。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    /// 判断给定 [`SemaphoreId`] 是否存在。
    #[inline]
    pub fn contains(&self, id: SemaphoreId) -> bool {
        self.sets.contains_key(&id)
    }

    /// 获取或创建信号量集合（对应 `semget(2)`）。
    ///
    /// - `key == IPC_PRIVATE`：总是创建新的私有信号量集合，要求 `1 <= count <= MAX_SEMAPHORES_PER_SET`；
    /// - `key` 已存在：
    ///   - 同时置位 `IPC_CREAT` 与 `IPC_EXCL` 时返回 `EEXIST`；
    ///   - 若 `count > 现有集合长度` 返回 `EINVAL`（`count == 0` 表示沿用现有长度）；
    ///   - 校验调用者是否满足 `flags.mode()` 请求的读写权限，否则返回 `EACCES`；
    /// - `key` 不存在：
    ///   - 未置位 `IPC_CREAT` 时返回 `ENOENT`；
    ///   - `count == 0` 或超过 [`MAX_SEMAPHORES_PER_SET`] 返回 `EINVAL`；
    ///   - ID 耗尽时返回 `ENOSPC`。
    pub fn get(
        &self,
        key: usize,
        count: usize,
        flags: IpcFlags,
        cred: &Credential,
        now: u64,
    ) -> SyscallResult<SemaphoreId> {
        let mode = flags.mode() as u16;

        if key == IPC_PRIVATE {
            if count == 0 || count > MAX_SEMAPHORES_PER_SET {
                return Err(PosixErrno::EINVAL);
            }
            let id = self.id_alloc.lock().alloc().ok_or(PosixErrno::ENOSPC)?;
            self.sets
                .insert(id, SemaphoreSet::new(IPC_PRIVATE, count, cred, mode, now));
            return Ok(id);
        }

        match self.key_map.entry(key) {
            Entry::Occupied(occ) => {
                if flags.create() && flags.exclusive() {
                    return Err(PosixErrno::EEXIST);
                }
                let id = *occ.get();
                drop(occ);
                let set = self.sets.get(&id).ok_or(PosixErrno::ENOENT)?;
                if count > set.len() {
                    return Err(PosixErrno::EINVAL);
                }
                if !set.meta.permissions.check_mode(cred, mode) {
                    return Err(PosixErrno::EACCES);
                }
                Ok(id)
            }
            Entry::Vacant(vac) => {
                if !flags.create() {
                    return Err(PosixErrno::ENOENT);
                }
                if count == 0 || count > MAX_SEMAPHORES_PER_SET {
                    return Err(PosixErrno::EINVAL);
                }
                let id = self.id_alloc.lock().alloc().ok_or(PosixErrno::ENOSPC)?;
                self.sets
                    .insert(id, SemaphoreSet::new(key, count, cred, mode, now));
                vac.insert(id);
                Ok(id)
            }
        }
    }

    /// 对指定信号量集合原子执行一批操作（对应 `semop(2)`）。
    ///
    /// 权限规则按 Linux `ipc/sem.c`：
    /// - 存在 `delta != 0` 的操作需要写（修改）权限；
    /// - 存在 `delta == 0` 的操作需要读权限。
    pub fn operate(
        &self,
        id: SemaphoreId,
        ops: &[SemaphoreOp],
        cred: &Credential,
        pid: usize,
        now: u64,
    ) -> SyscallResult<()> {
        if ops.is_empty() {
            return Err(PosixErrno::EINVAL);
        }
        if ops.len() > MAX_SEMAPHORE_OPS {
            return Err(PosixErrno::E2BIG);
        }

        let need_write = ops.iter().any(|op| op.delta != 0);
        let need_read = ops.iter().any(|op| op.delta == 0);

        let mut set = self.sets.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
        if need_write && !set.meta.permissions.can_write(cred) {
            return Err(PosixErrno::EACCES);
        }
        if need_read && !set.meta.permissions.can_read(cred) {
            return Err(PosixErrno::EACCES);
        }
        set.operate(ops, pid, now)
    }

    /// 对指定信号量集合执行控制操作（对应 `semctl(2)`）。
    pub fn control(
        &self,
        id: SemaphoreId,
        cmd: SemaphoreCommand,
        cred: &Credential,
        pid: usize,
        now: u64,
    ) -> SyscallResult<SemaphoreControlResult> {
        match cmd {
            SemaphoreCommand::Stat => {
                let set = self.sets.get(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_read(cred) {
                    return Err(PosixErrno::EACCES);
                }
                Ok(SemaphoreControlResult::Stat(set.stat()))
            }
            SemaphoreCommand::Set(attr) => {
                let mut set = self.sets.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_admin(cred) {
                    return Err(PosixErrno::EPERM);
                }
                set.meta.permissions.uid = attr.uid.0;
                set.meta.permissions.gid = attr.gid.0;
                set.meta.permissions.mode = attr.mode & 0o777;
                set.meta.change_time = now;
                Ok(SemaphoreControlResult::Unit)
            }
            SemaphoreCommand::Remove => {
                let removed = match self.sets.entry(id) {
                    Entry::Vacant(_) => return Err(PosixErrno::EINVAL),
                    Entry::Occupied(occ) => {
                        if !occ.get().meta.permissions.can_admin(cred) {
                            return Err(PosixErrno::EPERM);
                        }
                        occ.remove()
                    }
                };
                if removed.meta.permissions.key != IPC_PRIVATE {
                    self.key_map
                        .remove_if(&removed.meta.permissions.key, |_, &mapped_id| {
                            mapped_id == id
                        });
                }
                let _ = self.id_alloc.lock().dealloc(id);
                Ok(SemaphoreControlResult::Unit)
            }
            SemaphoreCommand::GetVal(index) => {
                let set = self.sets.get(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_read(cred) {
                    return Err(PosixErrno::EACCES);
                }
                let sem = set.get(index).ok_or(PosixErrno::EINVAL)?;
                Ok(SemaphoreControlResult::Value(sem.value))
            }
            SemaphoreCommand::SetVal { index, value } => {
                let mut set = self.sets.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_write(cred) {
                    return Err(PosixErrno::EACCES);
                }
                set.set_val(index, value, pid, now)?;
                Ok(SemaphoreControlResult::Unit)
            }
            SemaphoreCommand::GetAll => {
                let set = self.sets.get(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_read(cred) {
                    return Err(PosixErrno::EACCES);
                }
                let values = set.semaphores.iter().map(|s| s.value).collect();
                Ok(SemaphoreControlResult::Values(values))
            }
            SemaphoreCommand::SetAll(values) => {
                let mut set = self.sets.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_write(cred) {
                    return Err(PosixErrno::EACCES);
                }
                set.set_all(&values, pid, now)?;
                Ok(SemaphoreControlResult::Unit)
            }
            SemaphoreCommand::GetPid(index) => {
                let set = self.sets.get(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_read(cred) {
                    return Err(PosixErrno::EACCES);
                }
                let sem = set.get(index).ok_or(PosixErrno::EINVAL)?;
                Ok(SemaphoreControlResult::Count(sem.last_pid))
            }
            SemaphoreCommand::GetWaitPositiveCount(index) => {
                let set = self.sets.get(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_read(cred) {
                    return Err(PosixErrno::EACCES);
                }
                let sem = set.get(index).ok_or(PosixErrno::EINVAL)?;
                Ok(SemaphoreControlResult::Count(sem.wait_positive_count))
            }
            SemaphoreCommand::GetWaitZeroCount(index) => {
                let set = self.sets.get(&id).ok_or(PosixErrno::EINVAL)?;
                if !set.meta.permissions.can_read(cred) {
                    return Err(PosixErrno::EACCES);
                }
                let sem = set.get(index).ok_or(PosixErrno::EINVAL)?;
                Ok(SemaphoreControlResult::Count(sem.wait_zero_count))
            }
        }
    }

    /// 进程退出时清理其在所有信号量集合中残留的 `SEM_UNDO` 调整记录。
    pub fn cleanup_process(&self, pid: usize, now: u64) {
        for mut entry in self.sets.iter_mut() {
            entry.value_mut().undo_process(pid, now);
        }
    }
}

impl Default for SemaphoreTable {
    fn default() -> Self {
        Self::new()
    }
}

/// 内核全局信号量集合注册表。
#[lazy]
pub static SEMAPHORES: SemaphoreTable = SemaphoreTable::new();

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

/// 获取或创建 System V 信号量集合（对应 `semget(2)`）。
pub fn open_semaphore(key: usize, count: usize, flags: IpcFlags) -> SyscallResult<SemaphoreId> {
    let (cred, _) = current_caller();
    let now = Time::read();
    SEMAPHORES.get(key, count, flags, &cred, now)
}

/// 对指定信号量集合原子执行一批操作（对应 `semop(2)`）。
pub fn operate_semaphore(id: SemaphoreId, ops: &[SemaphoreOp]) -> SyscallResult<()> {
    let (cred, pid) = current_caller();
    let now = Time::read();
    SEMAPHORES.operate(id, ops, &cred, pid, now)
}

/// 对指定信号量集合执行控制操作（对应 `semctl(2)`）。
pub fn control_semaphore(
    id: SemaphoreId,
    cmd: SemaphoreCommand,
) -> SyscallResult<SemaphoreControlResult> {
    let (cred, pid) = current_caller();
    let now = Time::read();
    SEMAPHORES.control(id, cmd, &cred, pid, now)
}

/// 进程退出时回滚并清除该进程在所有信号量集合中的 `SEM_UNDO` 调整量。
pub fn cleanup_process_semaphores(pid: usize) {
    let now = Time::read();
    SEMAPHORES.cleanup_process(pid, now);
}
