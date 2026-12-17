//! Compile-time constant dimension (`ConstDim`) algebra and checked `ConstExpr` evaluation
//! for Sprint 4 const generics (`[T; N]`, `[T; N + 1]`) and immortal `.rodata` `const` items
//! (`LANGUAGE.md §3.9, §9`).

use bf_hir::{HirConstVal, IntKind};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

/// Symbolic or concrete compile-time array length (`usize`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ConstDim {
    Concrete(usize),
    Var(u32),
    Add(Box<ConstDim>, Box<ConstDim>),
    Sub(Box<ConstDim>, Box<ConstDim>),
    Mul(Box<ConstDim>, Box<ConstDim>),
    Div(Box<ConstDim>, Box<ConstDim>),
    Mod(Box<ConstDim>, Box<ConstDim>),
}

impl ConstDim {
    /// Substitutes bound `ConstDim` variables from `bindings` and folds constant subexpressions
    /// using checked `usize` arithmetic (returning `Err` on overflow/underflow/div-by-zero).
    pub(crate) fn resolve_and_simplify(
        &self,
        bindings: &HashMap<u32, ConstDim>,
    ) -> Result<ConstDim, String> {
        self.resolve_inner(bindings, 0)
    }

    fn resolve_inner(
        &self,
        bindings: &HashMap<u32, ConstDim>,
        depth: usize,
    ) -> Result<ConstDim, String> {
        if depth > 64 {
            return Err("const expression evaluation depth exceeded".to_string());
        }
        match self {
            ConstDim::Concrete(n) => Ok(ConstDim::Concrete(*n)),
            ConstDim::Var(id) => {
                if let Some(bound) = bindings.get(id) {
                    bound.resolve_inner(bindings, depth + 1)
                } else {
                    Ok(ConstDim::Var(*id))
                }
            }
            ConstDim::Add(a, b) => {
                let la = a.resolve_inner(bindings, depth + 1)?;
                let rb = b.resolve_inner(bindings, depth + 1)?;
                Self::fold_add(la, rb)
            }
            ConstDim::Sub(a, b) => {
                let la = a.resolve_inner(bindings, depth + 1)?;
                let rb = b.resolve_inner(bindings, depth + 1)?;
                Self::fold_sub(la, rb)
            }
            ConstDim::Mul(a, b) => {
                let la = a.resolve_inner(bindings, depth + 1)?;
                let rb = b.resolve_inner(bindings, depth + 1)?;
                Self::fold_mul(la, rb)
            }
            ConstDim::Div(a, b) => {
                let la = a.resolve_inner(bindings, depth + 1)?;
                let rb = b.resolve_inner(bindings, depth + 1)?;
                Self::fold_div(la, rb)
            }
            ConstDim::Mod(a, b) => {
                let la = a.resolve_inner(bindings, depth + 1)?;
                let rb = b.resolve_inner(bindings, depth + 1)?;
                Self::fold_mod(la, rb)
            }
        }
    }

    fn fold_add(a: ConstDim, b: ConstDim) -> Result<ConstDim, String> {
        match (a, b) {
            (ConstDim::Concrete(x), ConstDim::Concrete(y)) => x
                .checked_add(y)
                .map(ConstDim::Concrete)
                .ok_or_else(|| format!("const expression overflow: `{x} + {y}` exceeds `usize`")),
            (ConstDim::Concrete(0), other) | (other, ConstDim::Concrete(0)) => Ok(other),
            // Normalize `k + X` -> `X + k` and `(X + k1) + k2` -> `X + (k1 + k2)`.
            (ConstDim::Concrete(k), other) => Self::fold_add(other, ConstDim::Concrete(k)),
            (ConstDim::Add(inner, k1), ConstDim::Concrete(k2))
                if matches!(*k1, ConstDim::Concrete(_)) =>
            {
                let ConstDim::Concrete(c1) = *k1 else {
                    unreachable!()
                };
                let sum = c1.checked_add(k2).ok_or_else(|| {
                    format!("const expression overflow: `{c1} + {k2}` exceeds `usize`")
                })?;
                Ok(ConstDim::Add(inner, Box::new(ConstDim::Concrete(sum))))
            }
            // `(X - k) + k` -> `X` (note: caller still validates underflow when concrete at Stage 3)
            (ConstDim::Var(x), ConstDim::Var(y)) if x > y => {
                Ok(ConstDim::Add(Box::new(ConstDim::Var(y)), Box::new(ConstDim::Var(x))))
            }
            (la, rb) => Ok(ConstDim::Add(Box::new(la), Box::new(rb))),
        }
    }

