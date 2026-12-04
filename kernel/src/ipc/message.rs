//! System V 消息队列（`msgget` / `msgsnd` / `msgrcv` / `msgctl`）。
//!
//! # 设计说明
//!
//! - 全局状态统一收敛到 [`MessageQueueTable`]，使用 [`DashMap`] 分片并发存储 `key_map`
//!   与 `queues`，并以独立自旋锁保护 `id_alloc`；创建路径严格遵守 `key_map -> id_alloc / queues`
//!   锁序，删除路径使用 `Entry` + `remove_if` 消除 TOCTOU 与 ABA 竞态，不同队列的收发互不阻塞。
//! - 每个消息队列（[`MessageQueue`]）内部使用 [`VecDeque`] 存放消息，实现 FIFO 的 O(1)
//!   出队，并维护 [`MessageQueueStat`] 元数据（权限、字节配额、消息计数、最近收发 PID 与时间戳）。
//! - 权限校验基于 [`IpcPermissions`] 与 [`Credential`]；由于当前调度器尚未接入阻塞等待队列，
//!   队列已满（`msgsnd`）或无匹配消息（`msgrcv` 未置 `IPC_NOWAIT`）时返回 `EAGAIN`，
//!   置 `IPC_NOWAIT` 的 `msgrcv` 按 POSIX 返回 `ENOMSG`。

use alloc::{collections::VecDeque, vec::Vec};

pub use goethite_abi::{MessageFlags, MessageQueueStat};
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

/// 系统允许同时存在的最大消息队列数量（对应 Linux `MAX_MESSAGE_QUEUES`）。
pub const MAX_MESSAGE_QUEUES: usize = 1024;

/// 单条消息允许的最大负载字节数（对应 Linux `MAX_MESSAGE_SIZE`，默认 8 KiB）。
pub const MAX_MESSAGE_SIZE: usize = 8192;

/// 单个消息队列默认的字节容量上限（对应 Linux `DEFAULT_QUEUE_MAX_BYTES`，默认 16 KiB）。
pub const DEFAULT_QUEUE_MAX_BYTES: usize = 16384;

/// 消息队列标识符（对应 System V `msqid`）。
#[derive(Id)]
pub struct MessageId(pub usize);

impl MessageId {
    /// 返回底层整数 ID。
    #[inline]
    pub const fn into_usize(self) -> usize {
        self.0
    }
}

/// 单条 System V 消息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// 消息类型（System V 规定必须严格大于 0）。
    pub message_type: i64,
    /// 消息负载字节（长度不得超过 [`MAX_MESSAGE_SIZE`]）。
    pub payload: Vec<u8>,
}

impl Message {
    /// 构造并校验一条消息。
    ///
    /// 当 `message_type <= 0` 或 `payload.len() > MAX_MESSAGE_SIZE` 时返回 `EINVAL`。
    pub fn new(message_type: i64, payload: Vec<u8>) -> SyscallResult<Self> {
        if message_type <= 0 || payload.len() > MAX_MESSAGE_SIZE {
            return Err(PosixErrno::EINVAL);
        }
        Ok(Self {
            message_type,
            payload,
        })
    }

    /// 返回消息负载字节长度。
    #[inline]
    pub fn len(&self) -> usize {
        self.payload.len()
    }

    /// 返回消息负载是否为空。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }
}

/// `msgctl(IPC_SET)` 可修改的属性集合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageQueueAttrs {
    /// 新属主 UID。
    pub uid: Uid,
    /// 新属组 GID。
    pub gid: Gid,
    /// 新权限位（仅取低 9 位 `0o777`）。
    pub mode: u16,
    /// 新的字节容量上限（非特权进程不得将其提高到 [`DEFAULT_QUEUE_MAX_BYTES`] 以上）。
    pub max_bytes: usize,
}

impl From<&MessageQueueStat> for MessageQueueAttrs {
    #[inline]
    fn from(ds: &MessageQueueStat) -> Self {
        Self {
            uid: Uid(ds.permissions.uid),
            gid: Gid(ds.permissions.gid),
            mode: ds.permissions.mode,
            max_bytes: ds.max_bytes,
        }
    }
}

/// `msgctl` 控制命令。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageQueueCommand {
    /// 读取队列状态快照（对应 `IPC_STAT`）。
    Stat,
    /// 修改队列属主、权限与容量上限（对应 `IPC_SET`）。
    Set(MessageQueueAttrs),
    /// 删除队列并释放其 ID 与键映射（对应 `IPC_RMID`）。
    Remove,
}

/// 单个消息队列实例。
#[derive(Debug)]
pub struct MessageQueue {
    messages: VecDeque<Message>,
    meta: MessageQueueStat,
}

