//! Stage 3 Typed HIR: concrete resolved types, inferred effect sets, explicit widening/downcast
//! operations, resolved local variable IDs, and deterministic pretty-printing (`bf dump hir`).

use bf_diagnostics::Span;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

/// Concrete signed/unsigned integer primitive kinds matching Rust 1:1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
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

/// Concrete resolved Blowfish types supported in Sprint 2 HIR.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum HirType {
    Int(IntKind),
    Float(FloatKind),
    Bool,
    Char,
    Str,
    Bytes,
    Vec(Box<HirType>),
    Map(Box<HirType>, Box<HirType>),
    RawVal(Box<HirType>),
    Nullable(Box<HirType>),
    Range(RangeKind, Option<Box<HirType>>),
    RcStats,
    Unit,
    Never,
    /// `[#Ok(T) | #Overflow]` checked-downcast result variant (preserved for Sprint 1 goldens).
    CheckedOverflow(Box<HirType>),
    /// General structural `#Tag` variant (`BTreeMap<tag_name, optional_payload_ty>`).
    Variant(BTreeMap<String, Option<HirType>>),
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
        matches!(
            self,
            HirType::Str
                | HirType::Bytes
                | HirType::Vec(_)
                | HirType::Map(_, _)
                | HirType::RawVal(_)
        )
    }

    /// Helper to build a 2-arm `[#Ok(ok_ty) | #ErrTag]` or `[#Ok(ok_ty) | #ErrTag(err_ty)]` variant.
    pub fn ok_err_variant(ok_ty: HirType, err_tag: &str, err_ty: Option<HirType>) -> HirType {
        let mut arms = BTreeMap::new();
        arms.insert("Ok".to_string(), Some(ok_ty));
        arms.insert(err_tag.to_string(), err_ty);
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
            HirType::Char => f.write_str("Char"),
            HirType::Str => f.write_str("Str"),
            HirType::Bytes => f.write_str("Bytes"),
            HirType::Vec(elem) => write!(f, "Vec[{elem}]"),
            HirType::Map(k, v) => write!(f, "Map[{k}, {v}]"),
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
                for (i, (tag, payload)) in arms.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "#{tag}")?;
                    if let Some(p) = payload {
                        write!(f, "({p})")?;
                    }
                }
                f.write_str("]")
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

#[derive(Debug, Clone, Serialize)]
pub struct HirProgram {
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
pub struct HirFunction {
    pub id: FnId,
    pub name: String,
    pub is_pub: bool,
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
pub enum HirStmt {
    Let {
        id: LocalId,
        name: String,
        is_mut: bool,
        ty: HirType,
        value: HirExpr,
        span: Span,
    },
    Assign {
        id: LocalId,
        name: String,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum CtorOp {
    BytesNew,
    BytesWithCapacity,
    BytesFromStr,
    BytesFromVecU8,
    StrFromUtf8,
    IntParse,
    VecNew,
    VecWithCapacity,
    MapNew,
    RawValAlloc,
}

/// Read-only or consuming methods on Sprint 2 built-in types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ReadMethodOp {
    StrLen,
    StrIsEmpty,
    BytesLen,
    BytesIsEmpty,
    BytesGet,
    BytesSlice,
    BytesCompact,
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
    RawValRead,
    RawValIntoInner,
    RawValClone,
}

/// In-out `mut self` methods on Sprint 2 built-in types (`Bytes`, `Vec`, `Map`, `RawVal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MutMethodOp {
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
    /// Variant tag constructor (`#Ok(v)`, `#Empty`, `#Fail(msg)`, etc.).
    MakeVariant {
        tag: String,
        payload: Option<Box<HirExpr>>,
    },
    /// Converts a narrower variant (or `CheckedOverflow`) into a wider variant supertype.
    WidenVariant {
        expr: Box<HirExpr>,
    },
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
    /// Struct field access (e.g. `RcStats.allocs`).
    FieldAccess {
        receiver: Box<HirExpr>,
        field: String,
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

/// Formats Typed HIR for `bf dump hir [--fn glob]`.
pub fn format_program(program: &HirProgram, fn_filter: Option<&dyn Fn(&str) -> bool>) -> String {
    let mut out = String::new();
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
            HirStmt::Assign {
                id, name, value, ..
            } => {
                let _ = write!(out, "{name}#{} = ", id.0);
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
        HirExprKind::MakeVariant { tag, payload } => {
            let _ = write!(out, "#{tag}");
            if let Some(p) = payload {
                out.push('(');
                fmt_expr(p, indent, out);
                out.push(')');
            }
        }
        HirExprKind::WidenVariant { expr: inner } => {
            let _ = write!(out, "widen_variant[{}](", expr.ty);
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
        HirExprKind::FieldAccess { receiver, field } => {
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
