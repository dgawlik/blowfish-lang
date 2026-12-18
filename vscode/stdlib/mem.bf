//! Heap storage and weak references.
/// A heap-allocated value with copy-on-write updates.
pub opaque type RawVal[T] = {}
/// Allocate storage for a value.
pub fn RawVal.alloc[T](value: T) -> RawVal[T]
/// Load the stored value.
pub fn RawVal.read(self) -> T
/// Replace the stored value.
pub fn RawVal.write(mut self, value: T) -> Unit
/// Consume the handle and return its contents.
pub fn RawVal.into_inner(self) -> T
/// Clone the value handle.
pub fn RawVal.clone(self) -> RawVal[T]
/// A reference that does not keep its target alive.
pub opaque type Weak[T] = {}
/// Make a weak reference to the target.
pub fn Weak.new[T](target: T) -> Weak[T]
/// Return the target or null if it has expired.
pub fn Weak.upgrade(self) -> T?
/// Check whether the target still exists.
pub fn Weak.is_alive(self) -> Bool
