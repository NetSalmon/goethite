//! 分片锁守卫引用类型：[`Ref`]、[`RefMut`]、[`RefMulti`]、[`RefMutMulti`]
//! 以及映射视图 [`MappedRef`]、[`MappedRefMut`]。
//!
//! 这些类型在持有对应分片读锁或写锁的同时，直接暴露条目键值的借用；
//! 当引用被 `drop` 时，自动释放分片锁。

use alloc::sync::Arc;
use core::{
    fmt::{self, Debug},
    marker::PhantomData,
    ops::{Deref, DerefMut},
};

use goethite_sync::rwlock::{RwLockReadGuard, RwLockWriteGuard};

use crate::table::ShardMap;

/// 非阻塞查询（如 [`DashMap::try_get`](crate::DashMap::try_get)）的结果。
#[derive(Debug, PartialEq, Eq)]
pub enum TryResult<R> {
    /// 目标键存在，并成功获取对应分片的锁。
    Present(R),
    /// 目标键不存在（已成功获取分片锁并确认未命中）。
    Absent,
    /// 目标分片当前已被冲突的锁占用，未能立即获取。
    Locked,
}

impl<R> TryResult<R> {
    /// 若为 [`TryResult::Present`] 则返回 `true`。
    #[inline]
    pub const fn is_present(&self) -> bool {
        matches!(self, Self::Present(_))
    }

    /// 若为 [`TryResult::Absent`] 则返回 `true`。
    #[inline]
    pub const fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    /// 若为 [`TryResult::Locked`] 则返回 `true`。
    #[inline]
    pub const fn is_locked(&self) -> bool {
        matches!(self, Self::Locked)
    }

    /// 取出 [`TryResult::Present`] 中的值，其余情况返回 `None`。
    #[inline]
    pub fn try_unwrap(self) -> Option<R> {
        match self {
            Self::Present(r) => Some(r),
            Self::Absent | Self::Locked => None,
        }
    }

    /// 取出 [`TryResult::Present`] 中的值，若为其余变体则 panic。
    #[inline]
    pub fn unwrap(self) -> R {
        match self {
            Self::Present(r) => r,
            Self::Absent => panic!("called `TryResult::unwrap()` on an `Absent` value"),
            Self::Locked => panic!("called `TryResult::unwrap()` on a `Locked` value"),
        }
    }
}

/// 持有分片读锁的单个条目只读引用。
pub struct Ref<'a, K, V> {
    _guard: RwLockReadGuard<'a, ShardMap<K, V>>,
    k: *const K,
    v: *const V,
}

impl<'a, K, V> Ref<'a, K, V> {
    pub(crate) fn from_guard_and_index(
        guard: RwLockReadGuard<'a, ShardMap<K, V>>,
        idx: usize,
    ) -> Self {
        let (k_ref, v_ref) = guard.bucket_ref(idx).expect("indexed bucket occupied");
        let k: *const K = k_ref;
        let v: *const V = v_ref;
        Self {
            _guard: guard,
            k,
            v,
        }
    }

    /// 返回条目键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        // SAFETY: `_guard` 持有分片读锁，保证底层 `ShardMap` 不会修改或重分配，
        // `k` 在 `Ref` 存活期间始终有效且不可变。
        unsafe { &*self.k }
    }

    /// 返回条目值的只读引用。
    #[inline]
    pub fn value(&self) -> &V {
        // SAFETY: 同 `key()`。
        unsafe { &*self.v }
    }

    /// 同时返回键与值的只读引用。
    #[inline]
    pub fn pair(&self) -> (&K, &V) {
        (self.key(), self.value())
    }

    /// 将值引用映射为子字段或派生引用，同时继续持有分片读锁。
    pub fn map<F, T: ?Sized>(self, f: F) -> MappedRef<'a, K, V, T>
    where
        F: FnOnce(&V) -> &T,
    {
        // SAFETY: `self._guard` 仍持有读锁且即将转移到 `MappedRef`。
        let mapped: *const T = f(unsafe { &*self.v });
        MappedRef {
            _guard: self._guard,
            k: self.k,
            v: mapped,
        }
    }

    /// 尝试将值引用映射为子字段或派生引用；若闭包返回 `None` 则返回 `Err(self)`。
    pub fn try_map<F, T: ?Sized>(self, f: F) -> Result<MappedRef<'a, K, V, T>, Self>
    where
        F: FnOnce(&V) -> Option<&T>,
    {
        // SAFETY: `self._guard` 持有读锁。
        match f(unsafe { &*self.v }) {
            Some(mapped) => {
                let v: *const T = mapped;
                Ok(MappedRef {
                    _guard: self._guard,
                    k: self.k,
                    v,
                })
            }
            None => Err(self),
        }
    }
}

