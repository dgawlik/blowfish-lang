//! Registration and Cranelift `Signature` declarations for all `libbf_rt` C-ABI symbols.
//!
//! This module bridges Stage 5 Cranelift code generation (`bf-codegen`) and the
//! `bf_rt` runtime crate. It provides two complementary entry points:
//!
//! - [`register_runtime_symbols`] binds every `bf_rt` C-ABI function pointer (plus
//!   bulk-memory libcalls on static `musl` builds) into a [`JITBuilder`] so
//!   JIT-compiled code can resolve imported runtime symbols at link time.
//! - [`declare_runtime_funcs`] declares matching Cranelift [`Linkage::Import`]
//!   signatures in a [`Module`] (either JIT or native object) and returns their
//!   [`FuncId`] handles in [`RuntimeFuncs`].
//!
//! ## Declaration Ordering Invariants
//!
//! Symbol declaration order determines Cranelift's assigned `FuncId` indices and
//! emitted import tables:
//!
//! 1. The 21 core Sprint 1 runtime symbols (`trap_*`, `panic_bf_str`, `io_exit`,
//!    `print_*`, and 128-bit / checked numeric conversions) are declared first
//!    (`u0:0..u0:20`).
//! 2. `declare_user_fns` runs immediately after, keeping user function IDs
//!    deterministic starting at `u0:21`.
//! 3. All remaining Perceus RC, collection, `RawVal`, concurrency, OS, testing,
//!    boxed composite, array, closure, and initialization hooks are declared last.
//! 4. `bf_rt_float_parse` is registered eagerly in [`register_runtime_symbols`]
//!    but declared lazily via [`declare_float_parse`] so programs that do not
//!    use `Float.parse` retain unchanged symbol numbering and import tables.

use cranelift_codegen::ir::{AbiParam, Signature, Type, types};
use cranelift_codegen::isa::CallConv;
use cranelift_jit::JITBuilder;
use cranelift_module::{FuncId, Linkage, Module};

