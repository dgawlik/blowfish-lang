//! C-layout FFI contract shared verbatim between `bf_rt` and generated bridge crates.
//!
//! Only `#[repr(C)]` data crosses the DLL/staticlib boundary, and the runtime
//! instance that owns the caller also owns every heap buffer allocated through
//! [`BfRtVtable`] (preventing cross-allocator frees).
//!
//! Because `crates/bf-cli/src/abi.rs` embeds this file verbatim via
//! `include_str!` into standalone generated bridge crates that do not depend on
//! `bf_rt`, everything here must remain self-contained using only `std` items.
//! The host runtime instantiates [`BfRtVtable`] as `bf_rt::FFI_API` and passes
//! it into each bridge crate's initializer (`OnceLock<BfRtVtable>`).

/// Function-pointer table supplied by the host Blowfish runtime to generated
/// FFI bridge crates.
///
/// The host exports a single static instance (`bf_rt::FFI_API`) and initializes
/// each loaded bridge's `OnceLock<BfRtVtable>` before any foreign adapter runs.
/// Routing all allocations and fatal panics through this table ensures buffers
/// belong to the caller's allocator and Rust panics never unwind across the C ABI.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BfRtVtable {
    /// Allocates a Perceus reference-counted UTF-8 string buffer in the host
    /// runtime (header + payload, initial RC `1`) and copies `len` bytes from `ptr`.
    ///
    /// Backed by `bf_alloc_str` in `bf_rt`, which returns the immortal empty
    /// buffer sentinel without allocating when `len == 0` or `ptr` is null.
    ///
    /// # Safety
    /// `ptr` must be valid for reads of `len` bytes whenever `len > 0` and non-null.
    /// The returned pointer is the `BfBufHeader` address cast to `*mut u8`.
    pub alloc_str: unsafe extern "C" fn(*const u8, usize) -> *mut u8,
    /// Allocates a Perceus reference-counted byte buffer in the host runtime
    /// (header + payload, initial RC `1`) and copies `len` bytes from `ptr`.
    ///
    /// Backed by `bf_alloc_bytes` in `bf_rt`, which returns the immortal empty
    /// buffer sentinel without allocating when `len == 0` or `ptr` is null.
    ///
    /// # Safety
    /// `ptr` must be valid for reads of `len` bytes whenever `len > 0` and non-null.
    /// The returned pointer is the `BfBufHeader` address cast to `*mut u8`.
    pub alloc_bytes: unsafe extern "C" fn(*const u8, usize) -> *mut u8,
    /// Allocates a heap-boxed Perceus object of `(size, align)` bytes in the host
    /// runtime and initializes its leading 8-byte reference-count word to `1`.
    ///
    /// Backed by `bf_rt_alloc_box` in `bf_rt`. Callers are responsible for
    /// initializing the payload bytes after the 8-byte header (the generated
    /// bridge prelude zeroes `size - 8` bytes).
    pub alloc_box: extern "C" fn(usize, usize) -> *mut u8,
    /// Aborts execution via the host runtime's fail-fast panic path (exit code `101`).
    ///
    /// Backed by `bf_rt_panic` in `bf_rt`. Generated bridge adapters invoke this
    /// from `guard()` after catching unwinding Rust panics so unwinding never
    /// crosses the C ABI boundary.
    ///
    /// # Safety
    /// `ptr` must be valid for reads of `len` UTF-8 bytes whenever `len > 0` and
    /// non-null. Passing a null pointer or zero length substitutes a default message.
    pub panic: unsafe extern "C" fn(*const u8, usize) -> !,
}

/// C-layout borrowed UTF-8 byte-slice descriptor for crossing the FFI boundary.
///
/// Unlike `bf_rt`'s heap-allocated string buffer (which starts with a 24-byte
/// `BfBufHeader`), `BfStr` is a lightweight non-owning view constructed by bridge
/// adapters to expose the payload bytes directly as `&str`.
#[repr(C)]
pub struct BfStr {
    /// Pointer to the first byte of UTF-8 data (must be valid for `len` bytes when `len > 0`).
    pub ptr: *const u8,
    /// Length of the UTF-8 slice in bytes (not Unicode scalar values).
    pub len: usize,
}

/// C-layout borrowed raw byte-slice descriptor for crossing the FFI boundary.
///
/// Distinct from `bf_rt::bytes_rt::BfBytes` (the 24-byte runtime handle storing
/// `(buf, offset, len)`). Bridge adapters construct this struct with `ptr`
/// already offset past the backing buffer's 24-byte `BfBufHeader` and view offset.
#[repr(C)]
pub struct BfBytes {
    /// Pointer to the first byte of raw data (must be valid for `len` bytes when `len > 0`).
    pub ptr: *const u8,
    /// Number of accessible bytes starting at `ptr`.
    pub len: usize,
}

/// C-layout tagged representation of a `Result<T, E>` for FFI transport.
///
/// Rust's `Result` has no guaranteed C ABI layout. This struct encodes the active
/// arm explicitly using separate `MaybeUninit` fields (rather than a `union`) so
/// every field has a fixed, C-compatible offset.
///
/// # Invariants
/// - `tag` follows the canonical sorted Blowfish variant order: `0` for `Err`,
///   `1` for `Ok`.
/// - Only the field matching `tag` is initialized (`ok` when `tag == 1`, `err`
///   when `tag == 0`); the inactive field remains uninitialized and must never
///   be read or dropped.
/// - Because both payloads are wrapped in `MaybeUninit`, dropping a `BfResult`
///   does **not** run `Drop` on the active payload. Consumers must inspect `tag`
///   and extract or drop the initialized slot explicitly.
#[repr(C)]
pub struct BfResult<T, E> {
    /// Variant discriminant: `0` denotes `Err` (`err` initialized), `1` denotes
    /// `Ok` (`ok` initialized).
    pub tag: u8,
    /// Payload storage for the `Ok(T)` arm; initialized if and only if `tag == 1`.
    pub ok: std::mem::MaybeUninit<T>,
    /// Payload storage for the `Err(E)` arm; initialized if and only if `tag == 0`.
    pub err: std::mem::MaybeUninit<E>,
}

impl<T, E> From<Result<T, E>> for BfResult<T, E> {
    /// Converts a Rust [`Result<T, E>`] into its C-layout [`BfResult<T, E>`] form.
    ///
    /// Moves the active payload into the matching `MaybeUninit` field, sets `tag`
    /// (`1` for `Ok`, `0` for `Err`), and leaves the inactive field uninitialized.
    /// Ownership of the moved value transfers to the caller, which is responsible
    /// for reading or dropping only the active slot.
    fn from(value: Result<T, E>) -> Self {
        use std::mem::MaybeUninit as Slot;
        // Tags follow the canonical sorted arm order Err, Ok. Only the
        // selected field may be moved into the destination payload.
        match value {
            Ok(v) => Self {
                tag: 1,
                ok: Slot::new(v),
                err: Slot::uninit(),
            },
            Err(e) => Self {
                tag: 0,
                ok: Slot::uninit(),
                err: Slot::new(e),
            },
        }
    }
}
