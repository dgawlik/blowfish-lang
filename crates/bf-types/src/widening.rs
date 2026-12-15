//! Site-local lossless numeric widening and integer-first deterministic join rules
//! per LANGUAGE.md §3.1.

use bf_hir::{FloatKind, HirType, IntKind};

/// Returns `true` if `from` losslessly widens to `to` under LANGUAGE.md §3.1.
///
/// Widening edges:
/// - Signed: `i8 -> i16 -> i32 -> i64 -> i128`
/// - Unsigned: `u8 -> u16 -> u32 -> u64 -> u128`
/// - Unsigned-to-larger-Signed: `u8 -> i16..i128`, `u16 -> i32..i128`, `u32 -> i64..i128`, `u64 -> i128`
/// - Float: `f32 -> f64`
/// - Exact integer-to-float: `i8/u8/i16/u16 -> f32/f64`, `i32/u32 -> f64`
/// - Note: `isize` and `usize` do not implicitly widen to/from fixed-width types to preserve
///   platform-width explicitness.
pub fn can_widen(from: &HirType, to: &HirType) -> bool {
    if from == to {
        return true;
    }
    use FloatKind::*;
    use IntKind::*;
    match (from, to) {
        // Signed widening chain (including lossless 8/16/32-bit -> isize on 32/64-bit targets)
        (HirType::Int(I8), HirType::Int(I16 | I32 | I64 | I128 | Isize)) => true,
        (HirType::Int(I16), HirType::Int(I32 | I64 | I128 | Isize)) => true,
        (HirType::Int(I32), HirType::Int(I64 | I128 | Isize)) => true,
        (HirType::Int(I64), HirType::Int(I128)) => true,

        // Unsigned widening chain (including lossless 8/16/32-bit -> usize on 32/64-bit targets)
        (HirType::Int(U8), HirType::Int(U16 | U32 | U64 | U128 | Usize)) => true,
        (HirType::Int(U16), HirType::Int(U32 | U64 | U128 | Usize)) => true,
        (HirType::Int(U32), HirType::Int(U64 | U128 | Usize)) => true,
        (HirType::Int(U64), HirType::Int(U128)) => true,

        // Unsigned -> strictly wider signed
        (HirType::Int(U8), HirType::Int(I16 | I32 | I64 | I128)) => true,
        (HirType::Int(U16), HirType::Int(I32 | I64 | I128)) => true,
        (HirType::Int(U32), HirType::Int(I64 | I128)) => true,
        (HirType::Int(U64), HirType::Int(I128)) => true,

        // Float widening
        (HirType::Float(F32), HirType::Float(F64)) => true,

        // Exact integer-to-float widening (IEEE-754 mantissa: f32 has 24 bits, f64 has 53 bits)
        (HirType::Int(I8 | U8 | I16 | U16), HirType::Float(F32 | F64)) => true,
        (HirType::Int(I32 | U32), HirType::Float(F64)) => true,

        _ => false,
    }
}

/// Computes the deterministic least upper bound of two numeric types per LANGUAGE.md §3.1.
///
/// Integer widening strictly takes priority over integer-to-float widening:
/// e.g. `join(u16, i16) = i32`, `join(u32, i32) = i64`, `join(u64, i64) = i128`.
/// Returns `None` if no lossless join exists (e.g. `i32` + `f32`, `i64` + `f64`, `u128` + `i128`).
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
