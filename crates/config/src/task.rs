//! 任务常量。
//!
//! [`TID_MAX`] 为 TID（任务标识）分配器的最大可分配值。
use goethite_macros::const_val;

/// TID 分配器的最大可分配值。
#[const_val]
pub const TID_MAX: usize = 1024;
/// POSIX / Linux 惯例的初始用户进程（PID 1）搜索路径。
pub const INIT_PATHS: &[&str] = &["/sbin/init", "/etc/init", "/bin/init", "/init"];
