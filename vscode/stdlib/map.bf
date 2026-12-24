//! Open-addressed hash map (`Map[K, V]`) written in pure Blowfish on top of `Array[T]`.
//!
//! Uses power-of-two bucket tables (`Array[Bucket[K, V]]`) with linear probing, cached `u64` key
//! hashes, tombstone tracking, and automatic rehashing at 70% load factor. Because `Array[T]`
//! updates lower to Perceus FBIP reuse tokens, unique `Map` inserts, updates, and removals mutate
//! the backing bucket array in place with zero heap allocations between rehashes.

use std::vec::Vec

/// Individual slot in the open-addressed hash table.
/// Storing the cached `u64` hash avoids recomputing `K.hash()` on probes and rehashes.
type Bucket[K, V] = [#Empty | #Tombstone | #Occupied(u64, K, V)]

/// Open-addressed hash map mapping keys `K: Hashable + Eq` to values `V`, backed by `Array`.
pub opaque type Map[K, V] = {
    buckets: Array[Bucket[K, V]],
    len: usize,
    tombstones: usize,
}

/// Snapshot iterator over a `Map[K, V]` yielding `(K, V)` pairs.
pub opaque type MapIter[K, V] = {
    buckets: Array[Bucket[K, V]],
    idx: usize,
}

/// Minimum non-zero power-of-two bucket capacity allocated on initial growth.
const MIN_MAP_CAP: usize = 8

/// Rounds `min_cap` up to a power of two at least `MIN_MAP_CAP`.
fn next_power_of_two_cap(min_cap: usize) -> usize {
    let mut cap: usize = MIN_MAP_CAP
    while cap < min_cap {
        cap = cap * 2
    }
    cap
}

/// Maps a 64-bit hash to a bucket index within `0..cap` (where `cap` is a power of two).
fn bucket_index(h: u64, cap: usize) -> usize {
    let mask: u64 = (cap - 1).trunc_to_u64()
    bit_and(h, mask).trunc_to_usize()
}

/// Inserts an already-hashed `(h, key, val)` into a freshly allocated bucket array `dst`
/// guaranteed to contain no tombstones and at least one `#Empty` slot.
fn insert_into_buckets[K, V](mut dst: Array[Bucket[K, V]], h: u64, key: K, val: V) {
    let cap = dst.len()
    let mut idx = bucket_index(h, cap)
    loop {
        match dst[idx].inner() {
            #Empty => {
                dst[idx] = Bucket(#Occupied(h, key, val))
                return
            }
            _ => {
                idx = idx + 1
                if idx == cap {
                    idx = 0
                }
            }
        }
    }
}

/// Rehashes all live entries in `self` into a fresh power-of-two bucket table of size `new_cap`.
fn rehash[K, V](mut self: Map[K, V], new_cap: usize) {
    let mut fresh = Array.new[Bucket[K, V]](new_cap, Bucket(#Empty))
    let old_cap = self.buckets.len()
    let mut i: usize = 0
    while i < old_cap {
        match self.buckets[i].inner() {
            #Occupied(h, k, v) => {
                insert_into_buckets(mut fresh, h, k, v)
            }
            _ => {}
        }
        i = i + 1
    }
    self.buckets = fresh
    self.tombstones = 0
}

/// Ensures the table stays below the 70% load factor (counting tombstones) before an insertion.
fn ensure_load[K, V](mut self: Map[K, V]) {
    let cap = self.buckets.len()
    if cap == 0 {
        self.buckets = Array.new[Bucket[K, V]](MIN_MAP_CAP, Bucket(#Empty))
        return
    }
    let used = self.len + self.tombstones + 1
    if used * 10 > cap * 7 {
        // If tombstones caused the rehash while live load is low, reclaim in-place at same cap.
        let target_cap = if self.len * 2 >= cap { cap * 2 } else { cap }
        self.rehash(target_cap)
    }
}

/// Finds the bucket index of `key` (with precomputed hash `h`), or `null` if absent.
fn find_slot[K: Eq, V](buckets: Array[Bucket[K, V]], h: u64, key: K) -> usize? {
    let cap = buckets.len()
    if cap == 0 {
        return null
    }
    let mut idx = bucket_index(h, cap)
    let mut probes: usize = 0
    while probes < cap {
        match buckets[idx].inner() {
            #Empty => return null,
            #Tombstone => {}
            #Occupied(bh, bk, _) => {
                if bh == h and bk == key {
                    return idx
                }
            }
        }
        idx = idx + 1
        if idx == cap {
            idx = 0
        }
        probes = probes + 1
    }
    null
}

/// Mixes two 64-bit hashes into a single entry hash without overflowing checked arithmetic.
fn mix_entry_hash(kh: u64, vh: u64) -> u64 {
    let mut h = bit_xor(kh, bit_xor(vh, 11400714819323198485))
    h = bit_xor(h, shl(h, 13))
    h = bit_xor(h, shr(h, 7))
    h = bit_xor(h, shl(h, 17))
    h
}

// ---------------------------------------------------------------------------
// Associated Constructors
// ---------------------------------------------------------------------------

/// Creates a new empty `Map[K, V]` without allocating on the heap.
pub fn Map.new[K, V]() -> Map[K, V] {
    Map {
        buckets: Array.empty[Bucket[K, V]](),
        len: 0,
        tombstones: 0,
    }
}

/// Creates an empty `Map[K, V]` pre-sized to hold at least `expected_len` entries without rehashing.
pub fn Map.with_capacity[K, V](expected_len: usize) -> Map[K, V] {
    if expected_len == 0 {
        return Map.new[K, V]()
    }
    // Size buckets so `expected_len` entries fit under the 70% load ceiling.
    let needed = (expected_len * 10 + 6) / 7
    let cap = next_power_of_two_cap(needed)
    Map {
        buckets: Array.new[Bucket[K, V]](cap, Bucket(#Empty)),
        len: 0,
        tombstones: 0,
    }
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

/// Returns the number of live key-value entries in the map.
pub fn len[K, V](self: Map[K, V]) -> usize {
    self.len
}

/// Returns `true` if the map contains no entries.
pub fn is_empty[K, V](self: Map[K, V]) -> Bool {
    self.len == 0
}

/// Returns the number of allocated bucket slots in the backing array.
pub fn capacity[K, V](self: Map[K, V]) -> usize {
    self.buckets.len()
}

/// Returns `true` if `key` is present in the map.
pub fn contains_key[K: Hashable + Eq, V](self: Map[K, V], key: K) -> Bool {
    if self.len == 0 {
        return false
    }
    let h = key.hash()
    find_slot(self.buckets, h, key) != null
}

/// Returns the value associated with `key`, or `null` if absent.
pub fn get[K: Hashable + Eq, V](self: Map[K, V], key: K) -> V? {
    if self.len == 0 {
        return null
    }
    let h = key.hash()
    let slot = find_slot(self.buckets, h, key)
    if slot != null {
        match self.buckets[slot].inner() {
            #Occupied(_, _, v) => v,
            _ => null,
        }
    } else {
        null
    }
}

/// Returns `#Ok(value)` if `key` is present, or `#Missing` otherwise.
/// Lossless for nullable value types like `Map[Str, Int?]`.
pub fn try_get[K: Hashable + Eq, V](self: Map[K, V], key: K) -> [#Ok(V) | #Missing] {
    if self.len == 0 {
        return #Missing
    }
    let h = key.hash()
    let slot = find_slot(self.buckets, h, key)
    if slot != null {
        match self.buckets[slot].inner() {
            #Occupied(_, _, v) => #Ok(v),
            _ => #Missing,
        }
    } else {
        #Missing
    }
}

// ---------------------------------------------------------------------------
// Mutation
// ---------------------------------------------------------------------------

/// Inserts `(key, val)` into the map, returning the previous value if `key` was already present
/// (or `null` if newly inserted).
pub fn insert[K: Hashable + Eq, V](mut self: Map[K, V], key: K, val: V) -> V? {
    self.ensure_load()
    let h = key.hash()
    let cap = self.buckets.len()
    let mut idx = bucket_index(h, cap)
    let mut first_tombstone: usize? = null
    let mut probes: usize = 0
    while probes < cap {
        match self.buckets[idx].inner() {
            #Empty => {
                let target = if first_tombstone != null {
                    self.tombstones = self.tombstones - 1
                    first_tombstone
                } else {
                    idx
                }
                self.buckets[target] = Bucket(#Occupied(h, key, val))
                self.len = self.len + 1
                return null
            }
            #Tombstone => {
                if first_tombstone == null {
                    first_tombstone = idx
                }
            }
            #Occupied(bh, bk, old_v) => {
                if bh == h and bk == key {
                    self.buckets[idx] = Bucket(#Occupied(h, key, val))
                    return old_v
                }
            }
        }
        idx = idx + 1
        if idx == cap {
            idx = 0
        }
        probes = probes + 1
    }
    // Fallback if table was saturated by tombstones; rehash and retry once.
    self.rehash(cap * 2)
    self.insert(key, val)
}

/// Removes `key` from the map, returning `#Ok(value)` if present or `#Missing` otherwise.
pub fn remove[K: Hashable + Eq, V](mut self: Map[K, V], key: K) -> [#Ok(V) | #Missing] {
    if self.len == 0 {
        return #Missing
    }
    let h = key.hash()
    let slot = find_slot(self.buckets, h, key)
    if slot != null {
        match self.buckets[slot].inner() {
            #Occupied(_, _, old_v) => {
                self.buckets[slot] = Bucket(#Tombstone)
                self.len = self.len - 1
                self.tombstones = self.tombstones + 1
                #Ok(old_v)
            }
            _ => #Missing,
        }
    } else {
        #Missing
    }
}

/// Removes all entries from the map while keeping allocated bucket storage.
pub fn clear[K, V](mut self: Map[K, V]) {
    let cap = self.buckets.len()
    if cap == 0 {
        return
    }
    let mut i: usize = 0
    while i < cap {
        self.buckets[i] = Bucket(#Empty)
        i = i + 1
    }
    self.len = 0
    self.tombstones = 0
}

/// Returns the existing value for `key`, or inserts and returns `default` if absent.
pub fn get_or_insert[K: Hashable + Eq, V](mut self: Map[K, V], key: K, default: V) -> V {
    match self.try_get(key) {
        #Ok(v) => v,
        #Missing => {
            let _ = self.insert(key, default)
            default
        }
    }
}

/// Retains only entries where `pred(key, value)` returns `true`.
pub effect fn retain[K, V, e](mut self: Map[K, V], pred: effect<e> fn(K, V) -> Bool) {
    let cap = self.buckets.len()
    let mut i: usize = 0
    while i < cap {
        match self.buckets[i].inner() {
            #Occupied(_, k, v) => {
                if not pred(k, v) {
                    self.buckets[i] = Bucket(#Tombstone)
                    self.len = self.len - 1
                    self.tombstones = self.tombstones + 1
                }
            }
            _ => {}
        }
        i = i + 1
    }
}

// ---------------------------------------------------------------------------
// Views & Iteration
// ---------------------------------------------------------------------------

/// Collects all keys in the map into a `Vec[K]`.
pub fn keys[K, V](self: Map[K, V]) -> Vec[K] {
    let mut out = Vec.with_capacity[K](self.len)
    let cap = self.buckets.len()
    let mut i: usize = 0
    while i < cap {
        match self.buckets[i].inner() {
            #Occupied(_, k, _) => out.push(k),
            _ => {}
        }
        i = i + 1
    }
    out
}

/// Collects all values in the map into a `Vec[V]`.
pub fn values[K, V](self: Map[K, V]) -> Vec[V] {
    let mut out = Vec.with_capacity[V](self.len)
    let cap = self.buckets.len()
    let mut i: usize = 0
    while i < cap {
        match self.buckets[i].inner() {
            #Occupied(_, _, v) => out.push(v),
            _ => {}
        }
        i = i + 1
    }
    out
}

/// Collects all `(key, value)` pairs in the map into a `Vec[(K, V)]`.
pub fn entries[K, V](self: Map[K, V]) -> Vec[(K, V)] {
    let mut out = Vec.with_capacity[(K, V)](self.len)
    let cap = self.buckets.len()
    let mut i: usize = 0
    while i < cap {
        match self.buckets[i].inner() {
            #Occupied(_, k, v) => out.push((k, v)),
            _ => {}
        }
        i = i + 1
    }
    out
}

/// Returns a snapshot iterator over `(K, V)` entries in the map.
pub fn iter[K, V](self: Map[K, V]) -> MapIter[K, V] {
    MapIter {
        buckets: self.buckets,
        idx: 0,
    }
}

/// Advances the map iterator to the next occupied bucket.
pub fn next[K, V](mut self: MapIter[K, V]) -> [#Next((K, V)) | #Done] {
    let cap = self.buckets.len()
    while self.idx < cap {
        let cur = self.idx
        self.idx = cur + 1
        match self.buckets[cur].inner() {
            #Occupied(_, k, v) => return #Next((k, v)),
            _ => {}
        }
    }
    #Done
}

// ---------------------------------------------------------------------------
// Standard Prelude Interface Implementations
// ---------------------------------------------------------------------------

impl[K: Hashable + Eq, V] Index[K] for Map[K, V] {
    type Output = V

    fn index(self, key: K) -> V {
        match self.try_get(key) {
            #Ok(v) => v,
            #Missing => panic("Map key not found"),
        }
    }
}

impl[K: Hashable + Eq, V] IndexMut[K] for Map[K, V] {
    fn index_set(mut self, key: K, val: V) {
        let _ = self.insert(key, val)
    }

    effect fn index_modify[R, e](mut self, key: K, f: effect<e> fn(mut V) -> R) -> R {
        let h = key.hash()
        let slot = find_slot(self.buckets, h, key)
        if slot != null {
            match self.buckets[slot].inner() {
                #Occupied(bh, bk, mut cur_v) => {
                    // Vacate slot temporarily so uniquely owned values stay `header == 1`.
                    self.buckets[slot] = Bucket(#Tombstone)
                    let res = f(mut cur_v)
                    self.buckets[slot] = Bucket(#Occupied(bh, bk, cur_v))
                    res
                }
                _ => panic("Map key not found"),
            }
        } else {
            panic("Map key not found")
        }
    }
}

impl[K: Hashable + Eq, V: Eq] Eq for Map[K, V] {
    fn eq(self, other: Map[K, V]) -> Bool {
        if self.len != other.len {
            return false
        }
        let cap = self.buckets.len()
        let mut i: usize = 0
        while i < cap {
            match self.buckets[i].inner() {
                #Occupied(h, k, v) => {
                    let other_slot = find_slot(other.buckets, h, k)
                    if other_slot != null {
                        match other.buckets[other_slot].inner() {
                            #Occupied(_, _, ov) => {
                                if v != ov {
                                    return false
                                }
                            }
                            _ => return false,
                        }
                    } else {
                        return false
                    }
                }
                _ => {}
            }
            i = i + 1
        }
        true
    }
}

impl[K: Display, V: Display] Display for Map[K, V] {
    fn to_str(self) -> Str {
        let mut out = "\{"
        let mut emitted: usize = 0
        let cap = self.buckets.len()
        let mut i: usize = 0
        while i < cap {
            match self.buckets[i].inner() {
                #Occupied(_, k, v) => {
                    if emitted > 0 {
                        out = out + ", "
                    }
                    out = out + k.to_str() + ": " + v.to_str()
                    emitted = emitted + 1
                }
                _ => {}
            }
            i = i + 1
        }
        out + "}"
    }
}

impl[K: Hashable, V: Hashable] Hashable for Map[K, V] {
    fn hash(self) -> u64 {
        // Order-independent commutative XOR over per-entry mixed hashes so equal maps with
        // different insertion orders or capacities hash identically.
        let mut acc: u64 = self.len.hash()
        let cap = self.buckets.len()
        let mut i: usize = 0
        while i < cap {
            match self.buckets[i].inner() {
                #Occupied(kh, _, v) => {
                    acc = bit_xor(acc, mix_entry_hash(kh, v.hash()))
                }
                _ => {}
            }
            i = i + 1
        }
        acc
    }
}