impl<K, V> Deref for Ref<'_, K, V> {
    type Target = V;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.value()
    }
}

impl<K: Debug, V: Debug> Debug for Ref<'_, K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ref")
            .field("key", self.key())
            .field("value", self.value())
            .finish()
    }
}

/// 持有分片写锁的单个条目可变引用。
pub struct RefMut<'a, K, V> {
    _guard: RwLockWriteGuard<'a, ShardMap<K, V>>,
    k: *const K,
    v: *mut V,
}

impl<'a, K, V> RefMut<'a, K, V> {
    pub(crate) fn from_guard_and_index(
        mut guard: RwLockWriteGuard<'a, ShardMap<K, V>>,
        idx: usize,
    ) -> Self {
        let (k_ref, v_ref) = guard.bucket_mut(idx).expect("indexed bucket occupied");
        let k: *const K = k_ref;
        let v: *mut V = v_ref;
        Self {
            _guard: guard,
            k,
            v,
        }
    }

    /// 返回条目键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        // SAFETY: `_guard` 独占持有分片写锁，保证底层 `ShardMap` 不会重分配，
        // 且 `RefMut` 不会对外暴露 `&mut K`。
        unsafe { &*self.k }
    }

    /// 返回条目值的只读引用。
    #[inline]
    pub fn value(&self) -> &V {
        // SAFETY: `_guard` 独占持有分片写锁，通过 `&self` 借用保证无可变别名。
        unsafe { &*self.v }
    }

    /// 返回条目值的可变引用。
    #[inline]
    pub fn value_mut(&mut self) -> &mut V {
        // SAFETY: `_guard` 独占持有分片写锁，且 `&mut self` 保证独占访问 `v`。
        unsafe { &mut *self.v }
    }

    /// 同时返回键与值的只读引用。
    #[inline]
    pub fn pair(&self) -> (&K, &V) {
        (self.key(), self.value())
    }

    /// 同时返回键的只读引用与值的可变引用。
    #[inline]
    pub fn pair_mut(&mut self) -> (&K, &mut V) {
        // SAFETY: `k` 与 `v` 指向同一 `Bucket` 的不同字段，互不重叠。
        unsafe { (&*self.k, &mut *self.v) }
    }

    /// 将可变值引用映射为子字段或派生可变引用，同时继续持有分片写锁。
    pub fn map<F, T: ?Sized>(self, f: F) -> MappedRefMut<'a, K, V, T>
    where
        F: FnOnce(&mut V) -> &mut T,
    {
        // SAFETY: `self._guard` 独占持有写锁且即将转移到 `MappedRefMut`。
        let mapped: *mut T = f(unsafe { &mut *self.v });
        MappedRefMut {
            _guard: self._guard,
            k: self.k,
            v: mapped,
        }
    }

    /// 尝试将可变值引用映射为子字段或派生可变引用；若闭包返回 `None` 则返回 `Err(self)`。
    pub fn try_map<F, T: ?Sized>(self, f: F) -> Result<MappedRefMut<'a, K, V, T>, Self>
    where
        F: FnOnce(&mut V) -> Option<&mut T>,
    {
        // SAFETY: `self._guard` 独占持有写锁。
        match f(unsafe { &mut *self.v }) {
            Some(mapped) => {
                let v: *mut T = mapped;
                Ok(MappedRefMut {
                    _guard: self._guard,
                    k: self.k,
                    v,
                })
            }
            None => Err(self),
        }
    }
}

