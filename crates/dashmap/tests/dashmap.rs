use std::{
    collections::BTreeMap,
    hash::{BuildHasher, Hasher},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use goethite_dashmap::{DEFAULT_SHARD_AMOUNT, DashMap, Entry, TryResult};

/// 总是返回固定哈希值的测试哈希器，用于强迫所有键落入同一分片与同一初始桶，
/// 充分验证 Robin Hood 冲突探查、向后移位删除与回绕场景。
#[derive(Clone, Copy, Default)]
struct ConstBuildHasher(u64);

struct ConstHasher(u64);

impl Hasher for ConstHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _bytes: &[u8]) {}
}

impl BuildHasher for ConstBuildHasher {
    type Hasher = ConstHasher;

    fn build_hasher(&self) -> Self::Hasher {
        ConstHasher(self.0)
    }
}

#[test]
fn basic_insert_get_update_remove() {
    let map = DashMap::new();
    assert_eq!(map.shard_amount(), DEFAULT_SHARD_AMOUNT);
    assert!(map.is_empty());
    assert_eq!(map.len(), 0);
    assert_eq!(map.capacity(), 0);

    assert_eq!(map.insert("alpha", 1), None);
    assert_eq!(map.insert("beta", 2), None);
    assert_eq!(map.insert("alpha", 10), Some(1));

    assert!(!map.is_empty());
    assert_eq!(map.len(), 2);
    assert!(map.contains_key("alpha"));
    assert!(map.contains_key("beta"));
    assert!(!map.contains_key("gamma"));

    {
        let r = map.get("alpha").unwrap();
        assert_eq!(*r.key(), "alpha");
        assert_eq!(*r.value(), 10);
        assert_eq!(*r, 10);
        assert_eq!(r.pair(), (&"alpha", &10));
    }

    {
        let mut r = map.get_mut("beta").unwrap();
        *r += 40;
        assert_eq!(*r.value(), 42);
    }
    assert_eq!(*map.get("beta").unwrap(), 42);

    assert_eq!(map.remove("alpha"), Some(("alpha", 10)));
    assert_eq!(map.remove("alpha"), None);
    assert_eq!(map.len(), 1);

    map.clear();
    assert!(map.is_empty());
    assert_eq!(map.len(), 0);
    assert!(map.capacity() > 0);

    map.shrink_to_fit();
    assert_eq!(map.capacity(), 0);
}

#[test]
fn borrowed_key_lookup() {
    let map: DashMap<String, usize> = DashMap::new();
    map.insert(String::from("kernel"), 1);
    map.insert(String::from("userland"), 2);

    assert!(map.contains_key("kernel"));
    assert_eq!(*map.get("kernel").unwrap(), 1);
    *map.get_mut("userland").unwrap() = 20;
    assert_eq!(*map.get("userland").unwrap(), 20);
    assert_eq!(map.remove("kernel"), Some((String::from("kernel"), 1)));
    assert!(!map.contains_key("kernel"));
}

#[test]
fn heavy_hash_collisions_and_backward_shift() {
    // 使用接近表尾的哈希值（低位为 7）同时测试普通冲突与环形回绕。
    let map = DashMap::with_capacity_and_hasher_and_shard_amount(0, ConstBuildHasher(7), 4);
    let total = 200usize;

    for i in 0..total {
        assert_eq!(map.insert(i, i * 3), None);
    }
    assert_eq!(map.len(), total);

    for i in 0..total {
        assert_eq!(*map.get(&i).unwrap(), i * 3);
    }

    // 删除所有偶数键，检查奇数键依然可读且未破坏探查链。
    for i in (0..total).step_by(2) {
        assert_eq!(map.remove(&i), Some((i, i * 3)));
    }
    assert_eq!(map.len(), total / 2);

    for i in 0..total {
        if i % 2 == 0 {
            assert!(map.get(&i).is_none());
        } else {
            assert_eq!(*map.get(&i).unwrap(), i * 3);
        }
    }

    // 使用 retain 只保留 3 的倍数，并验证每个剩余元素恰好被访问一次。
    let mut visited = BTreeMap::new();
    map.retain(|k, v| {
        *visited.entry(*k).or_insert(0usize) += 1;
        *v += 1;
        k % 3 == 0
    });
    assert_eq!(visited.len(), total / 2);
    assert!(visited.values().all(|&count| count == 1));

    for i in 0..total {
        if i % 2 == 1 && i % 3 == 0 {
            assert_eq!(*map.get(&i).unwrap(), i * 3 + 1);
        } else {
            assert!(map.get(&i).is_none());
        }
    }

    map.shrink_to_fit();
    for i in 0..total {
        if i % 2 == 1 && i % 3 == 0 {
            assert_eq!(*map.get(&i).unwrap(), i * 3 + 1);
        }
    }
}

