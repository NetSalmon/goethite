//! 内核 panic 处理：打印信息后经 SBI 关机。

use core::panic::PanicInfo;

use goethite_console::eprintln;
use goethite_riscv64::sbi::srst::{ResetReason, ResetType};

#[panic_handler]
fn panic_handler(info: &PanicInfo<'_>) -> ! {
    eprintln!("kernel panicked at : {}:", info);
    eprintln!("{}", info.message());
    let _ = goethite_riscv64::sbi::srst::system_reset(ResetType::SHUTDOWN, ResetReason::NONE);

    loop {
        core::hint::spin_loop();
    }
}
