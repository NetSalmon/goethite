#![no_std]
//! 适用于 `#![no_std]` 内核环境的并发分片哈希表 [`DashMap`]。
//!
//! `DashMap` 将键空间按哈希高位切分为若干独立分片，每个分片由独立的
//! [`goethite_sync::RwLock`] 保护并按缓存行（64 字节）对齐以减少伪共享。
//!
//! - 同一分片内支持多读者并发访问，写操作互斥且写优先；
//! - 不同分片上的读写操作完全并行，互不阻塞；
//! - 单个分片内部采用 Robin Hood 开放寻址与向后移位删除，懒分配、无墓碑退化；
//! - 默认哈希器 [`DefaultBuildHasher`] 附带 SplitMix64 雪崩终结器，适合连续
//!   整数键（PID、FD、inode 等）以及任意 `Hash` 类型。
//!
//! # 死锁提示
//!
//! 与所有基于分片锁的并发映射一样，同一执行流在持有某个分片的 [`Ref`]、
//! [`RefMut`] 或 [`Entry`] 时，不应再次对同一 [`DashMap`] 发起可能落入同一分片的
//! 阻塞操作；如无法避免，请先 `drop` 已有守卫或使用 [`DashMap::try_get`] /
//! [`DashMap::try_get_mut`] / [`DashMap::try_entry`]。

extern crate alloc;

pub mod entry;
pub mod hasher;
pub mod iter;
pub mod mapref;
mod table;

use alloc::{boxed::Box, vec::Vec};
use core::{
    borrow::Borrow,
    fmt::{self, Debug},
    hash::{BuildHasher, Hash},
    ops::{Deref, DerefMut},
};

use goethite_sync::RwLock;

use crate::table::ShardMap;
pub use crate::{
    entry::{Entry, OccupiedEntry, VacantEntry},
    hasher::{DefaultBuildHasher, DefaultHasher},
    iter::{Iter, IterMut, OwningIter},
    mapref::{MappedRef, MappedRefMut, Ref, RefMulti, RefMut, RefMutMulti, TryResult},
};

/// 默认分片数量（2 的幂）。
pub const DEFAULT_SHARD_AMOUNT: usize = 16;

/// 64 字节缓存行对齐包装器，避免相邻分片锁之间发生伪共享。
#[repr(align(64))]
#[derive(Debug, Default)]
pub(crate) struct CachePadded<T>(T);

impl<T> CachePadded<T> {
    #[inline]
    pub(crate) const fn new(value: T) -> Self {
        Self(value)
    }

    #[inline]
    pub(crate) fn into_inner(self) -> T {
        self.0
    }
}

impl<T> Deref for CachePadded<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for CachePadded<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// 单个分片的缓存行对齐锁类型。
pub(crate) type Shard<K, V> = CachePadded<RwLock<ShardMap<K, V>>>;

/// 并发分片哈希表。
pub struct DashMap<K, V, S = DefaultBuildHasher> {
    shift: u32,
    shards: Box<[Shard<K, V>]>,
    hasher: S,
}

impl<K, V> DashMap<K, V, DefaultBuildHasher> {
    /// 创建一个使用默认哈希器与默认分片数（[`DEFAULT_SHARD_AMOUNT`]）的空 [`DashMap`]。
    #[must_use]
    pub fn new() -> Self {
        Self::with_hasher(DefaultBuildHasher::new())
    }

    /// 创建一个预留至少 `capacity` 个元素容量的 [`DashMap`]。
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_and_hasher(capacity, DefaultBuildHasher::new())
    }

    /// 创建一个指定分片数量的 [`DashMap`]。
    ///
    /// # Panics
    ///
    /// 当 `shard_amount` 为 0 或不是 2 的幂时 panic。
    #[must_use]
    pub fn with_shard_amount(shard_amount: usize) -> Self {
        Self::with_capacity_and_hasher_and_shard_amount(0, DefaultBuildHasher::new(), shard_amount)
    }
}

impl<K, V, S: Default> Default for DashMap<K, V, S> {
    fn default() -> Self {
        Self::with_hasher(S::default())
    }
}

impl<K, V, S> DashMap<K, V, S> {
    /// 使用自定义哈希工厂创建空的 [`DashMap`]。
    #[must_use]
    pub fn with_hasher(hasher: S) -> Self {
        Self::with_capacity_and_hasher_and_shard_amount(0, hasher, DEFAULT_SHARD_AMOUNT)
    }

    /// 使用指定容量与自定义哈希工厂创建 [`DashMap`]。
    #[must_use]
    pub fn with_capacity_and_hasher(capacity: usize, hasher: S) -> Self {
        Self::with_capacity_and_hasher_and_shard_amount(capacity, hasher, DEFAULT_SHARD_AMOUNT)
    }

