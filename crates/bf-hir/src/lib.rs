//! Stage 3 Typed HIR: concrete monomorphized types, nominal layout definitions,
//! inferred effect sets, explicit widening/downcast operations, resolved local variable IDs,
//! and deterministic pretty-printing (`bf dump hir`).
//!
//! Typed HIR is the compiler's canonical, monomorphized intermediate representation produced
//! by `bf-types` and consumed by downstream stages:
//! - [`layout`] and [`finalize_program_layouts`] compute concrete memory layouts (boxing,
//!   alignment, reference-count presence, null-pointer niches) and patch every embedded
//!   [`HirNominalRef`].
//! - `bf-ir` lowers [`HirProgram`] into Perceus-annotated basic-block IR for RC insertion,
//!   FBIP reuse analysis, and verification.
//! - `bf-codegen` mirrors [`ForeignSig`] and layout metadata to emit Cranelift machine code
//!   and C/Rust ABI shims, while `bf-rt` dispatches [`OsOp`] discriminants at runtime.
//! - `bf-cli` formats HIR dumps via [`format_program`] and generates foreign bridges.
//!
//! # Core Invariants
//!
//! - All generic types and functions have already been monomorphized into concrete [`HirType`]
//!   values; no type variables remain.
//! - Every [`HirNominalRef`] carries precomputed layout flags inline so queries in [`layout`]
//!   and [`HirType::uses_null_niche`] run in O(1) without recursing into cyclic definitions.
//! - Numeric widening, truncating casts, and checked downcasts are explicit expression nodes
//!   rather than implicit coercions.
//! - Local bindings and functions are addressed by dense, resolved [`LocalId`] and [`FnId`]
//!   identifiers rather than lexical names.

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
    /// Returns `true` for signed integer kinds (`i8`–`i128` and `isize`).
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

    /// Returns the bit width of this integer kind on the 64-bit target architecture.
    ///
    /// Both `isize` and `usize` are fixed at 64 bits.
    pub fn bit_width(self) -> u32 {
        match self {
            IntKind::I8 | IntKind::U8 => 8,
            IntKind::I16 | IntKind::U16 => 16,
            IntKind::I32 | IntKind::U32 => 32,
            IntKind::I64 | IntKind::U64 | IntKind::Isize | IntKind::Usize => 64,
            IntKind::I128 | IntKind::U128 => 128,
        }
    }

    /// Returns the inclusive lower representable bound as an `i128` for literal and cast checks.
    ///
    /// Unsigned kinds always return `0`. Paired with [`Self::max_unsigned`], this covers the
    /// full range of every integer kind without overflow.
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

    /// Returns the inclusive upper representable bound as a `u128` for literal and cast checks.
    ///
    /// Paired with [`Self::min_signed`], this covers the full range of every integer kind
    /// (including `u128::MAX`) without overflow.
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

/// Concrete IEEE-754 floating-point primitive kinds.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub enum FloatKind {
    /// 32-bit single-precision float (`f32`).
    F32,
    /// 64-bit double-precision float (`f64`).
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
///
/// The range kind determines which endpoint fields are present in [`HirExprKind::MakeRange`]
/// and whether the element type parameter in [`HirType::Range`] is `Some(T)` or `None`
/// (for [`RangeKind::Full`]).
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

/// Dense identifier indexing a concrete monomorphized nominal type definition in
/// [`HirProgram::type_defs`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub struct HirNominalId(pub u32);

/// Self-contained handle to a concrete nominal type carrying precomputed layout flags.
///
/// Carrying these flags inline lets [`layout::mem_layout`], [`HirType::uses_null_niche`],
/// [`layout::is_boxed_type`], and [`layout::type_has_rc`] execute in O(1) without recursing
/// into [`HirProgram::type_defs`], making layout queries inherently safe on cyclic types.
/// Values are initially populated as placeholders and finalized by [`finalize_program_layouts`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
pub struct HirNominalRef {
    /// Index/ID of the backing [`HirTypeDef`] in [`HirProgram::type_defs`].
    pub id: HirNominalId,
    /// Inline representation size in bytes (`8` for boxed pointer handles).
    pub size: u32,
    /// Inline alignment requirement in bytes.
    pub align: u32,
    /// Whether values of this type are Perceus-boxed on the heap.
    pub is_boxed: bool,
    /// Whether values of this type directly or transitively own reference-counted resources.
    pub has_rc: bool,
    /// Whether `T?` represents `null` using the zero-overhead `0x0` pointer niche.
    pub uses_null_niche: bool,
}

