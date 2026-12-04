#![allow(unused)]

use alloc::{
    collections::{BTreeMap, VecDeque},
    vec::Vec,
};
use core::arch::naked_asm;

use goethite_abi::WaitTarget;
use goethite_macros::lazy;
use goethite_riscv64::{
    registers::csr::{Sscratch, Stvec, Time},
    sbi, wait_for_interrupt,
};

use crate::{
    arch::riscv64::trap_entry::__user_trap_entry,
    mm::stack::Stack,
    proc::{
        BLOCK_REASONS, BlockReason, CURRENT_TASK, Context, STACKS, Task, TaskGroupId, TaskId,
        TaskStatus, credential::Credential,
    },
};

#[lazy(spin)]
pub static SCHEDULER: Scheduler = Scheduler::new();

pub struct Scheduler {
    pub tasks: BTreeMap<TaskId, Task>,
    runnable: VecDeque<TaskId>,
}

impl Scheduler {
    pub fn new() -> Self {
        Self {
            tasks: BTreeMap::new(),
            runnable: VecDeque::new(),
        }
    }

    pub fn next_runnable(&mut self) -> TaskId {
        self.try_next_runnable()
            .expect("scheduler: no runnable task")
    }

    pub fn try_next_runnable(&mut self) -> Option<TaskId> {
        let tid = self.runnable.pop_front()?;
        self.runnable.push_back(tid);
        Some(tid)
    }

    pub fn change_status(&mut self, task_id: TaskId, new_status: TaskStatus) {
        let Some(task) = self.tasks.get_mut(&task_id) else {
            return;
        };

        let was_runnable = task.status.is_runnable();
        let now_runnable = new_status.is_runnable();
        task.status = new_status;

        if !new_status.is_blocking() {
            BLOCK_REASONS.remove(&task_id);
        }

        match (was_runnable, now_runnable) {
            (false, true) => self.runnable.push_back(task_id),
            (true, false) => self.runnable.retain(|&tid| tid != task_id),
            _ => {}
        }
    }

    /// 将任务转入 [`TaskStatus::Blocking`] 并在 [`BLOCK_REASONS`] 中登记阻塞原因。
    pub fn block_task(&mut self, task_id: TaskId, reason: BlockReason) {
        if self.tasks.contains_key(&task_id) {
            BLOCK_REASONS.insert(task_id, reason);
            self.change_status(task_id, TaskStatus::Blocking);
        }
    }

    pub fn insert_task(&mut self, task: Task) {
        let tid = task.task_id;
        if task.status.is_runnable() {
            self.runnable.push_back(tid);
        }
        self.tasks.insert(tid, task);
    }

    pub fn remove_task(&mut self, tid: TaskId) {
        if self.tasks.remove(&tid).is_some() {
            self.runnable.retain(|&id| id != tid);
            BLOCK_REASONS.remove(&tid);
        }
    }

    pub fn task(&self, tid: TaskId) -> Option<&Task> {
        self.tasks.get(&tid)
    }

    pub fn task_mut(&mut self, tid: TaskId) -> Option<&mut Task> {
        self.tasks.get_mut(&tid)
    }

    pub fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.tasks.values()
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub fn runnable_len(&self) -> usize {
        self.runnable.len()
    }

    /// 唤醒所有已到达休眠截止时间（`wake_at <= now`）的 [`BlockReason::Sleep`] 任务。
    pub fn wake_expired_sleepers(&mut self, now: u64) -> usize {
        let expired: Vec<TaskId> = BLOCK_REASONS
            .iter()
            .filter_map(|entry| match *entry.value() {
                BlockReason::Sleep { wake_at } if wake_at <= now => Some(*entry.key()),
                _ => None,
            })
            .collect();
        let count = expired.len();
        for tid in expired {
            self.change_status(tid, TaskStatus::Ready);
        }
        count
    }

    /// 返回当前所有休眠任务中最早的 `wake_at` 截止时刻；无休眠任务时返回 `None`。
    pub fn next_sleep_deadline(&self) -> Option<u64> {
        BLOCK_REASONS
            .iter()
            .filter_map(|entry| match *entry.value() {
                BlockReason::Sleep { wake_at } => Some(wake_at),
                _ => None,
            })
            .min()
    }

    /// 根据当前最早的休眠截止时刻编程（或关闭）SBI 定时器。
    pub fn arm_next_timer(&self) {
        let deadline = self.next_sleep_deadline().unwrap_or(u64::MAX);
        let _ = sbi::time::set_timer(deadline);
    }

    /// 当前是否存在处于 [`TaskStatus::Blocking`] 状态的任务。
    pub fn has_blocking_tasks(&self) -> bool {
        !BLOCK_REASONS.is_empty()
    }

    /// 当目标任务退出变为僵尸态时，唤醒所有正在 [`BlockReason::WaitChild`] 中匹配该任务的等待者。
    pub fn wake_waiters_for(
        &mut self,
        exited_tid: TaskId,
        exited_parent: Option<TaskId>,
        exited_pgid: usize,
        exited_cred: &Credential,
    ) -> usize {
        let waiters: Vec<TaskId> = BLOCK_REASONS
            .iter()
            .filter_map(|entry| {
                let BlockReason::WaitChild(target) = *entry.value() else {
                    return None;
                };
                let waiter_tid = *entry.key();
                let w = self.tasks.get(&waiter_tid)?;
                if waiter_tid == exited_tid || !w.credential.can_access_task(exited_cred) {
                    return None;
                }
                if exited_parent.is_some() && exited_parent != Some(waiter_tid) {
                    return None;
                }
                let matched = match target {
                    WaitTarget::Any => true,
                    WaitTarget::Task(id) => id == exited_tid.0,
                    WaitTarget::CurrentProcessGroup => exited_pgid == w.process_group_id,
                    WaitTarget::ProcessGroup(pgid) => exited_pgid == pgid,
                };
                matched.then_some(waiter_tid)
            })
            .collect();
        let count = waiters.len();
        for tid in waiters {
            self.change_status(tid, TaskStatus::Ready);
        }
        count
    }