    fn fold_sub(a: ConstDim, b: ConstDim) -> Result<ConstDim, String> {
        match (a, b) {
            (ConstDim::Concrete(x), ConstDim::Concrete(y)) => x
                .checked_sub(y)
                .map(ConstDim::Concrete)
                .ok_or_else(|| format!("const expression underflow: `{x} - {y}` is negative for `usize`")),
            (other, ConstDim::Concrete(0)) => Ok(other),
            (ConstDim::Add(inner, k1), ConstDim::Concrete(k2))
                if matches!(*k1, ConstDim::Concrete(_)) =>
            {
                let ConstDim::Concrete(c1) = *k1 else {
                    unreachable!()
                };
                if c1 == k2 {
                    Ok(*inner)
                } else if c1 > k2 {
                    Ok(ConstDim::Add(inner, Box::new(ConstDim::Concrete(c1 - k2))))
                } else {
                    Ok(ConstDim::Sub(inner, Box::new(ConstDim::Concrete(k2 - c1))))
                }
            }
            (ConstDim::Sub(inner, k1), ConstDim::Concrete(k2))
                if matches!(*k1, ConstDim::Concrete(_)) =>
            {
                let ConstDim::Concrete(c1) = *k1 else {
                    unreachable!()
                };
                let sum = c1.checked_add(k2).ok_or_else(|| {
                    format!("const expression overflow: `{c1} + {k2}` exceeds `usize`")
                })?;
                Ok(ConstDim::Sub(inner, Box::new(ConstDim::Concrete(sum))))
            }
            (la, rb) => Ok(ConstDim::Sub(Box::new(la), Box::new(rb))),
        }
    }

    fn fold_mul(a: ConstDim, b: ConstDim) -> Result<ConstDim, String> {
        match (a, b) {
            (ConstDim::Concrete(x), ConstDim::Concrete(y)) => x
                .checked_mul(y)
                .map(ConstDim::Concrete)
                .ok_or_else(|| format!("const expression overflow: `{x} * {y}` exceeds `usize`")),
            (ConstDim::Concrete(0), _) | (_, ConstDim::Concrete(0)) => Ok(ConstDim::Concrete(0)),
            (ConstDim::Concrete(1), other) | (other, ConstDim::Concrete(1)) => Ok(other),
            (ConstDim::Concrete(k), other) => Ok(ConstDim::Mul(Box::new(other), Box::new(ConstDim::Concrete(k)))),
            (ConstDim::Var(x), ConstDim::Var(y)) if x > y => {
                Ok(ConstDim::Mul(Box::new(ConstDim::Var(y)), Box::new(ConstDim::Var(x))))
            }
            (la, rb) => Ok(ConstDim::Mul(Box::new(la), Box::new(rb))),
        }
    }

    fn fold_div(a: ConstDim, b: ConstDim) -> Result<ConstDim, String> {
        match (a, b) {
            (_, ConstDim::Concrete(0)) => {
                Err("const expression division by zero".to_string())
            }
            (ConstDim::Concrete(x), ConstDim::Concrete(y)) => x
                .checked_div(y)
                .map(ConstDim::Concrete)
                .ok_or_else(|| "const expression division by zero".to_string()),
            (other, ConstDim::Concrete(1)) => Ok(other),
            (la, rb) => Ok(ConstDim::Div(Box::new(la), Box::new(rb))),
        }
    }