/// Single field in a nominal [`HirTypeDefKind::Record`] definition with its computed byte offset.
#[derive(Debug, Clone, Serialize)]
pub struct HirRecordField {
    /// Source field name.
    pub name: String,
    /// Concrete monomorphized field type.
    pub ty: HirType,
    /// Byte offset from the start of the record payload, populated by [`finalize_program_layouts`].
    pub offset: u32,
}

/// Structural body of a concrete nominal type definition.
#[derive(Debug, Clone, Serialize)]
pub enum HirTypeDefKind {
    /// Nominal record (`type User = { name: Str, score: Int }`).
    Record { fields: Vec<HirRecordField> },
    /// Nominal ADT (`type Shape = [#Circle(Float) | #Rect(Float, Float)]`).
    Adt { arms: BTreeMap<String, Vec<HirType>> },
    /// Nominal newtype (`type UserId = u64`).
    Newtype { inner: HirType },
}

/// Concrete monomorphized nominal type definition with finalized memory layout metadata.
#[derive(Debug, Clone, Serialize)]
pub struct HirTypeDef {
    /// Whether this record uses C ABI layout (`repr(C)`) and suppresses Perceus boxing headers
    /// when embedded inside other `repr(C)` records.
    pub repr_c: bool,
    /// Unique identifier matching this definition's entry in [`HirProgram::type_defs`].
    pub id: HirNominalId,
    /// Defining module path.
    pub module: String,
    /// Monomorphized type name.
    pub name: String,
    /// Whether the type's representation is encapsulated outside its defining module.
    pub is_opaque: bool,
    /// Whether the type can reach itself via one or more inline (non-heap-indirected) edges.
    pub is_recursive: bool,
    /// Whether values are Perceus-boxed on the heap (always `true` for recursive types or `> 32B`).
    pub is_boxed: bool,
    /// Whether values directly or transitively require Perceus reference counting.
    pub has_rc: bool,
    /// Whether nullable wrappers `T?` reuse the `0x0` null-pointer niche.
    pub uses_null_niche: bool,
    /// Inline representation size in bytes (`8` for boxed types).
    pub size: u32,
    /// Inline alignment in bytes.
    pub align: u32,
    /// Total heap allocation size in bytes (including header and padding) when boxed.
    pub alloc_size: u32,
    /// Byte offset from the heap allocation base to the payload start when boxed.
    pub payload_offset: u32,
    /// Nominal shape (record, ADT, or newtype).
    pub kind: HirTypeDefKind,
}

impl HirTypeDef {
    /// Builds a self-contained [`HirNominalRef`] snapshot from this definition's layout fields.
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
///
/// All generics have been substituted prior to HIR construction. Composite types backed by
/// [`BTreeMap`] (`Variant`, `Record`) maintain deterministic sorted key order for hashing,
/// layout calculation, and pretty-printing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum HirType {
    /// Opaque FFI raw pointer tagged with its C pointee type name (`RawPtr[T]`).
    RawPtr(String),
    /// Dynamic interface object (`dyn InterfaceName`), represented as a closure-style vtable box.
    Dyn(String),
    Int(IntKind),
    Float(FloatKind),
    Bool,
    Char,
    Str,
    Bytes,
    Vec(Box<HirType>),
    Map(Box<HirType>, Box<HirType>),
    /// Non-owning weak reference to a heap-managed value (`Weak[T]`).
    Weak(Box<HirType>),
    /// OS or concurrency resource handle (`File`, `TcpStream`, `Thread[Msg, Ret]`, `Inbox[Msg]`, `Reply[Msg]`, etc.).
    Handle(HandleKind, Box<HirType>, Box<HirType>),
    /// Explicitly boxed raw heap value (`RawVal[T]`).
    RawVal(Box<HirType>),
    /// Flat optional type `T?` (constructed via [`HirType::nullable`] to enforce `T?? == T?`).
    Nullable(Box<HirType>),
    /// First-class range type; element type is `None` only for [`RangeKind::Full`].
    Range(RangeKind, Option<Box<HirType>>),
    /// Built-in runtime reference-count statistics snapshot returned by `testing.rc_stats`.
    RcStats,
    Unit,
    /// Bottom (diverging) type for expressions such as `return`, `break`, `continue`, or `panic`.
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
    /// Returns `true` for integer and floating-point primitive types.
    pub fn is_numeric(&self) -> bool {
        matches!(self, HirType::Int(_) | HirType::Float(_))
    }

