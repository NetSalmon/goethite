//! 持有分片写锁的原子条目视图：[`Entry`]、[`OccupiedEntry`] 与 [`VacantEntry`]。

use core::{
    fmt::{self, Debug},
    mem,
};

use goethite_sync::rwlock::RwLockWriteGuard;

use crate::{mapref::RefMut, table::ShardMap};

/// 映射中某个键的条目视图，可用于原子地执行「查找并插入 / 更新 / 删除」。
pub enum Entry<'a, K, V> {
    /// 键已存在于映射中。
    Occupied(OccupiedEntry<'a, K, V>),
    /// 键尚未存在于映射中。
    Vacant(VacantEntry<'a, K, V>),
}

impl<'a, K, V> Entry<'a, K, V> {
    /// 若键不存在则插入 `value`，并返回对应值的可变引用守卫。
    #[inline]
    pub fn or_insert(self, value: V) -> RefMut<'a, K, V> {
        match self {
            Self::Occupied(entry) => entry.into_ref(),
            Self::Vacant(entry) => entry.insert(value),
        }
    }

    /// 若键不存在则调用 `f` 计算值并插入，返回对应值的可变引用守卫。
    #[inline]
    pub fn or_insert_with(self, f: impl FnOnce() -> V) -> RefMut<'a, K, V> {
        match self {
            Self::Occupied(entry) => entry.into_ref(),
            Self::Vacant(entry) => entry.insert(f()),
        }
    }

    /// 若键不存在则将键的只读引用传入 `f` 计算值并插入，返回可变引用守卫。
    #[inline]
    pub fn or_insert_with_key(self, f: impl FnOnce(&K) -> V) -> RefMut<'a, K, V> {
        match self {
            Self::Occupied(entry) => entry.into_ref(),
            Self::Vacant(entry) => {
                let value = f(entry.key());
                entry.insert(value)
            }
        }
    }

    /// 若键不存在则尝试调用 `f` 计算值并插入；若 `f` 返回 `Err`，则不插入并返回该错误。
    #[inline]
    pub fn or_try_insert_with<E>(
        self,
        f: impl FnOnce() -> Result<V, E>,
    ) -> Result<RefMut<'a, K, V>, E> {
        match self {
            Self::Occupied(entry) => Ok(entry.into_ref()),
            Self::Vacant(entry) => Ok(entry.insert(f()?)),
        }
    }

    /// 若键不存在则插入 `V::default()`，并返回可变引用守卫。
    #[inline]
    pub fn or_default(self) -> RefMut<'a, K, V>
    where
        V: Default,
    {
        match self {
            Self::Occupied(entry) => entry.into_ref(),
            Self::Vacant(entry) => entry.insert(V::default()),
        }
    }

    /// 若键已存在，则先调用 `f` 原地修改现有值，再返回 `self` 以便链式调用。
    #[inline]
    pub fn and_modify(mut self, f: impl FnOnce(&mut V)) -> Self {
        if let Self::Occupied(entry) = &mut self {
            f(entry.get_mut());
        }
        self
    }

    /// 返回当前条目对应键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        match self {
            Self::Occupied(entry) => entry.key(),
            Self::Vacant(entry) => entry.key(),
        }
    }

    /// 无论键是否已存在，均将其值设为 `value` 并返回可变引用守卫。
    #[inline]
    pub fn insert(self, value: V) -> RefMut<'a, K, V> {
        match self {
            Self::Occupied(mut entry) => {
                entry.insert(value);
                entry.into_ref()
            }
            Self::Vacant(entry) => entry.insert(value),
        }
    }

    /// 无论键是否已存在，均将其值设为 `value` 并返回 [`OccupiedEntry`]。
    #[inline]
    pub fn insert_entry(self, value: V) -> OccupiedEntry<'a, K, V> {
        match self {
            Self::Occupied(mut entry) => {
                entry.insert(value);
                entry
            }
            Self::Vacant(entry) => entry.insert_entry(value),
        }
    }
}