    fn fold_mod(a: ConstDim, b: ConstDim) -> Result<ConstDim, String> {
        match (a, b) {
            (_, ConstDim::Concrete(0)) => {
                Err("const expression remainder by zero".to_string())
            }
            (ConstDim::Concrete(x), ConstDim::Concrete(y)) => x
                .checked_rem(y)
                .map(ConstDim::Concrete)
                .ok_or_else(|| "const expression remainder by zero".to_string()),
            (la, rb) => Ok(ConstDim::Mod(Box::new(la), Box::new(rb))),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn as_concrete(&self) -> Option<usize> {
        match self {
            ConstDim::Concrete(n) => Some(*n),
            _ => None,
        }
    }

    pub(crate) fn collect_vars(&self, out: &mut BTreeSet<u32>) {
        match self {
            ConstDim::Concrete(_) => {}
            ConstDim::Var(v) => {
                out.insert(*v);
            }
            ConstDim::Add(a, b)
            | ConstDim::Sub(a, b)
            | ConstDim::Mul(a, b)
            | ConstDim::Div(a, b)
            | ConstDim::Mod(a, b) => {
                a.collect_vars(out);
                b.collect_vars(out);
            }
        }
    }

    pub(crate) fn contains_var(&self, target: u32) -> bool {
        match self {
            ConstDim::Concrete(_) => false,
            ConstDim::Var(v) => *v == target,
            ConstDim::Add(a, b)
            | ConstDim::Sub(a, b)
            | ConstDim::Mul(a, b)
            | ConstDim::Div(a, b)
            | ConstDim::Mod(a, b) => a.contains_var(target) || b.contains_var(target),
        }
    }

    pub(crate) fn substitute_vars(&self, map: &HashMap<u32, ConstDim>) -> ConstDim {
        match self {
            ConstDim::Concrete(n) => ConstDim::Concrete(*n),
            ConstDim::Var(v) => map.get(v).cloned().unwrap_or(ConstDim::Var(*v)),
            ConstDim::Add(a, b) => ConstDim::Add(
                Box::new(a.substitute_vars(map)),
                Box::new(b.substitute_vars(map)),
            ),
            ConstDim::Sub(a, b) => ConstDim::Sub(
                Box::new(a.substitute_vars(map)),
                Box::new(b.substitute_vars(map)),
            ),
            ConstDim::Mul(a, b) => ConstDim::Mul(
                Box::new(a.substitute_vars(map)),
                Box::new(b.substitute_vars(map)),
            ),
            ConstDim::Div(a, b) => ConstDim::Div(
                Box::new(a.substitute_vars(map)),
                Box::new(b.substitute_vars(map)),
            ),
            ConstDim::Mod(a, b) => ConstDim::Mod(
                Box::new(a.substitute_vars(map)),
                Box::new(b.substitute_vars(map)),
            ),
        }
    }

    /// Evaluates a `ConstDim` to a concrete `usize` during Stage 3 monomorphization,
    /// using checked arithmetic and returning `Err` on underflow, overflow, div-by-zero, or unbound var.
    pub(crate) fn eval_concrete(
        &self,
        concrete_vars: &BTreeMap<u32, usize>,
    ) -> Result<usize, String> {
        match self {
            ConstDim::Concrete(n) => Ok(*n),
            ConstDim::Var(v) => concrete_vars
                .get(v)
                .copied()
                .ok_or_else(|| format!("unresolved const generic parameter `?c{v}`")),
            ConstDim::Add(a, b) => {
                let x = a.eval_concrete(concrete_vars)?;
                let y = b.eval_concrete(concrete_vars)?;
                x.checked_add(y)
                    .ok_or_else(|| format!("const expression overflow: `{x} + {y}` exceeds `usize`"))
            }
            ConstDim::Sub(a, b) => {
                let x = a.eval_concrete(concrete_vars)?;
                let y = b.eval_concrete(concrete_vars)?;
                x.checked_sub(y).ok_or_else(|| {
                    format!("const expression underflow: `{x} - {y}` is negative for `usize`")
                })
            }
            ConstDim::Mul(a, b) => {
                let x = a.eval_concrete(concrete_vars)?;
                let y = b.eval_concrete(concrete_vars)?;
                x.checked_mul(y)
                    .ok_or_else(|| format!("const expression overflow: `{x} * {y}` exceeds `usize`"))
            }
            ConstDim::Div(a, b) => {
                let x = a.eval_concrete(concrete_vars)?;
                let y = b.eval_concrete(concrete_vars)?;
                x.checked_div(y)
                    .ok_or_else(|| "const expression division by zero".to_string())
            }
            ConstDim::Mod(a, b) => {
                let x = a.eval_concrete(concrete_vars)?;
                let y = b.eval_concrete(concrete_vars)?;
                x.checked_rem(y)
                    .ok_or_else(|| "const expression remainder by zero".to_string())
            }
        }
    }
}

impl fmt::Display for ConstDim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConstDim::Concrete(n) => write!(f, "{n}"),
            ConstDim::Var(v) => write!(f, "?N{v}"),
            ConstDim::Add(a, b) => write!(f, "({a} + {b})"),
            ConstDim::Sub(a, b) => write!(f, "({a} - {b})"),
            ConstDim::Mul(a, b) => write!(f, "({a} * {b})"),
            ConstDim::Div(a, b) => write!(f, "({a} / {b})"),
            ConstDim::Mod(a, b) => write!(f, "({a} % {b})"),
        }
    }
}

