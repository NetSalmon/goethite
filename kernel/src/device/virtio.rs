//! virtio 设备：mmio 传输层与具体设备驱动（块设备、网卡、熵源）。

pub mod blk;
pub mod mmio;
pub mod net;
pub mod rng;
