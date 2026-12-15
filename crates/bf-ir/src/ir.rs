//! Stage 4 Custom Perceus SSA Block-Parameter IR data structures.
//!
//! Aligns 1:1 with LANGUAGE.md §8.3:
//! - SSA basic blocks with typed block parameters (zero PHI nodes).
//! - Explicit `owned`/`borrowed` parameter modes inferred by the Borrow Inference pass.
//! - Multi-value returns for in-out `mut` parameters (`Call` / `Return` `mut_outs`).
//! - First-class Perceus RC & FBIP instructions (`dup`, `drop`, `is_unique`, `drop_reuse`, `alloc_reuse`).

use bf_hir::{CtorOp, EffectSet, FloatKind, IntKind, Intrinsic, MutMethodOp, RangeKind, ReadMethodOp};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct ValueId(pub u32);

impl fmt::Display for ValueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%v{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct BlockId(pub u32);

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct StringId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct BytesId(pub u32);

/// Selected Stage 4 Perceus IR pass for `bf dump perceus --pass=...` (`RUNTIME.md §6.2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum PerceusPass {
    PreRc,
    PostBorrow,
    PostRc,
    PostFbip,
}

impl PerceusPass {
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "pre-rc" => Some(PerceusPass::PreRc),
            "post-borrow" => Some(PerceusPass::PostBorrow),
            "post-rc" => Some(PerceusPass::PostRc),
            "post-fbip" => Some(PerceusPass::PostFbip),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PerceusPass::PreRc => "pre-rc",
            PerceusPass::PostBorrow => "post-borrow",
            PerceusPass::PostRc => "post-rc",
            PerceusPass::PostFbip => "post-fbip",
        }
    }
}

/// Perceus parameter ownership mode (`LANGUAGE.md §8.3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum ParamMode {
    Owned,
    Borrowed,
}

impl fmt::Display for ParamMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParamMode::Owned => f.write_str("owned"),
            ParamMode::Borrowed => f.write_str("borrowed"),
        }
    }
}

/// Concrete SSA value types in Perceus IR.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum IrType {
    Int(IntKind),
    Float(FloatKind),
    Bool,
    Char,
    /// Perceus RC `Str` pointer (`[ header: i64 | cap | len | utf8... ]`).
    Str,
    /// 24-byte `Bytes` view `{ buf: ptr, offset: usize, len: usize }`.
    Bytes,
    /// Perceus RC `Vec[T]` pointer.
    Vec(Box<IrType>),
    /// Perceus RC `Map[K, V]` pointer.
    Map(Box<IrType>, Box<IrType>),
    /// Perceus RC `RawVal[T]` single-value heap box pointer.
    RawVal(Box<IrType>),
    /// Flat nullable `T?` (`0x0` niche for heap types, `{ tag: u8, val: T }` for scalars).
    Nullable(Box<IrType>),
    /// First-class range value (`Range[T]`, `RangeInclusive[T]`, `RangeFrom[T]`, `RangeTo[T]`, `RangeToInclusive[T]`, `RangeFull`).
    Range(RangeKind, Option<Box<IrType>>),
    /// `std::testing::rc_stats` 6-field `usize` struct.
    RcStats,
    /// Internal raw counter snapshot for `testing.rc_stats` / `assert_no_leaks`.
    RcRawSnapshot,
    Unit,
    Never,
    /// Multi-field checked downcast result `[#Ok(T) | #Overflow]` (preserved for Sprint 1 goldens).
    CheckedOverflow(Box<IrType>),
    /// General structural `#Tag` variant (`BTreeMap<tag_name, optional_payload_ty>`).
    Variant(BTreeMap<String, Option<IrType>>),
    /// Linear FBIP reuse token produced by `drop_reuse` and consumed by `alloc_reuse`.
    ReuseToken(Box<IrType>),
}

impl IrType {
    pub fn is_int(&self) -> bool {
        matches!(self, IrType::Int(_))
    }