    /// Returns `true` if this type is any signed or unsigned [`IntKind`].
    pub fn is_int(&self) -> bool {
        matches!(self, HirType::Int(_))
    }

    /// Returns `true` if this type is any [`FloatKind`].
    pub fn is_float(&self) -> bool {
        matches!(self, HirType::Float(_))
    }

    /// Idempotent flat nullable constructor enforcing `T?? == T?` (`LANGUAGE.md §3.2`).
    pub fn nullable(inner: HirType) -> HirType {
        match inner {
            HirType::Nullable(_) => inner,
            other => HirType::Nullable(Box::new(other)),
        }
    }

    /// Returns `true` if `T?` uses the zero-overhead `0x0` null-pointer niche (`LANGUAGE.md §8.2`).
    ///
    /// Heap-represented handles, raw pointers, `dyn` objects, and function values (`fn_ptr == 0`)
    /// always qualify. Structural aggregates delegate to [`layout::is_boxed_type`] so only
    /// heap-boxed composites reuse the null niche, while nominal types consult their cached flag.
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

    /// Builds a 2-arm `[#Ok(ok_ty) | #ErrTag]` or `[#Ok(ok_ty) | #ErrTag(err_ty)]` structural variant.
    ///
    /// # Arguments
    ///
    /// * `ok_ty` - Payload type for the `#Ok` arm.
    /// * `err_tag` - Name of the error tag (without leading `#`).
    /// * `err_ty` - Optional payload type for the error arm; `None` creates a unit tag.
    pub fn ok_err_variant(ok_ty: HirType, err_tag: &str, err_ty: Option<HirType>) -> HirType {
        let mut arms = BTreeMap::new();
        arms.insert("Ok".to_string(), vec![ok_ty]);
        arms.insert(err_tag.to_string(), err_ty.into_iter().collect());
        HirType::Variant(arms)
    }

    /// Returns the standard `std::testing` result type `[#Ok(()) | #Fail(Str)]`.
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
                // Preserve disambiguating trailing comma for 1-tuples.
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

/// Built-in Blowfish effect tags per `LANGUAGE.md §5.2`.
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
    /// Parses a lowercase effect tag name from source syntax, returning `None` for unknown names.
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

    /// Returns the canonical lowercase source name of this effect tag.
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

/// Deterministic ordered set of inferred or declared [`EffectTag`]s on a function.
pub type EffectSet = BTreeSet<EffectTag>;

/// Dense identifier indexing a function in [`HirProgram::functions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct FnId(pub u32);

/// Dense identifier for a local variable or parameter within a single [`HirFunction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct LocalId(pub u32);

/// Compiler-known intrinsics lowered directly by `bf-ir` and `bf-codegen`.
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

/// Unary operators on typed HIR expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum HirUnaryOp {
    /// Arithmetic negation (`-x`).
    Neg,
    /// Logical boolean negation (`not x`).
    Not,
}

/// Binary arithmetic, comparison, and short-circuiting logical operators.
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
    /// Unique symbol/display name for the constant entry.
    pub name: String,
    /// Concrete type of the evaluated value (patched by [`finalize_program_layouts`]).
    pub ty: HirType,
    /// Evaluated constant payload.
    pub val: HirConstVal,
}