#[test]
fn entry_api_full_flow() {
    let map: DashMap<&str, i32> = DashMap::new();

    {
        let mut r = map.entry("a").or_insert(1);
        assert_eq!(*r, 1);
        *r = 2;
    }
    assert_eq!(*map.get("a").unwrap(), 2);

    assert_eq!(*map.entry("b").or_insert_with(|| 10), 10);
    assert_eq!(*map.entry("ccc").or_insert_with_key(|k| k.len() as i32), 3);
    assert_eq!(*map.entry("def").or_default(), 0);

    let err: Result<_, &str> = map.entry("fail").or_try_insert_with(|| Err("boom"));
    assert!(err.is_err());
    assert!(!map.contains_key("fail"));

    let ok: Result<_, &str> = map.entry("ok").or_try_insert_with(|| Ok(99));
    assert_eq!(*ok.unwrap(), 99);

    map.entry("a").and_modify(|v| *v += 100).or_insert(0);
    assert_eq!(*map.get("a").unwrap(), 102);

    match map.entry("a") {
        Entry::Occupied(mut occ) => {
            assert_eq!(*occ.key(), "a");
            assert_eq!(*occ.get(), 102);
            assert_eq!(occ.insert(200), 102);
            assert_eq!(occ.remove_entry(), ("a", 200));
        }
        Entry::Vacant(_) => panic!("expected occupied entry"),
    }
    assert!(!map.contains_key("a"));

    match map.entry("ghost") {
        Entry::Vacant(vac) => {
            assert_eq!(*vac.key(), "ghost");
            assert_eq!(vac.into_key(), "ghost");
        }
        Entry::Occupied(_) => panic!("expected vacant entry"),
    }
    assert!(!map.contains_key("ghost"));

    assert_eq!(*map.entry("b").insert(777), 777);
    assert_eq!(*map.get("b").unwrap(), 777);
}

#[test]
fn try_get_try_get_mut_and_try_entry() {
    let map = DashMap::with_shard_amount(1);
    map.insert(1u32, 100u32);

    assert!(matches!(map.try_get(&2), TryResult::Absent));
    assert!(matches!(map.try_get_mut(&2), TryResult::Absent));

    {
        let r1 = map.try_get(&1).unwrap();
        let r2 = map.try_get(&1).unwrap();
        assert_eq!(*r1, 100);
        assert_eq!(*r2, 100);
        assert!(matches!(map.try_get_mut(&1), TryResult::Locked));
        assert!(map.try_entry(1).is_none());
    }

    {
        let mut w = map.try_get_mut(&1).unwrap();
        *w = 200;
        assert!(matches!(map.try_get(&1), TryResult::Locked));
        assert!(matches!(map.try_get_mut(&1), TryResult::Locked));
        assert!(map.try_entry(2).is_none());
    }

    match map.try_get(&1) {
        TryResult::Present(v) => assert_eq!(*v, 200),
        other => panic!("expected Present, got {other:?}"),
    }
}

#[test]
fn remove_if_alter_and_mapped_refs() {
    #[derive(Debug, PartialEq, Eq)]
    struct Record {
        name: String,
        score: u32,
    }

    let map = DashMap::new();
    map.insert(
        1u32,
        Record {
            name: String::from("alice"),
            score: 10,
        },
    );
    map.insert(
        2u32,
        Record {
            name: String::from("bob"),
            score: 20,
        },
    );

    {
        let name_ref = map.get(&1).unwrap().map(|rec| rec.name.as_str());
        assert_eq!(*name_ref.key(), 1);
        assert_eq!(&*name_ref, "alice");
    }

    {
        let mut score_ref = map.get_mut(&1).unwrap().map(|rec| &mut rec.score);
        *score_ref += 5;
    }
    assert_eq!(map.get(&1).unwrap().score, 15);

    assert!(
        map.get(&2)
            .unwrap()
            .try_map(|rec| (rec.score > 100).then_some(&rec.score))
            .is_err()
    );

    assert!(map.remove_if(&1, |_, rec| rec.score > 100).is_none());
    assert!(
        map.remove_if_mut(&1, |_, rec| {
            rec.score += 1;
            rec.score == 16
        })
        .is_some()
    );
    assert!(!map.contains_key(&1));

    map.alter(&2, |_, mut rec| {
        rec.score *= 2;
        rec
    });
    assert_eq!(map.get(&2).unwrap().score, 40);

    map.alter_all(|_, mut rec| {
        rec.score += 2;
        rec
    });
    assert_eq!(map.get(&2).unwrap().score, 42);
}

