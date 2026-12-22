//! Site-local lossless numeric widening and integer-first deterministic join rules
//! per `LANGUAGE.md` §3.1.
//!
//! # Role in `bf-types`
//!
//! Blowfish forbids silent lossy numeric conversions and records every accepted widening
//! explicitly in Stage 3 Typed HIR rather than leaving implicit coercions to code generation.
//! This module defines the single source of truth for both relations:
//!
//! - [`can_widen`] answers directed coercion queries during constant evaluation, assignment/return
//!   coercion (`TypeChecker::coerce_or_error`), HIR node insertion (`TypeChecker::wrap_widen`,
//!   which wraps coercions in `HirExprKind::Widen`), and call-site overload matching
//!   (`overload::match_ty`).
//! - [`numeric_join`] computes the deterministic least upper bound of two numeric types in
//!   `TypeChecker::join_types` (e.g. binary operators and branch merges), emitting
//!   `E_NO_LOSSLESS_JOIN` when no exact common type exists.
//!
//! # Design Principles
//!
//! - **Lossless only**: Every edge preserves all values of the source type without truncation,
//!   sign reinterpretation, or IEEE-754 rounding.
//! - **Integer-first joining**: Mixed integer operands always join to the smallest integer type
//!   holding both rather than jumping to a float.
//! - **No double-promotion on int/float mismatch**: Combining an integer with a float succeeds only
//!   when the integer directly widens into *that* float type (`i32 + f32` is rejected rather than
//!   silently promoting both operands to `f64`).

use bf_hir::{FloatKind, HirType, IntKind};

/// Returns `true` if `from` losslessly widens to `to` under `LANGUAGE.md` §3.1.
///
/// Widening is a reflexive partial order over numeric types (and trivially reflexive on any pair
/// of equal [`HirType`] values so callers can invoke it without a prior equality check):
///
/// - **Signed chain**: `i8 -> i16 -> i32 -> i64 -> i128`, plus `i8 | i16 | i32 -> isize`.
/// - **Unsigned chain**: `u8 -> u16 -> u32 -> u64 -> u128`, plus `u8 | u16 | u32 -> usize`.
/// - **Unsigned to strictly wider signed**: `u8 -> i16..i128`, `u16 -> i32..i128`,
///   `u32 -> i64..i128`, `u64 -> i128`.
/// - **Float chain**: `f32 -> f64`.
/// - **Exact integer to float**: `i8 | u8 | i16 | u16 -> f32 | f64` and `i32 | u32 -> f64`
///   (matching IEEE-754 significand precision: 24 bits for `f32`, 53 bits for `f64`).
///
/// # Platform-Width Asymmetry
///
/// 8-, 16-, and 32-bit fixed-width integers widen into the same-signedness platform-width integer
/// (`isize` / `usize`), which is lossless on both 32-bit and 64-bit targets. However, `isize` and
/// `usize` never widen *to* any fixed-width integer or float, and unsigned types never widen to
/// `isize` (nor signed types to `usize`), preventing target-dependent loss of precision.
///
/// # Arguments
///
/// * `from` - Source type of the expression or constant being coerced.
/// * `to` - Target type required by the surrounding context or overload parameter.
///
/// # Returns
///
/// `true` if `from == to` or a lossless numeric widening edge exists from `from` to `to`;
/// `false` for narrowing conversions, sign flips, rounding integer-to-float conversions,
/// `i32`/`u32 -> f32`, `i64`/`u64`/`i128`/`u128 -> f32 | f64`, `u128 <-> i128`, and distinct
/// non-numeric types.
pub fn can_widen(from: &HirType, to: &HirType) -> bool {
    // Reflexive short-circuit so callers can treat equality as a zero-cost widening.
    if from == to {
        return true;
    }
    use FloatKind::*;
    use IntKind::*;
    match (from, to) {
        // Signed widening chain (including lossless 8/16/32-bit -> isize on 32/64-bit targets).
        // `i64` is excluded from `isize` to remain valid on 32-bit targets.
        (HirType::Int(I8), HirType::Int(I16 | I32 | I64 | I128 | Isize)) => true,
        (HirType::Int(I16), HirType::Int(I32 | I64 | I128 | Isize)) => true,
        (HirType::Int(I32), HirType::Int(I64 | I128 | Isize)) => true,
        (HirType::Int(I64), HirType::Int(I128)) => true,

        // Unsigned widening chain (including lossless 8/16/32-bit -> usize on 32/64-bit targets).
        (HirType::Int(U8), HirType::Int(U16 | U32 | U64 | U128 | Usize)) => true,
        (HirType::Int(U16), HirType::Int(U32 | U64 | U128 | Usize)) => true,
        (HirType::Int(U32), HirType::Int(U64 | U128 | Usize)) => true,
        (HirType::Int(U64), HirType::Int(U128)) => true,

        // Unsigned -> strictly wider signed. The destination needs at least one extra bit above
        // the source width to hold the sign bit alongside the full unsigned range.
        (HirType::Int(U8), HirType::Int(I16 | I32 | I64 | I128)) => true,
        (HirType::Int(U16), HirType::Int(I32 | I64 | I128)) => true,
        (HirType::Int(U32), HirType::Int(I64 | I128)) => true,
        (HirType::Int(U64), HirType::Int(I128)) => true,

        // Float widening
        (HirType::Float(F32), HirType::Float(F64)) => true,

        // Exact integer-to-float widening based on IEEE-754 significand width:
        // f32 holds 24-bit integers exactly (covers 8/16-bit signed and unsigned);
        // f64 holds 53-bit integers exactly (covers up to 32-bit signed and unsigned).
        (HirType::Int(I8 | U8 | I16 | U16), HirType::Float(F32 | F64)) => true,
        (HirType::Int(I32 | U32), HirType::Float(F64)) => true,

        _ => false,
    }
}