impl<K, V> Deref for RefMut<'_, K, V> {
    type Target = V;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.value()
    }
}

impl<K, V> DerefMut for RefMut<'_, K, V> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.value_mut()
    }
}

impl<K: Debug, V: Debug> Debug for RefMut<'_, K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RefMut")
            .field("key", self.key())
            .field("value", self.value())
            .finish()
    }
}

/// 由 [`Ref::map`] 或 [`Ref::try_map`] 产生的映射只读引用。
pub struct MappedRef<'a, K, V, T: ?Sized> {
    _guard: RwLockReadGuard<'a, ShardMap<K, V>>,
    k: *const K,
    v: *const T,
}

impl<K, V, T: ?Sized> MappedRef<'_, K, V, T> {
    /// 返回条目键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        // SAFETY: `_guard` 持有分片读锁，`k` 始终有效。
        unsafe { &*self.k }
    }

    /// 返回映射后值的只读引用。
    #[inline]
    pub fn value(&self) -> &T {
        // SAFETY: `_guard` 持有分片读锁，`v` 派生自同一锁保护下的 `V`。
        unsafe { &*self.v }
    }

    /// 同时返回键与映射值的只读引用。
    #[inline]
    pub fn pair(&self) -> (&K, &T) {
        (self.key(), self.value())
    }
}

impl<K, V, T: ?Sized> Deref for MappedRef<'_, K, V, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.value()
    }
}

impl<K: Debug, V, T: Debug + ?Sized> Debug for MappedRef<'_, K, V, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedRef")
            .field("key", self.key())
            .field("value", &self.value())
            .finish()
    }
}

/// 由 [`RefMut::map`] 或 [`RefMut::try_map`] 产生的映射可变引用。
pub struct MappedRefMut<'a, K, V, T: ?Sized> {
    _guard: RwLockWriteGuard<'a, ShardMap<K, V>>,
    k: *const K,
    v: *mut T,
}

impl<K, V, T: ?Sized> MappedRefMut<'_, K, V, T> {
    /// 返回条目键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        // SAFETY: `_guard` 独占持有分片写锁，`k` 始终有效且不被可变借用。
        unsafe { &*self.k }
    }

    /// 返回映射后值的只读引用。
    #[inline]
    pub fn value(&self) -> &T {
        // SAFETY: `_guard` 独占持有分片写锁，通过 `&self` 访问无可变别名。
        unsafe { &*self.v }
    }

    /// 返回映射后值的可变引用。
    #[inline]
    pub fn value_mut(&mut self) -> &mut T {
        // SAFETY: `_guard` 独占持有分片写锁，且 `&mut self` 保证独占访问。
        unsafe { &mut *self.v }
    }

    /// 同时返回键与映射值的只读引用。
    #[inline]
    pub fn pair(&self) -> (&K, &T) {
        (self.key(), self.value())
    }

    /// 同时返回键的只读引用与映射值的可变引用。
    #[inline]
    pub fn pair_mut(&mut self) -> (&K, &mut T) {
        // SAFETY: `k` 与 `v` 分别来自键与值字段，互不重叠。
        unsafe { (&*self.k, &mut *self.v) }
    }
}

impl<K, V, T: ?Sized> Deref for MappedRefMut<'_, K, V, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.value()
    }
}

impl<K, V, T: ?Sized> DerefMut for MappedRefMut<'_, K, V, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.value_mut()
    }
}

impl<K: Debug, V, T: Debug + ?Sized> Debug for MappedRefMut<'_, K, V, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedRefMut")
            .field("key", self.key())
            .field("value", &self.value())
            .finish()
    }
}

/// 迭代过程中产出的只读条目引用，与迭代器共享当前分片的读锁。
pub struct RefMulti<'a, K, V> {
    _guard: Arc<RwLockReadGuard<'a, ShardMap<K, V>>>,
    k: *const K,
    v: *const V,
}

