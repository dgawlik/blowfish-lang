//! Precompiled runtime archive linked into Cargo-free Blowfish `--staticlib` outputs.
//!
//! Unlike `bf-standalone` (which supplies a C `main` entry point for standalone executables),
//! this crate builds a `staticlib` archive containing the `bf-rt` runtime and the descriptor
//! lookup hook without defining a `main` symbol, allowing host C or native code to own process
//! startup and call into compiled Blowfish code.
//!
//! # Linker Contract
//!
//! The compiler-emitted object linked with this archive must provide:
//! - [`bf_program_metadata`]: Read-only data object laid out as an 8-byte little-endian `u64`
//!   byte length prefix followed immediately by that many UTF-8 JSON bytes encoding the
//!   program's `(Vec<IrTypeDef>, Vec<Recipe>)` descriptor metadata.
//!
//! # Exported Symbols
//!
//! - [`bf_native_descriptor`]: Lazily rehydrates [`bf_program_metadata`] into a
//!   process-lifetime [`NativeDescriptors`] table and resolves recipe indices to raw runtime
//!   descriptor pointers.
//! - [`bf_rt::bf_rt_init`] (and the remaining C-ABI runtime entry points from `bf-rt`):
//!   Included in the archive so the host can bootstrap the Blowfish runtime before invoking
//!   compiled code.

use bf_rt::arena::NativeDescriptors;
use std::sync::OnceLock;

unsafe extern "C" {
    /// Base byte of the compiler-emitted, length-prefixed descriptor metadata blob.
    ///
    /// Stored in read-only memory with static program lifetime as an 8-byte little-endian
    /// `u64` byte length followed directly by the UTF-8 JSON payload consumed by
    /// [`NativeDescriptors::load`]. Declared as `u8` because the symbol carries no alignment
    /// guarantee beyond 1 byte and only its address is taken.
    static bf_program_metadata: u8;
}

/// Resolves a process-independent descriptor recipe index to its runtime pointer address.
///
/// On the first call from any thread, deserializes [`bf_program_metadata`] into a
/// process-lifetime [`NativeDescriptors`] table backed by a [`bf_rt::WorkerLease`] and caches
/// the resulting pointers in a static [`OnceLock`]. Subsequent calls perform a lock-free
/// lookup against the initialized table.
///
/// # Arguments
///
/// * `index` - Zero-based recipe index emitted by `bf-codegen` for a `TypeOps` descriptor or
///   `WorkerLease` entry in the program's metadata table.
///
/// # Returns
///
/// Raw pointer address (`*const TypeOps` or `*const WorkerLease`) cast to `usize`. The address
/// remains valid for the lifetime of the process.
///
/// # Panics
///
/// Panics if [`bf_program_metadata`] fails to deserialize as valid descriptor JSON on first
/// initialization, or if `index` is out of bounds for the loaded descriptor table.
#[unsafe(no_mangle)]
pub extern "C" fn bf_native_descriptor(index: usize) -> usize {
    // Rehydrate once per process so all descriptor pointers and their owning
    // `TypeOpsArena`/`WorkerLease` stay pinned at stable addresses across threads.
    static TABLE: OnceLock<NativeDescriptors> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            // Take a raw pointer directly to avoid creating a shared reference to only the
            // first byte before reading the trailing length-prefixed blob.
            let data = &raw const bf_program_metadata;
            unsafe {
                // Use `read_unaligned` because `bf_program_metadata` is typed as `u8` (1-byte
                // aligned). The linker contract guarantees an 8-byte little-endian length prefix
                // followed immediately by `len` readable bytes of JSON with static lifetime.
                let len = u64::from_le(data.cast::<u64>().read_unaligned()) as usize;
                NativeDescriptors::load(std::slice::from_raw_parts(data.add(8), len))
            }
        })
        .get(index)
}
