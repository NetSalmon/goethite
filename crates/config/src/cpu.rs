//! CPU 常量：编译期配置的最大 hart 数等。
use goethite_macros::const_val;

/// 编译期配置的最大 hart 数。
#[const_val]
pub const MAX_CPUS: usize = 1;
