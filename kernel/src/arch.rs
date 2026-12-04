//! 架构相关代码。
//!
//! 当前仅支持 RISC-V 64；寄存器与 CSR 的类型化封装见 `goethite-riscv64` crate，
//! 这里放置必须与内核本体一同链接的启动、栈切换与陷阱入口汇编。

pub mod riscv64;