/// Cranelift [`FuncId`] handles for all eagerly declared `libbf_rt` C-ABI hooks.
///
/// Returned by [`declare_runtime_funcs`] and passed throughout code generation so
/// lowering can emit calls to runtime helpers using the module's C calling
/// convention without re-declaring signatures.
///
/// This struct is `Copy` because each field is a lightweight integer handle into
/// the owning [`Module`]. Note that `bf_rt_float_parse` is intentionally omitted;
/// callers declare it on demand through [`declare_float_parse`].
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct RuntimeFuncs {
    // Core Sprint 1 traps, exit, printing, and checked/128-bit numerics (`u0:0..u0:20`).
    /// Traps on checked integer arithmetic overflow (`bf_rt_trap_overflow`).
    pub trap_overflow: FuncId,
    /// Traps on integer division or remainder by zero (`bf_rt_trap_div_zero`).
    pub trap_div_zero: FuncId,
    /// Traps when `io.exit` receives an out-of-range status code (`bf_rt_trap_invalid_exit`).
    pub trap_invalid_exit: FuncId,
    /// Aborts execution with a Blowfish `Str` panic message (`bf_rt_panic_bf_str`).
    pub panic_bf_str: FuncId,
    /// Terminates the process (or unwinds `expect_exit`) with an exit status (`bf_rt_io_exit`).
    pub io_exit: FuncId,
    /// Prints a Blowfish `Str` value (`bf_rt_print_bf_str`).
    pub print_bf_str: FuncId,
    /// Prints a signed 64-bit integer (`bf_rt_print_i64`).
    pub print_i64: FuncId,
    /// Prints an unsigned 64-bit integer (`bf_rt_print_u64`).
    pub print_u64: FuncId,
    /// Prints a signed 128-bit integer split into two `i64` halves (`bf_rt_print_i128`).
    pub print_i128: FuncId,
    /// Prints an unsigned 128-bit integer split into two `i64` halves (`bf_rt_print_u128`).
    pub print_u128: FuncId,
    /// Prints a 32-bit float (`bf_rt_print_f32`).
    pub print_f32: FuncId,
    /// Prints a 64-bit float (`bf_rt_print_f64`).
    pub print_f64: FuncId,
    /// Prints a boolean value passed as an `i8` flag (`bf_rt_print_bool`).
    pub print_bool: FuncId,
    /// Prints a Unicode scalar value (`i32`) (`bf_rt_print_char`).
    pub print_char: FuncId,
    /// Prints the `Unit` value (`bf_rt_print_unit`).
    pub print_unit: FuncId,
    /// Performs a 128-bit integer binary operation, writing the result halves via out-pointers (`bf_rt_int128_binop`).
    pub int128_binop: FuncId,
    /// Fallibly converts `f64` to a target integer width/signedness, returning `1` on success (`bf_rt_try_f64_to_int`).
    pub try_f64_to_int: FuncId,
    /// Converts `f64` to a 128-bit integer written via out-pointers (`bf_rt_f64_to_int128`).
    pub f64_to_int128: FuncId,
    /// Converts a split 128-bit integer to `f64` (`bf_rt_int128_to_f64`).
    pub int128_to_f64: FuncId,
    /// Converts a split 128-bit integer to `f32` (`bf_rt_int128_to_f32`).
    pub int128_to_f32: FuncId,
    /// Fallibly converts a split 128-bit integer between integer kinds, returning `1` on success (`bf_rt_try_int_to_int`).
    pub try_int_to_int: FuncId,

    // Sprint 2 Perceus RC, weak refs, OS/concurrency, stats, and generic TypeOps dispatch.
    /// Creates a weak reference from a strong heap allocation pointer (`bf_rt_weak_new`).
    pub weak_new: FuncId,
    /// Increments the weak reference count (`bf_rt_weak_dup`).
    pub weak_dup: FuncId,
    /// Decrements the weak reference count, freeing the control block when dead (`bf_rt_weak_drop`).
    pub weak_drop: FuncId,
    /// Attempts to upgrade a weak reference to a strong pointer, returning null if dead (`bf_rt_weak_upgrade`).
    pub weak_upgrade: FuncId,
    /// Reports whether a weak reference's target is still alive (`bf_rt_weak_is_alive`).
    pub weak_is_alive: FuncId,
    /// Prepares a `RawVal` cell for an explicit write, returning the cell pointer for in-place reuse if uniquely owned (`bf_rt_rawval_write_prepare`).
    pub rawval_write_prepare: FuncId,
    /// Traverses a value graph using `ops` and transitions reachable RC headers to shared/atomic mode (`bf_rt_mark_shared`).
    pub mark_shared: FuncId,
    /// Dispatches an OS I/O or environment operation selected by `op` with borrowed input slots (`bf_rt_os_call`).
    pub os_call: FuncId,
    /// Returns the process command-line arguments collection (`bf_rt_args`).
    pub args: FuncId,
    /// Spawns a worker thread executing a closure entry adapter with optional mailbox and `WorkerLease` (`bf_rt_conc_spawn`).
    pub conc_spawn: FuncId,
    /// Allocates a one-shot reply channel for synchronous worker request/response calls (`bf_rt_reply_new`).
    pub reply_new: FuncId,
    /// Performs a concurrency mailbox/join/reply call dispatched by tag (`bf_rt_conc_call`).
    pub conc_call: FuncId,
    /// Increments the reference count of a heap object (`bf_rt_rc_dup`).
    pub rc_dup: FuncId,
    /// Captures the current raw reference-counting counters into an output snapshot (`bf_rt_rc_raw_snapshot`).
    pub rc_raw_snapshot: FuncId,
    /// Computes the element-wise difference between two RC snapshots (`bf_rt_rc_stats_diff`).
    pub rc_stats_diff: FuncId,
    /// Duplicates a value via its runtime `TypeOps` vtable (`bf_rt_ops_dup`).
    pub ops_dup: FuncId,
    /// Drops a value via its runtime `TypeOps` vtable (`bf_rt_ops_drop`).
    pub ops_drop: FuncId,
    /// Compares two values for structural equality via their `TypeOps` vtable (`bf_rt_ops_eq`).
    pub ops_eq: FuncId,
    /// Hashes a value via its `TypeOps` vtable (`bf_rt_ops_hash`).
    pub ops_hash: FuncId,
    /// Formats a value into a newly allocated Blowfish `Str` via its `TypeOps` vtable (`bf_rt_ops_to_str`).
    pub ops_to_str: FuncId,

    // Str operations and scalar parsing.
    /// Allocates a `Str` buffer copied from a raw `(ptr, len)` slice (`bf_alloc_str`).
    pub str_alloc: FuncId,
    /// Decrements a `Str` buffer's reference count and frees it on zero (`bf_rt_str_drop`).
    pub str_drop: FuncId,
    /// Returns the byte length of a `Str` (`bf_rt_str_len`).
    pub str_len: FuncId,
    /// Returns the Unicode scalar count of a `Str` (`bf_rt_str_char_count`).
    pub str_char_count: FuncId,
    /// Reports whether a byte offset lies on a UTF-8 character boundary (`bf_rt_str_is_char_boundary`).
    pub str_is_char_boundary: FuncId,
    /// Reports whether a Unicode scalar value is whitespace (`bf_rt_char_is_whitespace`).
    pub char_is_whitespace: FuncId,
    /// Converts a `Str` to the case selected by the mode flag (`bf_rt_str_case`).
    pub str_case: FuncId,
    /// Returns the character at an index in a `Str`, or a sentinel for out-of-bounds (`bf_rt_str_get`).
    pub str_get: FuncId,
    /// Returns the character at an index in a `Str`, panicking on out-of-bounds (`bf_rt_str_index`).
    pub str_index: FuncId,
    /// Decodes the UTF-8 scalar starting at a byte offset (`bf_rt_str_decode`).
    pub str_decode: FuncId,
    /// Returns the UTF-8 encoded byte length of a Unicode scalar value (`bf_rt_char_utf8_len`).
    pub char_utf8_len: FuncId,
    /// Slices a `Str` over a byte range with inclusivity/bounds mode flags (`bf_rt_str_slice`).
    pub str_slice: FuncId,
    /// Concatenates two `Str` values into a new `Str` (`bf_rt_str_concat`).
    pub str_concat: FuncId,
    /// Compares two `Str` values for equality (`bf_rt_str_eq`).
    pub str_eq: FuncId,
    /// Lexicographically compares two `Str` values, returning `< 0`, `0`, or `> 0` (`bf_rt_str_cmp`).
    pub str_cmp: FuncId,
    /// Computes the SipHash of a `Str` (`bf_rt_str_hash`).
    pub str_hash: FuncId,
    /// Validates UTF-8 bytes and writes either the resulting `Str` or error payload (`bf_rt_str_from_utf8`).
    pub str_from_utf8: FuncId,
    /// Parses a `Str` into an integer written via out-pointer, returning `1` on success (`bf_rt_int_parse`).
    pub int_parse: FuncId,

    // Bytes view and buffer operations.
    /// Initializes an empty `Bytes` view (`bf_rt_bytes_new`).
    pub bytes_new: FuncId,
    /// Initializes an empty `Bytes` view backed by a buffer with reserved capacity (`bf_rt_bytes_with_capacity`).
    pub bytes_with_capacity: FuncId,
    /// Consumes an owned buffer zero-copy into a `Bytes` view (`bf_rt_bytes_from_buf_owned`).
    pub bytes_from_buf_owned: FuncId,
    /// Copies a `Bytes` slice into an exact-size unique buffer starting at offset 0 (`bf_rt_bytes_compact`).
    pub bytes_compact: FuncId,
    /// Fallibly reads a byte at `idx`, writing it to an out-pointer and returning `1` on success (`bf_rt_bytes_get`).
    pub bytes_get: FuncId,
    /// Reads a byte at `idx`, panicking if out of bounds (`bf_rt_bytes_index`).
    pub bytes_index: FuncId,
    /// Sets a byte at `idx` with copy-on-write uniqueness enforcement (`bf_rt_bytes_set`).
    pub bytes_set: FuncId,
    /// Appends a single byte with copy-on-write uniqueness enforcement (`bf_rt_bytes_push`).
    pub bytes_push: FuncId,
    /// Appends all bytes from another `Bytes` view (`bf_rt_bytes_append`).
    pub bytes_append: FuncId,
    /// Clears a `Bytes` view to length 0 (`bf_rt_bytes_clear`).
    pub bytes_clear: FuncId,
    /// Truncates a `Bytes` view to at most the specified length (`bf_rt_bytes_truncate`).
    pub bytes_truncate: FuncId,
    /// Fallibly reads a big-endian `u16` at an offset (`bf_rt_bytes_read_u16_be`).
    pub bytes_read_u16_be: FuncId,
    /// Fallibly reads a little-endian `u16` at an offset (`bf_rt_bytes_read_u16_le`).
    pub bytes_read_u16_le: FuncId,
    /// Fallibly reads a big-endian `u32` at an offset (`bf_rt_bytes_read_u32_be`).
    pub bytes_read_u32_be: FuncId,
    /// Fallibly reads a little-endian `u32` at an offset (`bf_rt_bytes_read_u32_le`).
    pub bytes_read_u32_le: FuncId,
    /// Fallibly reads a big-endian `u64` at an offset (`bf_rt_bytes_read_u64_be`).
    pub bytes_read_u64_be: FuncId,
    /// Fallibly reads a little-endian `u64` at an offset (`bf_rt_bytes_read_u64_le`).
    pub bytes_read_u64_le: FuncId,
    /// Fallibly reads a big-endian `f32` at an offset (`bf_rt_bytes_read_f32_be`).
    pub bytes_read_f32_be: FuncId,
    /// Fallibly reads a little-endian `f32` at an offset (`bf_rt_bytes_read_f32_le`).
    pub bytes_read_f32_le: FuncId,
    /// Fallibly reads a big-endian `f64` at an offset (`bf_rt_bytes_read_f64_be`).
    pub bytes_read_f64_be: FuncId,
    /// Fallibly reads a little-endian `f64` at an offset (`bf_rt_bytes_read_f64_le`).
    pub bytes_read_f64_le: FuncId,
    /// Appends a big-endian `u16` (`bf_rt_bytes_write_u16_be`).
    pub bytes_write_u16_be: FuncId,
    /// Appends a little-endian `u16` (`bf_rt_bytes_write_u16_le`).
    pub bytes_write_u16_le: FuncId,
    /// Appends a big-endian `u32` (`bf_rt_bytes_write_u32_be`).
    pub bytes_write_u32_be: FuncId,
    /// Appends a little-endian `u32` (`bf_rt_bytes_write_u32_le`).
    pub bytes_write_u32_le: FuncId,
    /// Appends a big-endian `u64` (`bf_rt_bytes_write_u64_be`).
    pub bytes_write_u64_be: FuncId,
    /// Appends a little-endian `u64` (`bf_rt_bytes_write_u64_le`).
    pub bytes_write_u64_le: FuncId,
    /// Compares two `Bytes` views for byte-wise equality (`bf_rt_bytes_eq`).
    pub bytes_eq: FuncId,
    /// Computes the SipHash of a `Bytes` view (`bf_rt_bytes_hash`).
    pub bytes_hash: FuncId,
    /// Formats a `Bytes` view as a Blowfish `Str` (`bf_rt_bytes_to_str`).
    pub bytes_to_str: FuncId,

    // Generic Vec operations (parameterized by element `TypeOps`).
    /// Allocates an empty `Vec` (`bf_rt_vec_new`).
    pub vec_new: FuncId,
    /// Allocates an empty `Vec` with reserved element capacity (`bf_rt_vec_with_capacity`).
    pub vec_with_capacity: FuncId,
    /// Returns the element count of a `Vec` (`bf_rt_vec_len`).
    pub vec_len: FuncId,
    /// Returns the allocated element capacity of a `Vec` (`bf_rt_vec_cap`).
    pub vec_cap: FuncId,
    /// Decrements a `Vec`'s reference count and drops elements when freed (`bf_rt_vec_drop`).
    pub vec_drop: FuncId,
    /// Appends an element to a `Vec` with copy-on-write uniqueness (`bf_rt_vec_push`).
    pub vec_push: FuncId,
    /// Pops the last element into an out-pointer, returning `1` if non-empty (`bf_rt_vec_pop`).
    pub vec_pop: FuncId,
    /// Removes the element at an index by swapping with the last element (`bf_rt_vec_swap_remove`).
    pub vec_swap_remove: FuncId,
    /// Drops all elements and resets length to 0 (`bf_rt_vec_clear`).
    pub vec_clear: FuncId,
    /// Shrinks a `Vec`'s backing capacity to match its length (`bf_rt_vec_shrink_to_fit`).
    pub vec_shrink_to_fit: FuncId,
    /// Fallibly clones an element at an index into an out-pointer (`bf_rt_vec_get`).
    pub vec_get: FuncId,
    /// Clones an element at an index into an out-pointer, panicking if out of bounds (`bf_rt_vec_index`).
    pub vec_index: FuncId,
    /// Replaces the element at an index with copy-on-write uniqueness (`bf_rt_vec_set`).
    pub vec_set: FuncId,
    /// Moves an element out of a slot for in-place `mut` access, paired with `vec_restore` (`bf_rt_vec_take`).
    pub vec_take: FuncId,
    /// Moves a potentially updated element back into a slot previously opened by `vec_take` (`bf_rt_vec_restore`).
    pub vec_restore: FuncId,
    /// Compares two `Vec` values for element-wise equality (`bf_rt_vec_eq`).
    pub vec_eq: FuncId,
    /// Hashes a `Vec` over its elements (`bf_rt_vec_hash`).
    pub vec_hash: FuncId,
    /// Formats a `Vec` as a Blowfish `Str` (`bf_rt_vec_to_str`).
    pub vec_to_str: FuncId,

    // Generic Map operations (parameterized by key/value `TypeOps`).
    /// Allocates an empty `Map` (`bf_rt_map_new`).
    pub map_new: FuncId,
    /// Returns the entry count of a `Map` (`bf_rt_map_len`).
    pub map_len: FuncId,
    /// Decrements a `Map`'s reference count and drops entries when freed (`bf_rt_map_drop`).
    pub map_drop: FuncId,
    /// Inserts or replaces a key-value entry with copy-on-write uniqueness (`bf_rt_map_insert`).
    pub map_insert: FuncId,
    /// Removes a key's entry, writing the removed value to an out-pointer if present (`bf_rt_map_remove`).
    pub map_remove: FuncId,
    /// Fallibly looks up a key and copies its value into an out-pointer (`bf_rt_map_get`).
    pub map_get: FuncId,
    /// Specialized fast-path lookup for `Bytes` keys mapped to plain 64-bit integer values (`bf_rt_map_get_bytes_word`).
    pub map_get_bytes_word: FuncId,
    /// Reports whether a key exists in a `Map` (`bf_rt_map_contains_key`).
    pub map_contains_key: FuncId,
    /// Looks up a key and writes its value to an out-pointer, panicking if missing (`bf_rt_map_index`).
    pub map_index: FuncId,
    /// Removes all entries from a `Map` (`bf_rt_map_clear`).
    pub map_clear: FuncId,
    /// Compares two `Map` values for structural equality (`bf_rt_map_eq`).
    pub map_eq: FuncId,
    /// Computes an order-independent hash of a `Map` (`bf_rt_map_hash`).
    pub map_hash: FuncId,
    /// Formats a `Map` as a Blowfish `Str` (`bf_rt_map_to_str`).
    pub map_to_str: FuncId,

    // RawVal cells and Functional But In-Place (FBIP) reuse hooks.
    /// Allocates a new `RawVal` cell containing the value in `slot` (`bf_rt_rawval_alloc`).
    pub rawval_alloc: FuncId,
    /// Constructs a `RawVal` cell, reusing a non-null token from `rawval_drop_reuse` or `rawval_write_prepare` (`bf_rt_rawval_alloc_reuse`).
    pub rawval_alloc_reuse: FuncId,
    /// Drops a `RawVal` cell's payload and returns a reuse token if uniquely owned (`bf_rt_rawval_drop_reuse`).
    pub rawval_drop_reuse: FuncId,
    /// Drops a `RawVal` cell and frees its storage when the strong count reaches zero (`bf_rt_rawval_drop`).
    pub rawval_drop: FuncId,
    /// Clones the payload inside a `RawVal` cell into an out-pointer (`bf_rt_rawval_read`).
    pub rawval_read: FuncId,
    /// Extracts the payload from a `RawVal` cell, moving without cloning when unique (`bf_rt_rawval_into_inner`).
    pub rawval_into_inner: FuncId,
    /// Deep-clones a `RawVal` cell (`bf_rt_rawval_clone`).
    pub rawval_clone: FuncId,
    /// Compares two `RawVal` cells for payload equality (`bf_rt_rawval_eq`).
    pub rawval_eq: FuncId,
    /// Hashes the payload inside a `RawVal` cell (`bf_rt_rawval_hash`).
    pub rawval_hash: FuncId,
    /// Formats a `RawVal` cell as a Blowfish `Str` (`bf_rt_rawval_to_str`).
    pub rawval_to_str: FuncId,

    // std::testing assertions, leak checking, and exit trapping.
    /// Builds the failure message for an `assert_eq` mismatch (`bf_rt_testing_assert_eq_fail_msg`).
    pub testing_assert_eq_fail_msg: FuncId,
    /// Builds the failure message for an `assert_ne` mismatch (`bf_rt_testing_assert_ne_fail_msg`).
    pub testing_assert_ne_fail_msg: FuncId,
    /// Compares two RC snapshots and reports whether no heap leaks occurred (`bf_rt_testing_check_no_leaks`).
    pub testing_check_no_leaks: FuncId,
    /// Executes a test thunk expecting a specific process exit status (`bf_rt_testing_expect_exit`).
    pub testing_expect_exit: FuncId,

    // Sprint 3 boxed composite, variant, and array runtime hooks (declared after user fns).
    /// Transfers a record field between standalone and embedded C-ABI layouts (`bf_rt_c_field`).
    pub c_field: FuncId,
    /// Allocates a reference-counted boxed value (`bf_rt_alloc_box`).
    pub alloc_box: FuncId,
    /// Allocates a boxed value, reusing a prior token if non-null (`bf_rt_box_alloc_reuse`).
    pub box_alloc_reuse: FuncId,
    /// Decrements a boxed value's reference count and drops its payload on zero (`bf_rt_box_drop`).
    pub box_drop: FuncId,
    /// Drops a boxed record and returns a reuse token when uniquely owned (`bf_rt_boxed_record_drop_reuse`).
    pub boxed_record_drop_reuse: FuncId,
    /// Drops a boxed variant and returns a reuse token when uniquely owned (`bf_rt_boxed_variant_drop_reuse`).
    pub boxed_variant_drop_reuse: FuncId,
    /// Traps on an out-of-bounds array index (`bf_rt_array_oob_trap`).
    pub array_oob_trap: FuncId,
    /// Writes to a boxed array element with copy-on-write cloning when shared (`bf_rt_boxed_array_cow_write`).
    pub boxed_array_cow_write: FuncId,

    // Sprint 4 arrays, `Bytes.from([u8; N])`, closures, and startup (declared after user fns).
    /// Copies raw bytes from a pointer/length pair into a fresh unique `Bytes` view (`bf_rt_bytes_from_raw`).
    pub bytes_from_raw: FuncId,
    /// Allocates a boxed array filled by cloning a prototype element (`bf_rt_boxed_array_repeat`).
    pub boxed_array_repeat: FuncId,
    /// Allocates a boxed array from a sub-slice of an existing array (`bf_rt_boxed_array_slice`).
    pub boxed_array_slice: FuncId,
    /// Drops a closure environment pointer (null-safe and immortal-safe for `.rodata` fn descriptors) (`bf_rt_closure_drop`).
    pub closure_drop: FuncId,
    /// Formats a function or closure value as a Blowfish `Str` (`bf_rt_fn_to_str`).
    pub fn_to_str: FuncId,
    /// Initializes process-global runtime state such as the SipHash seed (`bf_rt_init`).
    pub rt_init: FuncId,
}

