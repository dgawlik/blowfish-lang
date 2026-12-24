//! Growable contiguous array (`Vec[T]`) written in pure Blowfish on top of `Array[T]`.
//!
//! `Vec[T]` maintains a backing heap `Array[Slot[T]]` alongside an active element count `len`.
//! Empty vectors (`Vec.new()`) share `Array.empty()` with zero heap allocations and grow
//! geometrically (`0 -> 4 -> 8 -> 16 -> ...`) on demand. Because `Array[T]` element writes lower
//! to Perceus FBIP reuse tokens, pushing, popping, and mutating a uniquely owned `Vec[T]` within
//! capacity performs zero heap allocations.

/// Internal storage slot distinguishing uninitialized spare capacity (`#Empty`) from live
/// elements (`#Some(T)`). Using a nominal variant avoids nullable flattening (`T?? == T?`),
/// making `Vec[T?]` completely lossless for nullable element types.
type Slot[T] = [#Empty | #Some(T)]

/// Growable contiguous sequence with Rust `Vec<T>` parity, backed by `Array[Slot[T]]`.
pub opaque type Vec[T] = {
    data: Array[Slot[T]],
    len: usize,
}

/// Snapshot iterator over a `Vec[T]`, participating in `for x in v` via the UFCS
/// `iter(self)` / `next(mut self)` protocol.
pub opaque type VecIter[T] = {
    data: Array[Slot[T]],
    len: usize,
    idx: usize,
}

/// Minimum non-zero capacity allocated on initial growth.
const MIN_NON_ZERO_CAP: usize = 4

/// Unwraps a live slot within `0..len`.
fn unwrap_slot[T](slot: Slot[T]) -> T {
    match slot.inner() {
        #Some(v) => v,
        #Empty => panic("Vec internal invariant violated: empty slot within len"),
    }
}

/// Reallocates `self.data` to hold exactly `new_cap` slots (`new_cap >= self.len`).
fn realloc_cap[T](mut self: Vec[T], new_cap: usize) {
    if new_cap == 0 {
        self.data = Array.empty[Slot[T]]()
        return
    }
    let mut next = Array.new[Slot[T]](new_cap, Slot(#Empty))
    let mut i: usize = 0
    while i < self.len {
        next[i] = self.data[i]
        i = i + 1
    }
    self.data = next
}

/// Ensures `self` has capacity for at least `needed` total elements using geometric doubling.
fn ensure_capacity[T](mut self: Vec[T], needed: usize) {
    let cur_cap = self.data.len()
    if needed <= cur_cap {
        return
    }
    let doubled = cur_cap * 2
    let mut next_cap = if doubled < MIN_NON_ZERO_CAP {
        MIN_NON_ZERO_CAP
    } else {
        doubled
    }
    if next_cap < needed {
        next_cap = needed
    }
    self.realloc_cap(next_cap)
}

// ---------------------------------------------------------------------------
// Associated Constructors
// ---------------------------------------------------------------------------

/// Creates a new empty `Vec[T]` without allocating on the heap.
pub fn Vec.new[T]() -> Vec[T] {
    Vec {
        data: Array.empty[Slot[T]](),
        len: 0,
    }
}

/// Creates an empty `Vec[T]` with backing storage reserved for at least `cap` elements.
pub fn Vec.with_capacity[T](cap: usize) -> Vec[T] {
    if cap == 0 {
        return Vec.new[T]()
    }
    Vec {
        data: Array.new[Slot[T]](cap, Slot(#Empty)),
        len: 0,
    }
}

/// Creates a `Vec[T]` by copying all elements from a runtime-sized `Array[T]`.
pub fn from_array[T](arr: Array[T]) -> Vec[T] {
    let n = arr.len()
    if n == 0 {
        return Vec.new[T]()
    }
    let slots = Array.from_fn(n, fn(i: usize) -> Slot[T] {
        Slot(#Some(arr[i]))
    })
    Vec {
        data: slots,
        len: n,
    }
}

/// Creates a `Vec[T]` by copying all elements from a runtime-sized `Array[T]`.
pub fn Vec.from[T](arr: Array[T]) -> Vec[T] {
    from_array(arr)
}

/// Creates a `Vec[T]` containing `count` copies of `val`.
pub fn Vec.from_elem[T](val: T, count: usize) -> Vec[T] {
    if count == 0 {
        return Vec.new[T]()
    }
    Vec {
        data: Array.new[Slot[T]](count, Slot(#Some(val))),
        len: count,
    }
}

// ---------------------------------------------------------------------------
// Capacity & Sizing
// ---------------------------------------------------------------------------

/// Returns the number of elements in the vector.
pub fn len[T](self: Vec[T]) -> usize {
    self.len
}

/// Returns `true` if the vector contains no elements.
pub fn is_empty[T](self: Vec[T]) -> Bool {
    self.len == 0
}

/// Returns the number of elements the vector can hold without reallocating.
pub fn capacity[T](self: Vec[T]) -> usize {
    self.data.len()
}

/// Shorthand alias for `capacity(self)`.
pub fn cap[T](self: Vec[T]) -> usize {
    self.data.len()
}

/// Reserves capacity for at least `additional` more elements, using geometric growth to avoid
/// frequent reallocations.
pub fn reserve[T](mut self: Vec[T], additional: usize) {
    self.ensure_capacity(self.len + additional)
}

/// Reserves the exact minimum capacity needed for `additional` more elements.
pub fn reserve_exact[T](mut self: Vec[T], additional: usize) {
    let needed = self.len + additional
    if needed > self.data.len() {
        self.realloc_cap(needed)
    }
}

/// Shrinks the backing array capacity to match `self.len()`.
pub fn shrink_to_fit[T](mut self: Vec[T]) {
    if self.data.len() > self.len {
        self.realloc_cap(self.len)
    }
}

/// Shrinks capacity down to at least `min_cap` (never below `self.len()`).
pub fn shrink_to[T](mut self: Vec[T], min_cap: usize) {
    let target = if min_cap < self.len { self.len } else { min_cap }
    if self.data.len() > target {
        self.realloc_cap(target)
    }
}

/// Shortens the vector to `new_len` elements, releasing dropped trailing elements immediately.
/// Does nothing if `new_len >= self.len()`.
pub fn truncate[T](mut self: Vec[T], new_len: usize) {
    if new_len >= self.len {
        return
    }
    let mut i = new_len
    while i < self.len {
        self.data[i] = Slot(#Empty)
        i = i + 1
    }
    self.len = new_len
}

/// Resizes the vector in-place so `len == new_len`, filling new slots with `val` if growing.
pub fn resize[T](mut self: Vec[T], new_len: usize, val: T) {
    if new_len <= self.len {
        self.truncate(new_len)
        return
    }
    self.ensure_capacity(new_len)
    let mut i = self.len
    while i < new_len {
        self.data[i] = Slot(#Some(val))
        i = i + 1
    }
    self.len = new_len
}

/// Resizes the vector in-place so `len == new_len`, calling `f()` for each new element if growing.
pub effect fn resize_with[T, e](mut self: Vec[T], new_len: usize, f: effect<e> fn() -> T) {
    if new_len <= self.len {
        self.truncate(new_len)
        return
    }
    self.ensure_capacity(new_len)
    let mut i = self.len
    while i < new_len {
        self.data[i] = Slot(#Some(f()))
        i = i + 1
    }
    self.len = new_len
}

// ---------------------------------------------------------------------------
// Element Access
// ---------------------------------------------------------------------------

/// Returns the element at `idx`, or `null` if out of bounds.
pub fn get[T](self: Vec[T], idx: usize) -> T? {
    if idx >= self.len {
        return null
    }
    unwrap_slot(self.data[idx])
}

/// Returns `#Ok(elem)` if `idx < len`, or `#OutOfBounds` otherwise.
/// Unlike `get`, this distinguishes out-of-bounds from `null` elements in `Vec[T?]`.
pub fn try_get[T](self: Vec[T], idx: usize) -> [#Ok(T) | #OutOfBounds] {
    if idx >= self.len {
        return #OutOfBounds
    }
    #Ok(unwrap_slot(self.data[idx]))
}

/// Returns the first element of the vector, or `null` if empty.
pub fn first[T](self: Vec[T]) -> T? {
    if self.len == 0 {
        return null
    }
    unwrap_slot(self.data[0])
}

/// Returns the last element of the vector, or `null` if empty.
pub fn last[T](self: Vec[T]) -> T? {
    if self.len == 0 {
        return null
    }
    unwrap_slot(self.data[self.len - 1])
}

// ---------------------------------------------------------------------------
// Mutation
// ---------------------------------------------------------------------------

/// Appends `val` to the back of the vector in amortized O(1) time.
pub fn push[T](mut self: Vec[T], val: T) {
    let idx = self.len
    self.ensure_capacity(idx + 1)
    self.data[idx] = Slot(#Some(val))
    self.len = idx + 1
}

/// Removes and returns the last element, or `null` if empty.
pub fn pop[T](mut self: Vec[T]) -> T? {
    if self.len == 0 {
        return null
    }
    let last_idx = self.len - 1
    let val = unwrap_slot(self.data[last_idx])
    self.data[last_idx] = Slot(#Empty)
    self.len = last_idx
    val
}

/// Removes and returns `#Ok(val)` from the back of the vector, or `#Empty` if empty.
/// Lossless for nullable element types like `Vec[Int?]`.
pub fn try_pop[T](mut self: Vec[T]) -> [#Ok(T) | #Empty] {
    if self.len == 0 {
        return #Empty
    }
    let last_idx = self.len - 1
    let val = unwrap_slot(self.data[last_idx])
    self.data[last_idx] = Slot(#Empty)
    self.len = last_idx
    #Ok(val)
}

/// Inserts `val` at `idx`, shifting elements `idx..len` one position to the right.
/// Traps if `idx > len`.
pub fn insert[T](mut self: Vec[T], idx: usize, val: T) {
    if idx > self.len {
        panic("Vec.insert index out of bounds: index {idx} > len {self.len}")
    }
    self.ensure_capacity(self.len + 1)
    let mut i = self.len
    while i > idx {
        self.data[i] = self.data[i - 1]
        i = i - 1
    }
    self.data[idx] = Slot(#Some(val))
    self.len = self.len + 1
}

/// Removes and returns the element at `idx`, shifting subsequent elements left (O(n)).
/// Traps if `idx >= len`.
pub fn remove[T](mut self: Vec[T], idx: usize) -> T {
    if idx >= self.len {
        panic("Vec.remove index out of bounds: index {idx} >= len {self.len}")
    }
    let removed = unwrap_slot(self.data[idx])
    let last_idx = self.len - 1
    let mut i = idx
    while i < last_idx {
        self.data[i] = self.data[i + 1]
        i = i + 1
    }
    self.data[last_idx] = Slot(#Empty)
    self.len = last_idx
    removed
}

/// Removes and returns the element at `idx` in O(1) time by swapping in the last element.
/// Traps if `idx >= len`.
pub fn swap_remove[T](mut self: Vec[T], idx: usize) -> T {
    if idx >= self.len {
        panic("Vec.swap_remove index out of bounds: index {idx} >= len {self.len}")
    }
    let last_idx = self.len - 1
    let removed = unwrap_slot(self.data[idx])
    if idx != last_idx {
        self.data[idx] = self.data[last_idx]
    }
    self.data[last_idx] = Slot(#Empty)
    self.len = last_idx
    removed
}

/// Swaps the elements at indices `a` and `b`. Traps if either index is out of bounds.
pub fn swap[T](mut self: Vec[T], a: usize, b: usize) {
    if a >= self.len or b >= self.len {
        panic("Vec.swap index out of bounds: ({a}, {b}) for len {self.len}")
    }
    if a == b {
        return
    }
    let tmp = self.data[a]
    self.data[a] = self.data[b]
    self.data[b] = tmp
}

/// Clears the vector, dropping all elements while retaining allocated backing capacity.
pub fn clear[T](mut self: Vec[T]) {
    let mut i: usize = 0
    while i < self.len {
        self.data[i] = Slot(#Empty)
        i = i + 1
    }
    self.len = 0
}

/// Moves all elements of `other` into `self`, leaving `other` empty.
pub fn append[T](mut self: Vec[T], mut other: Vec[T]) {
    let other_len = other.len
    if other_len == 0 {
        return
    }
    self.ensure_capacity(self.len + other_len)
    let mut i: usize = 0
    while i < other_len {
        self.data[self.len + i] = other.data[i]
        other.data[i] = Slot(#Empty)
        i = i + 1
    }
    self.len = self.len + other_len
    other.len = 0
}

/// Appends every element of `arr` to the back of `self`.
pub fn extend_from_array[T](mut self: Vec[T], arr: Array[T]) {
    let n = arr.len()
    if n == 0 {
        return
    }
    self.ensure_capacity(self.len + n)
    let mut i: usize = 0
    while i < n {
        self.data[self.len + i] = Slot(#Some(arr[i]))
        i = i + 1
    }
    self.len = self.len + n
}

/// Appends a copy of every element from `other` to the back of `self`.
pub fn extend_from_vec[T](mut self: Vec[T], other: Vec[T]) {
    let n = other.len
    if n == 0 {
        return
    }
    self.ensure_capacity(self.len + n)
    let mut i: usize = 0
    while i < n {
        self.data[self.len + i] = other.data[i]
        i = i + 1
    }
    self.len = self.len + n
}

/// Reverses the order of elements in-place.
pub fn reverse[T](mut self: Vec[T]) {
    if self.len <= 1 {
        return
    }
    let mut lo: usize = 0
    let mut hi: usize = self.len - 1
    while lo < hi {
        let tmp = self.data[lo]
        self.data[lo] = self.data[hi]
        self.data[hi] = tmp
        lo = lo + 1
        hi = hi - 1
    }
}

/// Splits the vector into two at index `at`, keeping `0..at` in `self` and returning `at..len`.
/// Traps if `at > len`.
pub fn split_off[T](mut self: Vec[T], at: usize) -> Vec[T] {
    if at > self.len {
        panic("Vec.split_off index out of bounds: {at} > len {self.len}")
    }
    let tail_len = self.len - at
    let mut tail = Vec.with_capacity[T](tail_len)
    let mut i: usize = 0
    while i < tail_len {
        tail.data[i] = self.data[at + i]
        self.data[at + i] = Slot(#Empty)
        i = i + 1
    }
    tail.len = tail_len
    self.len = at
    tail
}

/// Removes the subrange `start..end` from `self`, shifting trailing elements left, and returns
/// the removed elements in a new `Vec[T]`. Traps if `start > end` or `end > len`.
pub fn drain[T](mut self: Vec[T], start: usize, end: usize) -> Vec[T] {
    if start > end or end > self.len {
        panic("Vec.drain range out of bounds: {start}..{end} for len {self.len}")
    }
    let count = end - start
    if count == 0 {
        return Vec.new[T]()
    }
    let mut removed = Vec.with_capacity[T](count)
    let mut i: usize = 0
    while i < count {
        removed.data[i] = self.data[start + i]
        i = i + 1
    }
    removed.len = count
    let tail = self.len - end
    let mut j: usize = 0
    while j < tail {
        self.data[start + j] = self.data[end + j]
        j = j + 1
    }
    let new_len = self.len - count
    let mut k = new_len
    while k < self.len {
        self.data[k] = Slot(#Empty)
        k = k + 1
    }
    self.len = new_len
    removed
}

/// Returns a new `Vec[T]` containing elements in `start..end`.
/// Traps if `start > end` or `end > len`.
pub fn slice[T](self: Vec[T], start: usize, end: usize) -> Vec[T] {
    if start > end or end > self.len {
        panic("Vec.slice range out of bounds: {start}..{end} for len {self.len}")
    }
    let count = end - start
    let mut out = Vec.with_capacity[T](count)
    let mut i: usize = 0
    while i < count {
        out.data[i] = self.data[start + i]
        i = i + 1
    }
    out.len = count
    out
}

/// Retains only the elements for which `pred(elem)` returns `true`, preserving order.
pub effect fn retain[T, e](mut self: Vec[T], pred: effect<e> fn(T) -> Bool) {
    let mut write_idx: usize = 0
    let mut read_idx: usize = 0
    while read_idx < self.len {
        let elem = unwrap_slot(self.data[read_idx])
        if pred(elem) {
            if write_idx != read_idx {
                self.data[write_idx] = self.data[read_idx]
            }
            write_idx = write_idx + 1
        }
        read_idx = read_idx + 1
    }
    self.truncate(write_idx)
}

/// Removes consecutive duplicate elements according to `same(a, b)`.
pub effect fn dedup_by[T, e](mut self: Vec[T], same: effect<e> fn(T, T) -> Bool) {
    if self.len <= 1 {
        return
    }
    let mut write_idx: usize = 1
    let mut read_idx: usize = 1
    while read_idx < self.len {
        let prev = unwrap_slot(self.data[write_idx - 1])
        let cur = unwrap_slot(self.data[read_idx])
        if not same(prev, cur) {
            if write_idx != read_idx {
                self.data[write_idx] = self.data[read_idx]
            }
            write_idx = write_idx + 1
        }
        read_idx = read_idx + 1
    }
    self.truncate(write_idx)
}

/// Removes consecutive equal elements in-place.
pub fn dedup[T: Eq](mut self: Vec[T]) {
    if self.len <= 1 {
        return
    }
    let mut write_idx: usize = 1
    let mut read_idx: usize = 1
    while read_idx < self.len {
        let prev = unwrap_slot(self.data[write_idx - 1])
        let cur = unwrap_slot(self.data[read_idx])
        if prev != cur {
            if write_idx != read_idx {
                self.data[write_idx] = self.data[read_idx]
            }
            write_idx = write_idx + 1
        }
        read_idx = read_idx + 1
    }
    self.truncate(write_idx)
}

/// Stable bottom-up O(n log n) merge sort using comparator `cmp`.
pub effect fn sort_by[T, e](mut self: Vec[T], cmp: effect<e> fn(T, T) -> [#Less | #Equal | #Greater]) {
    let n = self.len
    if n <= 1 {
        return
    }
    let mut scratch = Array.new[Slot[T]](n, Slot(#Empty))
    let mut width: usize = 1
    while width < n {
        let mut left: usize = 0
        while left < n {
            let mid_raw = left + width
            let mid = if mid_raw < n { mid_raw } else { n }
            let right_raw = left + width * 2
            let right = if right_raw < n { right_raw } else { n }

            let mut i = left
            let mut j = mid
            let mut k = left
            while i < mid and j < right {
                let a = unwrap_slot(self.data[i])
                let b = unwrap_slot(self.data[j])
                let take_left = match cmp(a, b) {
                    #Greater => false,
                    _ => true,
                }
                if take_left {
                    scratch[k] = self.data[i]
                    i = i + 1
                } else {
                    scratch[k] = self.data[j]
                    j = j + 1
                }
                k = k + 1
            }
            while i < mid {
                scratch[k] = self.data[i]
                i = i + 1
                k = k + 1
            }
            while j < right {
                scratch[k] = self.data[j]
                j = j + 1
                k = k + 1
            }
            let mut m = left
            while m < right {
                self.data[m] = scratch[m]
                m = m + 1
            }
            left = right
        }
        width = width * 2
    }
}

/// Sorts the vector stably in ascending order using `Ord`.
pub fn sort[T: Ord](mut self: Vec[T]) {
    self.sort_by(fn(a: T, b: T) -> [#Less | #Equal | #Greater] {
        a.cmp(b)
    })
}

// ---------------------------------------------------------------------------
// Searching, Conversion & Higher-Order Combinators
// ---------------------------------------------------------------------------

/// Returns `true` if `self` contains an element equal to `target`.
pub fn contains[T: Eq](self: Vec[T], target: T) -> Bool {
    let mut i: usize = 0
    while i < self.len {
        if unwrap_slot(self.data[i]) == target {
            return true
        }
        i = i + 1
    }
    false
}

/// Returns the index of the first element matching `pred`, or `null`.
pub effect fn position[T, e](self: Vec[T], pred: effect<e> fn(T) -> Bool) -> usize? {
    let mut i: usize = 0
    while i < self.len {
        if pred(unwrap_slot(self.data[i])) {
            return i
        }
        i = i + 1
    }
    null
}

/// Binary-searches a sorted vector for `target`.
/// Returns `#Ok(index)` if found, or `#Err(insert_index)` where `target` could be inserted
/// while maintaining sorted order.
pub fn binary_search[T: Ord](self: Vec[T], target: T) -> [#Ok(usize) | #Err(usize)] {
    let mut lo: usize = 0
    let mut hi: usize = self.len
    while lo < hi {
        let mid = lo + (hi - lo) / 2
        match unwrap_slot(self.data[mid]).cmp(target) {
            #Equal => return #Ok(mid),
            #Less => { lo = mid + 1 }
            #Greater => { hi = mid }
        }
    }
    #Err(lo)
}

/// Returns `true` if `prefix` matches the leading elements of `self`.
pub fn starts_with[T: Eq](self: Vec[T], prefix: Vec[T]) -> Bool {
    if prefix.len > self.len {
        return false
    }
    let mut i: usize = 0
    while i < prefix.len {
        if unwrap_slot(self.data[i]) != unwrap_slot(prefix.data[i]) {
            return false
        }
        i = i + 1
    }
    true
}

/// Returns `true` if `suffix` matches the trailing elements of `self`.
pub fn ends_with[T: Eq](self: Vec[T], suffix: Vec[T]) -> Bool {
    if suffix.len > self.len {
        return false
    }
    let offset = self.len - suffix.len
    let mut i: usize = 0
    while i < suffix.len {
        if unwrap_slot(self.data[offset + i]) != unwrap_slot(suffix.data[i]) {
            return false
        }
        i = i + 1
    }
    true
}

/// Converts the active elements `0..len` into a compact runtime-sized `Array[T]`.
pub fn to_array[T](self: Vec[T]) -> Array[T] {
    let n = self.len
    if n == 0 {
        return Array.empty[T]()
    }
    Array.from_fn(n, fn(i: usize) -> T {
        unwrap_slot(self.data[i])
    })
}

/// Maps each element through `f`, producing a new `Vec[U]` of the same length.
pub effect fn map[T, U, e](self: Vec[T], f: effect<e> fn(T) -> U) -> Vec[U] {
    let mut out = Vec.with_capacity[U](self.len)
    let mut i: usize = 0
    while i < self.len {
        out.push(f(unwrap_slot(self.data[i])))
        i = i + 1
    }
    out
}

/// Returns a new `Vec[T]` containing elements for which `pred(elem)` is `true`.
pub effect fn filter[T, e](self: Vec[T], pred: effect<e> fn(T) -> Bool) -> Vec[T] {
    let mut out = Vec.new[T]()
    let mut i: usize = 0
    while i < self.len {
        let elem = unwrap_slot(self.data[i])
        if pred(elem) {
            out.push(elem)
        }
        i = i + 1
    }
    out
}

/// Folds every element into an accumulator starting from `init`.
pub effect fn fold[T, A, e](self: Vec[T], init: A, f: effect<e> fn(A, T) -> A) -> A {
    let mut acc = init
    let mut i: usize = 0
    while i < self.len {
        acc = f(acc, unwrap_slot(self.data[i]))
        i = i + 1
    }
    acc
}

/// Returns `true` if `pred` returns `true` for at least one element.
pub effect fn any[T, e](self: Vec[T], pred: effect<e> fn(T) -> Bool) -> Bool {
    let mut i: usize = 0
    while i < self.len {
        if pred(unwrap_slot(self.data[i])) {
            return true
        }
        i = i + 1
    }
    false
}

/// Returns `true` if `pred` returns `true` for every element.
pub effect fn all[T, e](self: Vec[T], pred: effect<e> fn(T) -> Bool) -> Bool {
    let mut i: usize = 0
    while i < self.len {
        if not pred(unwrap_slot(self.data[i])) {
            return false
        }
        i = i + 1
    }
    true
}

// ---------------------------------------------------------------------------
// Iteration Protocol (`for x in v` and `v.iter()`)
// ---------------------------------------------------------------------------

/// Creates a snapshot iterator over `self`.
pub fn iter[T](self: Vec[T]) -> VecIter[T] {
    VecIter {
        data: self.data,
        len: self.len,
        idx: 0,
    }
}

/// Advances the iterator by one element, yielding `#Next(elem)` or `#Done`.
pub fn next[T](mut self: VecIter[T]) -> [#Next(T) | #Done] {
    if self.idx >= self.len {
        return #Done
    }
    let elem = unwrap_slot(self.data[self.idx])
    self.idx = self.idx + 1
    #Next(elem)
}

// ---------------------------------------------------------------------------
// Standard Prelude Interface Implementations
// ---------------------------------------------------------------------------

impl[T] Index[usize] for Vec[T] {
    type Output = T

    fn index(self, idx: usize) -> T {
        if idx >= self.len {
            panic("Vec index out of bounds: index {idx} >= len {self.len}")
        }
        unwrap_slot(self.data[idx])
    }
}

impl[T] IndexMut[usize] for Vec[T] {
    fn index_set(mut self, idx: usize, val: T) {
        if idx >= self.len {
            panic("Vec index out of bounds: index {idx} >= len {self.len}")
        }
        self.data[idx] = Slot(#Some(val))
    }

    effect fn index_modify[R, e](mut self, idx: usize, f: effect<e> fn(mut T) -> R) -> R {
        if idx >= self.len {
            panic("Vec index out of bounds: index {idx} >= len {self.len}")
        }
        // Temporarily vacate slot `idx` so a uniquely owned element keeps `header == 1`
        // during `f(mut elem)`, avoiding extra CoW clones on nested mutations like `grid[i].push(v)`.
        let mut elem = unwrap_slot(self.data[idx])
        self.data[idx] = Slot(#Empty)
        let res = f(mut elem)
        self.data[idx] = Slot(#Some(elem))
        res
    }
}

impl[T: Eq] Eq for Vec[T] {
    fn eq(self, other: Vec[T]) -> Bool {
        if self.len != other.len {
            return false
        }
        let mut i: usize = 0
        while i < self.len {
            if unwrap_slot(self.data[i]) != unwrap_slot(other.data[i]) {
                return false
            }
            i = i + 1
        }
        true
    }
}

impl[T: Ord] Ord for Vec[T] {
    fn cmp(self, other: Vec[T]) -> [#Less | #Equal | #Greater] {
        let min_len = if self.len < other.len { self.len } else { other.len }
        let mut i: usize = 0
        while i < min_len {
            let ord = unwrap_slot(self.data[i]).cmp(unwrap_slot(other.data[i]))
            match ord {
                #Equal => { i = i + 1 }
                other_ord => return other_ord,
            }
        }
        if self.len < other.len {
            #Less
        } else if self.len > other.len {
            #Greater
        } else {
            #Equal
        }
    }
}

impl[T: Display] Display for Vec[T] {
    fn to_str(self) -> Str {
        let mut out = "["
        let mut i: usize = 0
        while i < self.len {
            if i > 0 {
                out = out + ", "
            }
            out = out + unwrap_slot(self.data[i]).to_str()
            i = i + 1
        }
        out + "]"
    }
}

impl[T: Hashable] Hashable for Vec[T] {
    fn hash(self) -> u64 {
        // Order-sensitive xorshift avalanche mix over length and element hashes
        // (uses only bitwise shifts/XOR so checked integer arithmetic never traps).
        let mut h: u64 = bit_xor(14695981039346656037, self.len.hash())
        let mut i: usize = 0
        while i < self.len {
            let eh = unwrap_slot(self.data[i]).hash()
            h = bit_xor(h, eh)
            h = bit_xor(h, shl(h, 13))
            h = bit_xor(h, shr(h, 7))
            h = bit_xor(h, shl(h, 17))
            i = i + 1
        }
        h
    }
}

impl[T] From[Array[T]] for Vec[T] {
    fn from(src: Array[T]) -> Vec[T] {
        from_array(src)
    }
}