    pub fn is_float(&self) -> bool {
        matches!(self, IrType::Float(_))
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, IrType::Int(_) | IrType::Float(_))
    }

    /// Returns `true` if this type owns or transitively contains a Perceus RC heap handle
    /// requiring `dup`/`drop` management.
    pub fn is_rc(&self) -> bool {
        match self {
            IrType::Str
            | IrType::Bytes
            | IrType::Vec(_)
            | IrType::Map(_, _)
            | IrType::RawVal(_) => true,
            IrType::Nullable(inner) => inner.is_rc(),
            IrType::Variant(arms) => arms
                .values()
                .any(|p| p.as_ref().is_some_and(|t| t.is_rc())),
            IrType::Int(_)
            | IrType::Float(_)
            | IrType::Bool
            | IrType::Char
            | IrType::Range(_, _)
            | IrType::RcStats
            | IrType::RcRawSnapshot
            | IrType::Unit
            | IrType::Never
            | IrType::CheckedOverflow(_)
            | IrType::ReuseToken(_) => false,
        }
    }

    /// Returns true if `T?` uses the zero-overhead `0x0` null-pointer niche (`LANGUAGE.md §8.2`).
    pub fn uses_null_niche(&self) -> bool {
        matches!(
            self,
            IrType::Str
                | IrType::Bytes
                | IrType::Vec(_)
                | IrType::Map(_, _)
                | IrType::RawVal(_)
        )
    }

    /// Returns true if this type carries a runtime value (as opposed to zero-sized `Unit`/`Never`/`RangeFull`).
    pub fn has_runtime_repr(&self) -> bool {
        !matches!(
            self,
            IrType::Unit | IrType::Never | IrType::Range(RangeKind::Full, _)
        )
    }

    /// Returns the sorted canonical index of a variant tag name.
    pub fn variant_tag_index(&self, tag: &str) -> Option<u8> {
        if let IrType::Variant(arms) = self {
            arms.keys().position(|k| k == tag).map(|i| i as u8)
        } else {
            None
        }
    }
}