/// Compile-time constant value representation emitted into immortal `.rodata`.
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
    /// Non-null payload of a `T?` constant.
    Some(Box<HirConstVal>),
    Array(Vec<HirConstVal>),
    /// Repeat array constant `[elem; count]`, avoiding eager element duplication in HIR.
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
    /// Wraps a constant value in a nominal newtype or ADT shell.
    WrapNominal(Box<HirConstVal>),
}

/// Root compilation unit produced by Stage 2 monomorphization and consumed by `bf-ir`.
#[derive(Debug, Clone, Serialize)]
pub struct HirProgram {
    /// Concrete monomorphized nominal type definitions, indexed by [`HirNominalId`].
    pub type_defs: Vec<HirTypeDef>,
    /// Immortal `.rodata` constants (`header == 0`, zero runtime heap allocation).
    pub rodata_consts: Vec<HirConstEntry>,
    /// All monomorphized functions, lifted closures, and adapter thunks, indexed by [`FnId`].
    pub functions: Vec<HirFunction>,
    /// Entry-point function ID if the program defines `main`.
    pub main_fn: Option<FnId>,
    /// Isolated thunks lifted from `testing.expect_exit(code, effect fn() { ... })`.
    pub expect_exit_thunks: Vec<HirFunction>,
}

/// Typed parameter declaration on a [`HirFunction`].
#[derive(Debug, Clone, Serialize)]
pub struct HirParam {
    /// Function-local identifier referenced by [`HirExprKind::Local`] and assignment statements.
    pub id: LocalId,
    /// Source parameter name (preserved for diagnostics and pretty-printing).
    pub name: String,
    /// Whether the parameter uses in-out `mut` calling convention with caller write-back.
    pub is_mut: bool,
    /// Concrete parameter type.
    pub ty: HirType,
}

/// Foreign function ABI metadata attached to `extern` declarations and exports.
///
/// Consumed by `bf-codegen::foreign` and `bf-cli` bridge generation to select C vs. Rust
/// calling conventions and validate parameter passing modes.
#[derive(Debug, Clone, Serialize)]
pub struct ForeignSig {
    /// Linker symbol name at the foreign boundary.
    pub symbol: String,
    /// `true` when this Blowfish function is exported to foreign callers; `false` for imports.
    pub export: bool,
    /// `None` selects the C ABI; `Some(name)` selects a Rust import naming its crate or local bridge.
    pub source: Option<String>,
    /// Zero-based parameter indices passed by shared reference (disjoint from `mut` parameters).
    pub refs: Vec<usize>,
}

/// Fully typed, monomorphized function (or lifted closure / adapter thunk) in HIR.
#[derive(Debug, Clone, Serialize)]
pub struct HirFunction {
    /// Foreign import/export ABI specification when declared `extern`.
    pub foreign: Option<ForeignSig>,
    /// Dense ID matching this function's position in [`HirProgram::functions`].
    pub id: FnId,
    /// Defining module path.
    pub module: String,
    /// Internal/mangled monomorphized function name.
    pub name: String,
    /// Human-readable source name (used by `to_str` for `<fn name>` vs `<closure>`).
    pub display_name: String,
    /// Whether the function is publicly exported from its module.
    pub is_pub: bool,
    /// `true` only for root-module `test_*()` functions eligible for `bf test`.
    pub is_test: bool,
    /// `true` for lifted closure bodies and fn-value adapter thunks (pinned indirect-call ABI).
    pub is_closure: bool,
    /// Ordered types of captured values in the closure environment box (empty for captureless/normal fns).
    pub capture_tys: Vec<HirType>,
    /// Whether the function is marked `effect` (or inherits effects from its body).
    pub is_effectful: bool,
    /// Inferred/declared set of effect tags required to invoke this function.
    pub effects: EffectSet,
    /// Ordered parameter list.
    pub params: Vec<HirParam>,
    /// Concrete return type.
    pub ret_ty: HirType,
    /// Function body block.
    pub body: HirBlock,
    /// Source span covering the function declaration.
    pub span: Span,
}