impl<K: Debug, V: Debug> Debug for Entry<'_, K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Occupied(entry) => f.debug_tuple("Entry::Occupied").field(entry).finish(),
            Self::Vacant(entry) => f.debug_tuple("Entry::Vacant").field(entry).finish(),
        }
    }
}

/// 指向已存在条目的独占视图。
pub struct OccupiedEntry<'a, K, V> {
    guard: RwLockWriteGuard<'a, ShardMap<K, V>>,
    idx: usize,
}

impl<'a, K, V> OccupiedEntry<'a, K, V> {
    #[inline]
    pub(crate) fn new(guard: RwLockWriteGuard<'a, ShardMap<K, V>>, idx: usize) -> Self {
        Self { guard, idx }
    }

    /// 返回条目键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        self.guard
            .bucket_ref(self.idx)
            .expect("occupied entry bucket missing")
            .0
    }

    /// 返回条目值的只读引用。
    #[inline]
    pub fn get(&self) -> &V {
        self.guard
            .bucket_ref(self.idx)
            .expect("occupied entry bucket missing")
            .1
    }

    /// 返回条目值的可变引用。
    #[inline]
    pub fn get_mut(&mut self) -> &mut V {
        self.guard
            .bucket_mut(self.idx)
            .expect("occupied entry bucket missing")
            .1
    }

    /// 转换为持有分片写锁的 [`RefMut`]。
    #[inline]
    pub fn into_ref(self) -> RefMut<'a, K, V> {
        RefMut::from_guard_and_index(self.guard, self.idx)
    }

    /// 用新值替换当前值，并返回旧值。
    #[inline]
    pub fn insert(&mut self, value: V) -> V {
        mem::replace(self.get_mut(), value)
    }

    /// 移除该条目并返回其值。
    #[inline]
    pub fn remove(self) -> V {
        self.remove_entry().1
    }

    /// 移除该条目并返回 `(key, value)`。
    #[inline]
    pub fn remove_entry(mut self) -> (K, V) {
        self.guard.remove_at(self.idx)
    }

    /// 用新值替换当前值，返回旧值的同时释放写锁。
    #[inline]
    pub fn replace_entry(mut self, value: V) -> V {
        self.insert(value)
    }
}

impl<K: Debug, V: Debug> Debug for OccupiedEntry<'_, K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OccupiedEntry")
            .field("key", self.key())
            .field("value", self.get())
            .finish()
    }
}

/// 指向空缺槽位的独占视图。
pub struct VacantEntry<'a, K, V> {
    guard: RwLockWriteGuard<'a, ShardMap<K, V>>,
    hash: u64,
    key: K,
}

impl<'a, K, V> VacantEntry<'a, K, V> {
    #[inline]
    pub(crate) fn new(guard: RwLockWriteGuard<'a, ShardMap<K, V>>, hash: u64, key: K) -> Self {
        Self { guard, hash, key }
    }

    /// 返回待插入键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        &self.key
    }

    /// 放弃插入并取回键的所有权。
    #[inline]
    pub fn into_key(self) -> K {
        self.key
    }

    /// 插入新值，并返回持有分片写锁的 [`RefMut`]。
    #[inline]
    pub fn insert(mut self, value: V) -> RefMut<'a, K, V> {
        let idx = self.guard.insert_unique(self.hash, self.key, value);
        RefMut::from_guard_and_index(self.guard, idx)
    }

    /// 插入新值，并返回对应的 [`OccupiedEntry`]。
    #[inline]
    pub fn insert_entry(mut self, value: V) -> OccupiedEntry<'a, K, V> {
        let idx = self.guard.insert_unique(self.hash, self.key, value);
        OccupiedEntry::new(self.guard, idx)
    }
}

impl<K: Debug, V> Debug for VacantEntry<'_, K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VacantEntry")
            .field("key", &self.key)
            .finish()
    }
}