impl<'a, K, V> RefMulti<'a, K, V> {
    /// # Safety
    ///
    /// `k` 与 `v` 必须指向由 `guard` 锁保护的 `ShardMap` 中的有效且不可变槽位。
    pub(crate) unsafe fn new(
        guard: Arc<RwLockReadGuard<'a, ShardMap<K, V>>>,
        k: *const K,
        v: *const V,
    ) -> Self {
        Self {
            _guard: guard,
            k,
            v,
        }
    }

    /// 返回条目键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        // SAFETY: `_guard` 保持分片读锁有效，底层缓冲不会修改或释放。
        unsafe { &*self.k }
    }

    /// 返回条目值的只读引用。
    #[inline]
    pub fn value(&self) -> &V {
        // SAFETY: 同 `key()`。
        unsafe { &*self.v }
    }

    /// 同时返回键与值的只读引用。
    #[inline]
    pub fn pair(&self) -> (&K, &V) {
        (self.key(), self.value())
    }
}

impl<K, V> Deref for RefMulti<'_, K, V> {
    type Target = V;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.value()
    }
}

impl<K: Debug, V: Debug> Debug for RefMulti<'_, K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RefMulti")
            .field("key", self.key())
            .field("value", self.value())
            .finish()
    }
}

/// 迭代过程中产出的可变条目引用，与迭代器共享当前分片的写锁。
pub struct RefMutMulti<'a, K, V> {
    _guard: Arc<RwLockWriteGuard<'a, ShardMap<K, V>>>,
    k: *const K,
    v: *mut V,
    _marker: PhantomData<&'a mut V>,
}

impl<'a, K, V> RefMutMulti<'a, K, V> {
    /// # Safety
    ///
    /// `k` 与 `v` 必须指向由 `guard` 独占锁保护的 `ShardMap` 中的有效槽位，
    /// 且调用方保证同一槽位不会被构造出多个 `RefMutMulti`。
    pub(crate) unsafe fn new(
        guard: Arc<RwLockWriteGuard<'a, ShardMap<K, V>>>,
        k: *const K,
        v: *mut V,
    ) -> Self {
        Self {
            _guard: guard,
            k,
            v,
            _marker: PhantomData,
        }
    }

    /// 返回条目键的只读引用。
    #[inline]
    pub fn key(&self) -> &K {
        // SAFETY: `_guard` 保持分片写锁有效，且 `k` 仅用于只读访问。
        unsafe { &*self.k }
    }

    /// 返回条目值的只读引用。
    #[inline]
    pub fn value(&self) -> &V {
        // SAFETY: 每个槽位只产出唯一 `RefMutMulti`，无其他别名。
        unsafe { &*self.v }
    }

    /// 返回条目值的可变引用。
    #[inline]
    pub fn value_mut(&mut self) -> &mut V {
        // SAFETY: 每个槽位只产出唯一 `RefMutMulti`，且 `&mut self` 保证独占访问。
        unsafe { &mut *self.v }
    }

    /// 同时返回键与值的只读引用。
    #[inline]
    pub fn pair(&self) -> (&K, &V) {
        (self.key(), self.value())
    }

    /// 同时返回键的只读引用与值的可变引用。
    #[inline]
    pub fn pair_mut(&mut self) -> (&K, &mut V) {
        // SAFETY: `k` 与 `v` 指向同一 `Bucket` 的不同字段，互不重叠。
        unsafe { (&*self.k, &mut *self.v) }
    }
}

impl<K, V> Deref for RefMutMulti<'_, K, V> {
    type Target = V;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.value()
    }
}

impl<K, V> DerefMut for RefMutMulti<'_, K, V> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.value_mut()
    }
}

impl<K: Debug, V: Debug> Debug for RefMutMulti<'_, K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RefMutMulti")
            .field("key", self.key())
            .field("value", self.value())
            .finish()
    }
}
