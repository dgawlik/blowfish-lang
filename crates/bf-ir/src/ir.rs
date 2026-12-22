//! Stage 4 Custom Perceus SSA Block-Parameter IR data structures.
//!
//! Aligns 1:1 with `LANGUAGE.md §8.3`:
//! - SSA basic blocks with typed block parameters (zero PHI nodes).
//! - Explicit `owned`/`borrowed` parameter modes inferred by the Borrow Inference pass.
//! - Multi-value returns for in-out `mut` parameters (`Call` / `Return` `mut_outs`).
//! - First-class Perceus RC & FBIP instructions (`dup`, `drop`, `is_unique`, `drop_reuse`, `alloc_reuse`).
//!
//! # Role in the Compiler Pipeline
//!
//! This module defines the shared representation consumed by every Stage 4 pass and downstream
//! backend:
//! - `lower` constructs an [`IrModule`] at [`PerceusPass::PreRc`].
//! - `borrow` infers [`ParamMode`] annotations for non-closure functions ([`PerceusPass::PostBorrow`]).
//! - `rc` inserts balanced [`IrInst::Dup`]/[`IrInst::Drop`] and weak RC ops ([`PerceusPass::PostRc`]).
//! - `fbip` expands `RawValWrite` and pairs eligible drops with allocations into linear
//!   `DropReuse`/`AllocReuse*` reuse tokens ([`PerceusPass::PostFbip`]).
//! - `verify` checks SSA integrity, dominance, types, RC balance, and linear token pairing.
//! - `pretty` formats modules for `bf dump perceus`, and `bf-codegen` lowers them to Cranelift IR.
//!
//! # Key Invariants
//!
//! - [`IrType::mem_layout`] and boxing predicates mirror `bf_hir::layout` byte-for-byte so IR
//!   offsets, RC insertion, and Cranelift codegen agree on every unboxed/boxed boundary.
//! - [`IrInst::operand_uses`] is the single source of truth for instruction-level ownership modes
//!   across borrow inference, RC insertion, and verification.

use bf_hir::layout::{HEAP_HEADER_BYTES, UNBOXED_MAX_BYTES, align_up};
use bf_hir::{ConcOp, HandleKind};
use bf_hir::{
    CtorOp, EffectSet, FloatKind, HirNominalId, HirNominalRef, IntKind, Intrinsic, MutMethodOp,
    RangeKind, ReadMethodOp,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt;

/// Dense identifier indexing into [`IrModule::type_defs`], shared with HIR.
pub type IrNominalId = HirNominalId;
/// Inline nominal type reference carrying precomputed layout flags to avoid cyclic recursion.
pub type IrNominalRef = HirNominalRef;

/// A single field within an [`IrTypeDefKind::Record`] definition with its computed byte offset.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct IrRecordField {
    /// Field name as declared in source.
    pub name: String,
    /// Lowered concrete IR type of the field.
    pub ty: IrType,
    /// Byte offset from the start of the record payload (relative to payload start for boxed records).
    pub offset: u32,
}

/// Structural body of a monomorphized nominal type definition.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub enum IrTypeDefKind {
    /// Product record with precomputed field offsets.
    Record { fields: Vec<IrRecordField> },
    /// Tagged algebraic data type whose arms are stored in canonical sorted tag order.
    Adt { arms: BTreeMap<String, Vec<IrType>> },
    /// Single-field nominal wrapper around `inner`.
    Newtype { inner: IrType },
}

/// Complete lowered metadata and layout description for a monomorphized nominal type.
///
/// Stored in [`IrModule::type_defs`] and referenced via [`IrNominalId`]. Precomputed flags mirror
/// `bf_hir::layout` so downstream passes never recurse into self-referential definitions.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct IrTypeDef {
    /// Whether this type follows C ABI layout rules (bypassing Perceus headers when embedded).
    pub repr_c: bool,
    /// Unique index of this definition inside [`IrModule::type_defs`].
    pub id: IrNominalId,
    /// Defining module path.
    pub module: String,
    /// Monomorphized type name.
    pub name: String,
    /// Whether internal fields/arms are encapsulated as an `opaque type`.
    pub is_opaque: bool,
    /// Whether the type definition participates in a layout cycle (forces heap boxing).
    pub is_recursive: bool,
    /// Whether values are Perceus-boxed on the heap (`[ header: i64 | payload ]`).
    pub is_boxed: bool,
    /// Whether values own or transitively contain Perceus RC handles requiring `dup`/`drop`.
    pub has_rc: bool,
    /// Whether `T?` encodes `None` as the zero-overhead `0x0` null pointer.
    pub uses_null_niche: bool,
    /// Inline representation size in bytes (`8` when heap-boxed).
    pub size: u32,
    /// Inline representation alignment in bytes (`8` when heap-boxed).
    pub align: u32,
    /// Total heap allocation size in bytes including header and trailing alignment padding (when boxed).
    pub alloc_size: u32,
    /// Byte offset from the heap object header to the start of the payload (when boxed).
    pub payload_offset: u32,
    /// Record, ADT, or newtype definition body.
    pub kind: IrTypeDefKind,
}

/// Dense function-local SSA value identifier formatted as `%v<n>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct ValueId(pub u32);

impl fmt::Display for ValueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%v{}", self.0)
    }
}

/// Dense function-local basic block identifier formatted as `bb<n>`.
///
/// The entry block of every valid [`IrFunction`] is `bb0` (`BlockId(0)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct BlockId(pub u32);

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

/// Interned UTF-8 string index into [`IrModule::string_table`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct StringId(pub u32);

/// Interned byte-literal index into [`IrModule::bytes_table`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct BytesId(pub u32);

/// Selected Stage 4 Perceus IR pass for `bf dump perceus --pass=...` (`RUNTIME.md §6.2`).
///
/// Variants are ordered sequentially along the lowering pipeline so comparisons such as
/// `pass >= PerceusPass::PostRc` select cumulative transformations and verification rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum PerceusPass {
    /// Initial SSA IR directly after HIR lowering, before borrow inference or RC insertion.
    PreRc,
    /// After borrow inference has annotated non-closure function parameters as `Owned` or `Borrowed`.
    PostBorrow,
    /// After Perceus RC insertion has emitted balanced `dup`/`drop` and weak RC operations.
    PostRc,
    /// Final IR after FBIP reuse optimization has expanded `RawValWrite` and paired reuse tokens.
    PostFbip,
}