/// Validates that a signed `i128` fits in `IntKind`.
pub(crate) fn check_signed_range(v: i128, k: IntKind) -> Result<i128, String> {
    let (min, max): (i128, i128) = match k {
        IntKind::I8 => (i8::MIN as i128, i8::MAX as i128),
        IntKind::I16 => (i16::MIN as i128, i16::MAX as i128),
        IntKind::I32 => (i32::MIN as i128, i32::MAX as i128),
        IntKind::I64 | IntKind::Isize => (i64::MIN as i128, i64::MAX as i128),
        IntKind::I128 => (i128::MIN, i128::MAX),
        _ => return Err(format!("expected signed integer kind, got `{k}`")),
    };
    if v < min || v > max {
        Err(format!("const integer `{v}` out of range for `{k}` ({min}..={max})"))
    } else {
        Ok(v)
    }
}

/// Validates that an unsigned `u128` fits in `IntKind`.
pub(crate) fn check_unsigned_range(v: u128, k: IntKind) -> Result<u128, String> {
    let max: u128 = match k {
        IntKind::U8 => u8::MAX as u128,
        IntKind::U16 => u16::MAX as u128,
        IntKind::U32 => u32::MAX as u128,
        IntKind::U64 | IntKind::Usize => u64::MAX as u128,
        IntKind::U128 => u128::MAX,
        _ => return Err(format!("expected unsigned integer kind, got `{k}`")),
    };
    if v > max {
        Err(format!("const integer `{v}` out of range for `{k}` (0..={max})"))
    } else {
        Ok(v)
    }
}

/// Evaluates checked binary arithmetic on two `HirConstVal` integers of the same `IntKind`.
pub(crate) fn eval_const_int_binop(
    op: bf_syntax::ast::BinaryOp,
    lhs: &HirConstVal,
    rhs: &HirConstVal,
    k: IntKind,
) -> Result<HirConstVal, String> {
    use bf_syntax::ast::BinaryOp::*;
    if k.is_signed() {
        let a = match lhs {
            HirConstVal::Int(v) => *v,
            _ => return Err("expected signed integer operand in const expression".to_string()),
        };
        let b = match rhs {
            HirConstVal::Int(v) => *v,
            _ => return Err("expected signed integer operand in const expression".to_string()),
        };
        let res = match op {
            Add => a.checked_add(b).ok_or("const integer addition overflow")?,
            Sub => a.checked_sub(b).ok_or("const integer subtraction overflow")?,
            Mul => a.checked_mul(b).ok_or("const integer multiplication overflow")?,
            Div => {
                if b == 0 {
                    return Err("const integer division by zero".to_string());
                }
                a.checked_div(b).ok_or("const integer division overflow")?
            }
            Rem => {
                if b == 0 {
                    return Err("const integer remainder by zero".to_string());
                }
                a.checked_rem(b).ok_or("const integer remainder overflow")?
            }
            Eq => return Ok(HirConstVal::Bool(a == b)),
            Ne => return Ok(HirConstVal::Bool(a != b)),
            Lt => return Ok(HirConstVal::Bool(a < b)),
            Le => return Ok(HirConstVal::Bool(a <= b)),
            Gt => return Ok(HirConstVal::Bool(a > b)),
            Ge => return Ok(HirConstVal::Bool(a >= b)),
            _ => return Err(format!("unsupported const integer operator `{op:?}`")),
        };
        check_signed_range(res, k).map(HirConstVal::Int)
    } else {
        let a = match lhs {
            HirConstVal::Uint(v) => *v,
            _ => return Err("expected unsigned integer operand in const expression".to_string()),
        };
        let b = match rhs {
            HirConstVal::Uint(v) => *v,
            _ => return Err("expected unsigned integer operand in const expression".to_string()),
        };
        let res = match op {
            Add => a.checked_add(b).ok_or("const unsigned addition overflow")?,
            Sub => a.checked_sub(b).ok_or("const unsigned subtraction underflow")?,
            Mul => a.checked_mul(b).ok_or("const unsigned multiplication overflow")?,
            Div => {
                if b == 0 {
                    return Err("const unsigned division by zero".to_string());
                }
                a / b
            }
            Rem => {
                if b == 0 {
                    return Err("const unsigned remainder by zero".to_string());
                }
                a % b
            }
            Eq => return Ok(HirConstVal::Bool(a == b)),
            Ne => return Ok(HirConstVal::Bool(a != b)),
            Lt => return Ok(HirConstVal::Bool(a < b)),
            Le => return Ok(HirConstVal::Bool(a <= b)),
            Gt => return Ok(HirConstVal::Bool(a > b)),
            Ge => return Ok(HirConstVal::Bool(a >= b)),
            _ => return Err(format!("unsupported const integer operator `{op:?}`")),
        };
        check_unsigned_range(res, k).map(HirConstVal::Uint)
    }
}
