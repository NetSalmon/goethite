#![no_std]
#![no_main]

//! goethite —— 面向 RISC-V 64（`riscv64gc`）的宏内核，`#![no_std]` / `#![no_main]`。
//!
//! # 启动流程
//!
//! 1. 链接器入口 `_boot`（[`arch::riscv64::boot`]）在低地址建立 Sv39 页表并
//!    `sret` 到 [`__kernel_entry`]。
//! 2. [`__kernel_entry`] 换上 [`KERNEL_STACK`] 后进入 [`main`]。
//! 3. [`main`] 初始化伙伴系统、高半区页表、设备、PLIC 与文件系统，设置陷阱入口，
//!    按 [`goethite_config::INIT_PATHS`] 加载第一个用户程序，再切到调度器栈。
//!
//! # 模块
//!
//! - [`arch`]：启动页表、内核栈切换、陷阱入口汇编。
//! - [`mm`]：页表、伙伴系统、SLUB、地址空间、VMA。
//! - [`device`]、[`fs`]、[`proc`]、[`syscall`]、[`trap`]：设备、文件系统、进程、系统调用与陷阱。

pub mod arch;
pub mod device;
pub mod error;
pub mod fs;
pub mod init;
pub mod ipc;
pub mod mm;
mod panic;
pub mod proc;
pub mod syscall;
pub mod trap;

extern crate alloc;

use alloc::{collections::BTreeMap, string::ToString, vec};
use core::{
    arch::naked_asm,
    sync::atomic::{AtomicUsize, Ordering},
};

use goethite_config::{INIT_PATHS, KERNEL_STACK_SIZE};
use goethite_macros::{critical_section, load_symbol};
use goethite_riscv64::{
    addr::{PhysicalAddr, VirtualAddr},
    breakpoint,
    registers::csr::Stvec,
};

use crate::{
    arch::riscv64::{boot::BOOT_STACK_SIZE, switch::switch_stack, trap_entry::__kernel_trap_entry},
    mm::allocator::FRAME_ALLOCATOR,
    proc::{exec::try_spawn_elf, schedule::SCHEDULER_STACK},
};

/// 设备树的高半区虚拟地址；启动早期由 [`main`] 写入一次。
static FDT_ADDR: AtomicUsize = AtomicUsize::new(0);

/// 设备树（FDT）的内核虚拟地址。
pub fn fdt_addr() -> VirtualAddr {
    VirtualAddr::from(FDT_ADDR.load(Ordering::Acquire))
}

#[unsafe(link_section = ".bss.__stack")]
#[unsafe(export_name = "__kernel_stack")]
pub static KERNEL_STACK: [u8; KERNEL_STACK_SIZE] = [0; KERNEL_STACK_SIZE];

/// 高地址内核唯一入口
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
pub extern "C" fn __kernel_entry() {
    naked_asm!(
        "la sp, __kernel_stack + {}",
        "j main",
        const KERNEL_STACK_SIZE,
    )
}

#[unsafe(no_mangle)]
pub fn main(fdt_ptr: *mut u32) {
    critical_section! {
        let fdt_ptr = PhysicalAddr::from(fdt_ptr as usize).to_virtual_addr();
        FDT_ADDR.store(usize::from(fdt_ptr), Ordering::Release);

        let boot_stack = PhysicalAddr::from(load_symbol!(__boot_stack)).to_virtual_addr().into();

        // 销毁boot栈
        FRAME_ALLOCATOR
            .force()
            .lock()
            .add_frames(boot_stack, boot_stack + BOOT_STACK_SIZE);

        let memory = init::buddy_system().unwrap();
        init::page_table(&memory).unwrap();
        init::devices();
        init::interrupts();
        init::filesystem();
    }

    Stvec::write(__kernel_trap_entry as *const () as u64);

    breakpoint();

    let mut init_loaded = false;
    for path in INIT_PATHS {
        if try_spawn_elf((*path).into(), vec![(*path).to_string()], BTreeMap::new()).is_ok() {
            goethite_console::println!("starting init: {path}");
            init_loaded = true;
            break;
        }
    }

    assert!(init_loaded, "no init binary found in {:?}", INIT_PATHS);

    // 切入调度器独立内核栈并进入调度循环（KERNEL_STACK 不再使用）
    let mut boot_saved_sp = 0usize;
    unsafe {
        switch_stack(&mut boot_saved_sp, SCHEDULER_STACK.sp());
    }
}