#[test]
fn iterators_clone_eq_from_iter_and_extend() {
    let mut map: DashMap<usize, usize> = (0..64).map(|i| (i, i * 2)).collect();
    assert_eq!(map.len(), 64);

    let cloned = map.clone();
    assert_eq!(map, cloned);

    for mut entry in map.iter_mut() {
        *entry += 1;
    }
    assert_ne!(map, cloned);

    let mut seen = BTreeMap::new();
    for entry in &map {
        seen.insert(*entry.key(), *entry.value());
    }
    assert_eq!(seen.len(), 64);
    for i in 0..64 {
        assert_eq!(seen.get(&i), Some(&(i * 2 + 1)));
    }

    map.extend([(100, 200), (101, 202)]);
    assert_eq!(map.len(), 66);

    let owned: BTreeMap<usize, usize> = map.into_iter().collect();
    assert_eq!(owned.len(), 66);
    assert_eq!(owned.get(&100), Some(&200));
    assert_eq!(owned.get(&101), Some(&202));
}

#[test]
fn drops_values_exactly_once() {
    let drops = Arc::new(AtomicUsize::new(0));

    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    {
        let map = DashMap::new();
        for i in 0..32 {
            map.insert(i, DropCounter(Arc::clone(&drops)));
        }
        // 覆盖 8 个值
        for i in 0..8 {
            let old = map.insert(i, DropCounter(Arc::clone(&drops)));
            assert!(old.is_some());
        }
        assert_eq!(drops.load(Ordering::SeqCst), 8);

        // 删除 8 个值
        for i in 8..16 {
            let _ = map.remove(&i);
        }
        assert_eq!(drops.load(Ordering::SeqCst), 16);

        // retain 删掉偶数键（剩余 0..8 中的 4 个 + 16..32 中的 8 个 = 12 个）
        map.retain(|k, _| k % 2 == 1);
        assert_eq!(drops.load(Ordering::SeqCst), 28);
    }

    // 剩余 12 个在 map 释放时被 drop，总共创建 40 个。
    assert_eq!(drops.load(Ordering::SeqCst), 40);
}

#[test]
#[should_panic(expected = "power of two")]
fn zero_shards_panics() {
    let _map: DashMap<u32, u32> = DashMap::with_shard_amount(0);
}

#[test]
#[should_panic(expected = "power of two")]
fn non_power_of_two_shards_panics() {
    let _map: DashMap<u32, u32> = DashMap::with_shard_amount(3);
}

#[test]
fn concurrent_insert_update_read_and_iterate() {
    let map = Arc::new(DashMap::<usize, usize>::with_capacity(256));
    let threads = 8usize;
    let per_thread = 200usize;

    // 阶段 1：多线程并发对互不相交的键插入，并对共享热点键做原子累加。
    let mut handles = Vec::new();
    for tid in 0..threads {
        let map = Arc::clone(&map);
        handles.push(thread::spawn(move || {
            for i in 0..per_thread {
                let key = tid * 10_000 + i;
                map.insert(key, i);
                assert_eq!(*map.get(&key).unwrap(), i);

                // 共享热点键（16 个槽位）并发累加
                let hot_key = usize::MAX - (i % 16);
                *map.entry(hot_key).or_insert(0) += 1;
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(map.len(), threads * per_thread + 16);
    let hot_sum: usize = (0..16).map(|i| *map.get(&(usize::MAX - i)).unwrap()).sum();
    assert_eq!(hot_sum, threads * per_thread);

    // 阶段 2：并发读、迭代与删除。
    let mut handles = Vec::new();
    for tid in 0..threads {
        let map = Arc::clone(&map);
        handles.push(thread::spawn(move || {
            let mut snapshot_count = 0usize;
            for entry in map.iter() {
                let _ = entry.pair();
                snapshot_count += 1;
            }
            assert!(snapshot_count > 0);

            for i in 0..per_thread {
                let key = tid * 10_000 + i;
                assert_eq!(map.remove(&key), Some((key, i)));
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(map.len(), 16);
}