/// Lexical statement sequence with an optional trailing value expression.
#[derive(Debug, Clone, Serialize)]
pub struct HirBlock {
    /// Ordered statements executed before `tail`.
    pub stmts: Vec<HirStmt>,
    /// Optional trailing expression producing the block's value; `None` yields `Unit` (unless divergent).
    pub tail: Option<Box<HirExpr>>,
    /// Resulting type of the block.
    pub ty: HirType,
    /// Source span spanning the block braces.
    pub span: Span,
}

/// Single projection step in a chained copy-on-write [`HirStmt::FieldAssign`] path.
#[derive(Debug, Clone, Serialize)]
pub enum HirFieldStep {
    /// Record or nominal-record field step.
    Field {
        name: String,
        /// Canonical layout slot index within `container_ty`.
        index: usize,
        container_ty: HirType,
        field_ty: HirType,
    },
    /// Tuple positional projection step.
    TupleIndex {
        index: usize,
        container_ty: HirType,
        elem_ty: HirType,
    },
    /// Indexed collection step (`Vec`, `Bytes`, `Map`, or fixed array).
    Index {
        index: Box<HirExpr>,
        container_ty: HirType,
        elem_ty: HirType,
    },
}

/// Typed pattern node used in `let` destructuring, `while let`, and `match` arms.
#[derive(Debug, Clone, Serialize)]
pub struct HirPattern {
    pub kind: HirPatternKind,
    /// Concrete type matched by this pattern.
    pub ty: HirType,
    pub span: Span,
}

/// Pattern forms supported by Stage 3 HIR.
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

/// Single arm of a general [`HirExprKind::Match`] expression.
#[derive(Debug, Clone, Serialize)]
pub struct HirMatchArm {
    pub pattern: HirPattern,
    /// Optional boolean guard evaluated after `pattern` matches and bindings are in scope.
    pub guard: Option<HirExpr>,
    pub body: HirExpr,
}

/// Imperative statement forms inside a [`HirBlock`].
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
    /// When `Some(id)`, the callee receives the argument as `mut` and writes the updated value back to `id`.
    pub mut_local: Option<LocalId>,
}

/// Built-in OS and concurrency resource handle kinds stored in [`HirType::Handle`].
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
    /// Returns `true` for OS resource handles that represent exclusive ownership and omit type
    /// parameters when formatted (for example, `File` rather than `File[Msg]`).
    pub fn is_exclusive(self) -> bool {
        matches!(
            self,
            Self::File | Self::TcpStream | Self::TcpListener | Self::UdpSocket | Self::ChildProcess
        )
    }
}

/// Structured concurrency operations lowered via [`CtorOp::Concurrent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ConcOp {
    /// Spawns a worker thread; `mailbox` enables an inbox channel and `fallible` returns a checked result.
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

/// OS runtime operation opcodes dispatched across the `bf-codegen` / `bf-rt` boundary.
///
/// The `#[repr(u64)]` representation lets codegen pass opcode values directly to the runtime's
/// OS dispatcher (`bf-rt::os`).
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

/// Built-in associated constructors and runtime entry points (`Vec.new`, `Bytes.from`, `Str.from_utf8`, etc.).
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

/// Read-only or consuming methods on built-in types (`Str`, `Char`, `Bytes`, `Vec`, `Map`, `Weak`, `RawVal`, arrays).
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

/// In-out `mut self` methods on built-in types (`Bytes`, `Vec`, `Map`, `RawVal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MutMethodOp {
    /// Internal paired moves used by `bf-ir::lower` during nested CoW element mutation.
    /// No user expression executes with an open slot.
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

/// Single tag arm of a [`HirExprKind::MatchVariant`] expression.
#[derive(Debug, Clone, Serialize)]
pub struct HirVariantArm {
    /// Variant tag name (without leading `#`).
    pub tag: String,
    /// Optional local binding for the arm's payload value.
    pub binding: Option<(LocalId, String, HirType)>,
    pub body: HirExpr,
}

/// Typed HIR expression node paired with its concrete [`HirType`] and source [`Span`].
#[derive(Debug, Clone, Serialize)]
pub struct HirExpr {
    pub kind: HirExprKind,
    /// Concrete monomorphized result type of evaluating this expression.
    pub ty: HirType,
    pub span: Span,
}