/// Registers every `libbf_rt` C-ABI symbol pointer with a Cranelift [`JITBuilder`].
///
/// On static `musl` targets where dynamic symbol lookup is unavailable, this also
/// explicitly binds the C bulk-memory routines (`memcpy`, `memmove`, `memset`,
/// `memcmp`) required by Cranelift-generated code.
///
/// `bf_rt_float_parse` is registered here alongside the eagerly declared symbols
/// so that lazy declaration via [`declare_float_parse`] resolves cleanly at JIT
/// finalization time.
///
/// # Arguments
///
/// * `builder` - The [`JITBuilder`] whose symbol table will be populated prior to
///   constructing a `JITModule`.
pub fn register_runtime_symbols(builder: &mut JITBuilder) {
    // A statically linked musl process has no dynamic symbol lookup. Bind
    // Cranelift's bulk-memory libcalls explicitly in that configuration.
    #[cfg(target_env = "musl")]
    {
        use std::ffi::c_void;
        unsafe extern "C" {
            fn memcpy(dst: *mut c_void, src: *const c_void, size: usize) -> *mut c_void;
            fn memmove(dst: *mut c_void, src: *const c_void, size: usize) -> *mut c_void;
            fn memset(dst: *mut c_void, byte: i32, size: usize) -> *mut c_void;
            fn memcmp(a: *const c_void, b: *const c_void, size: usize) -> i32;
        }
        builder.symbol("memcpy", memcpy as *const u8);
        builder.symbol("memmove", memmove as *const u8);
        builder.symbol("memset", memset as *const u8);
        builder.symbol("memcmp", memcmp as *const u8);
    }
    // Bind each exported `bf_rt` item under its exact Rust/C symbol name so
    // `JITBuilder` matches the strings passed to `decl_ext`.
    macro_rules! sym {
        ($name:ident) => {
            builder.symbol(stringify!($name), bf_rt::$name as *const u8);
        };
    }
    sym!(bf_rt_trap_overflow);
    sym!(bf_rt_trap_div_zero);
    sym!(bf_rt_trap_invalid_exit);
    sym!(bf_rt_panic_bf_str);
    sym!(bf_rt_io_exit);
    sym!(bf_rt_print_bf_str);
    sym!(bf_rt_print_i64);
    sym!(bf_rt_print_u64);
    sym!(bf_rt_print_i128);
    sym!(bf_rt_print_u128);
    sym!(bf_rt_print_f32);
    sym!(bf_rt_print_f64);
    sym!(bf_rt_print_bool);
    sym!(bf_rt_print_char);
    sym!(bf_rt_print_unit);
    sym!(bf_rt_int128_binop);
    sym!(bf_rt_try_f64_to_int);
    sym!(bf_rt_f64_to_int128);
    sym!(bf_rt_int128_to_f64);
    sym!(bf_rt_int128_to_f32);
    sym!(bf_rt_try_int_to_int);

    sym!(bf_rt_weak_new);
    sym!(bf_rt_weak_dup);
    sym!(bf_rt_weak_drop);
    sym!(bf_rt_weak_upgrade);
    sym!(bf_rt_weak_is_alive);
    sym!(bf_rt_rawval_write_prepare);
    sym!(bf_rt_mark_shared);
    sym!(bf_rt_os_call);
    sym!(bf_rt_args);
    sym!(bf_rt_conc_spawn);
    sym!(bf_rt_reply_new);
    sym!(bf_rt_conc_call);
    sym!(bf_rt_rc_dup);
    sym!(bf_rt_rc_raw_snapshot);
    sym!(bf_rt_rc_stats_diff);
    sym!(bf_rt_ops_dup);
    sym!(bf_rt_ops_drop);
    sym!(bf_rt_ops_eq);
    sym!(bf_rt_ops_hash);
    sym!(bf_rt_ops_to_str);

    // Note: `bf_alloc_str` predates the `bf_rt_` naming prefix used by other hooks.
    sym!(bf_alloc_str);
    sym!(bf_rt_str_drop);
    sym!(bf_rt_str_len);
    sym!(bf_rt_str_char_count);
    sym!(bf_rt_str_is_char_boundary);
    sym!(bf_rt_char_is_whitespace);
    sym!(bf_rt_str_case);
    sym!(bf_rt_str_get);
    sym!(bf_rt_str_index);
    sym!(bf_rt_str_decode);
    sym!(bf_rt_char_utf8_len);
    sym!(bf_rt_str_slice);
    sym!(bf_rt_str_concat);
    sym!(bf_rt_str_eq);
    sym!(bf_rt_str_cmp);
    sym!(bf_rt_str_hash);
    sym!(bf_rt_str_from_utf8);
    sym!(bf_rt_int_parse);
    // Registered eagerly for JIT resolution, but declared lazily via `declare_float_parse`.
    sym!(bf_rt_float_parse);

    sym!(bf_rt_bytes_new);
    sym!(bf_rt_bytes_with_capacity);
    sym!(bf_rt_bytes_from_buf_owned);
    sym!(bf_rt_bytes_compact);
    sym!(bf_rt_bytes_get);
    sym!(bf_rt_bytes_index);
    sym!(bf_rt_bytes_set);
    sym!(bf_rt_bytes_push);
    sym!(bf_rt_bytes_append);
    sym!(bf_rt_bytes_clear);
    sym!(bf_rt_bytes_truncate);
    sym!(bf_rt_bytes_read_u16_be);
    sym!(bf_rt_bytes_read_u16_le);
    sym!(bf_rt_bytes_read_u32_be);
    sym!(bf_rt_bytes_read_u32_le);
    sym!(bf_rt_bytes_read_u64_be);
    sym!(bf_rt_bytes_read_u64_le);
    sym!(bf_rt_bytes_read_f32_be);
    sym!(bf_rt_bytes_read_f32_le);
    sym!(bf_rt_bytes_read_f64_be);
    sym!(bf_rt_bytes_read_f64_le);
    sym!(bf_rt_bytes_write_u16_be);
    sym!(bf_rt_bytes_write_u16_le);
    sym!(bf_rt_bytes_write_u32_be);
    sym!(bf_rt_bytes_write_u32_le);
    sym!(bf_rt_bytes_write_u64_be);
    sym!(bf_rt_bytes_write_u64_le);
    sym!(bf_rt_bytes_eq);
    sym!(bf_rt_bytes_hash);
    sym!(bf_rt_bytes_to_str);

    sym!(bf_rt_vec_new);
    sym!(bf_rt_vec_with_capacity);
    sym!(bf_rt_vec_len);
    sym!(bf_rt_vec_cap);
    sym!(bf_rt_vec_drop);
    sym!(bf_rt_vec_push);
    sym!(bf_rt_vec_pop);
    sym!(bf_rt_vec_swap_remove);
    sym!(bf_rt_vec_clear);
    sym!(bf_rt_vec_shrink_to_fit);
    sym!(bf_rt_vec_get);
    sym!(bf_rt_vec_index);
    sym!(bf_rt_vec_set);
    sym!(bf_rt_vec_take);
    sym!(bf_rt_vec_restore);
    sym!(bf_rt_vec_eq);
    sym!(bf_rt_vec_hash);
    sym!(bf_rt_vec_to_str);

    sym!(bf_rt_map_new);
    sym!(bf_rt_map_len);
    sym!(bf_rt_map_drop);
    sym!(bf_rt_map_insert);
    sym!(bf_rt_map_remove);
    sym!(bf_rt_map_get);
    sym!(bf_rt_map_get_bytes_word);
    sym!(bf_rt_map_contains_key);
    sym!(bf_rt_map_index);
    sym!(bf_rt_map_clear);
    sym!(bf_rt_map_eq);
    sym!(bf_rt_map_hash);
    sym!(bf_rt_map_to_str);

    sym!(bf_rt_rawval_alloc);
    sym!(bf_rt_rawval_alloc_reuse);
    sym!(bf_rt_rawval_drop_reuse);
    sym!(bf_rt_rawval_drop);
    sym!(bf_rt_rawval_read);
    sym!(bf_rt_rawval_into_inner);
    sym!(bf_rt_rawval_clone);
    sym!(bf_rt_rawval_eq);
    sym!(bf_rt_rawval_hash);
    sym!(bf_rt_rawval_to_str);

    sym!(bf_rt_testing_assert_eq_fail_msg);
    sym!(bf_rt_testing_assert_ne_fail_msg);
    sym!(bf_rt_testing_check_no_leaks);
    sym!(bf_rt_testing_expect_exit);

    sym!(bf_rt_c_field);
    sym!(bf_rt_alloc_box);
    sym!(bf_rt_box_alloc_reuse);
    sym!(bf_rt_box_drop);
    sym!(bf_rt_boxed_record_drop_reuse);
    sym!(bf_rt_boxed_variant_drop_reuse);
    sym!(bf_rt_array_oob_trap);
    sym!(bf_rt_boxed_array_cow_write);
    sym!(bf_rt_bytes_from_raw);
    sym!(bf_rt_boxed_array_repeat);
    sym!(bf_rt_boxed_array_slice);
    sym!(bf_rt_closure_drop);
    sym!(bf_rt_fn_to_str);
    sym!(bf_rt_init);
}