impl MessageQueue {
    /// 创建空消息队列，默认容量上限为 [`DEFAULT_QUEUE_MAX_BYTES`]。
    pub fn new(key: usize, cred: &Credential, mode: u16, now: u64) -> Self {
        Self {
            messages: VecDeque::new(),
            meta: MessageQueueStat {
                permissions: IpcPermissions::from_credential(key, cred, mode),
                last_send_time: 0,
                last_recv_time: 0,
                change_time: now,
                current_bytes: 0,
                message_count: 0,
                max_bytes: DEFAULT_QUEUE_MAX_BYTES,
                last_send_pid: 0,
                last_recv_pid: 0,
            },
        }
    }

    /// 返回当前队列的元数据快照。
    #[inline]
    pub const fn stat(&self) -> MessageQueueStat {
        self.meta
    }

    /// 返回当前队列中的消息条数。
    #[inline]
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// 返回队列是否为空。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// 返回当前已占用的总字节数。
    #[inline]
    pub const fn current_bytes(&self) -> usize {
        self.meta.current_bytes
    }

    /// 返回队列最大字节容量上限。
    #[inline]
    pub const fn max_bytes(&self) -> usize {
        self.meta.max_bytes
    }

    /// 向队尾推入一条消息并更新统计信息。
    ///
    /// 校验规则：
    /// - `message_type <= 0` 或 `payload.len() > MAX_MESSAGE_SIZE` 返回 `EINVAL`；
    /// - 字节数超出 `max_bytes`，或消息条数已达到 `max_bytes`（防止大量 0 字节消息耗尽内存）
    ///   返回 `EAGAIN`。
    pub fn push(&mut self, message: Message, pid: usize, now: u64) -> SyscallResult<()> {
        if message.message_type <= 0 || message.payload.len() > MAX_MESSAGE_SIZE {
            return Err(PosixErrno::EINVAL);
        }

        let msg_len = message.payload.len();
        let new_bytes = self
            .meta
            .current_bytes
            .checked_add(msg_len)
            .ok_or(PosixErrno::EAGAIN)?;
        let new_count = self
            .meta
            .message_count
            .checked_add(1)
            .ok_or(PosixErrno::EAGAIN)?;

        if new_bytes > self.meta.max_bytes || new_count > self.meta.max_bytes {
            return Err(PosixErrno::EAGAIN);
        }

        self.messages.push_back(message);
        self.meta.current_bytes = new_bytes;
        self.meta.message_count = new_count;
        self.meta.last_send_pid = pid;
        self.meta.last_send_time = now;
        Ok(())
    }

    /// 按 System V `msgrcv(2)` 语义从队列接收（或复制）一条消息。
    ///
    /// - `MSG_COPY`：非破坏性复制第 `message_type`（0-based）条消息；必须同时置位 `IPC_NOWAIT`
    ///   且不得与 `MSG_EXCEPT` 共用，`message_type < 0` 返回 `EINVAL`。不更新 `rtime` / `lrpid`。
    /// - `message_type == 0`：按 FIFO 取出队首第一条消息。
    /// - `message_type > 0`：取出第一条 `message_type == message_type` 的消息；若置位 `MSG_EXCEPT`，
    ///   则取出第一条 `message_type != message_type` 的消息。
    /// - `message_type < 0`：取出所有满足 `message_type <= |message_type|` 的消息中 `message_type` 最小
    ///   且最早入队的那一条。
    /// - 若匹配消息负载长度大于 `max_size`：
    ///   - 置位 `MSG_NOERROR` 时截断至 `max_size`；
    ///   - 否则返回 `E2BIG`，且保留消息在队列中不移除。
    pub fn receive(
        &mut self,
        max_size: usize,
        message_type: i64,
        flags: MessageFlags,
        pid: usize,
        now: u64,
    ) -> SyscallResult<Message> {
        if flags.copy() {
            if !flags.no_wait() || flags.except() || message_type < 0 {
                return Err(PosixErrno::EINVAL);
            }
            let idx = message_type as usize;
            let msg = self.messages.get(idx).ok_or(PosixErrno::ENOMSG)?;
            if msg.payload.len() > max_size && !flags.no_error() {
                return Err(PosixErrno::E2BIG);
            }
            let mut copied = msg.clone();
            if copied.payload.len() > max_size {
                copied.payload.truncate(max_size);
            }
            return Ok(copied);
        }

        let idx = self
            .find_match(message_type, flags.except())
            .ok_or_else(|| {
                if flags.no_wait() {
                    PosixErrno::ENOMSG
                } else {
                    PosixErrno::EAGAIN
                }
            })?;

        if self.messages[idx].payload.len() > max_size && !flags.no_error() {
            return Err(PosixErrno::E2BIG);
        }

        let mut msg = self
            .messages
            .remove(idx)
            .expect("matched message index must exist");
        self.meta.current_bytes -= msg.payload.len();
        self.meta.message_count -= 1;
        self.meta.last_recv_pid = pid;
        self.meta.last_recv_time = now;

        if msg.payload.len() > max_size {
            msg.payload.truncate(max_size);
        }
        Ok(msg)
    }

