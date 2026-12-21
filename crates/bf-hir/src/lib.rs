//! Stage 3 Typed HIR: concrete monomorphized types, nominal layout definitions,
//! inferred effect sets, explicit widening/downcast operations, resolved local variable IDs,
//! and deterministic pretty-printing (`bf dump hir`).

pub mod layout;

use bf_diagnostics::Span;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::{self, Write as _};

/// Concrete signed/unsigned integer primitive kinds matching Rust 1:1.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub enum IntKind {
    I8,
    I16,
    I32,
    I64,
    I128,
    Isize,
    U8,
    U16,
    U32,
    U64,
    U128,
    Usize,
}

impl IntKind {
    pub fn is_signed(self) -> bool {
        matches!(
            self,
            IntKind::I8
                | IntKind::I16
                | IntKind::I32
                | IntKind::I64
                | IntKind::I128
                | IntKind::Isize
        )
    }

    /// Bit width on the 64-bit target architecture.
    pub fn bit_width(self) -> u32 {
        match self {
            IntKind::I8 | IntKind::U8 => 8,
            IntKind::I16 | IntKind::U16 => 16,
            IntKind::I32 | IntKind::U32 => 32,
            IntKind::I64 | IntKind::U64 | IntKind::Isize | IntKind::Usize => 64,
            IntKind::I128 | IntKind::U128 => 128,
        }
    }

    /// Inclusive `(min, max)` representable bounds as `(i128, u128)` for literal & cast checks.
    pub fn min_signed(self) -> i128 {
        match self {
            IntKind::I8 => i8::MIN as i128,
            IntKind::I16 => i16::MIN as i128,
            IntKind::I32 => i32::MIN as i128,
            IntKind::I64 | IntKind::Isize => i64::MIN as i128,
            IntKind::I128 => i128::MIN,
            IntKind::U8
            | IntKind::U16
            | IntKind::U32
            | IntKind::U64
            | IntKind::U128
            | IntKind::Usize => 0,
        }
    }

    pub fn max_unsigned(self) -> u128 {
        match self {
            IntKind::I8 => i8::MAX as u128,
            IntKind::I16 => i16::MAX as u128,
            IntKind::I32 => i32::MAX as u128,
            IntKind::I64 | IntKind::Isize => i64::MAX as u128,
            IntKind::I128 => i128::MAX as u128,
            IntKind::U8 => u8::MAX as u128,
            IntKind::U16 => u16::MAX as u128,
            IntKind::U32 => u32::MAX as u128,
            IntKind::U64 | IntKind::Usize => u64::MAX as u128,
            IntKind::U128 => u128::MAX,
        }
    }
}

impl fmt::Display for IntKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            IntKind::I8 => "i8",
            IntKind::I16 => "i16",
            IntKind::I32 => "i32",
            IntKind::I64 => "i64",
            IntKind::I128 => "i128",
            IntKind::Isize => "isize",
            IntKind::U8 => "u8",
            IntKind::U16 => "u16",
            IntKind::U32 => "u32",
            IntKind::U64 => "u64",
            IntKind::U128 => "u128",
            IntKind::Usize => "usize",
        };
        f.write_str(s)
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub enum FloatKind {
    F32,
    F64,
}

impl fmt::Display for FloatKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FloatKind::F32 => f.write_str("f32"),
            FloatKind::F64 => f.write_str("f64"),
        }
    }
}

/// First-class range kinds (`LANGUAGE.md §3.1`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub enum RangeKind {
    HalfOpen,    // a..b
    Inclusive,   // a..=b
    From,        // a..
    To,          // ..b
    ToInclusive, // ..=b
    Full,        // ..
}

impl fmt::Display for RangeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RangeKind::HalfOpen => f.write_str("Range"),
            RangeKind::Inclusive => f.write_str("RangeInclusive"),
            RangeKind::From => f.write_str("RangeFrom"),
            RangeKind::To => f.write_str("RangeTo"),
            RangeKind::ToInclusive => f.write_str("RangeToInclusive"),
            RangeKind::Full => f.write_str("RangeFull"),
        }
    }
}

/// Identifier for a concrete monomorphized nominal type definition in `HirProgram.type_defs`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub struct HirNominalId(pub u32);

/// Self-contained handle to a concrete nominal type carrying precomputed layout flags.
/// Carrying these flags inline lets `mem_layout`, `uses_null_niche`, `is_boxed`, and `has_rc`
/// execute in O(1) without recursing into `HirProgram.type_defs` (safe on recursive types).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub struct HirNominalRef {
    pub id: HirNominalId,
    pub size: u32,
    pub align: u32,
    pub is_boxed: bool,
    pub has_rc: bool,
    pub uses_null_niche: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HirRecordField {
    pub name: String,
    pub ty: HirType,
    pub offset: u32,
}

#[derive(Debug, Clone, Serialize)]
pub enum HirTypeDefKind {
    /// Nominal record (`type User = { name: Str, score: Int }`).
    Record { fields: Vec<HirRecordField> },
    /// Nominal ADT (`type Shape = [#Circle(Float) | #Rect(Float, Float)]`).
    Adt { arms: BTreeMap<String, Vec<HirType>> },
    /// Nominal newtype (`type UserId = u64`).
    Newtype { inner: HirType },
}

#[derive(Debug, Clone, Serialize)]
pub struct HirTypeDef {
    pub repr_c: bool,
    pub id: HirNominalId,
    pub module: String,
    pub name: String,
    pub is_opaque: bool,
    pub is_recursive: bool,
    pub is_boxed: bool,
    pub has_rc: bool,
    pub uses_null_niche: bool,
    pub size: u32,
    pub align: u32,
    pub alloc_size: u32,
    pub payload_offset: u32,
    pub kind: HirTypeDefKind,
}

impl HirTypeDef {
    pub fn as_ref(&self) -> HirNominalRef {
        HirNominalRef {
            id: self.id,
            size: self.size,
            align: self.align,
            is_boxed: self.is_boxed,
            has_rc: self.has_rc,
            uses_null_niche: self.uses_null_niche,
        }
    }
}

/// Concrete resolved Blowfish types supported in Stage 3 HIR.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum HirType {
    RawPtr(String),
    Dyn(String),
    Int(IntKind),
    Float(FloatKind),
    Bool,
    Char,
    Str,
    Bytes,
    Vec(Box<HirType>),
    Map(Box<HirType>, Box<HirType>),
    Weak(Box<HirType>),
    Handle(HandleKind, Box<HirType>, Box<HirType>),
    RawVal(Box<HirType>),
    Nullable(Box<HirType>),
    Range(RangeKind, Option<Box<HirType>>),
    RcStats,
    Unit,
    Never,
    /// `[#Ok(T) | #Overflow]` checked-downcast result variant (preserved for Sprint 1 goldens).
    CheckedOverflow(Box<HirType>),
    /// General structural `#Tag` variant (`BTreeMap<tag_name, payload_types>`).
    Variant(BTreeMap<String, Vec<HirType>>),
    /// Structural anonymous record (`BTreeMap<field_name, field_ty>`).
    Record(BTreeMap<String, HirType>),
    /// Positional product tuple `(A, B, ...)`.
    Tuple(Vec<HirType>),
    /// Fixed-size array `[T; N]`.
    Array(Box<HirType>, usize),
    /// Concrete monomorphized nominal `type` or `opaque type`.
    Nominal(HirNominalRef),
    /// First-class function / closure value (`{ fn_ptr, env_ptr }`, `fn_ptr == 0` null niche).
    Fn {
        params: Vec<HirType>,
        ret: Box<HirType>,
    },
}

impl HirType {
    pub fn is_numeric(&self) -> bool {
        matches!(self, HirType::Int(_) | HirType::Float(_))
    }

    pub fn is_int(&self) -> bool {
        matches!(self, HirType::Int(_))
    }

    pub fn is_float(&self) -> bool {
        matches!(self, HirType::Float(_))
    }

    /// Idempotent flat nullable constructor (`T?? == T?`, `LANGUAGE.md §3.2`).
    pub fn nullable(inner: HirType) -> HirType {
        match inner {
            HirType::Nullable(_) => inner,
            other => HirType::Nullable(Box::new(other)),
        }
    }

    /// Returns true if `T?` uses the zero-overhead `0x0` null-pointer niche (`LANGUAGE.md §8.2`).
    pub fn uses_null_niche(&self) -> bool {
        match self {
            HirType::RawPtr(_) => true,
            HirType::Str
            | HirType::Bytes
            | HirType::Vec(_)
            | HirType::Map(_, _)
            | HirType::Handle(..)
            | HirType::Weak(_)
            | HirType::RawVal(_)
            | HirType::Dyn(_)
            | HirType::Fn { .. } => true,
            HirType::Nominal(n) => n.uses_null_niche,
            HirType::Record(_)
            | HirType::Tuple(_)
            | HirType::Array(_, _)
            | HirType::Variant(_) => layout::is_boxed_type(self),
            _ => false,
        }
    }