/// Lazily declares `bf_rt_float_parse` (`(ptr, ptr) -> i8`) in `module`.
///
/// This symbol is kept out of [`declare_runtime_funcs`] so that programs which
/// never call `Float.parse` keep identical Cranelift symbol numbers and import
/// lists.
///
/// # Arguments
///
/// * `module` - The Cranelift module in which to import `bf_rt_float_parse`.
///
/// # Returns
///
/// The [`FuncId`] of the imported `bf_rt_float_parse` function.
///
/// # Errors
///
/// Returns an error string if Cranelift fails to declare the import (for example,
/// on a signature mismatch with a prior declaration).
pub(super) fn declare_float_parse(module: &mut impl Module) -> Result<FuncId, String> {
    let c_conv = module.isa().default_call_conv();
    let p = module.target_config().pointer_type();
    decl_ext(module, "bf_rt_float_parse", c_conv, &[p, p], &[types::I8])
}

/// Declares an imported external runtime symbol with the given C-ABI signature.
///
/// # Arguments
///
/// * `module` - The Cranelift module to declare the import in.
/// * `name` - Exact exported symbol name in `libbf_rt`.
/// * `c_conv` - Host C calling convention to attach to the signature.
/// * `params` - Cranelift IR parameter types in positional order.
/// * `returns` - Cranelift IR return value types in positional order.
///
/// # Returns
///
/// The [`FuncId`] assigned by `module`.
///
/// # Errors
///
/// Returns a contextualized error string if [`Module::declare_function`] fails.
fn decl_ext(
    module: &mut impl Module,
    name: &str,
    c_conv: CallConv,
    params: &[Type],
    returns: &[Type],
) -> Result<FuncId, String> {
    let mut sig = Signature::new(c_conv);
    for &p in params {
        sig.params.push(AbiParam::new(p));
    }
    for &r in returns {
        sig.returns.push(AbiParam::new(r));
    }
    module
        .declare_function(name, Linkage::Import, &sig)
        .map_err(|e| format!("failed to declare runtime symbol `{name}`: {e}"))
}