impl PerceusPass {
    /// Parses a CLI pass name (`"pre-rc"`, `"post-borrow"`, `"post-rc"`, `"post-fbip"`).
    ///
    /// # Returns
    ///
    /// `Some(pass)` for recognized pass names, or `None` otherwise.
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "pre-rc" => Some(PerceusPass::PreRc),
            "post-borrow" => Some(PerceusPass::PostBorrow),
            "post-rc" => Some(PerceusPass::PostRc),
            "post-fbip" => Some(PerceusPass::PostFbip),
            _ => None,
        }
    }

    /// Returns the canonical kebab-case CLI name for this pass.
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
///
/// Governs who is responsible for balancing strong reference counts across a call or instruction
/// boundary:
/// - `Owned`: ownership transfers from caller/operand to callee/instruction, which must consume or
///   drop the value.
/// - `Borrowed`: caller retains ownership; callee/instruction may inspect the value (or `dup` it
///   to retain its own copy) but must never drop it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum ParamMode {
    /// Caller transfers ownership; callee must consume, return, or drop the value.
    Owned,
    /// Caller retains ownership; callee borrows the value read-only without dropping it.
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
///
/// All generics have already been monomorphized in Stage 3 HIR. Nominal types carry precomputed
/// layout flags inside [`IrNominalRef`] so queries like [`IrType::mem_layout`] and
/// [`IrType::is_rc`] remain O(1) on recursive types.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
pub enum IrType {
    /// Opaque non-RC foreign raw pointer (`RawPtr[T]`).
    RawPtr(String),
    /// Dynamic trait/interface fat pointer (`{ env_ptr, vtable_ptr }`).
    Dyn(String),
    /// Fixed-width signed or unsigned integer primitive.
    Int(IntKind),
    /// IEEE-754 floating-point primitive (`f32` or `f64`).
    Float(FloatKind),
    /// 1-byte boolean value.
    Bool,
    /// 4-byte Unicode scalar value.
    Char,
    /// Perceus RC `Str` pointer (`[ header: i64 | cap | len | utf8... ]`).
    Str,
    /// 24-byte `Bytes` view `{ buf: ptr, offset: usize, len: usize }`.
    Bytes,
    /// Perceus RC `Vec[T]` pointer.
    Vec(Box<IrType>),
    /// Perceus RC `Map[K, V]` pointer.
    Map(Box<IrType>, Box<IrType>),
    /// One weak handle plus any slice or dispatch words from the target.
    Weak(Box<IrType>),
    /// Concurrency or runtime handle (such as threads, channels, or exclusive handles).
    Handle(HandleKind, Box<IrType>, Box<IrType>),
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
    /// Zero-sized unit value.
    Unit,
    /// Uninhabited diverging type (bottom type).
    Never,
    /// Multi-field checked downcast result `[#Ok(T) | #Overflow]` (preserved for Sprint 1 goldens).
    CheckedOverflow(Box<IrType>),
    /// General structural `#Tag` variant (`BTreeMap<tag_name, payload_types>`).
    Variant(BTreeMap<String, Vec<IrType>>),
    /// Structural anonymous record (`BTreeMap<field_name, field_ty>`).
    Record(BTreeMap<String, IrType>),
    /// Positional product tuple `(A, B, ...)`.
    Tuple(Vec<IrType>),
    /// Fixed-size array `[T; N]`.
    Array(Box<IrType>, usize),
    /// Concrete monomorphized nominal `type` or `opaque type` with precomputed inline layout flags.
    Nominal(IrNominalRef),
    /// Linear FBIP reuse token produced by `drop_reuse` and consumed by `alloc_reuse*`.
    ReuseToken(Box<IrType>),
    /// First-class function / closure value (`{ fn_ptr, env_ptr }`, `fn_ptr == 0` null niche).
    Fn {
        params: Vec<IrType>,
        ret: Box<IrType>,
    },
    /// Non-RC raw environment pointer passed as hidden param 0 to lifted closures/thunks.
    ClosureEnv,
}

/// Byte size of `BfClosureEnvHeader { header: i64, env_ops: *const TypeOps, name_str: *mut BfBufHeader }`.
pub const CLOSURE_ENV_HEADER_BYTES: usize = 24;

/// Computes `(capture_offsets, max_align, alloc_size)` for a closure environment box.
///
/// Captures are laid out sequentially immediately after [`CLOSURE_ENV_HEADER_BYTES`], with each
/// capture aligned to its natural alignment from [`IrType::mem_layout`].
///
/// # Arguments
///
/// * `captures` - Types of the values captured by the closure in declaration order.
///
/// # Returns
///
/// A tuple `(offsets, max_align, alloc_size)` where `offsets[i]` is the byte offset of capture `i`
/// from the start of the environment allocation, `max_align` is the maximum alignment (at least 8),
/// and `alloc_size` is the total allocation size rounded up to `max_align`.
pub fn compute_closure_env_layout(captures: &[IrType]) -> (Vec<usize>, usize, usize) {
    let mut offsets = Vec::with_capacity(captures.len());
    let mut cur = CLOSURE_ENV_HEADER_BYTES;
    let mut max_align = 8usize;
    for cty in captures {
        let (sz, al) = cty.mem_layout();
        let al = al.max(1);
        cur = align_up(cur, al);
        offsets.push(cur);
        cur += sz;
        max_align = max_align.max(al);
    }
    let alloc_size = align_up(cur, max_align.max(8));
    (offsets, max_align, alloc_size)
}

impl IrType {
    /// Returns `true` if this type is a signed or unsigned integer primitive.
    pub fn is_int(&self) -> bool {
        matches!(self, IrType::Int(_))
    }

    /// Returns `true` if this type is a floating-point primitive (`f32` or `f64`).
    pub fn is_float(&self) -> bool {
        matches!(self, IrType::Float(_))
    }

    /// Returns `true` if this type is an integer or floating-point numeric primitive.
    pub fn is_numeric(&self) -> bool {
        matches!(self, IrType::Int(_) | IrType::Float(_))
    }

    /// Canonical `(size, align)` in memory, matching `bf_hir::layout::mem_layout` byte-for-byte.
    ///
    /// Aggregates exceeding [`UNBOXED_MAX_BYTES`] decay to an 8-byte aligned heap pointer `(8, 8)`.
    pub fn mem_layout(&self) -> (usize, usize) {
        match self {
            IrType::Int(k) => {
                let sz = (k.bit_width() / 8) as usize;
                (sz, sz)
            }
            IrType::Float(FloatKind::F32) => (4, 4),
            IrType::Float(FloatKind::F64) => (8, 8),
            IrType::Bool => (1, 1),
            IrType::Char => (4, 4),
            IrType::Str
            | IrType::Vec(_)
            | IrType::Map(_, _)
            | IrType::RawVal(_)
            | IrType::ReuseToken(_)
            | IrType::RawPtr(_)
            | IrType::ClosureEnv => (8, 8),
            // Fat pointers: `{ env_ptr, vtable_ptr }` for `Dyn`, `{ fn_ptr, env_ptr }` for `Fn`.
            IrType::Dyn(_) | IrType::Fn { .. } => (16, 8),
            IrType::Handle(..) => (8, 8),
            // Weak handles mirror the target word layout so extra slice/vtable words stay intact.
            IrType::Weak(target) => target.mem_layout(),
            IrType::Bytes => (24, 8),
            IrType::RcStats => (48, 8),
            IrType::RcRawSnapshot => (56, 8),
            IrType::Unit | IrType::Never => (0, 1),
            IrType::Nominal(n) => (n.size as usize, n.align as usize),
            IrType::Nullable(inner) => {
                let (isz, ialign) = inner.mem_layout();
                if inner.uses_null_niche() {
                    (isz, ialign)
                } else {
                    let val_off = align_up(1, ialign);
                    let sz = align_up(val_off + isz, ialign);
                    (sz, ialign.max(1))
                }
            }
            IrType::Range(kind, elem) => {
                let (esz, ealign) = elem.as_deref().map(IrType::mem_layout).unwrap_or((0, 1));
                match kind {
                    RangeKind::Full => (0, 1),
                    RangeKind::From | RangeKind::To | RangeKind::ToInclusive => (esz, ealign),
                    RangeKind::HalfOpen | RangeKind::Inclusive => (esz * 2, ealign),
                }
            }
            IrType::CheckedOverflow(inner) => {
                let (isz, ialign) = inner.mem_layout();
                let off = align_up(1, ialign);
                (align_up(off + isz, ialign), ialign.max(1))
            }
            IrType::Record(fields) => {
                let (psize, palign, is_boxed) = Self::composite_payload_metrics(fields.values());
                if is_boxed { (8, 8) } else { (psize, palign) }
            }
            IrType::Tuple(elems) => {
                let (psize, palign, is_boxed) = Self::composite_payload_metrics(elems.iter());
                if is_boxed { (8, 8) } else { (psize, palign) }
            }
            IrType::Array(elem, len) => {
                let (esz, ealign) = elem.mem_layout();
                let stride = align_up(esz, ealign.max(1));
                let total = stride * (*len);
                if total > UNBOXED_MAX_BYTES {
                    (8, 8)
                } else {
                    (total, ealign.max(1))
                }
            }
            IrType::Variant(arms) => {
                let (usize_b, ualign, is_boxed) = Self::variant_unboxed_metrics(arms);
                if is_boxed { (8, 8) } else { (usize_b, ualign) }
            }
        }
    }

