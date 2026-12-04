use goethite_console::println;
use goethite_riscv64::{
    addr::VirtualAddr,
    registers::{
        Registers,
        csr::{Sepc, Time},
    },
    trap::{Exception, Interrupt, Trap},
};
use goethite_riscv64_asm::Encoded;

use crate::{
    device::plic,
    proc::{
        CURRENT_TASK,
        schedule::{SCHEDULER, Scheduler},
    },
    syscall::{SyscallOutcome, UserAccessGuard, handle_syscall},
};

pub enum TrapAction {
    /// 写入 `a0`，并向后跳过 `skip` 条完整指令后继续执行。
    Return { value: u64, skip: u64 },
    /// 不修改返回值，并向后跳过 `skip` 条完整指令后继续执行。
    Advance { skip: u64 },
    /// 保持 `sepc` 不变，让调度器决定后续执行流。
    Yield,
    /// 保持 `sepc` 不变，直接返回。
    Resume,
}

/// 按实际指令长度推进 `skip` 条指令。
///
/// 每条指令的低两位决定它是 16 位压缩指令还是 32 位标准指令，
/// 因此不能假设固定 4 字节步长。
///
/// # Safety
///
/// 从 `pc` 开始的 `skip` 条指令都必须位于可读内存中。
#[inline]
unsafe fn skip_instructions(mut pc: u64, skip: u64) -> u64 {
    for _ in 0..skip {
        pc += unsafe { Encoded::read(pc as *const u8) }.size() as u64;
    }
    pc
}

#[unsafe(no_mangle)]
pub fn trap_handler(sepc: u64, scause: i64, stval: u64, _stvec: u64, sstatus: u64, sp: u64) {
    // `sstatus.SPP` (bit 8) == 0 表示陷阱来自用户态（U-mode）。
    let is_user_trap = (sstatus & (1 << 8)) == 0;

    let context = unsafe { &mut *(sp as *mut Registers) };

    let action = match Trap::from(scause) {
        Trap::Exception(ept) => match ept {
            Exception::BREAKPOINT => {
                println!("breakpoint at {:#p}", sepc as *const ());
                TrapAction::Advance { skip: 1 }
            }
            Exception::USER_ECALL => {
                // 在进入系统调用前先同步当前任务的最新寄存器现场与 ecall 之后的 sepc，
                // 确保 fork / spawn_process / spawn_thread 复制到的父上下文准确无误。
                let current_tid = *CURRENT_TASK.current();
                let next_sepc = {
                    let _sum = UserAccessGuard::enter();
                    unsafe { skip_instructions(sepc, 1) }
                };
                if let Some(tid) = current_tid
                    && let Some(current_task) = SCHEDULER.lock().task_mut(tid)
                {
                    current_task.context.registers = context.clone();
                    current_task.context.sepc = next_sepc;
                    current_task.context.sstatus = sstatus;
                }
                match handle_syscall(context) {
                    SyscallOutcome::Return(value) => TrapAction::Return { value, skip: 1 },
                    SyscallOutcome::Yield(value) => {
                        if let Some(tid) = current_tid
                            && let Some(current_task) = SCHEDULER.lock().task_mut(tid)
                        {
                            current_task.context.registers.a0 = value;
                            current_task.context.sepc = next_sepc;
                        }
                        Scheduler::run_global()
                    }
                    SyscallOutcome::Block { restart } => {
                        if let Some(tid) = current_tid
                            && let Some(current_task) = SCHEDULER.lock().task_mut(tid)
                        {
                            if restart {
                                current_task.context.sepc = sepc;
                            } else {
                                current_task.context.registers.a0 = 0;
                                current_task.context.sepc = next_sepc;
                            }
                        }
                        Scheduler::run_global()
                    }
                    SyscallOutcome::Exit => Scheduler::run_global(),
                    SyscallOutcome::ExecReplaced => {
                        let tid = current_tid.expect("execve without current task");
                        Scheduler::restore_task(tid)
                    }
                }
            }
            Exception::ILLEGAL_INSTRUCTION => {
                panic!("illegal instruction: {:#p}", sepc as *const ());
            }
            Exception::STORE_PAGE_FAULT => {
                if is_user_trap && let Some(tid) = *CURRENT_TASK.current() {
                    let vm = SCHEDULER
                        .lock()
                        .task(tid)
                        .map(|task| alloc::sync::Arc::clone(&task.memory_set));
                    let resolved = vm
                        .and_then(|vm| {
                            vm.lock()
                                .handle_cow_fault(VirtualAddr::from(stval as usize))
                                .ok()
                        })
                        .unwrap_or(false);
                    if resolved {
                        TrapAction::Resume
                    } else {
                        panic!(
                            "store page fault: sepc={:#p}, stval={:#p}",
                            sepc as *const (), stval as *const ()
                        );
                    }
                } else {
                    panic!(
                        "store page fault: sepc={:#p}, stval={:#p}",
                        sepc as *const (), stval as *const ()
                    );
                }
            }
            Exception::LOAD_PAGE_FAULT => {
                panic!(
                    "load page fault: sepc={:#p}, stval={:#p}",
                    sepc as *const (), stval as *const ()
                );
            }
            _ => TrapAction::Resume,
        },
        Trap::Interrupt(int) => {
            // S 模式外部中断交由 PLIC 认领并分派给已登记的设备处理函数；
            // S 模式定时器中断唤醒到期的休眠任务，必要时触发重新调度。
            if int == Interrupt::SUPERVISOR_EXTERNAL {
                plic::handle_external_interrupt();
            } else if int == Interrupt::SUPERVISOR_TIMER {
                let woke = {
                    let mut sched = SCHEDULER.lock();
                    let woke = sched.wake_expired_sleepers(Time::read());
                    sched.arm_next_timer();
                    woke
                };
                if is_user_trap
                    && woke > 0
                    && let Some(tid) = *CURRENT_TASK.current()
                {
                    if let Some(current_task) = SCHEDULER.lock().task_mut(tid) {
                        current_task.context.registers = context.clone();
                        current_task.context.sepc = sepc;
                        current_task.context.sstatus = sstatus;
                    }
                    Scheduler::run_global()
                }
            }
            TrapAction::Resume
        }
    };

    let sepc = match action {
        TrapAction::Return { value, skip } => {
            context.a0 = value;
            let _sum = is_user_trap.then(UserAccessGuard::enter);
            unsafe { skip_instructions(sepc, skip) }
        }
        TrapAction::Advance { skip } => {
            let _sum = is_user_trap.then(UserAccessGuard::enter);
            unsafe { skip_instructions(sepc, skip) }
        }
        TrapAction::Yield => sepc,
        TrapAction::Resume => sepc,
    };

    Sepc::write(sepc);

    if is_user_trap {
        let current = CURRENT_TASK.current();

        if let Some(tid) = *current {
            let clone_context = context.clone();

            if let Some(current_task) = SCHEDULER.lock().tasks.get_mut(&tid) {
                current_task.context.registers = clone_context;
                current_task.context.sepc = Sepc::read();
            }
        }
    }
}