    /// 使用指定容量、哈希工厂与分片数量创建 [`DashMap`]。
    ///
    /// # Panics
    ///
    /// 当 `shard_amount` 为 0 或不是 2 的幂时 panic。
    #[must_use]
    pub fn with_capacity_and_hasher_and_shard_amount(
        capacity: usize,
        hasher: S,
        shard_amount: usize,
    ) -> Self {
        assert!(
            shard_amount > 0 && shard_amount.is_power_of_two(),
            "shard_amount must be a non-zero power of two"
        );

        let per_shard_cap = if capacity == 0 {
            0
        } else {
            capacity.div_ceil(shard_amount)
        };

        let mut shards = Vec::with_capacity(shard_amount);
        for _ in 0..shard_amount {
            shards.push(CachePadded::new(RwLock::new(ShardMap::with_capacity(
                per_shard_cap,
            ))));
        }

        let shift = u64::BITS - shard_amount.trailing_zeros();
        Self {
            shift,
            shards: shards.into_boxed_slice(),
            hasher,
        }
    }

    /// 返回当前分片数量。
    #[inline]
    #[must_use]
    pub fn shard_amount(&self) -> usize {
        self.shards.len()
    }

    /// 返回底层哈希工厂的引用。
    #[inline]
    #[must_use]
    pub fn hasher(&self) -> &S {
        &self.hasher
    }

    /// 返回映射中当前元素总数的瞬时统计值。
    ///
    /// 在并发写入期间该值只反映逐分片采样之和，不构成全局快照。
    #[must_use]
    pub fn len(&self) -> usize {
        self.shards.iter().map(|s| s.read().len()).sum()
    }

    /// 若所有分片当前均为空则返回 `true`。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shards.iter().all(|s| s.read().is_empty())
    }

    /// 返回所有分片在不扩容前提下可容纳的元素总容量。
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.shards.iter().map(|s| s.read().capacity()).sum()
    }

    /// 清空所有分片中的元素，但保留已分配的内存。
    pub fn clear(&self) {
        for shard in self.shards.iter() {
            shard.write().clear();
        }
    }

    /// 收缩所有分片的底层存储以尽量贴合当前元素数量。
    pub fn shrink_to_fit(&self) {
        for shard in self.shards.iter() {
            shard.write().shrink_to_fit();
        }
    }

    /// 仅保留使谓词 `f(&key, &mut value)` 返回 `true` 的元素。
    pub fn retain(&self, mut f: impl FnMut(&K, &mut V) -> bool) {
        for shard in self.shards.iter() {
            shard.write().retain(&mut f);
        }
    }

    /// 原地变换映射中所有元素的值。
    pub fn alter_all(&self, mut f: impl FnMut(&K, V) -> V) {
        for shard in self.shards.iter() {
            shard.write().alter_all(&mut f);
        }
    }

    /// 返回遍历所有条目的只读迭代器。
    #[inline]
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter::new(&self.shards)
    }

    /// 返回遍历所有条目的可变迭代器。
    #[inline]
    pub fn iter_mut(&self) -> IterMut<'_, K, V> {
        IterMut::new(&self.shards)
    }

    #[inline]
    fn shard_index(&self, hash: u64) -> usize {
        if self.shards.len() == 1 {
            0
        } else {
            (hash >> self.shift) as usize
        }
    }
}

impl<K: Eq + Hash, V, S: BuildHasher> DashMap<K, V, S> {
    #[inline]
    fn hash_key<Q: Hash + ?Sized>(&self, key: &Q) -> u64 {
        self.hasher.hash_one(key)
    }