    /// Computes `(payload_size, max_align, is_boxed)` for an ordered sequence of aggregate fields.
    fn composite_payload_metrics<'a, I: Iterator<Item = &'a IrType>>(
        fields: I,
    ) -> (usize, usize, bool) {
        let mut cur = 0usize;
        let mut max_align = 1usize;
        for f in fields {
            let (sz, al) = f.mem_layout();
            let al = al.max(1);
            cur = align_up(cur, al);
            cur += sz;
            max_align = max_align.max(al);
        }
        let payload_size = align_up(cur, max_align);
        (payload_size, max_align, payload_size > UNBOXED_MAX_BYTES)
    }

    /// Computes `(unboxed_size, unboxed_align, is_boxed)` for a structural tagged variant.
    ///
    /// Unboxed variants reserve a 1-byte tag before the aligned payload and always align to at
    /// least 8 bytes to match `bf_hir::layout::compute_variant_layout`.
    fn variant_unboxed_metrics(arms: &BTreeMap<String, Vec<IrType>>) -> (usize, usize, bool) {
        let mut max_payload_size = 0usize;
        let mut max_payload_align = 1usize;
        for payloads in arms.values() {
            let mut cur = 0usize;
            let mut arm_align = 1usize;
            for p in payloads {
                let (sz, al) = p.mem_layout();
                let al = al.max(1);
                cur = align_up(cur, al);
                cur += sz;
                arm_align = arm_align.max(al);
            }
            let arm_size = align_up(cur, arm_align);
            max_payload_size = max_payload_size.max(arm_size);
            max_payload_align = max_payload_align.max(arm_align);
        }
        let unboxed_align = max_payload_align.max(8);
        let tag_payload_offset = align_up(1, unboxed_align);
        let unboxed_size = align_up(tag_payload_offset + max_payload_size, unboxed_align);
        (unboxed_size, unboxed_align, unboxed_size > UNBOXED_MAX_BYTES)
    }

    /// Returns `true` if this composite/nominal type is heap-boxed (`[ header: i64 | payload ]`).
    pub fn is_boxed(&self) -> bool {
        match self {
            IrType::Nominal(n) => n.is_boxed,
            IrType::Record(fields) => Self::composite_payload_metrics(fields.values()).2,
            IrType::Tuple(elems) => Self::composite_payload_metrics(elems.iter()).2,
            IrType::Array(elem, len) => {
                let (esz, ealign) = elem.mem_layout();
                align_up(esz, ealign.max(1)) * (*len) > UNBOXED_MAX_BYTES
            }
            IrType::Variant(arms) => Self::variant_unboxed_metrics(arms).2,
            _ => false,
        }
    }

    /// Returns `(payload_offset, alloc_size)` for a boxed composite, variant, or nominal type.
    ///
    /// For non-boxed/other types, returns `(0, 0)`. Allocation sizes are rounded up to an 8-byte
    /// boundary after accounting for [`HEAP_HEADER_BYTES`] (and the 1-byte discriminant for variants).
    pub fn boxed_alloc_metrics(&self, type_defs: &[IrTypeDef]) -> (usize, usize) {
        match self {
            IrType::Nominal(n) => {
                let d = &type_defs[n.id.0 as usize];
                (d.payload_offset as usize, d.alloc_size as usize)
            }
            IrType::Record(fields) => {
                let (psize, palign, _) = Self::composite_payload_metrics(fields.values());
                let po = align_up(HEAP_HEADER_BYTES, palign);
                (po, align_up(po + psize, 8))
            }
            IrType::Tuple(elems) => {
                let (psize, palign, _) = Self::composite_payload_metrics(elems.iter());
                let po = align_up(HEAP_HEADER_BYTES, palign);
                (po, align_up(po + psize, 8))
            }
            IrType::Array(elem, len) => {
                let (esz, ealign) = elem.mem_layout();
                let stride = align_up(esz, ealign.max(1));
                let po = align_up(HEAP_HEADER_BYTES, ealign.max(1));
                (po, align_up(po + stride * (*len), 8))
            }
            IrType::Variant(arms) => {
                let mut max_psize = 0usize;
                let mut max_palign = 1usize;
                for payloads in arms.values() {
                    let mut cur = 0usize;
                    let mut aa = 1usize;
                    for p in payloads {
                        let (sz, al) = p.mem_layout();
                        let al = al.max(1);
                        cur = align_up(cur, al);
                        cur += sz;
                        aa = aa.max(al);
                    }
                    max_psize = max_psize.max(align_up(cur, aa));
                    max_palign = max_palign.max(aa);
                }
                // Boxed variants store their 1-byte tag right after the Perceus header.
                let po = align_up(HEAP_HEADER_BYTES + 1, max_palign.max(8));
                (po, align_up(po + max_psize, 8))
            }
            _ => (0, 0),
        }
    }

    /// Returns `true` if this type owns or transitively contains a Perceus RC heap handle
    /// requiring `dup`/`drop` management.
    ///
    /// Note that `Bytes` owns an underlying RC buffer handle, `Dyn`/`Fn` may carry a heap
    /// environment pointer, and any heap-boxed composite requires RC management even when its
    /// fields are plain scalars.
    pub fn is_rc(&self) -> bool {
        match self {
            IrType::Str
            | IrType::Bytes
            | IrType::Vec(_)
            | IrType::Map(_, _)
            | IrType::Handle(..)
            | IrType::Weak(_)
            | IrType::RawVal(_)
            | IrType::Dyn(_)
            | IrType::Fn { .. } => true,
            IrType::Nominal(n) => n.has_rc,
            IrType::Nullable(inner) | IrType::CheckedOverflow(inner) => inner.is_rc(),
            IrType::Variant(arms) => {
                self.is_boxed() || arms.values().any(|ps| ps.iter().any(IrType::is_rc))
            }
            IrType::Record(fields) => self.is_boxed() || fields.values().any(IrType::is_rc),
            IrType::Tuple(elems) => self.is_boxed() || elems.iter().any(IrType::is_rc),
            // Zero-length arrays hold no elements and therefore never carry element RC handles.
            IrType::Array(elem, len) => self.is_boxed() || (*len > 0 && elem.is_rc()),
            IrType::Int(_)
            | IrType::Float(_)
            | IrType::Bool
            | IrType::Char
            | IrType::Range(_, _)
            | IrType::RcStats
            | IrType::RcRawSnapshot
            | IrType::Unit
            | IrType::Never
            | IrType::ReuseToken(_)
            | IrType::RawPtr(_)
            | IrType::ClosureEnv => false,
        }
    }

    /// Returns true if `T?` uses the zero-overhead `0x0` null-pointer niche (`LANGUAGE.md §8.2`).
    pub fn uses_null_niche(&self) -> bool {
        match self {
            IrType::RawPtr(_) => true,
            IrType::Str
            | IrType::Bytes
            | IrType::Vec(_)
            | IrType::Map(_, _)
            | IrType::Handle(..)
            | IrType::Weak(_)
            | IrType::RawVal(_)
            | IrType::Dyn(_)
            | IrType::Fn { .. } => true,
            IrType::Nominal(n) => n.uses_null_niche,
            IrType::Record(_)
            | IrType::Tuple(_)
            | IrType::Array(_, _)
            | IrType::Variant(_) => self.is_boxed(),
            _ => false,
        }
    }

    /// Returns true if this type carries a runtime value (as opposed to zero-sized `Unit`/`Never`/`RangeFull`).
    pub fn has_runtime_repr(&self) -> bool {
        match self {
            IrType::Unit | IrType::Never | IrType::Range(RangeKind::Full, _) => false,
            IrType::Record(_) | IrType::Tuple(_) | IrType::Array(_, _) | IrType::Nominal(_) => {
                self.mem_layout().0 > 0
            }
            _ => true,
        }
    }