    /// Helper to build a 2-arm `[#Ok(ok_ty) | #ErrTag]` or `[#Ok(ok_ty) | #ErrTag(err_ty)]` variant.
    pub fn ok_err_variant(ok_ty: HirType, err_tag: &str, err_ty: Option<HirType>) -> HirType {
        let mut arms = BTreeMap::new();
        arms.insert("Ok".to_string(), vec![ok_ty]);
        arms.insert(err_tag.to_string(), err_ty.into_iter().collect());
        HirType::Variant(arms)
    }

    /// Standard `std::testing` result type `[#Ok(()) | #Fail(Str)]`.
    pub fn testing_result() -> HirType {
        HirType::ok_err_variant(HirType::Unit, "Fail", Some(HirType::Str))
    }
}

impl fmt::Display for HirType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HirType::Int(k) => write!(f, "{k}"),
            HirType::Float(k) => write!(f, "{k}"),
            HirType::Bool => f.write_str("Bool"),
            HirType::RawPtr(name) => write!(f, "RawPtr[{name}]"),
            HirType::Char => f.write_str("Char"),
            HirType::Str => f.write_str("Str"),
            HirType::Bytes => f.write_str("Bytes"),
            HirType::Vec(elem) => write!(f, "Vec[{elem}]"),
            HirType::Map(k, v) => write!(f, "Map[{k}, {v}]"),
            HirType::Handle(HandleKind::Thread, msg, ret) => write!(f, "Thread[{msg}, {ret}]"),
            HirType::Handle(kind, ..) if kind.is_exclusive() => write!(f, "{kind:?}"),
            HirType::Handle(kind, msg, _) => write!(f, "{kind:?}[{msg}]"),
            HirType::Weak(elem) => write!(f, "Weak[{elem}]"),
            HirType::RawVal(elem) => write!(f, "RawVal[{elem}]"),
            HirType::Nullable(inner) => write!(f, "{inner}?"),
            HirType::Range(kind, None) => write!(f, "{kind}"),
            HirType::Range(kind, Some(elem)) => write!(f, "{kind}[{elem}]"),
            HirType::RcStats => f.write_str("RcStats"),
            HirType::Unit => f.write_str("Unit"),
            HirType::Never => f.write_str("Never"),
            HirType::CheckedOverflow(inner) => write!(f, "[#Ok({inner}) | #Overflow]"),
            HirType::Variant(arms) => {
                f.write_str("[")?;
                for (i, (tag, payloads)) in arms.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "#{tag}")?;
                    if !payloads.is_empty() {
                        f.write_str("(")?;
                        for (j, p) in payloads.iter().enumerate() {
                            if j > 0 {
                                f.write_str(", ")?;
                            }
                            write!(f, "{p}")?;
                        }
                        f.write_str(")")?;
                    }
                }
                f.write_str("]")
            }
            HirType::Record(fields) => {
                f.write_str("{ ")?;
                for (i, (name, ty)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{name}: {ty}")?;
                }
                f.write_str(" }")
            }
            HirType::Tuple(elems) => {
                f.write_str("(")?;
                for (i, e) in elems.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{e}")?;
                }
                if elems.len() == 1 {
                    f.write_str(",")?;
                }
                f.write_str(")")
            }
            HirType::Array(elem, len) => write!(f, "[{elem}; {len}]"),
            HirType::Nominal(n) => write!(f, "Nominal#{}", n.id.0),
            HirType::Dyn(name) => write!(f, "dyn {name}"),
            HirType::Fn { params, ret } => {
                f.write_str("fn(")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{p}")?;
                }
                write!(f, ") -> {ret}")
            }
        }
    }
}

/// Built-in Blowfish effect tags per LANGUAGE.md §5.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub enum EffectTag {
    Io,
    Fs,
    Net,
    Proc,
    Time,
    Rand,
    Conc,
    Ffi,
}

impl EffectTag {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "io" => Some(EffectTag::Io),
            "fs" => Some(EffectTag::Fs),
            "net" => Some(EffectTag::Net),
            "proc" => Some(EffectTag::Proc),
            "time" => Some(EffectTag::Time),
            "rand" => Some(EffectTag::Rand),
            "conc" => Some(EffectTag::Conc),
            "ffi" => Some(EffectTag::Ffi),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EffectTag::Io => "io",
            EffectTag::Fs => "fs",
            EffectTag::Net => "net",
            EffectTag::Proc => "proc",
            EffectTag::Time => "time",
            EffectTag::Rand => "rand",
            EffectTag::Conc => "conc",
            EffectTag::Ffi => "ffi",
        }
    }
}

impl fmt::Display for EffectTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub type EffectSet = BTreeSet<EffectTag>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct FnId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct LocalId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Intrinsic {
    IoPrintln,
    IoEprintln,
    IoExit,
    Panic,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    Shl,
    Shr,
}

impl fmt::Display for Intrinsic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Intrinsic::IoPrintln => "io.println",
            Intrinsic::IoEprintln => "io.eprintln",
            Intrinsic::IoExit => "io.exit",
            Intrinsic::Panic => "panic",
            Intrinsic::BitAnd => "bit_and",
            Intrinsic::BitOr => "bit_or",
            Intrinsic::BitXor => "bit_xor",
            Intrinsic::BitNot => "bit_not",
            Intrinsic::Shl => "shl",
            Intrinsic::Shr => "shr",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum HirUnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum HirBinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

/// Compile-time evaluated constant value stored in immortal `.rodata` (`header == 0`).
#[derive(Debug, Clone, Serialize)]
pub struct HirConstEntry {
    pub name: String,
    pub ty: HirType,
    pub val: HirConstVal,
}

#[derive(Debug, Clone, Serialize)]
pub enum HirConstVal {
    Int(i128),
    Uint(u128),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(String),
    Bytes(Vec<u8>),
    Null,
    Unit,
    Some(Box<HirConstVal>),
    Array(Vec<HirConstVal>),
    ArrayRepeat {
        elem: Box<HirConstVal>,
        count: usize,
    },
    Tuple(Vec<HirConstVal>),
    Record(Vec<(String, HirConstVal)>),
    Variant {
        tag: String,
        payloads: Vec<HirConstVal>,
    },
    WrapNominal(Box<HirConstVal>),
}