/// Computes the deterministic least upper bound of two numeric types per `LANGUAGE.md` §3.1.
///
/// The join checks direct widening first (`a == b`, `a -> b`, `b -> a`), and otherwise searches
/// fixed-width integer candidates in ascending bit-width order with integer widening strictly
/// prioritized over integer-to-float widening:
///
/// - `numeric_join(u16, i16) == Some(i32)`
/// - `numeric_join(u32, i32) == Some(i64)`
/// - `numeric_join(u64, i64) == Some(i128)`
/// - `numeric_join(i16, f32) == Some(f32)` (via direct `can_widen`)
///
/// Note that because [`can_widen`] is reflexive, passing two *equal* non-numeric types also
/// returns `Some(b.clone())`; callers in `bf-types` guard on [`HirType::is_numeric`] before
/// consulting this function.
///
/// # Arguments
///
/// * `a` - First operand type.
/// * `b` - Second operand type.
///
/// # Returns
///
/// `Some(joined)` with the unique smallest lossless common type, or `None` if no lossless join
/// exists (for example `i32` + `f32`, `i64` + `f64`, `u128` + `i128`, or incompatible pairs
/// involving `isize`/`usize`).
pub fn numeric_join(a: &HirType, b: &HirType) -> Option<HirType> {
    if a == b && a.is_numeric() {
        return Some(a.clone());
    }
    if can_widen(a, b) {
        return Some(b.clone());
    }
    if can_widen(b, a) {
        return Some(a.clone());
    }

    // Integer-to-integer join: smallest integer type that losslessly holds both operands.
    // Mixing an integer with a float only succeeds when the integer directly widens to that
    // float (handled by `can_widen` above), so `i32` + `f32` does NOT silently promote to `f64`
    // (LANGUAGE.md §3.1).
    if a.is_int() && b.is_int() {
        // Ordered strictly by ascending bit width, skipping 8-bit types because any distinct pair
        // requires at least 16 bits. `isize`/`usize` are intentionally omitted so joining
        // fixed-width types never produces a platform-dependent result. Signed precedes unsigned
        // at each width because mixed-sign joins can only fit in a signed destination.
        const INT_CANDIDATES: &[HirType] = &[
            HirType::Int(IntKind::I16),
            HirType::Int(IntKind::U16),
            HirType::Int(IntKind::I32),
            HirType::Int(IntKind::U32),
            HirType::Int(IntKind::I64),
            HirType::Int(IntKind::U64),
            HirType::Int(IntKind::I128),
            HirType::Int(IntKind::U128),
        ];
        for cand in INT_CANDIDATES {
            if can_widen(a, cand) && can_widen(b, cand) {
                return Some(cand.clone());
            }
        }
    }

    None
}
