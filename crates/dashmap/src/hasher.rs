//! 适用于 `#![no_std]` 内核环境的默认哈希器。
//!
//! 采用类似 FxHash 的 64 位乘法混合，并在 [`Hasher::finish`] 阶段附加
//! SplitMix64 雪崩终结器（avalanche finalizer），确保连续整数键（如 PID、
//! FD、inode 编号等内核常见键）在 64 位哈希的高位与低位都具备良好分布，
//! 避免分片索引（高位）与桶索引（低位）发生聚集。

use core::hash::{BuildHasher, Hasher};

const FX_SEED: u64 = 0x517c_c1b7_2722_0a95;
const ROTATE: u32 = 5;

/// 默认的快速非加密 64 位哈希器。
#[derive(Clone, Debug)]
pub struct DefaultHasher {
    state: u64,
}

impl DefaultHasher {
    /// 使用指定种子构造哈希器。
    #[inline]
    #[must_use]
    pub const fn with_seed(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    fn mix_u64(&mut self, word: u64) {
        self.state = (self.state.rotate_left(ROTATE) ^ word).wrapping_mul(FX_SEED);
    }
}

impl Default for DefaultHasher {
    #[inline]
    fn default() -> Self {
        Self::with_seed(0)
    }
}

impl Hasher for DefaultHasher {
    #[inline]
    fn finish(&self) -> u64 {
        // SplitMix64 终结器：把低位变化充分扩散到高位，保证分片选择均匀。
        let mut z = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let chunk = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            self.mix_u64(chunk);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let chunk = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.mix_u64(u64::from(chunk));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let chunk = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.mix_u64(u64::from(chunk));
            bytes = &bytes[2..];
        }
        if let Some(&last) = bytes.first() {
            self.mix_u64(u64::from(last));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix_u64(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.mix_u64(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix_u64(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix_u64(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix_u64(i as u64);
    }
}

/// [`DefaultHasher`] 的 [`BuildHasher`] 工厂。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DefaultBuildHasher {
    seed: u64,
}

impl DefaultBuildHasher {
    /// 创建一个使用默认种子的哈希工厂。
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { seed: 0 }
    }

    /// 创建一个使用指定种子的哈希工厂。
    #[inline]
    #[must_use]
    pub const fn with_seed(seed: u64) -> Self {
        Self { seed }
    }
}

impl BuildHasher for DefaultBuildHasher {
    type Hasher = DefaultHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        DefaultHasher::with_seed(self.seed)
    }
}