    /// Returns the sorted canonical index of a variant tag name.
    ///
    /// Returns `None` if `self` is not an [`IrType::Variant`] or does not contain `tag`.
    pub fn variant_tag_index(&self, tag: &str) -> Option<u8> {
        if let IrType::Variant(arms) = self {
            arms.keys().position(|k| k == tag).map(|i| i as u8)
        } else {
            None
        }
    }

    /// Returns the sorted canonical index of a tag on either a structural `Variant` or nominal `Adt`.
    ///
    /// Returns `None` if `self` is neither a structural variant nor a nominal ADT, or if `tag` is absent.
    pub fn variant_or_adt_tag_index(&self, tag: &str, type_defs: &[IrTypeDef]) -> Option<u8> {
        match self {
            IrType::Variant(arms) => arms.keys().position(|k| k == tag).map(|i| i as u8),
            IrType::Nominal(n) => match &type_defs[n.id.0 as usize].kind {
                IrTypeDefKind::Adt { arms } => arms.keys().position(|k| k == tag).map(|i| i as u8),
                _ => None,
            },
            _ => None,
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
            IrType::Handle(HandleKind::Thread, msg, ret) => write!(f, "Thread[{msg}, {ret}]"),
            IrType::Handle(kind, ..) if kind.is_exclusive() => write!(f, "{kind:?}"),
            IrType::Handle(kind, msg, _) => write!(f, "{kind:?}[{msg}]"),
            IrType::Weak(elem) => write!(f, "weak<{elem}>"),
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
                for (i, (tag, ps)) in arms.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "#{tag}")?;
                    if !ps.is_empty() {
                        f.write_str("(")?;
                        for (j, pt) in ps.iter().enumerate() {
                            if j > 0 {
                                f.write_str(", ")?;
                            }
                            write!(f, "{pt}")?;
                        }
                        f.write_str(")")?;
                    }
                }
                f.write_str("]")
            }
            IrType::Record(fields) => {
                f.write_str("{")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                f.write_str("}")
            }
            IrType::Tuple(elems) => {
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
            IrType::Array(elem, len) => write!(f, "[{elem}; {len}]"),
            IrType::Nominal(n) => write!(f, "nom#{}", n.id.0),
            IrType::ReuseToken(inner) => write!(f, "reuse_tok<{inner}>"),
            IrType::Dyn(name) => write!(f, "dyn {name}"),
            IrType::Fn { params, ret } => {
                f.write_str("fn(")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{p}")?;
                }
                write!(f, ") -> {ret}")
            }
            IrType::RawPtr(n) => write!(f, "RawPtr[{n}]"),
            IrType::ClosureEnv => f.write_str("closure_env"),
        }
    }
}

/// Unary arithmetic or logical operator in [`IrInst::Unary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrUnaryOp {
    /// Numeric negation (`-x`).
    Neg,
    /// Boolean or bitwise negation (`!x`).
    Not,
}

/// Binary arithmetic operator in [`IrInst::Binary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrBinOp {
    /// Addition (`+`).
    Add,
    /// Subtraction (`-`).
    Sub,
    /// Multiplication (`*`).
    Mul,
    /// Division (`/`).
    Div,
    /// Remainder (`%`).
    Rem,
}

/// Relational comparison operator in [`IrInst::Cmp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrCmpOp {
    /// Equality (`==`).
    Eq,
    /// Inequality (`!=`).
    Ne,
    /// Less than (`<`).
    Lt,
    /// Less than or equal (`<=`).
    Le,
    /// Greater than (`>`).
    Gt,
    /// Greater than or equal (`>=`).
    Ge,
}

/// Formal parameter descriptor on an [`IrFunction`].
#[derive(Debug, Clone, Serialize)]
pub struct IrParam {
    /// SSA value bound in the entry block (`bb0`).
    pub value: ValueId,
    /// Perceus ownership convention inferred by borrow inference (or pinned for closures).
    pub mode: ParamMode,
    /// Whether this parameter is an in-out `mut` parameter returned via `mut_outs`.
    pub is_mut: bool,
    /// Concrete parameter type.
    pub ty: IrType,
}

/// Immutable `.rodata` constant entry stored in [`IrModule::const_table`].
#[derive(Debug, Clone, Serialize)]
pub struct IrConstEntry {
    /// Constant symbol name.
    pub name: String,
    /// Lowered IR type of the constant.
    pub ty: IrType,
    /// Compile-time constant payload.
    pub val: bf_hir::HirConstVal,
}

/// Complete Stage 4 Perceus IR compilation unit lowered from an HIR program.
#[derive(Debug, Clone, Serialize)]
pub struct IrModule {
    /// All monomorphized nominal type definitions, indexed by [`IrNominalId`].
    pub type_defs: Vec<IrTypeDef>,
    /// Immortal `.rodata` `const` entries (`header == 0`, zero runtime heap allocation).
    pub const_table: Vec<IrConstEntry>,
    /// All functions in the module, including lifted closures, adapters, and test thunks.
    pub functions: Vec<IrFunction>,
    /// Index into `functions` for the program entry point, if present.
    pub main_fn: Option<usize>,
    /// Indices into `functions` for lifted `testing.expect_exit` thunks.
    pub expect_exit_thunks: Vec<usize>,
    /// Interned UTF-8 string literals indexed by [`StringId`].
    pub string_table: Vec<String>,
    /// Interned byte literals indexed by [`BytesId`].
    pub bytes_table: Vec<Vec<u8>>,
}

/// A single lowered function in SSA basic-block form with Perceus parameter modes.
#[derive(Debug, Clone, Serialize)]
pub struct IrFunction {
    /// Foreign ABI signature when this entry represents an imported external function.
    pub foreign: Option<bf_hir::ForeignSig>,
    /// Owning module path.
    pub module: String,
    /// Lowered function name.
    pub name: String,
    /// Whether this function is a unit test entry point.
    pub is_test: bool,
    /// When true, parameter modes are pinned to the canonical indirect-call ABI (`Owned` RC params,
    /// `Borrowed` hidden `%env: ClosureEnv` param 0).
    pub is_closure: bool,
    /// Types of values captured in this closure's heap environment box (empty for non-closures).
    pub capture_tys: Vec<IrType>,
    /// Formal parameters bound in entry block `bb0`.
    pub params: Vec<IrParam>,
    /// Indices into `params` for in-out `mut` parameters returned alongside `ret_ty`.
    pub mut_param_indices: Vec<usize>,
    /// Primary return value type.
    pub ret_ty: IrType,
    /// Whether the function may perform observable effects.
    pub is_effectful: bool,
    /// Inferred concrete effect set propagated from HIR.
    pub effects: EffectSet,
    /// Basic blocks comprising the function CFG (`blocks[0]` is entry `bb0`).
    pub blocks: Vec<IrBlock>,
}

/// An SSA basic block with typed block parameters (replacing PHI nodes) and a single terminator.
#[derive(Debug, Clone, Serialize)]
pub struct IrBlock {
    /// Block identifier matching its index in [`IrFunction::blocks`].
    pub id: BlockId,
    /// Typed SSA parameters populated by predecessor terminators on incoming edges.
    pub params: Vec<(ValueId, IrType)>,
    /// Straight-line instructions executed sequentially before `terminator`.
    pub insts: Vec<IrInst>,
    /// Control-flow transfer ending this block.
    pub terminator: IrTerminator,
}