    /// 根据键确定其所属分片下标。
    #[inline]
    #[must_use]
    pub fn determine_map<Q>(&self, key: &Q) -> usize
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.shard_index(self.hash_key(key))
    }

    /// 插入键值对；若键已存在则替换旧值并返回旧值。
    pub fn insert(&self, key: K, value: V) -> Option<V> {
        let hash = self.hash_key(&key);
        let shard_idx = self.shard_index(hash);
        self.shards[shard_idx].write().insert(hash, key, value)
    }

    /// 按键查询并返回持有分片读锁的 [`Ref`]。
    pub fn get<Q>(&self, key: &Q) -> Option<Ref<'_, K, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        let guard = self.shards[shard_idx].read();
        let idx = guard.find_index(hash, key)?;
        Some(Ref::from_guard_and_index(guard, idx))
    }

    /// 按键查询并返回持有分片写锁的 [`RefMut`]。
    pub fn get_mut<Q>(&self, key: &Q) -> Option<RefMut<'_, K, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        let guard = self.shards[shard_idx].write();
        let idx = guard.find_index(hash, key)?;
        Some(RefMut::from_guard_and_index(guard, idx))
    }

    /// 非阻塞地按键查询只读引用。
    ///
    /// 若目标分片已被写锁占用，立即返回 [`TryResult::Locked`]。
    pub fn try_get<Q>(&self, key: &Q) -> TryResult<Ref<'_, K, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        let Some(guard) = self.shards[shard_idx].try_read() else {
            return TryResult::Locked;
        };
        match guard.find_index(hash, key) {
            Some(idx) => TryResult::Present(Ref::from_guard_and_index(guard, idx)),
            None => TryResult::Absent,
        }
    }

    /// 非阻塞地按键查询可变引用。
    ///
    /// 若目标分片已被任何读者或写者占用，立即返回 [`TryResult::Locked`]。
    pub fn try_get_mut<Q>(&self, key: &Q) -> TryResult<RefMut<'_, K, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        let Some(guard) = self.shards[shard_idx].try_write() else {
            return TryResult::Locked;
        };
        match guard.find_index(hash, key) {
            Some(idx) => TryResult::Present(RefMut::from_guard_and_index(guard, idx)),
            None => TryResult::Absent,
        }
    }

    /// 判断映射中是否包含指定键。
    #[inline]
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        self.shards[shard_idx]
            .read()
            .find_index(hash, key)
            .is_some()
    }

    /// 按键移除元素并返回 `(key, value)`。
    pub fn remove<Q>(&self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        self.shards[shard_idx].write().remove(hash, key)
    }

    /// 仅当谓词 `f(&key, &value)` 返回 `true` 时移除对应元素。
    pub fn remove_if<Q>(&self, key: &Q, f: impl FnOnce(&K, &V) -> bool) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        self.shards[shard_idx].write().remove_if(hash, key, f)
    }

    /// 仅当谓词 `f(&key, &mut value)` 返回 `true` 时移除对应元素。
    pub fn remove_if_mut<Q>(&self, key: &Q, f: impl FnOnce(&K, &mut V) -> bool) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        self.shards[shard_idx].write().remove_if_mut(hash, key, f)
    }

    /// 若键存在，则在分片写锁保护下通过 `f(&key, value)` 原地替换其值。
    pub fn alter<Q>(&self, key: &Q, f: impl FnOnce(&K, V) -> V)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let hash = self.hash_key(key);
        let shard_idx = self.shard_index(hash);
        self.shards[shard_idx].write().alter(hash, key, f);
    }

    /// 获取指定键的 [`Entry`] 独占视图，用于原子地插入或更新。
    pub fn entry(&self, key: K) -> Entry<'_, K, V> {
        let hash = self.hash_key(&key);
        let shard_idx = self.shard_index(hash);
        let guard = self.shards[shard_idx].write();
        match guard.find_index(hash, &key) {
            Some(idx) => Entry::Occupied(OccupiedEntry::new(guard, idx)),
            None => Entry::Vacant(VacantEntry::new(guard, hash, key)),
        }
    }

    /// 非阻塞地获取指定键的 [`Entry`] 视图；若目标分片已被锁定则返回 `None`。
    pub fn try_entry(&self, key: K) -> Option<Entry<'_, K, V>> {
        let hash = self.hash_key(&key);
        let shard_idx = self.shard_index(hash);
        let guard = self.shards[shard_idx].try_write()?;
        Some(match guard.find_index(hash, &key) {
            Some(idx) => Entry::Occupied(OccupiedEntry::new(guard, idx)),
            None => Entry::Vacant(VacantEntry::new(guard, hash, key)),
        })
    }
}

impl<K: Clone, V: Clone, S: Clone> Clone for DashMap<K, V, S> {
    fn clone(&self) -> Self {
        let mut shards = Vec::with_capacity(self.shards.len());
        for shard in self.shards.iter() {
            let cloned = shard.read().clone();
            shards.push(CachePadded::new(RwLock::new(cloned)));
        }
        Self {
            shift: self.shift,
            shards: shards.into_boxed_slice(),
            hasher: self.hasher.clone(),
        }
    }
}

impl<K: Debug, V: Debug, S> Debug for DashMap<K, V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for entry in self.iter() {
            map.entry(entry.key(), entry.value());
        }
        map.finish()
    }
}

impl<K: Eq + Hash, V: PartialEq, S: BuildHasher> PartialEq for DashMap<K, V, S> {
    fn eq(&self, other: &Self) -> bool {
        if core::ptr::eq(self, other) {
            return true;
        }
        if self.len() != other.len() {
            return false;
        }
        self.iter()
            .all(|entry| other.get(entry.key()).is_some_and(|v| *v == *entry.value()))
    }
}

impl<K: Eq + Hash, V: Eq, S: BuildHasher> Eq for DashMap<K, V, S> {}

impl<K: Eq + Hash, V, S: BuildHasher + Default> FromIterator<(K, V)> for DashMap<K, V, S> {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let map = Self::with_capacity_and_hasher(lower, S::default());
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

impl<K: Eq + Hash, V, S: BuildHasher> Extend<(K, V)> for DashMap<K, V, S> {
    fn extend<T: IntoIterator<Item = (K, V)>>(&mut self, iter: T) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

impl<K, V, S> IntoIterator for DashMap<K, V, S> {
    type IntoIter = OwningIter<K, V>;
    type Item = (K, V);

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        OwningIter::new(self.shards)
    }
}

impl<'a, K, V, S> IntoIterator for &'a DashMap<K, V, S> {
    type IntoIter = Iter<'a, K, V>;
    type Item = RefMulti<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V, S> IntoIterator for &'a mut DashMap<K, V, S> {
    type IntoIter = IterMut<'a, K, V>;
    type Item = RefMutMulti<'a, K, V>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}