    /// 查找符合 `message_type` 与 `except` 条件的目标消息下标。
    fn find_match(&self, message_type: i64, except: bool) -> Option<usize> {
        if message_type == 0 {
            (!self.messages.is_empty()).then_some(0)
        } else if message_type > 0 {
            if except {
                self.messages
                    .iter()
                    .position(|m| m.message_type != message_type)
            } else {
                self.messages
                    .iter()
                    .position(|m| m.message_type == message_type)
            }
        } else {
            // 使用 unsigned_abs 避免 message_type == i64::MIN 时取反溢出。
            let limit = message_type.unsigned_abs();
            let mut best: Option<(usize, i64)> = None;
            for (i, msg) in self.messages.iter().enumerate() {
                let ty = msg.message_type;
                if (ty as u64) <= limit {
                    match best {
                        Some((_, best_ty)) if ty >= best_ty => {}
                        _ => best = Some((i, ty)),
                    }
                }
            }
            best.map(|(i, _)| i)
        }
    }
}

/// 全局消息队列注册表，统一管理 ID 分配、键映射与队列实例。
pub struct MessageQueueTable {
    id_alloc: SpinLock<IdAlloc<MessageId>>,
    key_map: DashMap<usize, MessageId>,
    queues: DashMap<MessageId, MessageQueue>,
}

impl MessageQueueTable {
    /// 创建空消息队列注册表，ID 分配范围为 `[0, MAX_MESSAGE_QUEUES)`。
    pub fn new() -> Self {
        let id_alloc = IdAlloc::from_range(MessageId(0)..MessageId(MAX_MESSAGE_QUEUES))
            .expect("message id range must be valid");
        Self {
            id_alloc: SpinLock::new(id_alloc),
            key_map: DashMap::new(),
            queues: DashMap::new(),
        }
    }

    /// 当前已创建的消息队列总数。
    #[inline]
    pub fn len(&self) -> usize {
        self.queues.len()
    }

