//! Copy-on-write collections.

/// A growable sequence of values.
pub opaque type Vec[T] = {}
/// Construct an empty vector.
pub fn Vec.new[T]() -> Vec[T]
/// Construct an empty vector with reserved space.
pub fn Vec.with_capacity[T](capacity: usize) -> Vec[T]
/// Number of elements.
pub fn Vec.len(self) -> usize
/// Number of elements that fit before reallocation.
pub fn Vec.cap(self) -> usize
/// True when the vector has no elements.
pub fn Vec.is_empty(self) -> Bool
/// Read an element or return null if the index is outside the vector.
pub fn Vec.get(self, index: usize) -> T?
/// Distinguish an out-of-bounds index from a stored null.
pub fn Vec.try_get(self, index: usize) -> [#Ok(T) | #OutOfBounds]
/// Append a value to the end of the vector.
pub fn Vec.push(mut self, value: T) -> Unit
/// Remove the last element.
pub fn Vec.pop(mut self) -> [#Ok(T) | #Empty]
/// Remove an element by moving the last element into its slot.
pub fn Vec.swap_remove(mut self, index: usize) -> [#Ok(T) | #OutOfBounds]
/// Remove all elements.
pub fn Vec.clear(mut self) -> Unit
/// Release excess capacity.
pub fn Vec.shrink_to_fit(mut self) -> Unit
/// Iterate through the vector in order.
pub fn Vec.iter(self) -> Iterator[T]

/// A hash table from keys to values.
pub opaque type Map[K, V] = {}
/// Construct an empty map.
pub fn Map.new[K, V]() -> Map[K, V]
/// Number of key-value pairs.
pub fn Map.len(self) -> usize
/// True when there are no entries.
pub fn Map.is_empty(self) -> Bool
/// Test whether the key exists.
pub fn Map.contains_key(self, key: K) -> Bool
/// Return the value or null if the key is absent.
pub fn Map.get(self, key: K) -> V?
/// Distinguish an absent key from a stored null.
pub fn Map.try_get(self, key: K) -> [#Ok(V) | #Missing]
/// Insert a new entry or replace an existing value.
pub fn Map.insert(mut self, key: K, value: V) -> Unit
/// Remove an entry and return its previous value.
pub fn Map.remove(mut self, key: K) -> [#Ok(V) | #Missing]
/// Remove every entry.
pub fn Map.clear(mut self) -> Unit
