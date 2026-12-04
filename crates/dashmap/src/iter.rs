//! [`DashMap`](crate::DashMap) 的只读、可变与所有权迭代器。
//!
//! [`Iter`] 与 [`IterMut`] 按分片下标升序逐个加锁并遍历；在推进到下一个分片时，
//! 会释放迭代器对上一个分片的锁引用。

use alloc::{boxed::Box, sync::Arc, vec};
use core::iter::FusedIterator;

use goethite_sync::rwlock::{RwLockReadGuard, RwLockWriteGuard};

use crate::{
    Shard,
    mapref::{RefMulti, RefMutMulti},
    table::{Bucket, ShardMap},
};

struct ActiveReadShard<'a, K, V> {
    guard: Arc<RwLockReadGuard<'a, ShardMap<K, V>>>,
    ptr: *const Option<Bucket<K, V>>,
    len: usize,
    idx: usize,
}

/// [`DashMap::iter`](crate::DashMap::iter) 返回的只读迭代器。
pub struct Iter<'a, K, V> {
    shards: &'a [Shard<K, V>],
    shard_idx: usize,
    current: Option<ActiveReadShard<'a, K, V>>,
}

impl<'a, K, V> Iter<'a, K, V> {
    pub(crate) fn new(shards: &'a [Shard<K, V>]) -> Self {
        Self {
            shards,
            shard_idx: 0,
            current: None,
        }
    }
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = RefMulti<'a, K, V>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(active) = self.current.as_mut() {
                while active.idx < active.len {
                    let idx = active.idx;
                    active.idx += 1;
                    // SAFETY: `active.guard` 持有该分片读锁，`ptr` 与 `len` 来自
                    // `ShardMap::buckets()` 且 `idx < len`。
                    let slot = unsafe { &*active.ptr.add(idx) };
                    if let Some(bucket) = slot.as_ref() {
                        let k: *const K = &bucket.key;
                        let v: *const V = &bucket.value;
                        // SAFETY: `k`、`v` 由 `active.guard` 保护，且我们把 `Arc` 克隆交给 `RefMulti`。
                        return Some(unsafe { RefMulti::new(Arc::clone(&active.guard), k, v) });
                    }
                }
                self.current = None;
            }

            if self.shard_idx >= self.shards.len() {
                return None;
            }

            let guard = self.shards[self.shard_idx].read();
            self.shard_idx += 1;

            let slice = guard.buckets();
            if slice.is_empty() {
                continue;
            }
            let ptr = slice.as_ptr();
            let len = slice.len();
            self.current = Some(ActiveReadShard {
                guard: Arc::new(guard),
                ptr,
                len,
                idx: 0,
            });
        }
    }
}

impl<K, V> FusedIterator for Iter<'_, K, V> {}

struct ActiveWriteShard<'a, K, V> {
    guard: Arc<RwLockWriteGuard<'a, ShardMap<K, V>>>,
    ptr: *mut Option<Bucket<K, V>>,
    len: usize,
    idx: usize,
}

/// [`DashMap::iter_mut`](crate::DashMap::iter_mut) 返回的可变迭代器。
pub struct IterMut<'a, K, V> {
    shards: &'a [Shard<K, V>],
    shard_idx: usize,
    current: Option<ActiveWriteShard<'a, K, V>>,
}

impl<'a, K, V> IterMut<'a, K, V> {
    pub(crate) fn new(shards: &'a [Shard<K, V>]) -> Self {
        Self {
            shards,
            shard_idx: 0,
            current: None,
        }
    }
}

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = RefMutMulti<'a, K, V>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(active) = self.current.as_mut() {
                while active.idx < active.len {
                    let idx = active.idx;
                    active.idx += 1;
                    // SAFETY: `active.guard` 独占持有该分片写锁，`ptr` 与 `len` 在加锁时
                    // 从 `ShardMap::buckets_mut()` 一次性获取，且每个 `idx` 至多访问一次，
                    // 不会与先前产出的任何 `RefMutMulti` 产生指针重叠。
                    let slot = unsafe { &mut *active.ptr.add(idx) };
                    if let Some(bucket) = slot.as_mut() {
                        let k: *const K = &bucket.key;
                        let v: *mut V = &mut bucket.value;
                        // SAFETY: `k`、`v` 由 `active.guard` 独占保护，且该槽位仅此一次被产出。
                        return Some(unsafe { RefMutMulti::new(Arc::clone(&active.guard), k, v) });
                    }
                }
                self.current = None;
            }

            if self.shard_idx >= self.shards.len() {
                return None;
            }

            let mut guard = self.shards[self.shard_idx].write();
            self.shard_idx += 1;

            let slice = guard.buckets_mut();
            if slice.is_empty() {
                continue;
            }
            let ptr = slice.as_mut_ptr();
            let len = slice.len();
            self.current = Some(ActiveWriteShard {
                guard: Arc::new(guard),
                ptr,
                len,
                idx: 0,
            });
        }
    }
}

impl<K, V> FusedIterator for IterMut<'_, K, V> {}

/// 消费 [`DashMap`](crate::DashMap) 的所有权迭代器，按 `(K, V)` 逐项产出。
pub struct OwningIter<K, V> {
    shards: vec::IntoIter<Shard<K, V>>,
    current: vec::IntoIter<Option<Bucket<K, V>>>,
}

impl<K, V> OwningIter<K, V> {
    pub(crate) fn new(shards: Box<[Shard<K, V>]>) -> Self {
        Self {
            shards: shards.into_vec().into_iter(),
            current: alloc::vec::Vec::new().into_iter(),
        }
    }
}

impl<K, V> Iterator for OwningIter<K, V> {
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(bucket) = self.current.by_ref().flatten().next() {
                return Some((bucket.key, bucket.value));
            }

            let shard = self.shards.next()?;
            self.current = shard.into_inner().into_inner().into_buckets().into_iter();
        }
    }
}

impl<K, V> FusedIterator for OwningIter<K, V> {}