/// All expression forms in Stage 3 Typed HIR.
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
    /// Indirect call through a first-class function / closure value (or `dyn` object method slot).
    CallIndirect {
        /// When set, propagates in-out `mut` write-back to the target local (for `mut self` methods).
        mut_local: Option<LocalId>,
        /// `None` for a closure, `Some(0)` for metadata, or a one-based `dyn` method vtable slot.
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
    /// Calls a built-in associated constructor or OS/concurrency runtime operation.
    CtorCall {
        op: CtorOp,
        args: Vec<HirExpr>,
    },
    /// Calls a read-only or consuming built-in method.
    MethodCall {
        receiver: Box<HirExpr>,
        op: ReadMethodOp,
        args: Vec<HirExpr>,
    },
    /// Calls an in-out `mut self` built-in method on a local variable or projected place.
    MutMethodCall {
        /// Optional projection expression rooted at `target_id` when mutating a nested container field/element.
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
        /// Index into [`HirProgram::expect_exit_thunks`].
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
    /// Direct call to a statically resolved monomorphized function.
    Call {
        callee: FnId,
        callee_name: String,
        args: Vec<HirCallArg>,
    },
    /// Direct invocation of a compiler-known [`Intrinsic`].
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

/// Single literal equality arm of a [`HirExprKind::MatchScalar`] expression.
#[derive(Debug, Clone, Serialize)]
pub struct HirScalarArm {
    pub literal: HirExpr,
    pub body: HirExpr,
}

/// Finalizes all nominal type layouts in `program.type_defs` (cycle detection, `<= 32B` vs `> 32B`
/// boxing, `has_rc`, `uses_null_niche`, field offsets) and patches every embedded [`HirNominalRef`]
/// across all constants, functions, thunks, statements, expressions, and patterns.
///
/// Must be called after Stage 2 monomorphization finishes emitting types and before lowering
/// to `bf-ir` or emitting code.
pub fn finalize_program_layouts(program: &mut HirProgram) {
    layout::finalize_nominal_layouts(&mut program.type_defs);
    // Avoid traversing the entire HIR when no nominal types exist to patch.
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

/// Patches every [`HirNominalRef`] embedded in a function's signature, captures, and body.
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

/// Patches the block result type and recursively patches all statements and the optional tail expression.
fn patch_block_refs(b: &mut HirBlock, refs_map: &HashMap<HirNominalId, HirNominalRef>) {
    layout::patch_type_refs(&mut b.ty, refs_map);
    for s in &mut b.stmts {
        patch_stmt_refs(s, refs_map);
    }
    if let Some(t) = &mut b.tail {
        patch_expr_refs(t, refs_map);
    }
}

/// Recursively patches every [`HirNominalRef`] in a pattern and any narrowed/rest binding types.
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

/// Recursively patches every [`HirNominalRef`] stored in a statement's types, patterns, and subexpressions.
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

/// Recursively patches `e.ty` and every nested type, pattern, block, or subexpression in `e`.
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
        // Leaf expressions carry no nested subexpressions or secondary types beyond `e.ty`.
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

/// Formats Typed HIR deterministically for `bf dump hir [--fn glob]`.
///
/// # Arguments
///
/// * `program` - The finalized HIR program to render.
/// * `fn_filter` - Optional predicate selecting functions by name. When `Some`, nominal type
///   definitions are omitted so filtered dumps stay focused on matching functions.
///
/// # Returns
///
/// A deterministic multi-line textual representation suitable for golden tests and debugging.
pub fn format_program(program: &HirProgram, fn_filter: Option<&dyn Fn(&str) -> bool>) -> String {
    let mut out = String::new();
    // Emit type layout headers only for unfiltered full-program dumps.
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

/// Renders a [`HirBlock`] with two-space indentation at the given nesting depth.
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

/// Renders a single [`HirExpr`] including explicit type annotations on literals, casts, and binary ops.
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

/// Renders a [`HirPattern`] using resolved `name#id` bindings for deterministic HIR dumps.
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