impl fmt::Display for IrType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IrType::Int(k) => write!(f, "{k}"),
            IrType::Float(k) => write!(f, "{k}"),
            IrType::Bool => f.write_str("bool"),
            IrType::Char => f.write_str("char"),
            IrType::Str => f.write_str("str"),
            IrType::Bytes => f.write_str("bytes"),
            IrType::Vec(elem) => write!(f, "vec<{elem}>"),
            IrType::Map(k, v) => write!(f, "map<{k}, {v}>"),
            IrType::RawVal(elem) => write!(f, "rawval<{elem}>"),
            IrType::Nullable(inner) => write!(f, "{inner}?"),
            IrType::Range(kind, None) => write!(f, "{kind}"),
            IrType::Range(kind, Some(elem)) => write!(f, "{kind}<{elem}>"),
            IrType::RcStats => f.write_str("rc_stats"),
            IrType::RcRawSnapshot => f.write_str("rc_raw_snap"),
            IrType::Unit => f.write_str("unit"),
            IrType::Never => f.write_str("never"),
            IrType::CheckedOverflow(inner) => write!(f, "checked<{inner}>"),
            IrType::Variant(arms) => {
                f.write_str("[")?;
                for (i, (tag, p)) in arms.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "#{tag}")?;
                    if let Some(pt) = p {
                        write!(f, "({pt})")?;
                    }
                }
                f.write_str("]")
            }
            IrType::ReuseToken(inner) => write!(f, "reuse_tok<{inner}>"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrUnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrCmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrParam {
    pub value: ValueId,
    pub mode: ParamMode,
    pub is_mut: bool,
    pub ty: IrType,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrModule {
    pub functions: Vec<IrFunction>,
    pub main_fn: Option<usize>,
    /// Indices into `functions` for lifted `testing.expect_exit` thunks.
    pub expect_exit_thunks: Vec<usize>,
    pub string_table: Vec<String>,
    pub bytes_table: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrFunction {
    pub name: String,
    pub params: Vec<IrParam>,
    /// Indices into `params` for in-out `mut` parameters returned alongside `ret_ty`.
    pub mut_param_indices: Vec<usize>,
    pub ret_ty: IrType,
    pub is_effectful: bool,
    pub effects: EffectSet,
    pub blocks: Vec<IrBlock>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrBlock {
    pub id: BlockId,
    pub params: Vec<(ValueId, IrType)>,
    pub insts: Vec<IrInst>,
    pub terminator: IrTerminator,
}

#[derive(Debug, Clone, Serialize)]
pub enum IrInst {
    ConstInt {
        dst: ValueId,
        ty: IrType,
        val: i128,
    },
    ConstUint {
        dst: ValueId,
        ty: IrType,
        val: u128,
    },
    ConstFloat {
        dst: ValueId,
        ty: IrType,
        val: f64,
    },
    ConstBool {
        dst: ValueId,
        val: bool,
    },
    ConstChar {
        dst: ValueId,
        val: char,
    },
    ConstStr {
        dst: ValueId,
        str_id: StringId,
    },
    ConstBytes {
        dst: ValueId,
        bytes_id: BytesId,
    },
    ConstNull {
        dst: ValueId,
        inner_ty: IrType,
    },
    ConstUnit {
        dst: ValueId,
    },
    /// Perceus biased strong RC increment (`LANGUAGE.md §8.3`).
    Dup {
        val: ValueId,
        ty: IrType,
    },
    /// Perceus biased strong RC decrement / destructor (`LANGUAGE.md §8.3`).
    Drop {
        val: ValueId,
        ty: IrType,
    },
    /// Perceus uniqueness predicate (`val != null && val->header == 1`).
    IsUnique {
        dst: ValueId,
        val: ValueId,
        ty: IrType,
    },
    /// Perceus FBIP `drop_reuse`: drops children and returns reuse token if `header == 1`, else drops and returns null token.
    DropReuse {
        dst: ValueId,
        val: ValueId,
        ty: IrType,
    },
    /// Single-value `RawVal[T]` heap box allocation (eligible for FBIP pairing with `Drop` -> `AllocReuse`).
    AllocBox {
        dst: ValueId,
        elem_ty: IrType,
        val: ValueId,
    },
    /// Perceus FBIP `alloc_reuse`: reuses `%token` in-place when non-null (zero alloc), else `mi_malloc`.
    AllocReuse {
        dst: ValueId,
        token: ValueId,
        elem_ty: IrType,
        val: ValueId,
    },
    MakeSome {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    NullableIsSome {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    NullableUnwrap {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    MakeRange {
        dst: ValueId,
        kind: RangeKind,
        elem_ty: Option<IrType>,
        start: Option<ValueId>,
        end: Option<ValueId>,
    },
    RangeStart {
        dst: ValueId,
        kind: RangeKind,
        elem_ty: IrType,
        range: ValueId,
    },
    RangeEnd {
        dst: ValueId,
        kind: RangeKind,
        elem_ty: IrType,
        range: ValueId,
    },
    MakeVariant {
        dst: ValueId,
        ty: IrType,
        tag_idx: u8,
        payload: Option<(ValueId, IrType)>,
    },
    VariantTag {
        dst: ValueId,
        ty: IrType,
        val: ValueId,
    },
    VariantPayload {
        dst: ValueId,
        variant_ty: IrType,
        tag_idx: u8,
        payload_ty: IrType,
        val: ValueId,
    },
    StrConcat {
        dst: ValueId,
        lhs: ValueId,
        rhs: ValueId,
    },
    ToStr {
        dst: ValueId,
        val: ValueId,
        ty: IrType,
    },
    Hash {
        dst: ValueId,
        val: ValueId,
        ty: IrType,
    },
    StructField {
        dst: ValueId,
        val: ValueId,
        ty: IrType,
        field_idx: u8,
        field_ty: IrType,
    },
    CtorCall {
        dst: ValueId,
        op: CtorOp,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
    ReadMethod {
        dst: ValueId,
        op: ReadMethodOp,
        receiver: ValueId,
        recv_ty: IrType,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
    MutMethod {
        dst: ValueId,
        new_recv: ValueId,
        op: MutMethodOp,
        receiver: ValueId,
        recv_ty: IrType,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
    IndexRead {
        dst: ValueId,
        receiver: ValueId,
        recv_ty: IrType,
        index: ValueId,
        idx_ty: IrType,
        elem_ty: IrType,
    },
    IndexWrite {
        new_recv: ValueId,
        receiver: ValueId,
        recv_ty: IrType,
        index: ValueId,
        idx_ty: IrType,
        val: ValueId,
        val_ty: IrType,
    },
    TestingAssert {
        dst: ValueId,
        cond: ValueId,
        msg: Option<ValueId>,
    },
    TestingAssertEq {
        dst: ValueId,
        actual: ValueId,
        expected: ValueId,
        op_ty: IrType,
        negate: bool,
    },
    TestingFail {
        dst: ValueId,
        msg: ValueId,
    },
    TestingExpectExit {
        dst: ValueId,
        expected_code: ValueId,
        thunk_id: u32,
    },
    RcRawSnapshot {
        dst: ValueId,
    },
    RcStatsDiff {
        dst: ValueId,
        before: ValueId,
        after: ValueId,
    },
    TestingCheckNoLeaks {
        dst: ValueId,
        stats: ValueId,
    },
    Unary {
        dst: ValueId,
        op: IrUnaryOp,
        ty: IrType,
        operand: ValueId,
        checked: bool,
    },
    Binary {
        dst: ValueId,
        op: IrBinOp,
        ty: IrType,
        lhs: ValueId,
        rhs: ValueId,
        checked: bool,
    },
    Cmp {
        dst: ValueId,
        op: IrCmpOp,
        ty: IrType,
        lhs: ValueId,
        rhs: ValueId,
    },
    Widen {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    TruncCast {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    TryCast {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    CheckedIsOk {
        dst: ValueId,
        val: ValueId,
    },
    CheckedUnwrap {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    Call {
        dst: ValueId,
        /// Updated SSA values returned by Cranelift multi-value return for in-out `mut` params.
        mut_outs: Vec<(ValueId, IrType)>,
        callee_idx: usize,
        callee_name: String,
        args: Vec<ValueId>,
        ret_ty: IrType,
    },
    CallIntrinsic {
        dst: ValueId,
        intrinsic: Intrinsic,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
}

impl IrInst {
    /// All SSA values defined by this instruction along with their types.
    pub fn defs(&self) -> Vec<(ValueId, IrType)> {
        match self {
            IrInst::Dup { .. } | IrInst::Drop { .. } => Vec::new(),
            IrInst::MutMethod {
                dst,
                new_recv,
                recv_ty,
                ret_ty,
                ..
            } => vec![(*dst, ret_ty.clone()), (*new_recv, recv_ty.clone())],
            IrInst::IndexWrite {
                new_recv, recv_ty, ..
            } => vec![(*new_recv, recv_ty.clone())],
            IrInst::Call {
                dst,
                mut_outs,
                ret_ty,
                ..
            } => {
                let mut v = Vec::with_capacity(1 + mut_outs.len());
                v.push((*dst, ret_ty.clone()));
                v.extend(mut_outs.iter().cloned());
                v
            }
            _ => {
                if let Some((d, t)) = self.single_def() {
                    vec![(d, t)]
                } else {
                    Vec::new()
                }
            }
        }
    }

    pub fn single_def(&self) -> Option<(ValueId, IrType)> {
        let (dst, ty) = match self {
            IrInst::ConstInt { dst, ty, .. }
            | IrInst::ConstUint { dst, ty, .. }
            | IrInst::ConstFloat { dst, ty, .. }
            | IrInst::Unary { dst, ty, .. }
            | IrInst::Binary { dst, ty, .. } => (*dst, ty.clone()),
            IrInst::ConstBool { dst, .. }
            | IrInst::Cmp { dst, .. }
            | IrInst::CheckedIsOk { dst, .. }
            | IrInst::IsUnique { dst, .. }
            | IrInst::NullableIsSome { dst, .. } => (*dst, IrType::Bool),
            IrInst::ConstChar { dst, .. } => (*dst, IrType::Char),
            IrInst::ConstStr { dst, .. } | IrInst::StrConcat { dst, .. } | IrInst::ToStr { dst, .. } => {
                (*dst, IrType::Str)
            }
            IrInst::ConstBytes { dst, .. } => (*dst, IrType::Bytes),
            IrInst::ConstNull { dst, inner_ty } | IrInst::MakeSome { dst, inner_ty, .. } => {
                (*dst, IrType::Nullable(Box::new(inner_ty.clone())))
            }
            IrInst::NullableUnwrap { dst, inner_ty, .. } => (*dst, inner_ty.clone()),
            IrInst::ConstUnit { dst } => (*dst, IrType::Unit),
            IrInst::DropReuse { dst, ty, .. } => (*dst, IrType::ReuseToken(Box::new(ty.clone()))),
            IrInst::AllocBox { dst, elem_ty, .. } | IrInst::AllocReuse { dst, elem_ty, .. } => {
                (*dst, IrType::RawVal(Box::new(elem_ty.clone())))
            }
            IrInst::MakeRange {
                dst,
                kind,
                elem_ty,
                ..
            } => (*dst, IrType::Range(*kind, elem_ty.clone().map(Box::new))),
            IrInst::RangeStart { dst, elem_ty, .. } | IrInst::RangeEnd { dst, elem_ty, .. } => {
                (*dst, elem_ty.clone())
            }
            IrInst::MakeVariant { dst, ty, .. } => (*dst, ty.clone()),
            IrInst::VariantTag { dst, .. } => (*dst, IrType::Int(IntKind::U8)),
            IrInst::VariantPayload {
                dst, payload_ty, ..
            } => (*dst, payload_ty.clone()),
            IrInst::Hash { dst, .. } => (*dst, IrType::Int(IntKind::U64)),
            IrInst::StructField { dst, field_ty, .. } => (*dst, field_ty.clone()),
            IrInst::CtorCall { dst, ret_ty, .. }
            | IrInst::ReadMethod { dst, ret_ty, .. }
            | IrInst::CallIntrinsic { dst, ret_ty, .. } => (*dst, ret_ty.clone()),
            IrInst::IndexRead { dst, elem_ty, .. } => (*dst, elem_ty.clone()),
            IrInst::TestingAssert { dst, .. }
            | IrInst::TestingAssertEq { dst, .. }
            | IrInst::TestingFail { dst, .. }
            | IrInst::TestingExpectExit { dst, .. }
            | IrInst::TestingCheckNoLeaks { dst, .. } => {
                let mut arms = BTreeMap::new();
                arms.insert("Fail".to_string(), Some(IrType::Str));
                arms.insert("Ok".to_string(), Some(IrType::Unit));
                (*dst, IrType::Variant(arms))
            }
            IrInst::RcRawSnapshot { dst } => (*dst, IrType::RcRawSnapshot),
            IrInst::RcStatsDiff { dst, .. } => (*dst, IrType::RcStats),
            IrInst::Widen { dst, to_ty, .. } | IrInst::TruncCast { dst, to_ty, .. } => {
                (*dst, to_ty.clone())
            }
            IrInst::TryCast { dst, to_ty, .. } => {
                (*dst, IrType::CheckedOverflow(Box::new(to_ty.clone())))
            }
            IrInst::CheckedUnwrap { dst, inner_ty, .. } => (*dst, inner_ty.clone()),
            IrInst::Dup { .. }
            | IrInst::Drop { .. }
            | IrInst::MutMethod { .. }
            | IrInst::IndexWrite { .. }
            | IrInst::Call { .. } => return None,
        };
        Some((dst, ty))
    }

    /// Single source of truth for operand ownership requirements across borrow inference,
    /// Perceus RC insertion, and the Perceus IR Verifier.
    pub fn operand_uses(&self, module: &IrModule) -> Vec<(ValueId, ParamMode)> {
        use ParamMode::{Borrowed, Owned};
        match self {
            IrInst::ConstInt { .. }
            | IrInst::ConstUint { .. }
            | IrInst::ConstFloat { .. }
            | IrInst::ConstBool { .. }
            | IrInst::ConstChar { .. }
            | IrInst::ConstStr { .. }
            | IrInst::ConstBytes { .. }
            | IrInst::ConstNull { .. }
            | IrInst::ConstUnit { .. }
            | IrInst::RcRawSnapshot { .. } => Vec::new(),

            IrInst::Dup { val, .. } => vec![(*val, Borrowed)],
            IrInst::Drop { val, .. } | IrInst::DropReuse { val, .. } => vec![(*val, Owned)],
            IrInst::IsUnique { val, .. } => vec![(*val, Borrowed)],
            IrInst::AllocBox { val, .. } => vec![(*val, Owned)],
            IrInst::AllocReuse { token, val, .. } => vec![(*token, Owned), (*val, Owned)],

            IrInst::MakeSome { val, .. } => vec![(*val, Owned)],
            IrInst::NullableIsSome { val, .. } | IrInst::NullableUnwrap { val, .. } => {
                vec![(*val, Borrowed)]
            }
            IrInst::MakeRange { start, end, .. } => {
                let mut v = Vec::new();
                if let Some(s) = start {
                    v.push((*s, Borrowed));
                }
                if let Some(e) = end {
                    v.push((*e, Borrowed));
                }
                v
            }
            IrInst::RangeStart { range, .. } | IrInst::RangeEnd { range, .. } => {
                vec![(*range, Borrowed)]
            }
            IrInst::MakeVariant { payload, .. } => match payload {
                Some((p, _)) => vec![(*p, Owned)],
                None => Vec::new(),
            },
            IrInst::VariantTag { val, .. } | IrInst::VariantPayload { val, .. } => {
                vec![(*val, Borrowed)]
            }
            IrInst::StrConcat { lhs, rhs, .. } => vec![(*lhs, Borrowed), (*rhs, Borrowed)],
            IrInst::ToStr { val, .. }
            | IrInst::Hash { val, .. }
            | IrInst::StructField { val, .. } => vec![(*val, Borrowed)],

            IrInst::CtorCall { op, args, .. } => {
                let mode = match op {
                    CtorOp::BytesFromStr | CtorOp::BytesFromVecU8 | CtorOp::RawValAlloc => Owned,
                    _ => Borrowed,
                };
                args.iter().map(|&a| (a, mode)).collect()
            }
            IrInst::ReadMethod {
                op,
                receiver,
                args,
                ..
            } => {
                let recv_mode = if *op == ReadMethodOp::RawValIntoInner {
                    Owned
                } else {
                    Borrowed
                };
                let mut v = Vec::with_capacity(1 + args.len());
                v.push((*receiver, recv_mode));
                for &a in args {
                    v.push((a, Borrowed));
                }
                v
            }
            IrInst::MutMethod {
                op,
                receiver,
                args,
                ..
            } => {
                let mut v = Vec::with_capacity(1 + args.len());
                v.push((*receiver, Owned));
                for &a in args {
                    let arg_mode = match op {
                        MutMethodOp::VecPush | MutMethodOp::MapInsert | MutMethodOp::RawValWrite => {
                            Owned
                        }
                        _ => Borrowed,
                    };
                    v.push((a, arg_mode));
                }
                v
            }
            IrInst::IndexRead {
                receiver, index, ..
            } => vec![(*receiver, Borrowed), (*index, Borrowed)],
            IrInst::IndexWrite {
                receiver,
                recv_ty,
                index,
                val,
                ..
            } => {
                let idx_mode = if matches!(recv_ty, IrType::Map(_, _)) {
                    Owned
                } else {
                    Borrowed
                };
                vec![(*receiver, Owned), (*index, idx_mode), (*val, Owned)]
            }
            IrInst::TestingAssert { cond, msg, .. } => {
                let mut v = vec![(*cond, Borrowed)];
                if let Some(m) = msg {
                    v.push((*m, Borrowed));
                }
                v
            }
            IrInst::TestingAssertEq {
                actual, expected, ..
            } => vec![(*actual, Borrowed), (*expected, Borrowed)],
            IrInst::TestingFail { msg, .. } => vec![(*msg, Owned)],
            IrInst::TestingExpectExit { expected_code, .. } => vec![(*expected_code, Borrowed)],
            IrInst::RcStatsDiff { before, after, .. } => vec![(*before, Borrowed), (*after, Borrowed)],
            IrInst::TestingCheckNoLeaks { stats, .. } => vec![(*stats, Borrowed)],

            IrInst::Unary { operand, .. } => vec![(*operand, Borrowed)],
            IrInst::Binary { lhs, rhs, .. } | IrInst::Cmp { lhs, rhs, .. } => {
                vec![(*lhs, Borrowed), (*rhs, Borrowed)]
            }
            IrInst::Widen { val, .. }
            | IrInst::TruncCast { val, .. }
            | IrInst::TryCast { val, .. }
            | IrInst::CheckedIsOk { val, .. }
            | IrInst::CheckedUnwrap { val, .. } => vec![(*val, Borrowed)],

            IrInst::Call {
                callee_idx, args, ..
            } => {
                let callee = module.functions.get(*callee_idx);
                args.iter()
                    .enumerate()
                    .map(|(i, &a)| {
                        let mode = callee
                            .and_then(|c| c.params.get(i))
                            .map(|p| p.mode)
                            .unwrap_or(Owned);
                        (a, mode)
                    })
                    .collect()
            }
            IrInst::CallIntrinsic { args, .. } => args.iter().map(|&a| (a, Borrowed)).collect(),
        }
    }

    pub fn used_values(&self) -> Vec<ValueId> {
        match self {
            IrInst::ConstInt { .. }
            | IrInst::ConstUint { .. }
            | IrInst::ConstFloat { .. }
            | IrInst::ConstBool { .. }
            | IrInst::ConstChar { .. }
            | IrInst::ConstStr { .. }
            | IrInst::ConstBytes { .. }
            | IrInst::ConstNull { .. }
            | IrInst::ConstUnit { .. }
            | IrInst::RcRawSnapshot { .. } => Vec::new(),

            IrInst::Dup { val, .. }
            | IrInst::Drop { val, .. }
            | IrInst::IsUnique { val, .. }
            | IrInst::DropReuse { val, .. }
            | IrInst::AllocBox { val, .. }
            | IrInst::MakeSome { val, .. }
            | IrInst::NullableIsSome { val, .. }
            | IrInst::NullableUnwrap { val, .. }
            | IrInst::VariantTag { val, .. }
            | IrInst::VariantPayload { val, .. }
            | IrInst::ToStr { val, .. }
            | IrInst::Hash { val, .. }
            | IrInst::StructField { val, .. }
            | IrInst::Widen { val, .. }
            | IrInst::TruncCast { val, .. }
            | IrInst::TryCast { val, .. }
            | IrInst::CheckedIsOk { val, .. }
            | IrInst::CheckedUnwrap { val, .. } => vec![*val],

            IrInst::AllocReuse { token, val, .. } => vec![*token, *val],
            IrInst::RangeStart { range, .. } | IrInst::RangeEnd { range, .. } => vec![*range],
            IrInst::MakeRange { start, end, .. } => {
                let mut v = Vec::new();
                if let Some(s) = start {
                    v.push(*s);
                }
                if let Some(e) = end {
                    v.push(*e);
                }
                v
            }
            IrInst::MakeVariant { payload, .. } => payload.as_ref().map(|(p, _)| vec![*p]).unwrap_or_default(),
            IrInst::StrConcat { lhs, rhs, .. }
            | IrInst::Binary { lhs, rhs, .. }
            | IrInst::Cmp { lhs, rhs, .. } => vec![*lhs, *rhs],
            IrInst::Unary { operand, .. } => vec![*operand],
            IrInst::CtorCall { args, .. }
            | IrInst::Call { args, .. }
            | IrInst::CallIntrinsic { args, .. } => args.clone(),
            IrInst::ReadMethod { receiver, args, .. }
            | IrInst::MutMethod { receiver, args, .. } => {
                let mut v = Vec::with_capacity(1 + args.len());
                v.push(*receiver);
                v.extend_from_slice(args);
                v
            }
            IrInst::IndexRead {
                receiver, index, ..
            } => vec![*receiver, *index],
            IrInst::IndexWrite {
                receiver,
                index,
                val,
                ..
            } => vec![*receiver, *index, *val],
            IrInst::TestingAssert { cond, msg, .. } => {
                let mut v = vec![*cond];
                if let Some(m) = msg {
                    v.push(*m);
                }
                v
            }
            IrInst::TestingAssertEq {
                actual, expected, ..
            } => vec![*actual, *expected],
            IrInst::TestingFail { msg, .. } => vec![*msg],
            IrInst::TestingExpectExit { expected_code, .. } => vec![*expected_code],
            IrInst::RcStatsDiff { before, after, .. } => vec![*before, *after],
            IrInst::TestingCheckNoLeaks { stats, .. } => vec![*stats],
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub enum IrTerminator {
    Jump {
        target: BlockId,
        args: Vec<ValueId>,
    },
    BrIf {
        cond: ValueId,
        then_bb: BlockId,
        then_args: Vec<ValueId>,
        else_bb: BlockId,
        else_args: Vec<ValueId>,
    },
    Return {
        val: Option<ValueId>,
        /// Updated values of in-out `mut` parameters returned via Cranelift multi-value return.
        mut_outs: Vec<ValueId>,
    },
    Unreachable,
}

impl IrTerminator {
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            IrTerminator::Jump { target, .. } => vec![*target],
            IrTerminator::BrIf {
                then_bb, else_bb, ..
            } => vec![*then_bb, *else_bb],
            IrTerminator::Return { .. } | IrTerminator::Unreachable => Vec::new(),
        }
    }

    pub fn used_values(&self) -> Vec<ValueId> {
        match self {
            IrTerminator::Jump { args, .. } => args.clone(),
            IrTerminator::BrIf {
                cond,
                then_args,
                else_args,
                ..
            } => {
                let mut v = Vec::with_capacity(1 + then_args.len() + else_args.len());
                v.push(*cond);
                v.extend_from_slice(then_args);
                v.extend_from_slice(else_args);
                v
            }
            IrTerminator::Return { val, mut_outs } => {
                let mut v = Vec::new();
                if let Some(r) = val {
                    v.push(*r);
                }
                v.extend_from_slice(mut_outs);
                v
            }
            IrTerminator::Unreachable => Vec::new(),
        }
    }
}

/// Per-function IR & Perceus RC telemetry emitted by `bf dump perceus --json` (`RUNTIME.md §6.2`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct PerceusFnStats {
    pub block_count: usize,
    pub inst_count: usize,
    pub dup_count: usize,
    pub drop_count: usize,
    pub fbip_reuse_count: usize,
    pub weak_op_count: usize,
    pub mark_shared_count: usize,
}

impl IrFunction {
    pub fn stats(&self) -> PerceusFnStats {
        let mut stats = PerceusFnStats {
            block_count: self.blocks.len(),
            ..Default::default()
        };
        for bb in &self.blocks {
            stats.inst_count += bb.insts.len();
            for inst in &bb.insts {
                match inst {
                    IrInst::Dup { .. } => stats.dup_count += 1,
                    IrInst::Drop { .. } => stats.drop_count += 1,
                    IrInst::AllocReuse { .. } => stats.fbip_reuse_count += 1,
                    _ => {}
                }
            }
        }
        stats
    }

    /// Returns the next unused `ValueId` in this function.
    pub fn next_value_id(&self) -> u32 {
        let mut max_id = 0u32;
        for bb in &self.blocks {
            for &(v, _) in &bb.params {
                max_id = max_id.max(v.0 + 1);
            }
            for inst in &bb.insts {
                for (v, _) in inst.defs() {
                    max_id = max_id.max(v.0 + 1);
                }
            }
        }
        max_id
    }
}
