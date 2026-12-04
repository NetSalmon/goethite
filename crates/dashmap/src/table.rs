//! 单个分片内部使用的开放寻址哈希表（Robin Hood + 向后移位删除）。
//!
//! - 不使用墓碑标记，删除后通过向后移位（backward-shift deletion）保持探查链紧凑；
//! - 缓存 64 位哈希值，扩容与查表无需重新计算哈希；
//! - 懒分配：空分片不分配堆内存，直到首次插入或显式预留容量。

use alloc::vec::Vec;
use core::{borrow::Borrow, mem};

/// 首次分配的最小桶数量（2 的幂）。
const MIN_CAPACITY: usize = 8;

/// 哈希表中的单个条目。
#[derive(Clone, Debug)]
pub(crate) struct Bucket<K, V> {
    pub(crate) hash: u64,
    pub(crate) key: K,
    pub(crate) value: V,
}

/// 单分片内部的 Robin Hood 哈希表。
#[derive(Clone, Debug)]
pub(crate) struct ShardMap<K, V> {
    buckets: Vec<Option<Bucket<K, V>>>,
    len: usize,
}

impl<K, V> Default for ShardMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> ShardMap<K, V> {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            buckets: Vec::new(),
            len: 0,
        }
    }

    pub(crate) fn with_capacity(capacity: usize) -> Self {
        if capacity == 0 {
            return Self::new();
        }
        let bucket_count = capacity_to_buckets(capacity);
        let mut buckets = Vec::with_capacity(bucket_count);
        buckets.resize_with(bucket_count, || None);
        Self { buckets, len: 0 }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 返回当前在不触发扩容前提下可容纳的最大元素数（75% 负载因子）。
    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        (self.buckets.len() * 3) / 4
    }

    #[inline]
    pub(crate) fn buckets(&self) -> &[Option<Bucket<K, V>>] {
        &self.buckets
    }

    #[inline]
    pub(crate) fn buckets_mut(&mut self) -> &mut [Option<Bucket<K, V>>] {
        &mut self.buckets
    }

    #[inline]
    pub(crate) fn bucket_ref(&self, idx: usize) -> Option<(&K, &V)> {
        self.buckets[idx].as_ref().map(|b| (&b.key, &b.value))
    }

    #[inline]
    pub(crate) fn bucket_mut(&mut self, idx: usize) -> Option<(&K, &mut V)> {
        self.buckets[idx].as_mut().map(|b| (&b.key, &mut b.value))
    }

    #[inline]
    pub(crate) fn into_buckets(self) -> Vec<Option<Bucket<K, V>>> {
        self.buckets
    }

    /// 按哈希与键查找槽位下标。
    pub(crate) fn find_index<Q>(&self, hash: u64, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        if self.len == 0 {
            return None;
        }
        let mask = self.buckets.len() - 1;
        let mut idx = (hash as usize) & mask;
        let mut dist = 0usize;

        loop {
            let bucket = self.buckets[idx].as_ref()?;
            if bucket.hash == hash && bucket.key.borrow() == key {
                return Some(idx);
            }
            let existing_dist = probe_distance(idx, bucket.hash, mask);
            if existing_dist < dist {
                return None;
            }
            idx = (idx + 1) & mask;
            dist += 1;
        }
    }

    /// 插入键值对；若键已存在则替换旧值并返回旧值。
    pub(crate) fn insert(&mut self, hash: u64, key: K, value: V) -> Option<V>
    where
        K: Eq,
    {
        if let Some(idx) = self.find_index(hash, &key) {
            let bucket = self.buckets[idx].as_mut().expect("indexed bucket occupied");
            return Some(mem::replace(&mut bucket.value, value));
        }

        self.insert_unique(hash, key, value);
        None
    }

    /// 插入一个保证当前表中不存在的新键，返回该新键最终落位的槽位下标。
    pub(crate) fn insert_unique(&mut self, hash: u64, key: K, value: V) -> usize {
        self.reserve_one();
        self.insert_unique_no_grow(Bucket { hash, key, value })
    }

    /// 移除指定槽位的元素，并执行向后移位以保持 Robin Hood 不变量。
    pub(crate) fn remove_at(&mut self, mut idx: usize) -> (K, V) {
        let removed = self.buckets[idx].take().expect("remove_at on empty bucket");
        self.len -= 1;

        let mask = self.buckets.len() - 1;
        loop {
            let next = (idx + 1) & mask;
            match &self.buckets[next] {
                None => break,
                Some(bucket) => {
                    if probe_distance(next, bucket.hash, mask) == 0 {
                        break;
                    }
                }
            }
            self.buckets[idx] = self.buckets[next].take();
            idx = next;
        }

        (removed.key, removed.value)
    }

    /// 按键移除元素并返回 `(K, V)`。
    pub(crate) fn remove<Q>(&mut self, hash: u64, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        let idx = self.find_index(hash, key)?;
        Some(self.remove_at(idx))
    }

    /// 仅当谓词返回 `true` 时移除对应元素。
    pub(crate) fn remove_if<Q>(
        &mut self,
        hash: u64,
        key: &Q,
        f: impl FnOnce(&K, &V) -> bool,
    ) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        let idx = self.find_index(hash, key)?;
        let should_remove = {
            let bucket = self.buckets[idx].as_ref().expect("indexed bucket occupied");
            f(&bucket.key, &bucket.value)
        };
        if should_remove {
            Some(self.remove_at(idx))
        } else {
            None
        }
    }

    /// 仅当可变谓词返回 `true` 时移除对应元素。
    pub(crate) fn remove_if_mut<Q>(
        &mut self,
        hash: u64,
        key: &Q,
        f: impl FnOnce(&K, &mut V) -> bool,
    ) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        let idx = self.find_index(hash, key)?;
        let should_remove = {
            let bucket = self.buckets[idx].as_mut().expect("indexed bucket occupied");
            f(&bucket.key, &mut bucket.value)
        };
        if should_remove {
            Some(self.remove_at(idx))
        } else {
            None
        }
    }

    /// 原地变换某个键对应的值。
    ///
    /// 若闭包发生 panic，该条目会被安全移除而不会留下未初始化内存。
    pub(crate) fn alter<Q>(&mut self, hash: u64, key: &Q, f: impl FnOnce(&K, V) -> V)
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        let Some(idx) = self.find_index(hash, key) else {
            return;
        };
        let (k, v) = self.remove_at(idx);
        let new_v = f(&k, v);
        self.insert_unique(hash, k, new_v);
    }

    /// 原地变换分片中的所有值。
    pub(crate) fn alter_all(&mut self, mut f: impl FnMut(&K, V) -> V) {
        for slot in &mut self.buckets {
            if let Some(bucket) = slot.take() {
                self.len -= 1;
                let new_value = f(&bucket.key, bucket.value);
                *slot = Some(Bucket {
                    hash: bucket.hash,
                    key: bucket.key,
                    value: new_value,
                });
                self.len += 1;
            }
        }
    }

    /// 仅保留使谓词返回 `true` 的条目，每个元素严格访问一次。
    pub(crate) fn retain(&mut self, mut f: impl FnMut(&K, &mut V) -> bool) {
        if self.len == 0 {
            return;
        }
        let cap = self.buckets.len();
        // 因为负载因子上限为 75%，表中必然至少存在一个空槽。
        // 从某个空槽的后继开始遍历，可保证向后移位删除不会把已访问元素拉回当前位置。
        let empty_idx = self
            .buckets
            .iter()
            .position(Option::is_none)
            .expect("shard table must have at least one empty slot");
        let start = (empty_idx + 1) & (cap - 1);

        let mut step = 0usize;
        while step < cap {
            let idx = (start + step) & (cap - 1);
            let keep = match self.buckets[idx].as_mut() {
                None => {
                    step += 1;
                    continue;
                }
                Some(bucket) => f(&bucket.key, &mut bucket.value),
            };
            if keep {
                step += 1;
            } else {
                self.remove_at(idx);
                // 不增加 step：新移位到 idx 的元素尚未访问。
            }
        }
    }

    /// 清空所有元素但保留已分配桶数组。
    pub(crate) fn clear(&mut self) {
        if self.len == 0 {
            return;
        }
        for slot in &mut self.buckets {
            *slot = None;
        }
        self.len = 0;
    }

    /// 按当前元素数量收缩桶数组容量。
    pub(crate) fn shrink_to_fit(&mut self) {
        if self.len == 0 {
            self.buckets = Vec::new();
            return;
        }
        let target = capacity_to_buckets(self.len);
        if target < self.buckets.len() {
            self.rehash(target);
        }
    }

    /// 确保至少还能再插入一个元素。
    fn reserve_one(&mut self) {
        let cap = self.buckets.len();
        if cap == 0 {
            self.rehash(MIN_CAPACITY);
        } else if (self.len + 1) * 4 > cap * 3 {
            let new_cap = cap.checked_mul(2).expect("shard table capacity overflow");
            self.rehash(new_cap);
        }
    }

    fn rehash(&mut self, new_cap: usize) {
        debug_assert!(new_cap.is_power_of_two() && new_cap >= MIN_CAPACITY);
        let old_buckets = mem::replace(&mut self.buckets, {
            let mut v = Vec::with_capacity(new_cap);
            v.resize_with(new_cap, || None);
            v
        });
        self.len = 0;
        for bucket in old_buckets.into_iter().flatten() {
            self.insert_unique_no_grow(bucket);
        }
    }

    fn insert_unique_no_grow(&mut self, mut incoming: Bucket<K, V>) -> usize {
        let mask = self.buckets.len() - 1;
        let mut idx = (incoming.hash as usize) & mask;
        let mut dist = 0usize;
        let mut inserted_idx = None;

        loop {
            match &mut self.buckets[idx] {
                None => {
                    self.buckets[idx] = Some(incoming);
                    self.len += 1;
                    return inserted_idx.unwrap_or(idx);
                }
                Some(existing) => {
                    let existing_dist = probe_distance(idx, existing.hash, mask);
                    if existing_dist < dist {
                        if inserted_idx.is_none() {
                            inserted_idx = Some(idx);
                        }
                        mem::swap(existing, &mut incoming);
                        dist = existing_dist;
                    }
                }
            }
            idx = (idx + 1) & mask;
            dist += 1;
        }
    }
}

#[inline]
const fn probe_distance(slot_idx: usize, hash: u64, mask: usize) -> usize {
    slot_idx.wrapping_sub(hash as usize) & mask
}

#[inline]
fn capacity_to_buckets(capacity: usize) -> usize {
    // 保证 capacity * 4 <= buckets * 3
    let required = capacity.saturating_mul(4).div_ceil(3);
    required.max(MIN_CAPACITY).next_power_of_two()
}
