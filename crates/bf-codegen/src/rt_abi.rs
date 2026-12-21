//! Registration and Cranelift `Signature` declarations for all `libbf_rt` C-ABI symbols.

use cranelift_codegen::ir::{AbiParam, Signature, Type, types};
use cranelift_codegen::isa::CallConv;
use cranelift_jit::JITBuilder;
use cranelift_module::{FuncId, Linkage, Module};

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct RuntimeFuncs {
    pub trap_overflow: FuncId,
    pub trap_div_zero: FuncId,
    pub trap_invalid_exit: FuncId,
    pub panic_bf_str: FuncId,
    pub io_exit: FuncId,
    pub print_bf_str: FuncId,
    pub print_i64: FuncId,
    pub print_u64: FuncId,
    pub print_i128: FuncId,
    pub print_u128: FuncId,
    pub print_f32: FuncId,
    pub print_f64: FuncId,
    pub print_bool: FuncId,
    pub print_char: FuncId,
    pub print_unit: FuncId,
    pub int128_binop: FuncId,
    pub try_f64_to_int: FuncId,
    pub f64_to_int128: FuncId,
    pub int128_to_f64: FuncId,
    pub int128_to_f32: FuncId,
    pub try_int_to_int: FuncId,

    // Sprint 2 Perceus RC, stats, and generic TypeOps dispatch
    pub weak_new: FuncId,
    pub weak_dup: FuncId,
    pub weak_drop: FuncId,
    pub weak_upgrade: FuncId,
    pub weak_is_alive: FuncId,
    pub rawval_write_prepare: FuncId,
    pub mark_shared: FuncId,
    pub os_call: FuncId,
    pub args: FuncId,
    pub conc_spawn: FuncId,
    pub reply_new: FuncId,
    pub conc_call: FuncId,
    pub rc_dup: FuncId,
    pub rc_raw_snapshot: FuncId,
    pub rc_stats_diff: FuncId,
    pub ops_dup: FuncId,
    pub ops_drop: FuncId,
    pub ops_eq: FuncId,
    pub ops_hash: FuncId,
    pub ops_to_str: FuncId,

    // Str
    pub str_alloc: FuncId,
    pub str_drop: FuncId,
    pub str_len: FuncId,
    pub str_char_count: FuncId,
    pub str_is_char_boundary: FuncId,
    pub char_is_whitespace: FuncId,
    pub str_case: FuncId,
    pub str_get: FuncId,
    pub str_index: FuncId,
    pub str_decode: FuncId,
    pub char_utf8_len: FuncId,
    pub str_slice: FuncId,
    pub str_concat: FuncId,
    pub str_eq: FuncId,
    pub str_cmp: FuncId,
    pub str_hash: FuncId,
    pub str_from_utf8: FuncId,
    pub int_parse: FuncId,

    // Bytes
    pub bytes_new: FuncId,
    pub bytes_with_capacity: FuncId,
    pub bytes_from_buf_owned: FuncId,
    pub bytes_compact: FuncId,
    pub bytes_get: FuncId,
    pub bytes_index: FuncId,
    pub bytes_set: FuncId,
    pub bytes_push: FuncId,
    pub bytes_append: FuncId,
    pub bytes_clear: FuncId,
    pub bytes_truncate: FuncId,
    pub bytes_read_u16_be: FuncId,
    pub bytes_read_u16_le: FuncId,
    pub bytes_read_u32_be: FuncId,
    pub bytes_read_u32_le: FuncId,
    pub bytes_read_u64_be: FuncId,
    pub bytes_read_u64_le: FuncId,
    pub bytes_read_f32_be: FuncId,
    pub bytes_read_f32_le: FuncId,
    pub bytes_read_f64_be: FuncId,
    pub bytes_read_f64_le: FuncId,
    pub bytes_write_u16_be: FuncId,
    pub bytes_write_u16_le: FuncId,
    pub bytes_write_u32_be: FuncId,
    pub bytes_write_u32_le: FuncId,
    pub bytes_write_u64_be: FuncId,
    pub bytes_write_u64_le: FuncId,
    pub bytes_eq: FuncId,
    pub bytes_hash: FuncId,
    pub bytes_to_str: FuncId,

    // Vec
    pub vec_new: FuncId,
    pub vec_with_capacity: FuncId,
    pub vec_len: FuncId,
    pub vec_cap: FuncId,
    pub vec_drop: FuncId,
    pub vec_push: FuncId,
    pub vec_pop: FuncId,
    pub vec_swap_remove: FuncId,
    pub vec_clear: FuncId,
    pub vec_shrink_to_fit: FuncId,
    pub vec_get: FuncId,
    pub vec_index: FuncId,
    pub vec_set: FuncId,
    pub vec_take: FuncId,
    pub vec_restore: FuncId,
    pub vec_eq: FuncId,
    pub vec_hash: FuncId,
    pub vec_to_str: FuncId,

    // Map
    pub map_new: FuncId,
    pub map_len: FuncId,
    pub map_drop: FuncId,
    pub map_insert: FuncId,
    pub map_remove: FuncId,
    pub map_get: FuncId,
    pub map_get_bytes_word: FuncId,
    pub map_contains_key: FuncId,
    pub map_index: FuncId,
    pub map_clear: FuncId,
    pub map_eq: FuncId,
    pub map_hash: FuncId,
    pub map_to_str: FuncId,

    // RawVal & FBIP
    pub rawval_alloc: FuncId,
    pub rawval_alloc_reuse: FuncId,
    pub rawval_drop_reuse: FuncId,
    pub rawval_drop: FuncId,
    pub rawval_read: FuncId,
    pub rawval_into_inner: FuncId,
    pub rawval_clone: FuncId,
    pub rawval_eq: FuncId,
    pub rawval_hash: FuncId,
    pub rawval_to_str: FuncId,

    // std::testing
    pub testing_assert_eq_fail_msg: FuncId,
    pub testing_assert_ne_fail_msg: FuncId,
    pub testing_check_no_leaks: FuncId,
    pub testing_expect_exit: FuncId,

    // Sprint 3 Boxed Composite / Variant / Array Runtime Hooks (declared after user fns)
    pub c_field: FuncId,
    pub alloc_box: FuncId,
    pub box_alloc_reuse: FuncId,
    pub box_drop: FuncId,
    pub boxed_record_drop_reuse: FuncId,
    pub boxed_variant_drop_reuse: FuncId,
    pub array_oob_trap: FuncId,
    pub boxed_array_cow_write: FuncId,

    // Sprint 4 Arrays, Bytes.from([u8; N]) & Closures (declared after user fns)
    pub bytes_from_raw: FuncId,
    pub boxed_array_repeat: FuncId,
    pub boxed_array_slice: FuncId,
    pub closure_drop: FuncId,
    pub fn_to_str: FuncId,
    pub rt_init: FuncId,
}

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

// Keep symbol numbers and imports unchanged for programs without Float.parse.
pub(super) fn declare_float_parse(module: &mut impl Module) -> Result<FuncId, String> {
    let c_conv = module.isa().default_call_conv();
    let p = module.target_config().pointer_type();
    decl_ext(module, "bf_rt_float_parse", c_conv, &[p, p], &[types::I8])
}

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

/// Declares the 21 core Sprint 1 runtime symbols (`u0:0..u0:20`) first, then invokes
/// `declare_user_fns` (so user functions keep deterministic `FuncId`s starting at `u0:21`),
/// then declares the Sprint 2 Perceus RC / collection / testing runtime hooks.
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