/// Primitive SSA instruction set for Stage 4 Perceus IR.
///
/// Covers constants, concurrency/shared-RC transitions, weak references, Perceus RC and FBIP reuse
/// primitives, aggregate construction/projection, closures and dynamic dispatch, runtime container
/// operations, testing primitives, arithmetic/comparisons/casts, and direct/intrinsic calls.
#[derive(Debug, Clone, Serialize)]
pub enum IrInst {
    /// Transitions a value's reachable heap graph to shared atomic RC mode before cross-thread transfer.
    MarkShared {
        val: ValueId,
        ty: IrType,
    },
    /// Allocates a one-shot reply channel paired with `worker`, defining both `dst` and the waiter token (`usize`).
    ReplyNew {
        dst: ValueId,
        waiter: ValueId,
        worker: ValueId,
        ty: IrType,
    },
    /// Materializes a signed integer constant of type `ty`.
    ConstInt {
        dst: ValueId,
        ty: IrType,
        val: i128,
    },
    /// Materializes an unsigned integer constant of type `ty`.
    ConstUint {
        dst: ValueId,
        ty: IrType,
        val: u128,
    },
    /// Materializes a floating-point constant of type `ty`.
    ConstFloat {
        dst: ValueId,
        ty: IrType,
        val: f64,
    },
    /// Materializes a boolean constant.
    ConstBool {
        dst: ValueId,
        val: bool,
    },
    /// Materializes a Unicode scalar (`char`) constant.
    ConstChar {
        dst: ValueId,
        val: char,
    },
    /// Loads an interned UTF-8 string literal from [`IrModule::string_table`].
    ConstStr {
        dst: ValueId,
        str_id: StringId,
    },
    /// Loads an interned byte-slice literal from [`IrModule::bytes_table`].
    ConstBytes {
        dst: ValueId,
        bytes_id: BytesId,
    },
    /// Loads an immortal `.rodata` constant entry (`header == 0`).
    ConstData {
        dst: ValueId,
        const_id: usize,
        ty: IrType,
    },
    /// Materializes the null value of `Nullable(inner_ty)`.
    ConstNull {
        dst: ValueId,
        inner_ty: IrType,
    },
    /// Materializes the zero-sized `Unit` value.
    ConstUnit {
        dst: ValueId,
    },
    /// Only the first word is managed. Remaining words preserve a view or vtable.
    WeakNew {
        dst: ValueId,
        val: ValueId,
        target: IrType,
    },
    /// Attempts to upgrade a weak handle to `Nullable(target)`, zeroing trailing words on failure.
    WeakUpgrade {
        dst: ValueId,
        val: ValueId,
        target: IrType,
    },
    /// Tests whether the heap object backing a weak handle is still alive.
    WeakIsAlive {
        dst: ValueId,
        val: ValueId,
    },
    /// Increments the weak reference count on `val`'s managed handle word.
    WeakDup {
        val: ValueId,
        ty: IrType,
    },
    /// Decrements the weak reference count on `val`'s managed handle word.
    WeakDrop {
        val: ValueId,
        ty: IrType,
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
    ///
    /// When `observer_write` is `true` (emitted only when lowering `MutMethodOp::RawValWrite`),
    /// runtime codegen calls `rawval_write_prepare` so an observed thread-local strong-unique cell
    /// may be reused in place without leaking weak observers to unrelated allocations.
    DropReuse {
        observer_write: bool,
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
    /// Wraps `val` into a non-null `Nullable(inner_ty)` value.
    MakeSome {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    /// Tests whether a `Nullable(inner_ty)` value is present (`Some`).
    NullableIsSome {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    /// Extracts the inner value from a `Nullable(inner_ty)` known to be present.
    NullableUnwrap {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    /// Constructs a range value from optional `start` and `end` bounds according to `kind`.
    MakeRange {
        dst: ValueId,
        kind: RangeKind,
        elem_ty: Option<IrType>,
        start: Option<ValueId>,
        end: Option<ValueId>,
    },
    /// Extracts the lower bound from a range value.
    RangeStart {
        dst: ValueId,
        kind: RangeKind,
        elem_ty: IrType,
        range: ValueId,
    },
    /// Extracts the upper bound from a range value.
    RangeEnd {
        dst: ValueId,
        kind: RangeKind,
        elem_ty: IrType,
        range: ValueId,
    },
    /// Constructs an unboxed structural variant or nominal ADT with canonical tag index `tag_idx`.
    MakeVariant {
        dst: ValueId,
        ty: IrType,
        tag_idx: u8,
        payloads: Vec<(ValueId, IrType)>,
    },
    /// Perceus-boxed variant or nominal ADT heap allocation (`> 32B` or recursive; FBIP-eligible).
    AllocBoxedVariant {
        dst: ValueId,
        ty: IrType,
        tag_idx: u8,
        payloads: Vec<(ValueId, IrType)>,
    },
    /// Perceus FBIP `alloc_reuse_variant`: reuses `%token` in-place when non-null, else `bf_alloc`.
    AllocReuseVariant {
        dst: ValueId,
        token: ValueId,
        ty: IrType,
        tag_idx: u8,
        payloads: Vec<(ValueId, IrType)>,
    },
    /// Reads the `u8` canonical tag discriminant from a variant or nominal ADT.
    VariantTag {
        dst: ValueId,
        ty: IrType,
        val: ValueId,
    },
    /// Reads payload slot `payload_idx` of arm `tag_idx` from a variant or nominal ADT (returns owned).
    VariantPayload {
        dst: ValueId,
        variant_ty: IrType,
        tag_idx: u8,
        payload_idx: usize,
        payload_ty: IrType,
        val: ValueId,
    },
    /// Unboxed structural or nominal record construction (`<= 32B`, non-recursive).
    MakeRecord {
        dst: ValueId,
        ty: IrType,
        fields: Vec<(ValueId, IrType)>,
    },
    /// Perceus-boxed structural or nominal record heap allocation (`> 32B` or recursive; FBIP-eligible).
    AllocBoxedRecord {
        dst: ValueId,
        ty: IrType,
        fields: Vec<(ValueId, IrType)>,
    },
    /// Perceus FBIP `alloc_reuse_record`: reuses `%token` in-place when non-null, else `bf_alloc`.
    AllocReuseRecord {
        dst: ValueId,
        token: ValueId,
        ty: IrType,
        fields: Vec<(ValueId, IrType)>,
    },
    /// Reads field `field_idx` from a structural or nominal record (boxed or unboxed), returning an owned value.
    RecordField {
        dst: ValueId,
        val: ValueId,
        container_ty: IrType,
        field_idx: usize,
        field_ty: IrType,
    },
    /// Constructs a positional tuple (unboxed `<= 32B` or Perceus-boxed `> 32B`).
    MakeTuple {
        dst: ValueId,
        ty: IrType,
        elems: Vec<(ValueId, IrType)>,
    },
    /// Reads element `index` from a tuple (boxed or unboxed), returning an owned value.
    TupleField {
        dst: ValueId,
        val: ValueId,
        container_ty: IrType,
        index: usize,
        elem_ty: IrType,
    },
    /// Constructs a fixed-size array `[T; N]` (unboxed `<= 32B` or Perceus-boxed `> 32B`).
    MakeArray {
        dst: ValueId,
        ty: IrType,
        elem_ty: IrType,
        elems: Vec<ValueId>,
    },
    /// Constructs a fixed-size repeat array `[val; N]` (consumes `elem`, dups for slots `1..N`).
    MakeArrayRepeat {
        dst: ValueId,
        ty: IrType,
        elem_ty: IrType,
        elem: ValueId,
        count: usize,
    },
    /// Extracts a fixed-size suffix slice `[start .. start + dst_len]` from `[T; N]`.
    ArraySlice {
        dst: ValueId,
        val: ValueId,
        src_ty: IrType,
        start: usize,
        dst_ty: IrType,
    },
    /// Constructs a closure value `{ fn_ptr, env_ptr }` capturing values by owned Perceus snapshot.
    ///
    /// When `vtable` is `Some((type_id, method_fn_indices))`, codegen instead emits a `Dyn` fat
    /// pointer `{ env_ptr, vtable_ptr }` referencing the generated method dispatch table.
    MakeClosure {
        vtable: Option<(usize, Vec<usize>)>,
        dst: ValueId,
        ty: IrType,
        fn_idx: usize,
        captures: Vec<(ValueId, IrType)>,
    },
    /// Constructs a first-class named function value `{ adapter_fn_ptr, rodata_name_meta_ptr }`.
    FnValue {
        dst: ValueId,
        ty: IrType,
        fn_idx: usize,
        name_str_id: StringId,
    },
    /// Loads captured value `index` at byte `offset` from closure `%env` (dups if RC).
    LoadCapture {
        dst: ValueId,
        env: ValueId,
        index: usize,
        offset: usize,
        ty: IrType,
    },
    /// Indirect call through a first-class function/closure value (`callee` borrowed, `args` owned).
    ///
    /// When `slot` is `Some(index)`, `callee` is a `Dyn` fat pointer `{ env_ptr, vtable_ptr }` and
    /// dispatch loads entry `index` (byte offset `index * 8`) from the vtable; `slot == Some(0)`
    /// reads the slot-0 metadata word directly without invoking a function. When `mut_out` is
    /// `Some`, the callee returns an updated receiver/value alongside `ret_ty`.
    CallIndirect {
        mut_out: Option<(ValueId, IrType)>,
        slot: Option<usize>,
        dst: ValueId,
        callee: ValueId,
        callee_ty: IrType,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
    /// Reads constant-index element `index` from `[T; N]` (boxed or unboxed), returning an owned value.
    ArrayElem {
        dst: ValueId,
        val: ValueId,
        arr_ty: IrType,
        index: usize,
        elem_ty: IrType,
    },
    /// Wraps an inner value into a nominal newtype or nominal ADT (consumes `val`).
    WrapNominal {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    /// Unwraps a nominal newtype or nominal ADT (borrows `val`, returns owned inner value).
    UnwrapNominal {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    /// Concatenates two borrowed `Str` values into a new owned `Str`.
    StrConcat {
        dst: ValueId,
        lhs: ValueId,
        rhs: ValueId,
    },
    /// Formats a value of type `ty` into a newly allocated `Str`.
    ToStr {
        dst: ValueId,
        val: ValueId,
        ty: IrType,
    },
    /// Computes the `u64` hash of a borrowed value of type `ty`.
    Hash {
        dst: ValueId,
        val: ValueId,
        ty: IrType,
    },
    /// Reads field `field_idx` from a built-in runtime struct (such as `RcStats`).
    StructField {
        dst: ValueId,
        val: ValueId,
        ty: IrType,
        field_idx: u8,
        field_ty: IrType,
    },
    /// Invokes a built-in runtime constructor (including concurrency ops in [`ConcOp`]).
    CtorCall {
        dst: ValueId,
        op: CtorOp,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
    /// Invokes a read-only method on a built-in runtime container or handle.
    ReadMethod {
        dst: ValueId,
        op: ReadMethodOp,
        receiver: ValueId,
        recv_ty: IrType,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
    /// Invokes a mutating method on an owned receiver, returning both `dst` and updated `new_recv`.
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
    /// Reads an element from a container (`Vec`, `Map`, `Bytes`, etc.) at `index`.
    IndexRead {
        dst: ValueId,
        receiver: ValueId,
        recv_ty: IrType,
        index: ValueId,
        idx_ty: IrType,
        elem_ty: IrType,
    },
    /// Updates an element in an owned container, producing the updated handle in `new_recv`.
    IndexWrite {
        new_recv: ValueId,
        receiver: ValueId,
        recv_ty: IrType,
        index: ValueId,
        idx_ty: IrType,
        val: ValueId,
        val_ty: IrType,
    },
    /// Evaluates a test assertion, returning `[#Fail(str) | #Ok(unit)]`.
    TestingAssert {
        dst: ValueId,
        cond: ValueId,
        msg: Option<ValueId>,
    },
    /// Evaluates a test equality/inequality assertion, returning `[#Fail(str) | #Ok(unit)]`.
    TestingAssertEq {
        dst: ValueId,
        actual: ValueId,
        expected: ValueId,
        op_ty: IrType,
        negate: bool,
    },
    /// Unconditionally fails the current test with an owned message, returning `[#Fail(str) | #Ok(unit)]`.
    TestingFail {
        dst: ValueId,
        msg: ValueId,
    },
    /// Runs lifted thunk `thunk_id` and verifies it exits with `expected_code`.
    TestingExpectExit {
        dst: ValueId,
        expected_code: ValueId,
        thunk_id: u32,
    },
    /// Captures the runtime's current raw RC allocation/free counter snapshot.
    RcRawSnapshot {
        dst: ValueId,
    },
    /// Computes the [`IrType::RcStats`] delta between two [`IrType::RcRawSnapshot`] values.
    RcStatsDiff {
        dst: ValueId,
        before: ValueId,
        after: ValueId,
    },
    /// Checks an [`IrType::RcStats`] diff for zero leaks, returning `[#Fail(str) | #Ok(unit)]`.
    TestingCheckNoLeaks {
        dst: ValueId,
        stats: ValueId,
    },
    /// Unary arithmetic or logical operation; traps on overflow when `checked` is `true`.
    Unary {
        dst: ValueId,
        op: IrUnaryOp,
        ty: IrType,
        operand: ValueId,
        checked: bool,
    },
    /// Binary arithmetic operation; traps on overflow when `checked` is `true`.
    Binary {
        dst: ValueId,
        op: IrBinOp,
        ty: IrType,
        lhs: ValueId,
        rhs: ValueId,
        checked: bool,
    },
    /// Relational comparison producing a `Bool`.
    Cmp {
        dst: ValueId,
        op: IrCmpOp,
        ty: IrType,
        lhs: ValueId,
        rhs: ValueId,
    },
    /// Lossless numeric widening conversion from `from_ty` to `to_ty`.
    Widen {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    /// Explicit truncating or lossy numeric cast from `from_ty` to `to_ty`.
    TruncCast {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    /// Range-checked numeric downcast producing `CheckedOverflow(to_ty)`.
    TryCast {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    /// Tests whether a `CheckedOverflow` value holds `#Ok`.
    CheckedIsOk {
        dst: ValueId,
        val: ValueId,
    },
    /// Extracts the `#Ok(inner_ty)` payload from a `CheckedOverflow` value known to succeed.
    CheckedUnwrap {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    /// Direct call to `module.functions[callee_idx]`.
    Call {
        dst: ValueId,
        /// Updated SSA values returned by Cranelift multi-value return for in-out `mut` params.
        mut_outs: Vec<(ValueId, IrType)>,
        callee_idx: usize,
        callee_name: String,
        args: Vec<ValueId>,
        ret_ty: IrType,
    },
    /// Call to a compiler-recognized scalar or math intrinsic.
    CallIntrinsic {
        dst: ValueId,
        intrinsic: Intrinsic,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
}

impl IrInst {
    /// Returns all SSA values defined by this instruction along with their types.
    ///
    /// Multi-result instructions (`ReplyNew`, `MutMethod`, `CallIndirect` with `mut_out`, `Call`
    /// with `mut_outs`) return their primary result followed by auxiliary/in-out definitions.
    /// Pure side-effect instructions (`Dup`, `Drop`, `WeakDup`, `WeakDrop`, `MarkShared`) return
    /// an empty vector.
    pub fn defs(&self) -> Vec<(ValueId, IrType)> {
        match self {
            IrInst::ReplyNew {
                dst, waiter, ty, ..
            } => vec![(*dst, ty.clone()), (*waiter, IrType::Int(IntKind::Usize))],
            IrInst::MarkShared { .. }
            | IrInst::WeakDup { .. }
            | IrInst::Dup { .. }
            | IrInst::WeakDrop { .. }
            | IrInst::Drop { .. } => Vec::new(),
            IrInst::MutMethod {
                dst,
                new_recv,
                recv_ty,
                ret_ty,
                ..
            } => vec![(*dst, ret_ty.clone()), (*new_recv, recv_ty.clone())],
            IrInst::CallIndirect {
                dst,
                ret_ty,
                mut_out: Some(out),
                ..
            } => vec![(*dst, ret_ty.clone()), out.clone()],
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

    /// Returns the sole SSA definition and its type when this instruction defines a single result.
    ///
    /// Returns `None` for zero-result instructions (such as RC barriers) and multi-result
    /// instructions (`Call`, `MutMethod`, `ReplyNew`, etc.) handled by [`IrInst::defs`].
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
            IrInst::ConstData { dst, ty, .. } => (*dst, ty.clone()),
            IrInst::ConstNull { dst, inner_ty } | IrInst::MakeSome { dst, inner_ty, .. } => {
                (*dst, IrType::Nullable(Box::new(inner_ty.clone())))
            }
            IrInst::NullableUnwrap { dst, inner_ty, .. } => (*dst, inner_ty.clone()),
            IrInst::ConstUnit { dst } => (*dst, IrType::Unit),
            IrInst::WeakNew { dst, target, .. } => (*dst, IrType::Weak(Box::new(target.clone()))),
            IrInst::WeakUpgrade { dst, target, .. } => {
                (*dst, IrType::Nullable(Box::new(target.clone())))
            }
            IrInst::WeakIsAlive { dst, .. } => (*dst, IrType::Bool),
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
            IrInst::MakeVariant { dst, ty, .. }
            | IrInst::AllocBoxedVariant { dst, ty, .. }
            | IrInst::AllocReuseVariant { dst, ty, .. }
            | IrInst::MakeRecord { dst, ty, .. }
            | IrInst::AllocBoxedRecord { dst, ty, .. }
            | IrInst::AllocReuseRecord { dst, ty, .. }
            | IrInst::MakeTuple { dst, ty, .. }
            | IrInst::MakeArray { dst, ty, .. }
            | IrInst::MakeArrayRepeat { dst, ty, .. }
            | IrInst::MakeClosure { dst, ty, .. }
            | IrInst::FnValue { dst, ty, .. }
            | IrInst::LoadCapture { dst, ty, .. } => (*dst, ty.clone()),
            IrInst::ArraySlice { dst, dst_ty, .. } => (*dst, dst_ty.clone()),
            IrInst::CallIndirect { dst, ret_ty, .. } => (*dst, ret_ty.clone()),
            IrInst::VariantTag { dst, .. } => (*dst, IrType::Int(IntKind::U8)),
            IrInst::VariantPayload {
                dst, payload_ty, ..
            } => (*dst, payload_ty.clone()),
            IrInst::RecordField { dst, field_ty, .. } => (*dst, field_ty.clone()),
            IrInst::TupleField { dst, elem_ty, .. } | IrInst::ArrayElem { dst, elem_ty, .. } => {
                (*dst, elem_ty.clone())
            }
            IrInst::WrapNominal { dst, to_ty, .. } | IrInst::UnwrapNominal { dst, to_ty, .. } => {
                (*dst, to_ty.clone())
            }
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
                arms.insert("Fail".to_string(), vec![IrType::Str]);
                arms.insert("Ok".to_string(), vec![IrType::Unit]);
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
            IrInst::ReplyNew { .. }
            | IrInst::MarkShared { .. }
            | IrInst::WeakDup { .. }
            | IrInst::Dup { .. }
            | IrInst::WeakDrop { .. }
            | IrInst::Drop { .. }
            | IrInst::MutMethod { .. }
            | IrInst::IndexWrite { .. }
            | IrInst::Call { .. } => return None,
        };
        Some((dst, ty))
    }

    /// Single source of truth for operand ownership requirements across borrow inference,
    /// Perceus RC insertion, and the Perceus IR Verifier.
    ///
    /// # Arguments
    ///
    /// * `module` - Enclosing module used to look up callee parameter modes on [`IrInst::Call`].
    ///
    /// # Returns
    ///
    /// `(value, mode)` pairs for every SSA operand read by this instruction.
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
            | IrInst::ConstData { .. }
            | IrInst::ConstNull { .. }
            | IrInst::ConstUnit { .. }
            | IrInst::FnValue { .. }
            | IrInst::RcRawSnapshot { .. } => Vec::new(),

            IrInst::ReplyNew { worker: val, .. }
            | IrInst::MarkShared { val, .. }
            | IrInst::WeakNew { val, .. }
            | IrInst::WeakUpgrade { val, .. }
            | IrInst::WeakIsAlive { val, .. }
            | IrInst::WeakDup { val, .. }
            | IrInst::Dup { val, .. } => vec![(*val, Borrowed)],
            IrInst::WeakDrop { val, .. }
            | IrInst::Drop { val, .. }
            | IrInst::DropReuse { val, .. } => vec![(*val, Owned)],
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
            IrInst::MakeVariant { payloads, .. }
            | IrInst::AllocBoxedVariant { payloads, .. } => {
                payloads.iter().map(|(p, _)| (*p, Owned)).collect()
            }
            IrInst::AllocReuseVariant {
                token, payloads, ..
            } => {
                let mut v = Vec::with_capacity(1 + payloads.len());
                v.push((*token, Owned));
                for (p, _) in payloads {
                    v.push((*p, Owned));
                }
                v
            }
            IrInst::VariantTag { val, .. } | IrInst::VariantPayload { val, .. } => {
                vec![(*val, Borrowed)]
            }
            IrInst::MakeRecord { fields, .. } | IrInst::AllocBoxedRecord { fields, .. } => {
                fields.iter().map(|(f, _)| (*f, Owned)).collect()
            }
            IrInst::AllocReuseRecord { token, fields, .. } => {
                let mut v = Vec::with_capacity(1 + fields.len());
                v.push((*token, Owned));
                for (f, _) in fields {
                    v.push((*f, Owned));
                }
                v
            }
            IrInst::MakeTuple { elems, .. } => elems.iter().map(|(e, _)| (*e, Owned)).collect(),
            IrInst::MakeArray { elems, .. } => elems.iter().map(|&e| (e, Owned)).collect(),
            IrInst::MakeArrayRepeat { elem, .. } => vec![(*elem, Owned)],
            IrInst::ArraySlice { val, .. } => vec![(*val, Borrowed)],
            IrInst::MakeClosure { captures, .. } => {
                captures.iter().map(|(c, _)| (*c, Owned)).collect()
            }
            IrInst::LoadCapture { env, .. } => vec![(*env, Borrowed)],
            IrInst::CallIndirect { callee, args, .. } => {
                let mut v = Vec::with_capacity(1 + args.len());
                v.push((*callee, Borrowed));
                for &a in args {
                    v.push((a, Owned));
                }
                v
            }
            IrInst::RecordField { val, .. }
            | IrInst::TupleField { val, .. }
            | IrInst::ArrayElem { val, .. }
            | IrInst::UnwrapNominal { val, .. } => vec![(*val, Borrowed)],
            IrInst::WrapNominal { val, .. } => vec![(*val, Owned)],
            IrInst::StrConcat { lhs, rhs, .. } => vec![(*lhs, Borrowed), (*rhs, Borrowed)],
            IrInst::ToStr { val, .. }
            | IrInst::Hash { val, .. }
            | IrInst::StructField { val, .. } => vec![(*val, Borrowed)],

            // Transferring concurrency ops always take ownership of their final argument
            // (the spawned closure/value or message sent across threads); handles remain borrowed.
            IrInst::CtorCall {
                op: CtorOp::Concurrent(op),
                args,
                ..
            } => {
                let transfer = matches!(
                    op,
                    ConcOp::Spawn { .. }
                        | ConcOp::Send
                        | ConcOp::TrySend
                        | ConcOp::Ask
                        | ConcOp::AskTimeout
                        | ConcOp::Reply
                );
                args.iter()
                    .enumerate()
                    .map(|(i, &a)| {
                        (
                            a,
                            if transfer && i + 1 == args.len() {
                                Owned
                            } else {
                                Borrowed
                            },
                        )
                    })
                    .collect()
            }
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
                        MutMethodOp::VecRestore
                        | MutMethodOp::VecPush
                        | MutMethodOp::MapInsert
                        | MutMethodOp::RawValWrite => Owned,
                        _ => Borrowed,
                    };
                    v.push((a, arg_mode));
                }
                v
            }
            IrInst::IndexRead {
                receiver, index, ..
            } => vec![(*receiver, Borrowed), (*index, Borrowed)],
            // Map writes store the key inside the table and therefore consume `index`;
            // integer-indexed containers only borrow `index`.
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

            // Default to `Owned` when callee metadata is unavailable (e.g. out-of-bounds index)
            // so verification fails conservatively rather than silently under-counting RC drops.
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

    /// Returns all SSA operand [`ValueId`]s read by this instruction without querying callee modes.
    pub fn used_values(&self) -> Vec<ValueId> {
        match self {
            IrInst::ConstInt { .. }
            | IrInst::ConstUint { .. }
            | IrInst::ConstFloat { .. }
            | IrInst::ConstBool { .. }
            | IrInst::ConstChar { .. }
            | IrInst::ConstStr { .. }
            | IrInst::ConstBytes { .. }
            | IrInst::ConstData { .. }
            | IrInst::ConstNull { .. }
            | IrInst::ConstUnit { .. }
            | IrInst::FnValue { .. }
            | IrInst::RcRawSnapshot { .. } => Vec::new(),

            IrInst::ReplyNew { worker: val, .. }
            | IrInst::MarkShared { val, .. }
            | IrInst::WeakNew { val, .. }
            | IrInst::WeakUpgrade { val, .. }
            | IrInst::WeakIsAlive { val, .. }
            | IrInst::WeakDup { val, .. }
            | IrInst::Dup { val, .. }
            | IrInst::WeakDrop { val, .. }
            | IrInst::Drop { val, .. }
            | IrInst::IsUnique { val, .. }
            | IrInst::DropReuse { val, .. }
            | IrInst::AllocBox { val, .. }
            | IrInst::MakeSome { val, .. }
            | IrInst::NullableIsSome { val, .. }
            | IrInst::NullableUnwrap { val, .. }
            | IrInst::VariantTag { val, .. }
            | IrInst::VariantPayload { val, .. }
            | IrInst::RecordField { val, .. }
            | IrInst::TupleField { val, .. }
            | IrInst::ArrayElem { val, .. }
            | IrInst::WrapNominal { val, .. }
            | IrInst::UnwrapNominal { val, .. }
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
            IrInst::MakeVariant { payloads, .. }
            | IrInst::AllocBoxedVariant { payloads, .. } => {
                payloads.iter().map(|(p, _)| *p).collect()
            }
            IrInst::AllocReuseVariant {
                token, payloads, ..
            } => {
                let mut v = Vec::with_capacity(1 + payloads.len());
                v.push(*token);
                for (p, _) in payloads {
                    v.push(*p);
                }
                v
            }
            IrInst::MakeRecord { fields, .. } | IrInst::AllocBoxedRecord { fields, .. } => {
                fields.iter().map(|(f, _)| *f).collect()
            }
            IrInst::AllocReuseRecord { token, fields, .. } => {
                let mut v = Vec::with_capacity(1 + fields.len());
                v.push(*token);
                for (f, _) in fields {
                    v.push(*f);
                }
                v
            }
            IrInst::MakeTuple { elems, .. } => elems.iter().map(|(e, _)| *e).collect(),
            IrInst::MakeArray { elems, .. } => elems.clone(),
            IrInst::MakeArrayRepeat { elem, .. } => vec![*elem],
            IrInst::ArraySlice { val, .. } => vec![*val],
            IrInst::MakeClosure { captures, .. } => captures.iter().map(|(c, _)| *c).collect(),
            IrInst::LoadCapture { env, .. } => vec![*env],
            IrInst::CallIndirect { callee, args, .. } => {
                let mut v = Vec::with_capacity(1 + args.len());
                v.push(*callee);
                v.extend_from_slice(args);
                v
            }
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

/// Control-flow transfer instruction ending an [`IrBlock`].
#[derive(Debug, Clone, Serialize)]
pub enum IrTerminator {
    /// Unconditional branch passing `args` to `target`'s block parameters.
    Jump {
        target: BlockId,
        args: Vec<ValueId>,
    },
    /// Conditional branch selecting `then_bb` or `else_bb` based on boolean `cond`.
    BrIf {
        cond: ValueId,
        then_bb: BlockId,
        then_args: Vec<ValueId>,
        else_bb: BlockId,
        else_args: Vec<ValueId>,
    },
    /// Returns from the enclosing function, optionally carrying a primary return value.
    Return {
        val: Option<ValueId>,
        /// Updated values of in-out `mut` parameters returned via Cranelift multi-value return.
        mut_outs: Vec<ValueId>,
    },
    /// Marks a control-flow point that must never be reached at runtime (e.g. after diverging calls).
    Unreachable,
}

impl IrTerminator {
    /// Returns the list of successor basic block IDs reachable via this terminator.
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            IrTerminator::Jump { target, .. } => vec![*target],
            IrTerminator::BrIf {
                then_bb, else_bb, ..
            } => vec![*then_bb, *else_bb],
            IrTerminator::Return { .. } | IrTerminator::Unreachable => Vec::new(),
        }
    }

    /// Returns all SSA [`ValueId`]s consumed by this terminator (condition, branch args, return values).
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
    /// Total number of basic blocks in the function.
    pub block_count: usize,
    /// Total number of non-terminator instructions across all basic blocks.
    pub inst_count: usize,
    /// Number of [`IrInst::Dup`] instructions.
    pub dup_count: usize,
    /// Number of [`IrInst::Drop`] instructions (plus unlowered `RawValWrite` ops pre-FBIP).
    pub drop_count: usize,
    /// Number of FBIP `AllocReuse*` instructions eligible for in-place cell reuse.
    pub fbip_reuse_count: usize,
    /// Number of weak-reference management instructions (`WeakNew`/`Upgrade`/`IsAlive`/`Dup`/`Drop`).
    pub weak_op_count: usize,
    /// Number of [`IrInst::MarkShared`] cross-thread promotion barriers.
    pub mark_shared_count: usize,
}

impl IrFunction {
    /// Aggregates block, instruction, RC, weak-reference, sharing, and FBIP reuse counts.
    pub fn stats(&self) -> PerceusFnStats {
        let mut stats = PerceusFnStats {
            block_count: self.blocks.len(),
            ..Default::default()
        };
        for bb in &self.blocks {
            stats.inst_count += bb.insts.len();
            for inst in &bb.insts {
                match inst {
                    IrInst::MarkShared { .. } => stats.mark_shared_count += 1,
                    IrInst::WeakNew { .. }
                    | IrInst::WeakUpgrade { .. }
                    | IrInst::WeakIsAlive { .. }
                    | IrInst::WeakDup { .. }
                    | IrInst::WeakDrop { .. } => stats.weak_op_count += 1,
                    IrInst::Dup { .. } => stats.dup_count += 1,
                    // Before FBIP runs, `RawValWrite` stands in for the drop-and-reuse pair it lowers to.
                    IrInst::MutMethod {
                        op: MutMethodOp::RawValWrite,
                        ..
                    }
                    | IrInst::Drop { .. } => stats.drop_count += 1,
                    IrInst::AllocReuse { .. }
                    | IrInst::AllocReuseRecord { .. }
                    | IrInst::AllocReuseVariant { .. } => stats.fbip_reuse_count += 1,
                    _ => {}
                }
            }
        }
        stats
    }

    /// Returns the next unused `ValueId` in this function.
    ///
    /// Scans all block parameters and instruction definitions to guarantee fresh IDs do not collide
    /// with existing SSA definitions.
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