/// Declares the `libbf_rt` runtime hooks around user function declarations.
///
/// Declares the 21 core Sprint 1 runtime symbols (`u0:0..u0:20`) first, then
/// invokes `declare_user_fns` (so user functions keep deterministic `FuncId`s
/// starting at `u0:21`), and finally declares the remaining Sprint 2–4 Perceus
/// RC, collection, `RawVal`, concurrency, OS, testing, composite, array, closure,
/// and initialization hooks.
///
/// `bf_rt_float_parse` is intentionally excluded here; call
/// [`declare_float_parse`] only when lowering `Float.parse`.
///
/// # Arguments
///
/// * `module` - The target Cranelift module (JIT or native object).
/// * `ptr_ty` - Target pointer integer type (`I64` or `I32`).
/// * `c_conv` - Host C calling convention for all runtime imports.
/// * `declare_user_fns` - Callback that declares all user-defined module functions
///   between the core and extended runtime symbol blocks.
///
/// # Returns
///
/// A tuple `(RuntimeFuncs, T)` containing all eagerly declared runtime handles
/// and the value returned by `declare_user_fns`.
///
/// # Errors
///
/// Returns an error string if declaring any runtime symbol or running
/// `declare_user_fns` fails.
pub fn declare_runtime_funcs<M: Module, F, T>(
    module: &mut M,
    ptr_ty: Type,
    c_conv: CallConv,
    declare_user_fns: F,
) -> Result<(RuntimeFuncs, T), String>
where
    F: FnOnce(&mut M) -> Result<T, String>,
{
    use types::*;
    let p = ptr_ty;
    let trap_overflow = decl_ext(module, "bf_rt_trap_overflow", c_conv, &[], &[])?;
    let trap_div_zero = decl_ext(module, "bf_rt_trap_div_zero", c_conv, &[], &[])?;
    let trap_invalid_exit = decl_ext(module, "bf_rt_trap_invalid_exit", c_conv, &[I64], &[])?;
    let panic_bf_str = decl_ext(module, "bf_rt_panic_bf_str", c_conv, &[p], &[])?;
    let io_exit = decl_ext(module, "bf_rt_io_exit", c_conv, &[I64], &[])?;
    let print_bf_str = decl_ext(module, "bf_rt_print_bf_str", c_conv, &[I8, p], &[])?;
    let print_i64 = decl_ext(module, "bf_rt_print_i64", c_conv, &[I8, I64], &[])?;
    let print_u64 = decl_ext(module, "bf_rt_print_u64", c_conv, &[I8, I64], &[])?;
    let print_i128 = decl_ext(module, "bf_rt_print_i128", c_conv, &[I8, I64, I64], &[])?;
    let print_u128 = decl_ext(module, "bf_rt_print_u128", c_conv, &[I8, I64, I64], &[])?;
    let print_f32 = decl_ext(module, "bf_rt_print_f32", c_conv, &[I8, F32], &[])?;
    let print_f64 = decl_ext(module, "bf_rt_print_f64", c_conv, &[I8, F64], &[])?;
    let print_bool = decl_ext(module, "bf_rt_print_bool", c_conv, &[I8, I8], &[])?;
    let print_char = decl_ext(module, "bf_rt_print_char", c_conv, &[I8, I32], &[])?;
    let print_unit = decl_ext(module, "bf_rt_print_unit", c_conv, &[I8], &[])?;
    let int128_binop = decl_ext(
        module,
        "bf_rt_int128_binop",
        c_conv,
        &[I8, I8, I8, I64, I64, I64, I64, p, p],
        &[],
    )?;
    let try_f64_to_int = decl_ext(
        module,
        "bf_rt_try_f64_to_int",
        c_conv,
        &[F64, I8, I8, p, p],
        &[I8],
    )?;
    let f64_to_int128 = decl_ext(module, "bf_rt_f64_to_int128", c_conv, &[F64, I8, p, p], &[])?;
    let int128_to_f64 = decl_ext(module, "bf_rt_int128_to_f64", c_conv, &[I64, I64, I8], &[F64])?;
    let int128_to_f32 = decl_ext(module, "bf_rt_int128_to_f32", c_conv, &[I64, I64, I8], &[F32])?;
    let try_int_to_int = decl_ext(
        module,
        "bf_rt_try_int_to_int",
        c_conv,
        &[I64, I64, I8, I8, I8, p, p],
        &[I8],
    )?;

    // User functions must be declared here so their `FuncId`s remain pinned at `u0:21..`.
    let user_val = declare_user_fns(module)?;

    let rt = RuntimeFuncs {
        trap_overflow,
        trap_div_zero,
        trap_invalid_exit,
        panic_bf_str,
        io_exit,
        print_bf_str,
        print_i64,
        print_u64,
        print_i128,
        print_u128,
        print_f32,
        print_f64,
        print_bool,
        print_char,
        print_unit,
        int128_binop,
        try_f64_to_int,
        f64_to_int128,
        int128_to_f64,
        int128_to_f32,
        try_int_to_int,

        weak_new: decl_ext(module, "bf_rt_weak_new", c_conv, &[p], &[p])?,
        weak_dup: decl_ext(module, "bf_rt_weak_dup", c_conv, &[p], &[])?,
        weak_drop: decl_ext(module, "bf_rt_weak_drop", c_conv, &[p], &[])?,
        weak_upgrade: decl_ext(module, "bf_rt_weak_upgrade", c_conv, &[p], &[p])?,
        weak_is_alive: decl_ext(module, "bf_rt_weak_is_alive", c_conv, &[p], &[I8])?,
        rawval_write_prepare: decl_ext(
            module,
            "bf_rt_rawval_write_prepare",
            c_conv,
            &[p, p],
            &[p],
        )?,
        mark_shared: decl_ext(module, "bf_rt_mark_shared", c_conv, &[p, p], &[])?,
        os_call: decl_ext(module, "bf_rt_os_call", c_conv, &[p, p, p, p, p, p], &[])?,
        args: decl_ext(module, "bf_rt_args", c_conv, &[], &[p])?,
        conc_spawn: decl_ext(
            module,
            "bf_rt_conc_spawn",
            c_conv,
            &[p, p, p, p, p, p, p, p, I64],
            &[],
        )?,
        reply_new: decl_ext(module, "bf_rt_reply_new", c_conv, &[p, p], &[p])?,
        conc_call: decl_ext(
            module,
            "bf_rt_conc_call",
            c_conv,
            &[I64, p, p, p, I64, p, p, p],
            &[],
        )?,
        rc_dup: decl_ext(module, "bf_rt_rc_dup", c_conv, &[p], &[])?,
        rc_raw_snapshot: decl_ext(module, "bf_rt_rc_raw_snapshot", c_conv, &[p], &[])?,
        rc_stats_diff: decl_ext(module, "bf_rt_rc_stats_diff", c_conv, &[p, p, p], &[])?,
        ops_dup: decl_ext(module, "bf_rt_ops_dup", c_conv, &[p, p], &[])?,
        ops_drop: decl_ext(module, "bf_rt_ops_drop", c_conv, &[p, p], &[])?,
        ops_eq: decl_ext(module, "bf_rt_ops_eq", c_conv, &[p, p, p], &[I8])?,
        ops_hash: decl_ext(module, "bf_rt_ops_hash", c_conv, &[p, p], &[I64])?,
        ops_to_str: decl_ext(module, "bf_rt_ops_to_str", c_conv, &[p, p], &[p])?,

        str_alloc: decl_ext(module, "bf_alloc_str", c_conv, &[p, p], &[p])?,
        str_drop: decl_ext(module, "bf_rt_str_drop", c_conv, &[p], &[])?,
        str_len: decl_ext(module, "bf_rt_str_len", c_conv, &[p], &[p])?,
        str_char_count: decl_ext(module, "bf_rt_str_char_count", c_conv, &[p], &[p])?,
        str_is_char_boundary: decl_ext(
            module,
            "bf_rt_str_is_char_boundary",
            c_conv,
            &[p, p],
            &[I8],
        )?,
        char_is_whitespace: decl_ext(module, "bf_rt_char_is_whitespace", c_conv, &[I32], &[I8])?,
        str_case: decl_ext(module, "bf_rt_str_case", c_conv, &[p, I8], &[p])?,
        str_get: decl_ext(module, "bf_rt_str_get", c_conv, &[p, p], &[I32])?,
        str_index: decl_ext(module, "bf_rt_str_index", c_conv, &[p, p], &[I32])?,
        str_decode: decl_ext(module, "bf_rt_str_decode", c_conv, &[p, p], &[I32])?,
        char_utf8_len: decl_ext(module, "bf_rt_char_utf8_len", c_conv, &[I32], &[p])?,
        str_slice: decl_ext(module, "bf_rt_str_slice", c_conv, &[p, p, p, I8, I8], &[p])?,
        str_concat: decl_ext(module, "bf_rt_str_concat", c_conv, &[p, p], &[p])?,
        str_eq: decl_ext(module, "bf_rt_str_eq", c_conv, &[p, p], &[I8])?,
        str_cmp: decl_ext(module, "bf_rt_str_cmp", c_conv, &[p, p], &[I32])?,
        str_hash: decl_ext(module, "bf_rt_str_hash", c_conv, &[p], &[I64])?,
        str_from_utf8: decl_ext(module, "bf_rt_str_from_utf8", c_conv, &[p, p, p, p, p], &[I8])?,
        int_parse: decl_ext(module, "bf_rt_int_parse", c_conv, &[p, p], &[I8])?,

        bytes_new: decl_ext(module, "bf_rt_bytes_new", c_conv, &[p], &[])?,
        bytes_with_capacity: decl_ext(module, "bf_rt_bytes_with_capacity", c_conv, &[p, p], &[])?,
        bytes_from_buf_owned: decl_ext(module, "bf_rt_bytes_from_buf_owned", c_conv, &[p, p], &[])?,
        bytes_compact: decl_ext(module, "bf_rt_bytes_compact", c_conv, &[p, p], &[])?,
        bytes_get: decl_ext(module, "bf_rt_bytes_get", c_conv, &[p, p, p], &[I8])?,
        bytes_index: decl_ext(module, "bf_rt_bytes_index", c_conv, &[p, p], &[I8])?,
        bytes_set: decl_ext(module, "bf_rt_bytes_set", c_conv, &[p, p, I8], &[])?,
        bytes_push: decl_ext(module, "bf_rt_bytes_push", c_conv, &[p, I8], &[])?,
        bytes_append: decl_ext(module, "bf_rt_bytes_append", c_conv, &[p, p], &[])?,
        bytes_clear: decl_ext(module, "bf_rt_bytes_clear", c_conv, &[p], &[])?,
        bytes_truncate: decl_ext(module, "bf_rt_bytes_truncate", c_conv, &[p, p], &[])?,
        bytes_read_u16_be: decl_ext(module, "bf_rt_bytes_read_u16_be", c_conv, &[p, p, p], &[I8])?,
        bytes_read_u16_le: decl_ext(module, "bf_rt_bytes_read_u16_le", c_conv, &[p, p, p], &[I8])?,
        bytes_read_u32_be: decl_ext(module, "bf_rt_bytes_read_u32_be", c_conv, &[p, p, p], &[I8])?,
        bytes_read_u32_le: decl_ext(module, "bf_rt_bytes_read_u32_le", c_conv, &[p, p, p], &[I8])?,
        bytes_read_u64_be: decl_ext(module, "bf_rt_bytes_read_u64_be", c_conv, &[p, p, p], &[I8])?,
        bytes_read_u64_le: decl_ext(module, "bf_rt_bytes_read_u64_le", c_conv, &[p, p, p], &[I8])?,
        bytes_read_f32_be: decl_ext(module, "bf_rt_bytes_read_f32_be", c_conv, &[p, p, p], &[I8])?,
        bytes_read_f32_le: decl_ext(module, "bf_rt_bytes_read_f32_le", c_conv, &[p, p, p], &[I8])?,
        bytes_read_f64_be: decl_ext(module, "bf_rt_bytes_read_f64_be", c_conv, &[p, p, p], &[I8])?,
        bytes_read_f64_le: decl_ext(module, "bf_rt_bytes_read_f64_le", c_conv, &[p, p, p], &[I8])?,
        bytes_write_u16_be: decl_ext(module, "bf_rt_bytes_write_u16_be", c_conv, &[p, I16], &[])?,
        bytes_write_u16_le: decl_ext(module, "bf_rt_bytes_write_u16_le", c_conv, &[p, I16], &[])?,
        bytes_write_u32_be: decl_ext(module, "bf_rt_bytes_write_u32_be", c_conv, &[p, I32], &[])?,
        bytes_write_u32_le: decl_ext(module, "bf_rt_bytes_write_u32_le", c_conv, &[p, I32], &[])?,
        bytes_write_u64_be: decl_ext(module, "bf_rt_bytes_write_u64_be", c_conv, &[p, I64], &[])?,
        bytes_write_u64_le: decl_ext(module, "bf_rt_bytes_write_u64_le", c_conv, &[p, I64], &[])?,
        bytes_eq: decl_ext(module, "bf_rt_bytes_eq", c_conv, &[p, p], &[I8])?,
        bytes_hash: decl_ext(module, "bf_rt_bytes_hash", c_conv, &[p], &[I64])?,
        bytes_to_str: decl_ext(module, "bf_rt_bytes_to_str", c_conv, &[p], &[p])?,

        vec_new: decl_ext(module, "bf_rt_vec_new", c_conv, &[], &[p])?,
        vec_with_capacity: decl_ext(module, "bf_rt_vec_with_capacity", c_conv, &[p, p], &[p])?,
        vec_len: decl_ext(module, "bf_rt_vec_len", c_conv, &[p], &[p])?,
        vec_cap: decl_ext(module, "bf_rt_vec_cap", c_conv, &[p], &[p])?,
        vec_drop: decl_ext(module, "bf_rt_vec_drop", c_conv, &[p, p], &[])?,
        vec_push: decl_ext(module, "bf_rt_vec_push", c_conv, &[p, p, p], &[p])?,
        vec_pop: decl_ext(module, "bf_rt_vec_pop", c_conv, &[p, p, p], &[I8])?,
        vec_swap_remove: decl_ext(module, "bf_rt_vec_swap_remove", c_conv, &[p, p, p, p], &[I8])?,
        vec_clear: decl_ext(module, "bf_rt_vec_clear", c_conv, &[p, p], &[p])?,
        vec_shrink_to_fit: decl_ext(module, "bf_rt_vec_shrink_to_fit", c_conv, &[p, p], &[p])?,
        vec_get: decl_ext(module, "bf_rt_vec_get", c_conv, &[p, p, p, p], &[I8])?,
        vec_index: decl_ext(module, "bf_rt_vec_index", c_conv, &[p, p, p, p], &[])?,
        vec_set: decl_ext(module, "bf_rt_vec_set", c_conv, &[p, p, p, p], &[p])?,
        vec_take: decl_ext(module, "bf_rt_vec_take", c_conv, &[p, p, p, p], &[p])?,
        vec_restore: decl_ext(module, "bf_rt_vec_restore", c_conv, &[p, p, p, p], &[p])?,
        vec_eq: decl_ext(module, "bf_rt_vec_eq", c_conv, &[p, p, p], &[I8])?,
        vec_hash: decl_ext(module, "bf_rt_vec_hash", c_conv, &[p, p], &[I64])?,
        vec_to_str: decl_ext(module, "bf_rt_vec_to_str", c_conv, &[p, p], &[p])?,

        map_new: decl_ext(module, "bf_rt_map_new", c_conv, &[], &[p])?,
        map_len: decl_ext(module, "bf_rt_map_len", c_conv, &[p], &[p])?,
        map_drop: decl_ext(module, "bf_rt_map_drop", c_conv, &[p, p, p], &[])?,
        map_insert: decl_ext(module, "bf_rt_map_insert", c_conv, &[p, p, p, p, p], &[p])?,
        map_remove: decl_ext(module, "bf_rt_map_remove", c_conv, &[p, p, p, p, p], &[I8])?,
        map_get_bytes_word: decl_ext(
            module,
            "bf_rt_map_get_bytes_word",
            c_conv,
            &[p, p, p],
            &[I8],
        )?,
        map_get: decl_ext(module, "bf_rt_map_get", c_conv, &[p, p, p, p, p], &[I8])?,
        map_contains_key: decl_ext(module, "bf_rt_map_contains_key", c_conv, &[p, p, p, p], &[I8])?,
        map_index: decl_ext(module, "bf_rt_map_index", c_conv, &[p, p, p, p, p], &[])?,
        map_clear: decl_ext(module, "bf_rt_map_clear", c_conv, &[p, p, p], &[p])?,
        map_eq: decl_ext(module, "bf_rt_map_eq", c_conv, &[p, p, p, p], &[I8])?,
        map_hash: decl_ext(module, "bf_rt_map_hash", c_conv, &[p, p, p], &[I64])?,
        map_to_str: decl_ext(module, "bf_rt_map_to_str", c_conv, &[p, p, p], &[p])?,

        rawval_alloc: decl_ext(module, "bf_rt_rawval_alloc", c_conv, &[p, p], &[p])?,
        rawval_alloc_reuse: decl_ext(module, "bf_rt_rawval_alloc_reuse", c_conv, &[p, p, p], &[p])?,
        rawval_drop_reuse: decl_ext(module, "bf_rt_rawval_drop_reuse", c_conv, &[p, p], &[p])?,
        rawval_drop: decl_ext(module, "bf_rt_rawval_drop", c_conv, &[p, p], &[])?,
        rawval_read: decl_ext(module, "bf_rt_rawval_read", c_conv, &[p, p, p], &[])?,
        rawval_into_inner: decl_ext(module, "bf_rt_rawval_into_inner", c_conv, &[p, p, p], &[])?,
        rawval_clone: decl_ext(module, "bf_rt_rawval_clone", c_conv, &[p, p], &[p])?,
        rawval_eq: decl_ext(module, "bf_rt_rawval_eq", c_conv, &[p, p, p], &[I8])?,
        rawval_hash: decl_ext(module, "bf_rt_rawval_hash", c_conv, &[p, p], &[I64])?,
        rawval_to_str: decl_ext(module, "bf_rt_rawval_to_str", c_conv, &[p, p], &[p])?,

        testing_assert_eq_fail_msg: decl_ext(
            module,
            "bf_rt_testing_assert_eq_fail_msg",
            c_conv,
            &[p, p, p],
            &[p],
        )?,
        testing_assert_ne_fail_msg: decl_ext(
            module,
            "bf_rt_testing_assert_ne_fail_msg",
            c_conv,
            &[p, p, p],
            &[p],
        )?,
        testing_check_no_leaks: decl_ext(
            module,
            "bf_rt_testing_check_no_leaks",
            c_conv,
            &[p, p],
            &[I8],
        )?,
        testing_expect_exit: decl_ext(
            module,
            "bf_rt_testing_expect_exit",
            c_conv,
            &[I32, I32, p],
            &[I8],
        )?,

        c_field: decl_ext(module, "bf_rt_c_field", c_conv, &[p; 6], &[])?,
        alloc_box: decl_ext(module, "bf_rt_alloc_box", c_conv, &[p, p], &[p])?,
        box_alloc_reuse: decl_ext(module, "bf_rt_box_alloc_reuse", c_conv, &[p, p, p], &[p])?,
        box_drop: decl_ext(module, "bf_rt_box_drop", c_conv, &[p, p], &[])?,
        boxed_record_drop_reuse: decl_ext(
            module,
            "bf_rt_boxed_record_drop_reuse",
            c_conv,
            &[p, p],
            &[p],
        )?,
        boxed_variant_drop_reuse: decl_ext(
            module,
            "bf_rt_boxed_variant_drop_reuse",
            c_conv,
            &[p, p],
            &[p],
        )?,
        array_oob_trap: decl_ext(module, "bf_rt_array_oob_trap", c_conv, &[p, p], &[])?,
        boxed_array_cow_write: decl_ext(
            module,
            "bf_rt_boxed_array_cow_write",
            c_conv,
            &[p, p, p, p],
            &[p],
        )?,

        bytes_from_raw: decl_ext(module, "bf_rt_bytes_from_raw", c_conv, &[p, p, p], &[])?,
        boxed_array_repeat: decl_ext(module, "bf_rt_boxed_array_repeat", c_conv, &[p, p], &[p])?,
        boxed_array_slice: decl_ext(
            module,
            "bf_rt_boxed_array_slice",
            c_conv,
            &[p, p, p, p],
            &[p],
        )?,
        closure_drop: decl_ext(module, "bf_rt_closure_drop", c_conv, &[p], &[])?,
        fn_to_str: decl_ext(module, "bf_rt_fn_to_str", c_conv, &[p], &[p])?,
        rt_init: decl_ext(module, "bf_rt_init", c_conv, &[], &[])?,
    };
    Ok((rt, user_val))
}
