//! 内核访问用户态内存的 RAII 守卫。

use core::arch::asm;

/// `sstatus.SUM`（bit 18）：允许 S-mode 临时访问 U=1 的用户态页。
const SSTATUS_SUM: usize = 1 << 18;

/// RAII 守卫：构造时置位 `sstatus.SUM`，析构时清除，用于内核安全读写用户态缓冲区。
pub struct UserAccessGuard;

impl UserAccessGuard {
    #[inline]
    pub fn enter() -> Self {
        unsafe {
            asm!("csrs sstatus, {}", in(reg) SSTATUS_SUM, options(nomem, nostack));
        }
        Self
    }
}

impl Drop for UserAccessGuard {
    #[inline]
    fn drop(&mut self) {
        unsafe {
            asm!("csrc sstatus, {}", in(reg) SSTATUS_SUM, options(nomem, nostack));
        }
    }
}