    /// 将所有以 `exiting_tid` 为父任务的子任务标记为孤儿（`parent_id = None`）。
    pub fn reparent_children(&mut self, exiting_tid: TaskId) {
        for task in self.tasks.values_mut() {
            if task.parent_id == Some(exiting_tid) {
                task.parent_id = None;
            }
        }
    }

    /// 调度并切入 `task_id`：设置当前任务、准备用户态陷阱现场，然后加载其
    /// [`Context`](crate::proc::Context) 并通过 `sret` 进入目标程序。
    ///
    /// 由于 [`Context::restore`](crate::proc::Context::restore) 永不返回，本函数
    /// 也永不返回；`Option` 仅用于在任务不存在时提前返回 `None`。
    ///
    /// # 前置条件
    ///
    /// 目标地址空间必须包含内核映射（见 [`Context::restore`] 的说明），否则
    /// `sret` 后第一次陷入用户态时无法进入内核陷阱入口。
    pub fn restore(&self, task_id: TaskId) -> Option<()> {
        let task = self.tasks.get(&task_id)?;
        let context = task.context.clone();

        // 记录当前 hart 正在运行的任务。
        *CURRENT_TASK.current() = Some(task_id);

        // 进入用户态前准备好陷阱现场：
        // - `sscratch` 保存内核栈顶，供 `__user_trap_entry` 与用户 sp 交换；
        // - `stvec` 指向用户态陷阱入口，使下一次用户陷入被识别为用户陷阱。
        let kernel_stack_top = STACKS.entry(task.task_group_id).or_default().top() as u64;

        Sscratch::write(kernel_stack_top);
        Stvec::write(__user_trap_entry as *const () as u64);

        context.restore()
    }

    pub fn prepare_restore(&self, task_id: TaskId) -> Option<(TaskGroupId, Context)> {
        let task = self.tasks.get(&task_id)?;
        Some((task.task_group_id, task.context.clone()))
    }

    pub fn run(&mut self) {
        loop {
            let tid = self.next_runnable();
            self.restore(tid);
        }
    }

    /// 切入指定任务 `tid`（不持锁进入用户态，永不返回）。
    pub fn restore_task(tid: TaskId) -> ! {
        let (tgid, context) = {
            let sched = SCHEDULER.lock();
            sched
                .prepare_restore(tid)
                .expect("scheduler: target task does not exist")
        };

        *CURRENT_TASK.current() = Some(tid);

        let kernel_stack_top = STACKS.entry(tgid).or_default().top() as u64;

        Sscratch::write(kernel_stack_top);
        Stvec::write(__user_trap_entry as *const () as u64);

        context.restore()
    }

    /// 调度器主循环：在释放 `SCHEDULER` 锁之后再切入用户态，避免用户态陷入后
    /// 再次获取 `SCHEDULER` 锁导致死锁。
    ///
    /// 若当前无就绪任务但存在定时休眠任务，则在释放锁后通过 SBI 定时器 + `wfi`
    /// 低功耗等待至最早的唤醒时刻再继续调度。
    pub fn run_global() -> ! {
        loop {
            enum NextStep {
                Run(TaskId),
                WaitTimer(u64),
                Shutdown { blocked: bool },
            }

            let step = {
                let mut sched = SCHEDULER.lock();
                sched.wake_expired_sleepers(Time::read());
                if let Some(tid) = sched.try_next_runnable() {
                    sched.arm_next_timer();
                    NextStep::Run(tid)
                } else if let Some(deadline) = sched.next_sleep_deadline() {
                    let _ = sbi::time::set_timer(deadline);
                    NextStep::WaitTimer(deadline)
                } else {
                    let _ = sbi::time::set_timer(u64::MAX);
                    NextStep::Shutdown {
                        blocked: sched.has_blocking_tasks(),
                    }
                }
            };

            match step {
                NextStep::Run(tid) => Self::restore_task(tid),
                NextStep::WaitTimer(deadline) => {
                    while Time::read() < deadline {
                        wait_for_interrupt();
                    }
                }
                NextStep::Shutdown { blocked } => {
                    if blocked {
                        goethite_console::println!(
                            "scheduler: no runnable tasks (remaining tasks blocked), shutting down"
                        );
                    } else {
                        goethite_console::println!("scheduler: all tasks exited, shutting down");
                    }
                    let _ = goethite_riscv64::sbi::srst::system_reset(
                        goethite_riscv64::sbi::srst::ResetType::SHUTDOWN,
                        goethite_riscv64::sbi::srst::ResetReason::NONE,
                    );
                    loop {
                        core::hint::spin_loop();
                    }
                }
            }
        }
    }
}

extern "C" fn scheduler_entry() {
    Scheduler::run_global();
}

#[lazy]
pub static SCHEDULER_STACK: Stack = {
    let mut stack = Stack::new();
    stack.set_entry(scheduler_entry);
    stack
};

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}
