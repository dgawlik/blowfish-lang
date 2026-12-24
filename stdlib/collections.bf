//! Blowfish standard collections re-exported from pure-Blowfish implementations:
//! - `Vec[T]` (`std::vec`) — growable array built on top of `Array[T]`
//! - `Map[K, V]` (`std::map`) — open-addressed hash map built on top of `Array[T]`
//! - `Buffer` (`std::buffer`) — growable byte buffer built on top of `Vec[u8]`

pub use std::vec::{Vec, VecIter}
pub use std::map::{Map, MapIter}
pub use std::buffer::Buffer