    /// 当前是否没有任何消息队列。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.queues.is_empty()
    }

    /// 判断给定 [`MessageId`] 是否存在。
    #[inline]
    pub fn contains(&self, id: MessageId) -> bool {
        self.queues.contains_key(&id)
    }

    /// 获取或创建消息队列（对应 `msgget(2)`）。
    ///
    /// - `key == IPC_PRIVATE`：总是创建新的私有消息队列，不注册到 `key_map`；
    /// - `key` 已存在：
    ///   - 同时置位 `IPC_CREAT` 与 `IPC_EXCL` 时返回 `EEXIST`；
    ///   - 校验调用者是否满足 `flags.mode()` 请求的读写权限，否则返回 `EACCES`；
    /// - `key` 不存在：
    ///   - 未置位 `IPC_CREAT` 时返回 `ENOENT`；
    ///   - ID 耗尽时返回 `ENOSPC`。
    pub fn get(
        &self,
        key: usize,
        flags: IpcFlags,
        cred: &Credential,
        now: u64,
    ) -> SyscallResult<MessageId> {
        let mode = flags.mode() as u16;

        if key == IPC_PRIVATE {
            let id = self.id_alloc.lock().alloc().ok_or(PosixErrno::ENOSPC)?;
            self.queues
                .insert(id, MessageQueue::new(IPC_PRIVATE, cred, mode, now));
            return Ok(id);
        }

        match self.key_map.entry(key) {
            Entry::Occupied(occ) => {
                if flags.create() && flags.exclusive() {
                    return Err(PosixErrno::EEXIST);
                }
                let id = *occ.get();
                drop(occ);
                let queue = self.queues.get(&id).ok_or(PosixErrno::ENOENT)?;
                if !queue.meta.permissions.check_mode(cred, mode) {
                    return Err(PosixErrno::EACCES);
                }
                Ok(id)
            }
            Entry::Vacant(vac) => {
                if !flags.create() {
                    return Err(PosixErrno::ENOENT);
                }
                let id = self.id_alloc.lock().alloc().ok_or(PosixErrno::ENOSPC)?;
                self.queues
                    .insert(id, MessageQueue::new(key, cred, mode, now));
                vac.insert(id);
                Ok(id)
            }
        }
    }

    /// 向指定消息队列发送一条消息（对应 `msgsnd(2)`）。
    pub fn send(
        &self,
        id: MessageId,
        message: Message,
        flags: MessageFlags,
        cred: &Credential,
        pid: usize,
        now: u64,
    ) -> SyscallResult<()> {
        let _ = flags;
        let mut queue = self.queues.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
        if !queue.meta.permissions.can_write(cred) {
            return Err(PosixErrno::EACCES);
        }
        queue.push(message, pid, now)
    }

    /// 从指定消息队列接收一条消息（对应 `msgrcv(2)`）。
    #[allow(clippy::too_many_arguments)]
    pub fn receive(
        &self,
        id: MessageId,
        max_size: usize,
        message_type: i64,
        flags: MessageFlags,
        cred: &Credential,
        pid: usize,
        now: u64,
    ) -> SyscallResult<Message> {
        let mut queue = self.queues.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
        if !queue.meta.permissions.can_read(cred) {
            return Err(PosixErrno::EACCES);
        }
        queue.receive(max_size, message_type, flags, pid, now)
    }

    /// 对指定消息队列执行控制操作（对应 `msgctl(2)`）。
    ///
    /// - [`MessageQueueCommand::Stat`]：需要读权限，返回 `Ok(Some(MessageQueueStat))`；
    /// - [`MessageQueueCommand::Set`]：需要属主/创建者或 `root` 权限；非 `root` 不得将 `max_bytes`
    ///   提升至 [`DEFAULT_QUEUE_MAX_BYTES`] 以上；返回 `Ok(None)`；
    /// - [`MessageQueueCommand::Remove`]：需要属主/创建者或 `root` 权限，删除队列并归还 ID 与键映射；
    ///   返回 `Ok(None)`。
    pub fn control(
        &self,
        id: MessageId,
        cmd: MessageQueueCommand,
        cred: &Credential,
        now: u64,
    ) -> SyscallResult<Option<MessageQueueStat>> {
        match cmd {
            MessageQueueCommand::Stat => {
                let queue = self.queues.get(&id).ok_or(PosixErrno::EINVAL)?;
                if !queue.meta.permissions.can_read(cred) {
                    return Err(PosixErrno::EACCES);
                }
                Ok(Some(queue.stat()))
            }
            MessageQueueCommand::Set(attr) => {
                let mut queue = self.queues.get_mut(&id).ok_or(PosixErrno::EINVAL)?;
                if !queue.meta.permissions.can_admin(cred) {
                    return Err(PosixErrno::EPERM);
                }
                if attr.max_bytes > DEFAULT_QUEUE_MAX_BYTES && !cred.is_root() {
                    return Err(PosixErrno::EPERM);
                }
                queue.meta.permissions.uid = attr.uid.0;
                queue.meta.permissions.gid = attr.gid.0;
                queue.meta.permissions.mode = attr.mode & 0o777;
                queue.meta.max_bytes = attr.max_bytes;
                queue.meta.change_time = now;
                Ok(None)
            }
            MessageQueueCommand::Remove => {
                let removed = match self.queues.entry(id) {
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
                Ok(None)
            }
        }
    }
}

impl Default for MessageQueueTable {
    fn default() -> Self {
        Self::new()
    }
}

/// 内核全局消息队列注册表。
#[lazy]
pub static MESSAGE_QUEUES: MessageQueueTable = MessageQueueTable::new();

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

/// 获取或创建 System V 消息队列（对应 `msgget(2)`）。
pub fn open_queue(key: usize, flags: IpcFlags) -> SyscallResult<MessageId> {
    let (cred, _) = current_caller();
    let now = Time::read();
    MESSAGE_QUEUES.get(key, flags, &cred, now)
}

/// 向指定消息队列发送一条消息（对应 `msgsnd(2)`）。
pub fn send_message(id: MessageId, message: Message, flags: MessageFlags) -> SyscallResult<()> {
    let (cred, pid) = current_caller();
    let now = Time::read();
    MESSAGE_QUEUES.send(id, message, flags, &cred, pid, now)
}

/// 从指定消息队列接收一条消息（对应 `msgrcv(2)`）。
pub fn receive_message(
    id: MessageId,
    max_size: usize,
    message_type: i64,
    flags: MessageFlags,
) -> SyscallResult<Message> {
    let (cred, pid) = current_caller();
    let now = Time::read();
    MESSAGE_QUEUES.receive(id, max_size, message_type, flags, &cred, pid, now)
}

/// 对指定消息队列执行控制操作（对应 `msgctl(2)`）。
pub fn control_queue(
    id: MessageId,
    cmd: MessageQueueCommand,
) -> SyscallResult<Option<MessageQueueStat>> {
    let (cred, _) = current_caller();
    let now = Time::read();
    MESSAGE_QUEUES.control(id, cmd, &cred, now)
}