#[derive(Debug, Clone, Serialize)]
pub struct HirProgram {
    pub type_defs: Vec<HirTypeDef>,
    /// Immortal `.rodata` constants (`header == 0`, zero runtime heap allocation).
    pub rodata_consts: Vec<HirConstEntry>,
    pub functions: Vec<HirFunction>,
    pub main_fn: Option<FnId>,
    /// Isolated thunks lifted from `testing.expect_exit(code, effect fn() { ... })`.
    pub expect_exit_thunks: Vec<HirFunction>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HirParam {
    pub id: LocalId,
    pub name: String,
    pub is_mut: bool,
    pub ty: HirType,
}

#[derive(Debug, Clone, Serialize)]
pub struct ForeignSig {
    pub symbol: String,
    pub export: bool,
    /// None selects C. Rust imports name their crate or the local bridge.
    pub source: Option<String>,
    pub refs: Vec<usize>,
}
#[derive(Debug, Clone, Serialize)]
pub struct HirFunction {
    pub foreign: Option<ForeignSig>,
    pub id: FnId,
    pub module: String,
    pub name: String,
    /// Human-readable source name (used by `to_str` for `<fn name>` vs `<closure>`).
    pub display_name: String,
    pub is_pub: bool,
    /// True only for root-module `test_*()` functions eligible for `bf test`.
    pub is_test: bool,
    /// True for lifted closure bodies and fn-value adapter thunks (pinned indirect-call ABI).
    pub is_closure: bool,
    /// Ordered types of captured values in the closure environment box (empty for captureless/normal fns).
    pub capture_tys: Vec<HirType>,
    pub is_effectful: bool,
    pub effects: EffectSet,
    pub params: Vec<HirParam>,
    pub ret_ty: HirType,
    pub body: HirBlock,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub struct HirBlock {
    pub stmts: Vec<HirStmt>,
    pub tail: Option<Box<HirExpr>>,
    pub ty: HirType,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub enum HirFieldStep {
    Field {
        name: String,
        index: usize,
        container_ty: HirType,
        field_ty: HirType,
    },
    TupleIndex {
        index: usize,
        container_ty: HirType,
        elem_ty: HirType,
    },
    Index {
        index: Box<HirExpr>,
        container_ty: HirType,
        elem_ty: HirType,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct HirPattern {
    pub kind: HirPatternKind,
    pub ty: HirType,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub enum HirPatternKind {
    Wildcard,
    Binding {
        id: LocalId,
        name: String,
        is_mut: bool,
        /// When set, narrows a variant scrutinee to the remaining unmatched variant type.
        narrow_to: Option<HirType>,
    },
    IntLit(i128),
    UintLit(u128),
    FloatLit(f64),
    BoolLit(bool),
    CharLit(char),
    StrLit(String),
    NullLit,
    UnitLit,
    /// Matches a non-null `T?` and matches inner pattern against unwrapped `T`.
    Some(Box<HirPattern>),
    /// Matches a `#Tag(p1, p2, ...)` arm of a structural `Variant` or `CheckedOverflow`.
    Tag {
        tag: String,
        args: Vec<HirPattern>,
    },
    /// Unwraps a nominal newtype or nominal ADT and matches inner pattern.
    NominalWrap(Box<HirPattern>),
    /// Matches fields of a record/nominal record by `(optional_field_index, field_name, pattern)`.
    /// `None` index indicates an omitted optional field in a monomorphized record (matches `null`).
    Record {
        fields: Vec<(Option<usize>, String, HirPattern)>,
    },
    /// Matches elements of a tuple.
    Tuple(Vec<HirPattern>),
    /// Matches elements of a fixed-size array `[p0, p1, ..rest]`.
    Array {
        elems: Vec<HirPattern>,
        rest: Option<(LocalId, String, HirType)>,
    },
    /// Or-pattern `p1 | p2 | ...` (all alternatives bind the same `LocalId`s).
    Or(Vec<HirPattern>),
}

#[derive(Debug, Clone, Serialize)]
pub struct HirMatchArm {
    pub pattern: HirPattern,
    pub guard: Option<HirExpr>,
    pub body: HirExpr,
}

#[derive(Debug, Clone, Serialize)]
pub enum HirStmt {
    Let {
        id: LocalId,
        name: String,
        is_mut: bool,
        ty: HirType,
        value: HirExpr,
        span: Span,
    },
    /// Irrefutable destructuring `let pat = value` (`let (mut a, b) = pair`, `let { host } = cfg`).
    LetPat {
        pattern: HirPattern,
        value: HirExpr,
        span: Span,
    },
    Assign {
        id: LocalId,
        name: String,
        value: HirExpr,
        span: Span,
    },
    /// Field / tuple-index CoW mutation (`r.f = val`, `a.b.c = val`, `t.0 = val`).
    FieldAssign {
        target_id: LocalId,
        target_name: String,
        target_ty: HirType,
        path: Vec<HirFieldStep>,
        value: HirExpr,
        span: Span,
    },
    /// Indexed CoW mutation (`v[idx] = val`, `b[idx] = byte`, `m[key] = val`).
    IndexAssign {
        target_id: LocalId,
        target_name: String,
        target_ty: HirType,
        index: HirExpr,
        value: HirExpr,
        span: Span,
    },
    While {
        cond: HirExpr,
        body: HirBlock,
        span: Span,
    },
    WhileLet {
        pattern: HirPattern,
        scrutinee: HirExpr,
        body: HirBlock,
        span: Span,
    },
    /// Zero-overhead counter loop over an integer range (`a..b` or `a..=b`).
    ForRange {
        var_id: LocalId,
        var_name: String,
        var_ty: HirType,
        start: HirExpr,
        end: HirExpr,
        inclusive: bool,
        body: HirBlock,
        span: Span,
    },
    /// CoW snapshot iteration over `Vec[T]` or `Bytes` (`LANGUAGE.md §3.1`).
    ForCollection {
        var_id: LocalId,
        var_name: String,
        var_ty: HirType,
        iter: HirExpr,
        body: HirBlock,
        span: Span,
    },
    Expr(HirExpr),
}

/// Argument to a user function call; records `mut_local` for in-out `mut` write-back.
#[derive(Debug, Clone, Serialize)]
pub struct HirCallArg {
    pub expr: HirExpr,
    pub mut_local: Option<LocalId>,
}

/// Built-in associated constructors (`Vec.new`, `Bytes.from`, `Str.from_utf8`, etc.).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub enum HandleKind {
    File,
    TcpStream,
    TcpListener,
    UdpSocket,
    ChildProcess,
    Thread,
    Inbox,
    Reply,
}

impl HandleKind {
    pub fn is_exclusive(self) -> bool {
        matches!(
            self,
            Self::File | Self::TcpStream | Self::TcpListener | Self::UdpSocket | Self::ChildProcess
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ConcOp {
    Spawn { mailbox: bool, fallible: bool },
    Send,
    TrySend,
    Ask,
    AskTimeout,
    Close,
    Join,
    TryJoin,
    Recv,
    TryRecv,
    RecvTimeout,
    Reply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[repr(u64)]
pub enum OsOp {
    Env,
    ReadLine,
    Print,
    Eprint,
    ReadText,
    WriteText,
    AppendText,
    ReadBytes,
    WriteBytes,
    Create,
    Open,
    Delete,
    Rename,
    List,
    Mkdir,
    Stat,
    Exists,
    Dns,
    Connect,
    Bind,
    UdpBind,
    Accept,
    LocalAddr,
    SendTo,
    RecvFrom,
    Read,
    Write,
    Timeout,
    Close,
    Spawn,
    Wait,
    Kill,
    Now,
    Monotonic,
    Sleep,
    Random,
    Fill,
    TlsConnect,
    TlsAccept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum CtorOp {
    Os(OsOp),
    Concurrent(ConcOp),
    BytesNew,
    BytesWithCapacity,
    BytesFromStr,
    BytesFromVecU8,
    BytesFromArrayU8,
    StrFromUtf8,
    IntParse,
    FloatParse,
    VecNew,
    VecWithCapacity,
    MapNew,
    WeakNew,
    RawValAlloc,
}

/// Read-only or consuming methods on Sprint 2 built-in types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ReadMethodOp {
    StrLen,
    StrByteLen,
    StrIsCharBoundary,
    StrLowercase,
    StrUppercase,
    CharIsWhitespace,
    StrIndex,
    StrGet,
    StrSlice,
    // Internal iterator operations use a byte cursor, never a scalar index.
    StrDecode,
    CharUtf8Len,
    StrIsEmpty,
    BytesLen,
    BytesIsEmpty,
    BytesGet,
    BytesSlice,
    BytesCompact,
    BytesTryToArray,
    BytesReadU16Be,
    BytesReadU16Le,
    BytesReadU32Be,
    BytesReadU32Le,
    BytesReadU64Be,
    BytesReadU64Le,
    BytesReadF32Be,
    BytesReadF32Le,
    BytesReadF64Be,
    BytesReadF64Le,
    VecLen,
    VecCap,
    VecIsEmpty,
    VecGet,
    VecTryGet,
    MapLen,
    MapIsEmpty,
    MapContainsKey,
    MapGet,
    MapTryGet,
    WeakUpgrade,
    WeakIsAlive,
    RawValRead,
    RawValIntoInner,
    RawValClone,
    ArrayIsEmpty,
    ArrayGet,
    ArrayTryGet,
}

/// In-out `mut self` methods on Sprint 2 built-in types (`Bytes`, `Vec`, `Map`, `RawVal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MutMethodOp {
    /// Internal paired moves. No user expression executes with an open slot.
    VecTake,
    VecRestore,
    BytesPush,
    BytesAppend,
    BytesClear,
    BytesTruncate,
    BytesWriteU16Be,
    BytesWriteU16Le,
    BytesWriteU32Be,
    BytesWriteU32Le,
    BytesWriteU64Be,
    BytesWriteU64Le,
    VecPush,
    VecPop,
    VecSwapRemove,
    VecClear,
    VecShrinkToFit,
    MapInsert,
    MapRemove,
    MapClear,
    RawValWrite,
}

#[derive(Debug, Clone, Serialize)]
pub struct HirVariantArm {
    pub tag: String,
    pub binding: Option<(LocalId, String, HirType)>,
    pub body: HirExpr,
}

#[derive(Debug, Clone, Serialize)]
pub struct HirExpr {
    pub kind: HirExprKind,
    pub ty: HirType,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize)]
pub enum HirExprKind {
    IntLit(i128),
    UintLit(u128),
    FloatLit(f64),
    BoolLit(bool),
    CharLit(char),
    StrLit(String),
    BytesLit(Vec<u8>),
    NullLit,
    UnitLit,
    Local(LocalId, String),
    /// Wraps a non-null `T` value into `T?`.
    MakeSome(Box<HirExpr>),
    /// Flow-sensitive smart-cast unwrap of a proven non-null `T?` into `T`.
    UnwrapNullable(Box<HirExpr>),
    /// Short-circuiting optional chaining (`x?.field`, `x?.method(args)`, `x?.0`).
    /// Evaluates `scrutinee` once; if `null`, skips `some_expr` and yields `null`;
    /// otherwise binds the unwrapped value to `binding` and evaluates `some_expr` (flattened to `T?`).
    OptChain {
        scrutinee: Box<HirExpr>,
        binding: (LocalId, String, HirType),
        some_expr: Box<HirExpr>,
    },
    /// Null-coalescing `a ?? b`.
    Coalesce {
        lhs: Box<HirExpr>,
        rhs: Box<HirExpr>,
    },
    /// First-class range value (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`).
    MakeRange {
        kind: RangeKind,
        start: Option<Box<HirExpr>>,
        end: Option<Box<HirExpr>>,
    },
    /// Variant tag constructor (`#Ok(v)`, `#Empty`, `#Rect(w, h)`, etc.).
    MakeVariant {
        tag: String,
        payloads: Vec<HirExpr>,
    },
    /// Converts a narrower variant (or `CheckedOverflow`) into a wider variant supertype.
    WidenVariant {
        expr: Box<HirExpr>,
    },
    /// Constructs a structural or nominal record with fields in canonical layout order.
    MakeRecord {
        fields: Vec<(String, HirExpr)>,
    },
    /// Functional record update (`Name { ..old, f: v }` or `{ ..old, f: v }`).
    /// Kept explicit so Stage 4 orders field reads and `Drop(base)` right before `AllocBoxedRecord` for FBIP.
    RecordUpdate {
        base: Box<HirExpr>,
        updates: Vec<(usize, String, HirExpr)>,
    },
    /// Positional tuple literal `(a, b, ...)`.
    MakeTuple(Vec<HirExpr>),
    /// Tuple element projection `t.0`.
    TupleIndex {
        receiver: Box<HirExpr>,
        index: usize,
    },
    /// Fixed-size array literal `[a, b, c]`.
    MakeArray(Vec<HirExpr>),
    /// Fixed-size array repeat literal `[val; N]` (evaluates `elem` once).
    MakeArrayRepeat {
        elem: Box<HirExpr>,
        count: usize,
    },
    /// Reference to an immortal `.rodata` `const` entry (`header == 0`).
    ConstRef(usize),
    /// Constructs a closure value `{ fn_ptr, env_ptr }` capturing values by immutable CoW snapshot.
    MakeClosure {
        /// Object environments use the same capture ABI. The table contains
        /// a static metadata constant followed by method adapter IDs.
        vtable: Option<(usize, Vec<FnId>)>,
        fn_id: FnId,
        captures: Vec<HirExpr>,
    },
    /// First-class named function value `{ adapter_fn_ptr, rodata_name_meta_ptr }`.
    FnValue {
        fn_id: FnId,
        display_name: String,
    },
    /// Loads captured value at `index` from the current closure's environment pointer.
    LoadCapture {
        index: usize,
    },
    /// Indirect call through a first-class function / closure value.
    CallIndirect {
        mut_local: Option<LocalId>,
        /// None for a closure, zero for metadata, one-based method slot otherwise.
        slot: Option<usize>,
        callee: Box<HirExpr>,
        args: Vec<HirExpr>,
    },
    /// Higher-order `.map(f)` on `[T; N]`, `Vec[T]`, `Bytes`, or bounded `Range[T]`.
    CollectionMap {
        receiver: Box<HirExpr>,
        func: Box<HirExpr>,
    },
    /// Higher-order `.filter(f)` on `[T; N]`, `Vec[T]`, `Bytes`, or bounded `Range[T]` -> `Vec[T]`.
    CollectionFilter {
        receiver: Box<HirExpr>,
        func: Box<HirExpr>,
    },
    /// Higher-order `.fold(init, f)` on `[T; N]`, `Vec[T]`, `Bytes`, or bounded `Range[T]` -> `Acc`.
    CollectionFold {
        receiver: Box<HirExpr>,
        init: Box<HirExpr>,
        func: Box<HirExpr>,
    },
    /// Wraps an inner value into a nominal newtype or nominal ADT (`UserId(42)`, `Shape(#Circle(3.0))`).
    WrapNominal(Box<HirExpr>),
    /// Unwraps a nominal newtype or nominal ADT into its underlying representation (`.inner()`).
    UnwrapNominal(Box<HirExpr>),
    /// String concatenation (`a + b` or interpolation chunk).
    StrConcat {
        lhs: Box<HirExpr>,
        rhs: Box<HirExpr>,
    },
    /// Built-in universal `to_str(x)` / `x.to_str()`.
    ToStr(Box<HirExpr>),
    /// Built-in structural `hash(x)` / `x.hash()`.
    Hash(Box<HirExpr>),
    /// Indexing read (`v[i]`, `b[i]`, `m[k]`).
    Index {
        receiver: Box<HirExpr>,
        index: Box<HirExpr>,
    },
    /// Struct/record field access (e.g. `RcStats.allocs`, `cfg.host`, `u.name`).
    /// `field_index` is the concrete layout slot index (for records/nominals) or `0` for `RcStats`.
    FieldAccess {
        receiver: Box<HirExpr>,
        field: String,
        field_index: usize,
    },
    /// Postfix `?` operator on `[#Ok(T) | ..r]`.
    Try {
        scrutinee: Box<HirExpr>,
        ok_ty: HirType,
        target_ret_ty: HirType,
    },
    CtorCall {
        op: CtorOp,
        args: Vec<HirExpr>,
    },
    MethodCall {
        receiver: Box<HirExpr>,
        op: ReadMethodOp,
        args: Vec<HirExpr>,
    },
    MutMethodCall {
        place: Option<Box<HirExpr>>,
        target_id: LocalId,
        target_name: String,
        target_ty: HirType,
        op: MutMethodOp,
        args: Vec<HirExpr>,
    },
    TestingAssert {
        cond: Box<HirExpr>,
        msg: Option<Box<HirExpr>>,
    },
    TestingAssertEq {
        actual: Box<HirExpr>,
        expected: Box<HirExpr>,
        negate: bool,
    },
    TestingFail {
        msg: Box<HirExpr>,
    },
    TestingRcStats {
        body: HirBlock,
    },
    TestingAssertNoLeaks {
        body: HirBlock,
    },
    TestingExpectExit {
        expected_code: Box<HirExpr>,
        thunk_id: u32,
    },
    Unary {
        op: HirUnaryOp,
        expr: Box<HirExpr>,
    },
    Binary {
        op: HirBinaryOp,
        lhs: Box<HirExpr>,
        rhs: Box<HirExpr>,
    },
    /// Lossless numeric widening inserted explicitly by Stage 2 (`LANGUAGE.md §3.1`).
    Widen {
        from: HirType,
        to: HirType,
        expr: Box<HirExpr>,
    },
    /// Explicit truncating/wrapping downcast (`trunc_to_*`).
    TruncCast {
        from: HirType,
        to: HirType,
        expr: Box<HirExpr>,
    },
    /// Explicit checked downcast (`try_to_*` -> `[#Ok(T) | #Overflow]`).
    TryCast {
        from: HirType,
        to: HirType,
        expr: Box<HirExpr>,
    },
    Call {
        callee: FnId,
        callee_name: String,
        args: Vec<HirCallArg>,
    },
    CallIntrinsic {
        intrinsic: Intrinsic,
        args: Vec<HirExpr>,
    },
    Block(HirBlock),
    If {
        cond: Box<HirExpr>,
        then_block: HirBlock,
        else_branch: Option<Box<HirExpr>>,
    },
    /// Branch on a `[#Ok(T) | #Overflow]` checked-cast result.
    MatchChecked {
        scrutinee: Box<HirExpr>,
        ok_binding: Option<(LocalId, String, HirType)>,
        ok_body: Box<HirExpr>,
        overflow_body: Box<HirExpr>,
    },
    /// Branch on a general `#Tag` variant.
    MatchVariant {
        scrutinee: Box<HirExpr>,
        arms: Vec<HirVariantArm>,
        default_arm: Option<(Option<(LocalId, String)>, Box<HirExpr>)>,
    },
    /// Branch on a nullable `T?` (`null => ..., x => ...`).
    MatchNullable {
        scrutinee: Box<HirExpr>,
        null_body: Box<HirExpr>,
        some_binding: Option<(LocalId, String, HirType)>,
        some_body: Box<HirExpr>,
    },
    /// General pattern matching (`match` with nested patterns, or-patterns, guards, row narrowing).
    Match {
        scrutinee: Box<HirExpr>,
        arms: Vec<HirMatchArm>,
    },
    /// Scalar equality dispatch (`match` on integers/bools/chars/strings).
    MatchScalar {
        scrutinee: Box<HirExpr>,
        arms: Vec<HirScalarArm>,
        default_arm: Option<(Option<(LocalId, String)>, Box<HirExpr>)>,
    },
    Loop {
        body: HirBlock,
    },
    Break {
        value: Option<Box<HirExpr>>,
    },
    Continue,
    Return {
        value: Option<Box<HirExpr>>,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct HirScalarArm {
    pub literal: HirExpr,
    pub body: HirExpr,
}

/// Finalizes all nominal type layouts in `program.type_defs` (cycle detection, `<= 32B` vs `> 32B`
/// boxing, `has_rc`, `uses_null_niche`, field offsets) and patches every embedded `HirNominalRef`
/// across all functions, statements, expressions, and patterns.
pub fn finalize_program_layouts(program: &mut HirProgram) {
    layout::finalize_nominal_layouts(&mut program.type_defs);
    if program.type_defs.is_empty() {
        return;
    }
    let refs_map: HashMap<HirNominalId, HirNominalRef> = program
        .type_defs
        .iter()
        .map(|d| (d.id, d.as_ref()))
        .collect();
    for c in &mut program.rodata_consts {
        layout::patch_type_refs(&mut c.ty, &refs_map);
    }
    for f in &mut program.functions {
        patch_fn_refs(f, &refs_map);
    }
    for t in &mut program.expect_exit_thunks {
        patch_fn_refs(t, &refs_map);
    }
}

fn patch_fn_refs(f: &mut HirFunction, refs_map: &HashMap<HirNominalId, HirNominalRef>) {
    for p in &mut f.params {
        layout::patch_type_refs(&mut p.ty, refs_map);
    }
    for cty in &mut f.capture_tys {
        layout::patch_type_refs(cty, refs_map);
    }
    layout::patch_type_refs(&mut f.ret_ty, refs_map);
    patch_block_refs(&mut f.body, refs_map);
}

fn patch_block_refs(b: &mut HirBlock, refs_map: &HashMap<HirNominalId, HirNominalRef>) {
    layout::patch_type_refs(&mut b.ty, refs_map);
    for s in &mut b.stmts {
        patch_stmt_refs(s, refs_map);
    }
    if let Some(t) = &mut b.tail {
        patch_expr_refs(t, refs_map);
    }
}

fn patch_pat_refs(p: &mut HirPattern, refs_map: &HashMap<HirNominalId, HirNominalRef>) {
    layout::patch_type_refs(&mut p.ty, refs_map);
    match &mut p.kind {
        HirPatternKind::Binding { narrow_to, .. } => {
            if let Some(nt) = narrow_to {
                layout::patch_type_refs(nt, refs_map);
            }
        }
        HirPatternKind::Some(inner) | HirPatternKind::NominalWrap(inner) => {
            patch_pat_refs(inner, refs_map);
        }
        HirPatternKind::Tag { args, .. } | HirPatternKind::Tuple(args) | HirPatternKind::Or(args) => {
            for a in args {
                patch_pat_refs(a, refs_map);
            }
        }
        HirPatternKind::Record { fields } => {
            for (_, _, fp) in fields {
                patch_pat_refs(fp, refs_map);
            }
        }
        HirPatternKind::Array { elems, rest } => {
            for e in elems {
                patch_pat_refs(e, refs_map);
            }
            if let Some((_, _, rty)) = rest {
                layout::patch_type_refs(rty, refs_map);
            }
        }
        _ => {}
    }
}

fn patch_stmt_refs(s: &mut HirStmt, refs_map: &HashMap<HirNominalId, HirNominalRef>) {
    match s {
        HirStmt::Let { ty, value, .. } => {
            layout::patch_type_refs(ty, refs_map);
            patch_expr_refs(value, refs_map);
        }
        HirStmt::LetPat { pattern, value, .. } => {
            patch_pat_refs(pattern, refs_map);
            patch_expr_refs(value, refs_map);
        }
        HirStmt::Assign { value, .. } => patch_expr_refs(value, refs_map),
        HirStmt::FieldAssign {
            target_ty,
            path,
            value,
            ..
        } => {
            layout::patch_type_refs(target_ty, refs_map);
            for step in path {
                match step {
                    HirFieldStep::Field {
                        container_ty,
                        field_ty,
                        ..
                    } => {
                        layout::patch_type_refs(container_ty, refs_map);
                        layout::patch_type_refs(field_ty, refs_map);
                    }
                    HirFieldStep::TupleIndex {
                        container_ty,
                        elem_ty,
                        ..
                    } => {
                        layout::patch_type_refs(container_ty, refs_map);
                        layout::patch_type_refs(elem_ty, refs_map);
                    }
                    HirFieldStep::Index {
                        index,
                        container_ty,
                        elem_ty,
                    } => {
                        patch_expr_refs(index, refs_map);
                        layout::patch_type_refs(container_ty, refs_map);
                        layout::patch_type_refs(elem_ty, refs_map);
                    }
                }
            }
            patch_expr_refs(value, refs_map);
        }
        HirStmt::IndexAssign {
            target_ty,
            index,
            value,
            ..
        } => {
            layout::patch_type_refs(target_ty, refs_map);
            patch_expr_refs(index, refs_map);
            patch_expr_refs(value, refs_map);
        }
        HirStmt::While { cond, body, .. } => {
            patch_expr_refs(cond, refs_map);
            patch_block_refs(body, refs_map);
        }
        HirStmt::WhileLet {
            pattern,
            scrutinee,
            body,
            ..
        } => {
            patch_pat_refs(pattern, refs_map);
            patch_expr_refs(scrutinee, refs_map);
            patch_block_refs(body, refs_map);
        }
        HirStmt::ForRange {
            var_ty,
            start,
            end,
            body,
            ..
        } => {
            layout::patch_type_refs(var_ty, refs_map);
            patch_expr_refs(start, refs_map);
            patch_expr_refs(end, refs_map);
            patch_block_refs(body, refs_map);
        }
        HirStmt::ForCollection {
            var_ty, iter, body, ..
        } => {
            layout::patch_type_refs(var_ty, refs_map);
            patch_expr_refs(iter, refs_map);
            patch_block_refs(body, refs_map);
        }
        HirStmt::Expr(e) => patch_expr_refs(e, refs_map),
    }
}

fn patch_expr_refs(e: &mut HirExpr, refs_map: &HashMap<HirNominalId, HirNominalRef>) {
    layout::patch_type_refs(&mut e.ty, refs_map);
    match &mut e.kind {
        HirExprKind::MakeSome(x)
        | HirExprKind::UnwrapNullable(x)
        | HirExprKind::WidenVariant { expr: x }
        | HirExprKind::ToStr(x)
        | HirExprKind::Hash(x)
        | HirExprKind::FieldAccess { receiver: x, .. }
        | HirExprKind::TupleIndex { receiver: x, .. }
        | HirExprKind::WrapNominal(x)
        | HirExprKind::UnwrapNominal(x)
        | HirExprKind::TestingFail { msg: x }
        | HirExprKind::Unary { expr: x, .. } => patch_expr_refs(x, refs_map),
        HirExprKind::OptChain {
            scrutinee,
            binding,
            some_expr,
        } => {
            patch_expr_refs(scrutinee, refs_map);
            layout::patch_type_refs(&mut binding.2, refs_map);
            patch_expr_refs(some_expr, refs_map);
        }
        HirExprKind::Coalesce { lhs, rhs }
        | HirExprKind::StrConcat { lhs, rhs }
        | HirExprKind::Binary { lhs, rhs, .. }
        | HirExprKind::Index {
            receiver: lhs,
            index: rhs,
        }
        | HirExprKind::TestingAssertEq {
            actual: lhs,
            expected: rhs,
            ..
        } => {
            patch_expr_refs(lhs, refs_map);
            patch_expr_refs(rhs, refs_map);
        }
        HirExprKind::MakeRange { start, end, .. } => {
            if let Some(s) = start {
                patch_expr_refs(s, refs_map);
            }
            if let Some(en) = end {
                patch_expr_refs(en, refs_map);
            }
        }
        HirExprKind::MakeVariant { payloads, .. }
        | HirExprKind::MakeTuple(payloads)
        | HirExprKind::MakeArray(payloads)
        | HirExprKind::MakeClosure { captures: payloads, .. }
        | HirExprKind::CtorCall { args: payloads, .. }
        | HirExprKind::CallIntrinsic { args: payloads, .. } => {
            for p in payloads {
                patch_expr_refs(p, refs_map);
            }
        }
        HirExprKind::MakeArrayRepeat { elem, .. } => patch_expr_refs(elem, refs_map),
        HirExprKind::CallIndirect { callee, args, .. } => {
            patch_expr_refs(callee, refs_map);
            for a in args {
                patch_expr_refs(a, refs_map);
            }
        }
        HirExprKind::CollectionMap { receiver, func }
        | HirExprKind::CollectionFilter { receiver, func } => {
            patch_expr_refs(receiver, refs_map);
            patch_expr_refs(func, refs_map);
        }
        HirExprKind::CollectionFold {
            receiver,
            init,
            func,
        } => {
            patch_expr_refs(receiver, refs_map);
            patch_expr_refs(init, refs_map);
            patch_expr_refs(func, refs_map);
        }
        HirExprKind::MakeRecord { fields } => {
            for (_, v) in fields {
                patch_expr_refs(v, refs_map);
            }
        }
        HirExprKind::RecordUpdate { base, updates } => {
            patch_expr_refs(base, refs_map);
            for (_, _, v) in updates {
                patch_expr_refs(v, refs_map);
            }
        }
        HirExprKind::Try {
            scrutinee,
            ok_ty,
            target_ret_ty,
        } => {
            patch_expr_refs(scrutinee, refs_map);
            layout::patch_type_refs(ok_ty, refs_map);
            layout::patch_type_refs(target_ret_ty, refs_map);
        }
        HirExprKind::MethodCall { receiver, args, .. } => {
            patch_expr_refs(receiver, refs_map);
            for a in args {
                patch_expr_refs(a, refs_map);
            }
        }
        HirExprKind::MutMethodCall {
            target_ty,
            args,
            place,
            ..
        } => {
            if let Some(p) = place {
                patch_expr_refs(p, refs_map);
            }
            layout::patch_type_refs(target_ty, refs_map);
            for a in args {
                patch_expr_refs(a, refs_map);
            }
        }
        HirExprKind::TestingAssert { cond, msg } => {
            patch_expr_refs(cond, refs_map);
            if let Some(m) = msg {
                patch_expr_refs(m, refs_map);
            }
        }
        HirExprKind::TestingRcStats { body }
        | HirExprKind::TestingAssertNoLeaks { body }
        | HirExprKind::Block(body)
        | HirExprKind::Loop { body } => patch_block_refs(body, refs_map),
        HirExprKind::TestingExpectExit { expected_code, .. } => {
            patch_expr_refs(expected_code, refs_map);
        }
        HirExprKind::Widen { from, to, expr }
        | HirExprKind::TruncCast { from, to, expr }
        | HirExprKind::TryCast { from, to, expr } => {
            layout::patch_type_refs(from, refs_map);
            layout::patch_type_refs(to, refs_map);
            patch_expr_refs(expr, refs_map);
        }
        HirExprKind::Call { args, .. } => {
            for a in args {
                patch_expr_refs(&mut a.expr, refs_map);
            }
        }
        HirExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            patch_expr_refs(cond, refs_map);
            patch_block_refs(then_block, refs_map);
            if let Some(el) = else_branch {
                patch_expr_refs(el, refs_map);
            }
        }
        HirExprKind::MatchChecked {
            scrutinee,
            ok_binding,
            ok_body,
            overflow_body,
        } => {
            patch_expr_refs(scrutinee, refs_map);
            if let Some((_, _, ty)) = ok_binding {
                layout::patch_type_refs(ty, refs_map);
            }
            patch_expr_refs(ok_body, refs_map);
            patch_expr_refs(overflow_body, refs_map);
        }
        HirExprKind::MatchVariant {
            scrutinee,
            arms,
            default_arm,
        } => {
            patch_expr_refs(scrutinee, refs_map);
            for arm in arms {
                if let Some((_, _, ty)) = &mut arm.binding {
                    layout::patch_type_refs(ty, refs_map);
                }
                patch_expr_refs(&mut arm.body, refs_map);
            }
            if let Some((_, body)) = default_arm {
                patch_expr_refs(body, refs_map);
            }
        }
        HirExprKind::MatchNullable {
            scrutinee,
            null_body,
            some_binding,
            some_body,
        } => {
            patch_expr_refs(scrutinee, refs_map);
            patch_expr_refs(null_body, refs_map);
            if let Some((_, _, ty)) = some_binding {
                layout::patch_type_refs(ty, refs_map);
            }
            patch_expr_refs(some_body, refs_map);
        }
        HirExprKind::Match { scrutinee, arms } => {
            patch_expr_refs(scrutinee, refs_map);
            for arm in arms {
                patch_pat_refs(&mut arm.pattern, refs_map);
                if let Some(g) = &mut arm.guard {
                    patch_expr_refs(g, refs_map);
                }
                patch_expr_refs(&mut arm.body, refs_map);
            }
        }
        HirExprKind::MatchScalar {
            scrutinee,
            arms,
            default_arm,
        } => {
            patch_expr_refs(scrutinee, refs_map);
            for arm in arms {
                patch_expr_refs(&mut arm.literal, refs_map);
                patch_expr_refs(&mut arm.body, refs_map);
            }
            if let Some((_, body)) = default_arm {
                patch_expr_refs(body, refs_map);
            }
        }
        HirExprKind::Break { value } | HirExprKind::Return { value } => {
            if let Some(v) = value {
                patch_expr_refs(v, refs_map);
            }
        }
        HirExprKind::IntLit(_)
        | HirExprKind::UintLit(_)
        | HirExprKind::FloatLit(_)
        | HirExprKind::BoolLit(_)
        | HirExprKind::CharLit(_)
        | HirExprKind::StrLit(_)
        | HirExprKind::BytesLit(_)
        | HirExprKind::NullLit
        | HirExprKind::UnitLit
        | HirExprKind::Local(_, _)
        | HirExprKind::ConstRef(_)
        | HirExprKind::FnValue { .. }
        | HirExprKind::LoadCapture { .. }
        | HirExprKind::Continue => {}
    }
}

/// Formats Typed HIR for `bf dump hir [--fn glob]`.
pub fn format_program(program: &HirProgram, fn_filter: Option<&dyn Fn(&str) -> bool>) -> String {
    let mut out = String::new();
    if fn_filter.is_none() {
        for td in &program.type_defs {
            let opq = if td.is_opaque { "opaque " } else { "" };
            let repr = if td.is_boxed {
                format!("boxed(alloc={}B)", td.alloc_size)
            } else {
                format!("unboxed({}B)", td.size)
            };
            let _ = write!(out, "{opq}type {}#{} [{}] = ", td.name, td.id.0, repr);
            match &td.kind {
                HirTypeDefKind::Record { fields } => {
                    out.push_str("{ ");
                    for (i, f) in fields.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        let _ = write!(out, "{}: {}@{}", f.name, f.ty, f.offset);
                    }
                    out.push_str(" }");
                }
                HirTypeDefKind::Adt { arms } => {
                    out.push('[');
                    for (i, (tag, ps)) in arms.iter().enumerate() {
                        if i > 0 {
                            out.push_str(" | ");
                        }
                        let _ = write!(out, "#{tag}");
                        if !ps.is_empty() {
                            out.push('(');
                            for (j, p) in ps.iter().enumerate() {
                                if j > 0 {
                                    out.push_str(", ");
                                }
                                let _ = write!(out, "{p}");
                            }
                            out.push(')');
                        }
                    }
                    out.push(']');
                }
                HirTypeDefKind::Newtype { inner } => {
                    let _ = write!(out, "{inner}");
                }
            }
            out.push('\n');
        }
    }
    for f in &program.functions {
        if let Some(filter) = fn_filter
            && !filter(&f.name)
        {
            continue;
        }
        let eff = if f.is_effectful {
            let tags: Vec<&str> = f.effects.iter().map(|e| e.as_str()).collect();
            format!("effect<{}> ", tags.join(", "))
        } else {
            String::new()
        };
        let _ = write!(out, "{eff}fn {}(", f.name);
        for (i, p) in f.params.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            if p.is_mut {
                out.push_str("mut ");
            }
            let _ = write!(out, "{}#{}: {}", p.name, p.id.0, p.ty);
        }
        let _ = write!(out, ") -> {} ", f.ret_ty);
        fmt_block(&f.body, 0, &mut out);
        out.push('\n');
    }
    out
}

fn fmt_block(block: &HirBlock, indent: usize, out: &mut String) {
    out.push_str("{\n");
    let pad = "  ".repeat(indent + 1);
    for stmt in &block.stmts {
        out.push_str(&pad);
        match stmt {
            HirStmt::Let {
                id,
                name,
                is_mut,
                ty,
                value,
                ..
            } => {
                let m = if *is_mut { "mut " } else { "" };
                let _ = write!(out, "let {m}{name}#{}: {ty} = ", id.0);
                fmt_expr(value, indent + 1, out);
            }
            HirStmt::LetPat { pattern, value, .. } => {
                out.push_str("let ");
                fmt_hir_pattern(pattern, out);
                out.push_str(" = ");
                fmt_expr(value, indent + 1, out);
            }
            HirStmt::Assign {
                id, name, value, ..
            } => {
                let _ = write!(out, "{name}#{} = ", id.0);
                fmt_expr(value, indent + 1, out);
            }
            HirStmt::FieldAssign {
                target_id,
                target_name,
                path,
                value,
                ..
            } => {
                let _ = write!(out, "{target_name}#{}", target_id.0);
                for step in path {
                    match step {
                        HirFieldStep::Field { name, .. } => {
                            let _ = write!(out, ".{name}");
                        }
                        HirFieldStep::TupleIndex { index, .. } => {
                            let _ = write!(out, ".{index}");
                        }
                        HirFieldStep::Index { index, .. } => {
                            out.push('[');
                            fmt_expr(index, indent + 1, out);
                            out.push(']');
                        }
                    }
                }
                out.push_str(" = ");
                fmt_expr(value, indent + 1, out);
            }
            HirStmt::IndexAssign {
                target_id,
                target_name,
                index,
                value,
                ..
            } => {
                let _ = write!(out, "{target_name}#{}[", target_id.0);
                fmt_expr(index, indent + 1, out);
                out.push_str("] = ");
                fmt_expr(value, indent + 1, out);
            }
            HirStmt::While { cond, body, .. } => {
                out.push_str("while ");
                fmt_expr(cond, indent + 1, out);
                out.push(' ');
                fmt_block(body, indent + 1, out);
            }
            HirStmt::WhileLet {
                pattern,
                scrutinee,
                body,
                ..
            } => {
                out.push_str("while let ");
                fmt_hir_pattern(pattern, out);
                out.push_str(" = ");
                fmt_expr(scrutinee, indent + 1, out);
                out.push(' ');
                fmt_block(body, indent + 1, out);
            }
            HirStmt::ForRange {
                var_id,
                var_name,
                start,
                end,
                inclusive,
                body,
                ..
            } => {
                let _ = write!(out, "for {var_name}#{} in ", var_id.0);
                fmt_expr(start, indent + 1, out);
                out.push_str(if *inclusive { "..=" } else { ".." });
                fmt_expr(end, indent + 1, out);
                out.push(' ');
                fmt_block(body, indent + 1, out);
            }
            HirStmt::ForCollection {
                var_id,
                var_name,
                iter,
                body,
                ..
            } => {
                let _ = write!(out, "for {var_name}#{} in ", var_id.0);
                fmt_expr(iter, indent + 1, out);
                out.push(' ');
                fmt_block(body, indent + 1, out);
            }
            HirStmt::Expr(e) => fmt_expr(e, indent + 1, out),
        }
        out.push('\n');
    }
    if let Some(tail) = &block.tail {
        out.push_str(&pad);
        fmt_expr(tail, indent + 1, out);
        out.push('\n');
    }
    out.push_str(&"  ".repeat(indent));
    out.push('}');
}

fn fmt_expr(expr: &HirExpr, indent: usize, out: &mut String) {
    match &expr.kind {
        HirExprKind::IntLit(v) => {
            let _ = write!(out, "{v}:{}", expr.ty);
        }
        HirExprKind::UintLit(v) => {
            let _ = write!(out, "{v}:{}", expr.ty);
        }
        HirExprKind::FloatLit(v) => {
            let _ = write!(out, "{v:?}:{}", expr.ty);
        }
        HirExprKind::BoolLit(b) => {
            let _ = write!(out, "{b}");
        }
        HirExprKind::CharLit(c) => {
            let _ = write!(out, "{c:?}");
        }
        HirExprKind::StrLit(s) => {
            let _ = write!(out, "{s:?}");
        }
        HirExprKind::BytesLit(b) => {
            let _ = write!(out, "b\"({} bytes)\"", b.len());
        }
        HirExprKind::NullLit => out.push_str("null"),
        HirExprKind::UnitLit => out.push_str("()"),
        HirExprKind::Local(id, name) => {
            let _ = write!(out, "{name}#{}", id.0);
        }
        HirExprKind::MakeSome(inner) => {
            out.push_str("some(");
            fmt_expr(inner, indent, out);
            out.push(')');
        }
        HirExprKind::UnwrapNullable(inner) => {
            out.push_str("unwrap_some(");
            fmt_expr(inner, indent, out);
            out.push(')');
        }
        HirExprKind::OptChain {
            scrutinee,
            binding,
            some_expr,
        } => {
            out.push_str("opt_chain(");
            fmt_expr(scrutinee, indent, out);
            let _ = write!(out, " as {}#{} => ", binding.1, binding.0.0);
            fmt_expr(some_expr, indent, out);
            out.push(')');
        }
        HirExprKind::Coalesce { lhs, rhs } => {
            out.push('(');
            fmt_expr(lhs, indent, out);
            out.push_str(" ?? ");
            fmt_expr(rhs, indent, out);
            out.push(')');
        }
        HirExprKind::MakeRange {
            start,
            end,
            kind,
        } => {
            let _ = write!(out, "{kind}(");
            if let Some(s) = start {
                fmt_expr(s, indent, out);
            }
            out.push_str("..");
            if let Some(e) = end {
                fmt_expr(e, indent, out);
            }
            out.push(')');
        }
        HirExprKind::MakeVariant { tag, payloads } => {
            let _ = write!(out, "#{tag}");
            if !payloads.is_empty() {
                out.push('(');
                for (i, p) in payloads.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    fmt_expr(p, indent, out);
                }
                out.push(')');
            }
        }
        HirExprKind::WidenVariant { expr: inner } => {
            let _ = write!(out, "widen_variant[{}](", expr.ty);
            fmt_expr(inner, indent, out);
            out.push(')');
        }
        HirExprKind::MakeRecord { fields } => {
            out.push_str("{ ");
            for (i, (k, v)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{k}: ");
                fmt_expr(v, indent, out);
            }
            out.push_str(" }");
        }
        HirExprKind::RecordUpdate { base, updates } => {
            out.push_str("{ ..");
            fmt_expr(base, indent, out);
            for (_, k, v) in updates {
                let _ = write!(out, ", {k}: ");
                fmt_expr(v, indent, out);
            }
            out.push_str(" }");
        }
        HirExprKind::MakeTuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(e, indent, out);
            }
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        HirExprKind::TupleIndex { receiver, index } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, ".{index}");
        }
        HirExprKind::MakeArray(elems) => {
            out.push('[');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(e, indent, out);
            }
            out.push(']');
        }
        HirExprKind::MakeArrayRepeat { elem, count } => {
            out.push('[');
            fmt_expr(elem, indent, out);
            let _ = write!(out, "; {count}]");
        }
        HirExprKind::ConstRef(id) => {
            let _ = write!(out, "@const#{id}");
        }
        HirExprKind::MakeClosure {
            fn_id, captures, ..
        } => {
            let _ = write!(out, "closure#fn{}(", fn_id.0);
            for (i, c) in captures.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(c, indent, out);
            }
            out.push(')');
        }
        HirExprKind::FnValue {
            fn_id,
            display_name,
        } => {
            let _ = write!(out, "fn_val#{}({display_name})", fn_id.0);
        }
        HirExprKind::LoadCapture { index } => {
            let _ = write!(out, "capture[{index}]");
        }
        HirExprKind::CallIndirect { callee, args, .. } => {
            out.push('(');
            fmt_expr(callee, indent, out);
            out.push_str(")(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(a, indent, out);
            }
            out.push(')');
        }
        HirExprKind::CollectionMap { receiver, func } => {
            fmt_expr(receiver, indent, out);
            out.push_str(".@map(");
            fmt_expr(func, indent, out);
            out.push(')');
        }
        HirExprKind::CollectionFilter { receiver, func } => {
            fmt_expr(receiver, indent, out);
            out.push_str(".@filter(");
            fmt_expr(func, indent, out);
            out.push(')');
        }
        HirExprKind::CollectionFold {
            receiver,
            init,
            func,
        } => {
            fmt_expr(receiver, indent, out);
            out.push_str(".@fold(");
            fmt_expr(init, indent, out);
            out.push_str(", ");
            fmt_expr(func, indent, out);
            out.push(')');
        }
        HirExprKind::WrapNominal(inner) => {
            let _ = write!(out, "wrap[{}](", expr.ty);
            fmt_expr(inner, indent, out);
            out.push(')');
        }
        HirExprKind::UnwrapNominal(inner) => {
            out.push_str("unwrap_nominal(");
            fmt_expr(inner, indent, out);
            out.push(')');
        }
        HirExprKind::StrConcat { lhs, rhs } => {
            out.push_str("str_concat(");
            fmt_expr(lhs, indent, out);
            out.push_str(", ");
            fmt_expr(rhs, indent, out);
            out.push(')');
        }
        HirExprKind::ToStr(inner) => {
            out.push_str("to_str(");
            fmt_expr(inner, indent, out);
            out.push(')');
        }
        HirExprKind::Hash(inner) => {
            out.push_str("hash(");
            fmt_expr(inner, indent, out);
            out.push(')');
        }
        HirExprKind::Index { receiver, index } => {
            fmt_expr(receiver, indent, out);
            out.push('[');
            fmt_expr(index, indent, out);
            out.push(']');
        }
        HirExprKind::FieldAccess {
            receiver, field, ..
        } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, ".{field}");
        }
        HirExprKind::Try { scrutinee, .. } => {
            fmt_expr(scrutinee, indent, out);
            out.push('?');
        }
        HirExprKind::CtorCall { op, args } => {
            let _ = write!(out, "@{op:?}(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(a, indent, out);
            }
            out.push(')');
        }
        HirExprKind::MethodCall { receiver, op, args } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, ".@{op:?}(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(a, indent, out);
            }
            out.push(')');
        }
        HirExprKind::MutMethodCall {
            target_id,
            target_name,
            op,
            args,
            ..
        } => {
            let _ = write!(out, "(mut {target_name}#{}).@{op:?}(", target_id.0);
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(a, indent, out);
            }
            out.push(')');
        }
        HirExprKind::TestingAssert { cond, msg } => {
            out.push_str("testing.assert(");
            fmt_expr(cond, indent, out);
            if let Some(m) = msg {
                out.push_str(", ");
                fmt_expr(m, indent, out);
            }
            out.push(')');
        }
        HirExprKind::TestingAssertEq {
            actual,
            expected,
            negate,
        } => {
            out.push_str(if *negate {
                "testing.assert_ne("
            } else {
                "testing.assert_eq("
            });
            fmt_expr(actual, indent, out);
            out.push_str(", ");
            fmt_expr(expected, indent, out);
            out.push(')');
        }
        HirExprKind::TestingFail { msg } => {
            out.push_str("testing.fail(");
            fmt_expr(msg, indent, out);
            out.push(')');
        }
        HirExprKind::TestingRcStats { body } => {
            out.push_str("testing.rc_stats ");
            fmt_block(body, indent, out);
        }
        HirExprKind::TestingAssertNoLeaks { body } => {
            out.push_str("testing.assert_no_leaks ");
            fmt_block(body, indent, out);
        }
        HirExprKind::TestingExpectExit {
            expected_code,
            thunk_id,
        } => {
            out.push_str("testing.expect_exit(");
            fmt_expr(expected_code, indent, out);
            let _ = write!(out, ", thunk#{thunk_id})");
        }
        HirExprKind::Unary { op, expr: inner } => {
            let sym = match op {
                HirUnaryOp::Neg => "-",
                HirUnaryOp::Not => "not ",
            };
            let _ = write!(out, "{sym}(");
            fmt_expr(inner, indent, out);
            out.push(')');
        }
        HirExprKind::Binary { op, lhs, rhs } => {
            out.push('(');
            fmt_expr(lhs, indent, out);
            let sym = match op {
                HirBinaryOp::Add => " + ",
                HirBinaryOp::Sub => " - ",
                HirBinaryOp::Mul => " * ",
                HirBinaryOp::Div => " / ",
                HirBinaryOp::Rem => " % ",
                HirBinaryOp::Eq => " == ",
                HirBinaryOp::Ne => " != ",
                HirBinaryOp::Lt => " < ",
                HirBinaryOp::Le => " <= ",
                HirBinaryOp::Gt => " > ",
                HirBinaryOp::Ge => " >= ",
                HirBinaryOp::And => " and ",
                HirBinaryOp::Or => " or ",
            };
            out.push_str(sym);
            fmt_expr(rhs, indent, out);
            let _ = write!(out, "):{}", expr.ty);
        }
        HirExprKind::Widen { from, to, expr: e } => {
            let _ = write!(out, "widen[{from}->{to}](");
            fmt_expr(e, indent, out);
            out.push(')');
        }
        HirExprKind::TruncCast { from, to, expr: e } => {
            let _ = write!(out, "trunc[{from}->{to}](");
            fmt_expr(e, indent, out);
            out.push(')');
        }
        HirExprKind::TryCast { from, to, expr: e } => {
            let _ = write!(out, "try_cast[{from}->{to}](");
            fmt_expr(e, indent, out);
            out.push(')');
        }
        HirExprKind::Call {
            callee_name, args, ..
        } => {
            let _ = write!(out, "{callee_name}(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if a.mut_local.is_some() {
                    out.push_str("mut ");
                }
                fmt_expr(&a.expr, indent, out);
            }
            out.push(')');
        }
        HirExprKind::CallIntrinsic { intrinsic, args } => {
            let _ = write!(out, "@{intrinsic}(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(a, indent, out);
            }
            out.push(')');
        }
        HirExprKind::Block(b) => fmt_block(b, indent, out),
        HirExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            out.push_str("if ");
            fmt_expr(cond, indent, out);
            out.push(' ');
            fmt_block(then_block, indent, out);
            if let Some(el) = else_branch {
                out.push_str(" else ");
                fmt_expr(el, indent, out);
            }
        }
        HirExprKind::MatchChecked {
            scrutinee,
            ok_binding,
            ok_body,
            overflow_body,
        } => {
            out.push_str("match ");
            fmt_expr(scrutinee, indent, out);
            out.push_str(" { #Ok(");
            if let Some((id, name, ty)) = ok_binding {
                let _ = write!(out, "{name}#{}: {ty}", id.0);
            } else {
                out.push('_');
            }
            out.push_str(") => ");
            fmt_expr(ok_body, indent, out);
            out.push_str(", #Overflow => ");
            fmt_expr(overflow_body, indent, out);
            out.push_str(" }");
        }
        HirExprKind::MatchVariant {
            scrutinee,
            arms,
            default_arm,
        } => {
            out.push_str("match ");
            fmt_expr(scrutinee, indent, out);
            out.push_str(" { ");
            for arm in arms {
                let _ = write!(out, "#{}", arm.tag);
                if let Some((id, name, ty)) = &arm.binding {
                    let _ = write!(out, "({name}#{}: {ty})", id.0);
                }
                out.push_str(" => ");
                fmt_expr(&arm.body, indent, out);
                out.push_str(", ");
            }
            if let Some((bind, body)) = default_arm {
                if let Some((id, name)) = bind {
                    let _ = write!(out, "{name}#{} => ", id.0);
                } else {
                    out.push_str("_ => ");
                }
                fmt_expr(body, indent, out);
            }
            out.push_str(" }");
        }
        HirExprKind::MatchNullable {
            scrutinee,
            null_body,
            some_binding,
            some_body,
        } => {
            out.push_str("match ");
            fmt_expr(scrutinee, indent, out);
            out.push_str(" { null => ");
            fmt_expr(null_body, indent, out);
            out.push_str(", ");
            if let Some((id, name, ty)) = some_binding {
                let _ = write!(out, "{name}#{}: {ty} => ", id.0);
            } else {
                out.push_str("_ => ");
            }
            fmt_expr(some_body, indent, out);
            out.push_str(" }");
        }
        HirExprKind::Match { scrutinee, arms } => {
            out.push_str("match ");
            fmt_expr(scrutinee, indent, out);
            out.push_str(" { ");
            for (i, arm) in arms.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_hir_pattern(&arm.pattern, out);
                if let Some(g) = &arm.guard {
                    out.push_str(" if ");
                    fmt_expr(g, indent, out);
                }
                out.push_str(" => ");
                fmt_expr(&arm.body, indent, out);
            }
            out.push_str(" }");
        }
        HirExprKind::MatchScalar {
            scrutinee,
            arms,
            default_arm,
        } => {
            out.push_str("match ");
            fmt_expr(scrutinee, indent, out);
            out.push_str(" { ");
            for arm in arms {
                fmt_expr(&arm.literal, indent, out);
                out.push_str(" => ");
                fmt_expr(&arm.body, indent, out);
                out.push_str(", ");
            }
            if let Some((bind, body)) = default_arm {
                if let Some((id, name)) = bind {
                    let _ = write!(out, "{name}#{} => ", id.0);
                } else {
                    out.push_str("_ => ");
                }
                fmt_expr(body, indent, out);
            }
            out.push_str(" }");
        }
        HirExprKind::Loop { body } => {
            out.push_str("loop ");
            fmt_block(body, indent, out);
        }
        HirExprKind::Break { value } => {
            out.push_str("break");
            if let Some(v) = value {
                out.push(' ');
                fmt_expr(v, indent, out);
            }
        }
        HirExprKind::Continue => out.push_str("continue"),
        HirExprKind::Return { value } => {
            out.push_str("return");
            if let Some(v) = value {
                out.push(' ');
                fmt_expr(v, indent, out);
            }
        }
    }
}

fn fmt_hir_pattern(pat: &HirPattern, out: &mut String) {
    match &pat.kind {
        HirPatternKind::Wildcard => out.push('_'),
        HirPatternKind::Binding {
            id, name, is_mut, ..
        } => {
            if *is_mut {
                out.push_str("mut ");
            }
            let _ = write!(out, "{name}#{}", id.0);
        }
        HirPatternKind::IntLit(v) => {
            let _ = write!(out, "{v}");
        }
        HirPatternKind::UintLit(v) => {
            let _ = write!(out, "{v}");
        }
        HirPatternKind::FloatLit(v) => {
            let _ = write!(out, "{v:?}");
        }
        HirPatternKind::BoolLit(b) => {
            let _ = write!(out, "{b}");
        }
        HirPatternKind::CharLit(c) => {
            let _ = write!(out, "{c:?}");
        }
        HirPatternKind::StrLit(s) => {
            let _ = write!(out, "{s:?}");
        }
        HirPatternKind::NullLit => out.push_str("null"),
        HirPatternKind::UnitLit => out.push_str("()"),
        HirPatternKind::Some(inner) => {
            out.push_str("some(");
            fmt_hir_pattern(inner, out);
            out.push(')');
        }
        HirPatternKind::Tag { tag, args } => {
            let _ = write!(out, "#{tag}");
            if !args.is_empty() {
                out.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    fmt_hir_pattern(a, out);
                }
                out.push(')');
            }
        }
        HirPatternKind::NominalWrap(inner) => {
            let _ = write!(out, "wrap[{}](", pat.ty);
            fmt_hir_pattern(inner, out);
            out.push(')');
        }
        HirPatternKind::Record { fields } => {
            out.push_str("{ ");
            for (i, (_, name, p)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{name}: ");
                fmt_hir_pattern(p, out);
            }
            out.push_str(" }");
        }
        HirPatternKind::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_hir_pattern(e, out);
            }
            out.push(')');
        }
        HirPatternKind::Array { elems, rest } => {
            out.push('[');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_hir_pattern(e, out);
            }
            if let Some((id, name, _)) = rest {
                if !elems.is_empty() {
                    out.push_str(", ");
                }
                let _ = write!(out, "..{name}#{}", id.0);
            }
            out.push(']');
        }
        HirPatternKind::Or(pats) => {
            for (i, p) in pats.iter().enumerate() {
                if i > 0 {
                    out.push_str(" | ");
                }
                fmt_hir_pattern(p, out);
            }
        }
    }
}
