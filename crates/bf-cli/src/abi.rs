//! Generate Rust ABI adapters from the same concrete layouts as Cranelift.
//!
//! Only the adapter's public edge uses native ABI classification (C ABI structs
//! and pointers for `extern "C"` imports/exports, or native Rust types for
//! `extern "rust"` imports). Its private edge facing Blowfish-generated code is
//! a `slots: *mut *mut u8` array of addresses pointing into 16-byte-aligned
//! Blowfish value slots ordered as:
//! `[param_0, ..., param_{n-1}, return_value, mut_writeback_0, ...]`.
//!
//! Generated source code starts from [`API`] (shared verbatim with standalone
//! bridge crates; `bridge::native_source` replaces it with `use bf_rt::ffi_api::*;`
//! when compiling directly against `bf_rt`) followed by [`PRELUDE`], which
//! supplies the runtime `OnceLock<BfRtVtable>` and low-level slot read/write,
//! allocation, string/bytes, and panic-guard helpers.
use bf_hir::layout::align_up;
use bf_ir::{IrFunction, IrModule, IrType as T, IrTypeDefKind};
use std::collections::BTreeSet;
use std::fmt::Write;

/// Verbatim contents of `crates/bf-rt/src/ffi_api.rs` defining the C-layout
/// runtime vtable and FFI transport structs (`BfRtVtable`, `BfStr`, `BfBytes`,
/// and `BfResult`). Embedded into standalone generated bridge crates so both
/// sides share identical definitions across the DLL/staticlib boundary.
pub const API: &str = include_str!("../../bf-rt/src/ffi_api.rs");

/// Verbatim contents of `bridge_prelude.txt` defining the generated adapter's
/// `OnceLock<BfRtVtable>` storage and helper functions (`read`, `put`, `object`,
/// `text`, `bytes`, `write_text`, `write_bytes`, and `guard`).
pub const PRELUDE: &str = include_str!("bridge_prelude.txt");

/// Stateful Rust source emitter for Blowfish FFI import/export adapters.
///
/// Tracks which nominal record types have already been emitted as `#[repr(C)]`
/// helper structs (`BfRecord{id}`) so each definition is written into [`Self::code`]
/// at most once across all generated functions.
pub struct Emitter<'a> {
    /// IR module supplying nominal type definitions, layout metrics, and foreign functions.
    ir: &'a IrModule,
    /// Set of nominal type IDs whose `#[repr(C)]` Rust struct definitions have been emitted.
    records: BTreeSet<usize>,
    /// Accumulated Rust source code for the generated adapter module.
    pub code: String,
}
impl<'a> Emitter<'a> {
    /// Creates a new adapter emitter seeded with [`API`] and [`PRELUDE`].
    ///
    /// # Arguments
    /// * `ir` - The concrete IR module whose types and foreign signatures will be adapted.
    pub fn new(ir: &'a IrModule) -> Self {
        // Strip module-level `//!` doc comments from `API` because generated bridge crates
        // prepend module declarations before `emitter.code` (where inner doc comments fail E0753).
        let api_body: String = API
            .lines()
            .filter(|l| !l.trim_start().starts_with("//!"))
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            ir,
            records: BTreeSet::new(),
            code: format!("{api_body}\n{PRELUDE}\n"),
        }
    }

    /// Returns the Rust C-ABI type spelling for `t`, lazily emitting `#[repr(C)]`
    /// `BfRecord{id}` struct definitions into [`Self::code`] for nominal records.
    ///
    /// Maps `Bool` to `u8` (since Blowfish booleans are 1-byte tags with explicit
    /// `0`/`1` normalization at the boundary) and raw pointers to `*mut c_void`.
    /// Field names use raw identifiers (`r#`) to avoid Rust keyword collisions.
    ///
    /// # Panics
    /// Panics if `t` is not valid in a C ABI signature or if a nominal type referenced
    /// here is not a record.
    fn ty(&mut self, t: &T) -> String {
        match t {
            T::Unit => "()".into(),
            T::Int(k) => k.to_string(),
            T::Float(k) => k.to_string(),
            T::Bool => "u8".into(),
            T::RawPtr(_) => "*mut std::ffi::c_void".into(),
            T::Nullable(v) => self.ty(v),
            T::Array(v, n) => format!("[{};{n}]", self.ty(v)),
            T::Nominal(n) => {
                let i = n.id.0 as usize;
                let name = format!("BfRecord{i}");
                // Emit each nominal C-layout struct once before it is referenced in a signature or parent record.
                if self.records.insert(i) {
                    let IrTypeDefKind::Record { fields } = &self.ir.type_defs[i].kind else {
                        unreachable!()
                    };
                    let body = fields
                        .iter()
                        .map(|f| format!("pub r#{}: {},", f.name, self.ty(&f.ty)))
                        .collect::<String>();
                    writeln!(
                        self.code,
                        "#[repr(C)] #[derive(Clone,Copy)] pub struct {name}{{{body}}}"
                    )
                    .unwrap();
                }
                name
            }
            _ => unreachable!("invalid C type {t}"),
        }
    }

    /// Returns `true` when a read-only by-reference C pointer can alias directly
    /// into the source Blowfish slot payload without decoding or copying.
    ///
    /// Rejects non-`repr(C)` nominal records and arrays containing boxed or non-flat elements.
    fn flat(&self, t: &T) -> bool {
        match t {
            T::Nominal(n) => self.ir.type_defs[n.id.0 as usize].repr_c,
            T::Array(v, _) => !v.is_boxed() && self.flat(v),
            _ => true,
        }
    }

    /// Returns a Rust pointer expression pointing to the start of `t`'s payload
    /// inside slot address expression `p`.
    ///
    /// For heap-boxed types, dereferences the slot handle and advances past the
    /// Perceus header and alignment padding reported by `boxed_alloc_metrics`.
    fn payload(&self, t: &T, p: &str) -> String {
        if t.is_boxed() {
            format!(
                "read::<*mut u8>({p}).add({})",
                t.boxed_alloc_metrics(&self.ir.type_defs).0
            )
        } else {
            p.into()
        }
    }

    /// Generates a Rust expression that decodes a value of type `t` from Blowfish
    /// slot pointer expression `p`.
    ///
    /// # Arguments
    /// * `t` - Concrete Blowfish IR type stored in the slot.
    /// * `p` - Rust expression yielding `*mut u8` to the slot.
    /// * `rust` - When `true`, decodes into native Rust types (`bool`, `Option`,
    ///   `Result`); when `false`, decodes into C-ABI representations (`u8` for bool,
    ///   `BfRecord{id}` structs, and fixed arrays).
    fn decode(&mut self, t: &T, p: &str, rust: bool) -> String {
        let base = self.payload(t, p);
        match t {
            T::Str => format!("text({p})"),
            T::DynArray(inner) if matches!(**inner, T::Int(bf_hir::IntKind::U8)) => {
                format!("bytes({p})")
            }
            T::Char => format!("char::from_u32(read({p})).unwrap()"),
            T::Bool if rust => format!("read::<u8>({p})!=0"),
            T::Bool => format!("u8::from(read::<u8>({p})!=0)"),
            T::Unit => "()".into(),
            T::Nullable(v) if rust => {
                // Null-niche types signal absence with a zeroed leading word; others carry a u8 tag at offset 0.
                let (present, off) = if v.uses_null_niche() {
                    (format!("read::<usize>({p})!=0"), 0)
                } else {
                    (format!("read::<u8>({p})!=0"), v.mem_layout().1)
                };
                format!(
                    "if {present} {{Some({})}}else{{None}}",
                    self.decode(v, &format!("{p}.add({off})"), true)
                )
            }
            T::Variant(arms) => {
                // Result-shaped variants follow canonical sorted arm order (Err = 0, Ok = 1), matching BfResult.
                let (tag, off) = self.variant(t);
                let ok = self.decode(&arms["Ok"][0], "payload", true);
                let err = self.decode(&arms["Err"][0], "payload", true);
                let ptr = if t.is_boxed() {
                    format!("read::<*mut u8>({p})")
                } else {
                    p.into()
                };
                format!(
                    "{{let root={ptr};let payload=root.add({off});if read::<u8>(root.add({tag}))==1 {{Ok({ok})}}else{{Err({err})}}}}"
                )
            }
            T::Array(v, len) => {
                let name = self.ty(t);
                let size = v.mem_layout().0;
                // Array elements always use C-ABI decoding inside fixed arrays.
                let item = self.decode(v, "item", false);
                format!(
                    "{{let start={base}; let a:{name}=std::array::from_fn::<_,{len},_>(|j|{{let item=start.add(j*{size});{item}}});a}}"
                )
            }
            T::Nominal(_) => format!("read::<{}>({base})", self.ty(t)),
            _ => format!("read::<{}>({p})", self.ty(t)),
        }
    }

    /// Computes `(tag_offset, payload_offset)` for a variant relative to its root pointer.
    ///
    /// Boxed variants place the `u8` tag immediately after the 8-byte Perceus heap
    /// header; unboxed variants place the tag at byte 0 and align the payload to at
    /// least 8 bytes to match `BfResult`'s layout.
    fn variant(&self, t: &T) -> (usize, usize) {
        if t.is_boxed() {
            (8, t.boxed_alloc_metrics(&self.ir.type_defs).0)
        } else {
            (0, align_up(1, t.mem_layout().1.max(8)))
        }
    }

    /// Generates Rust statements that encode value expression `v` of type `t`
    /// into destination Blowfish slot pointer expression `p`.
    ///
    /// Heap-boxed composites allocate and zero-initialize a new Perceus object
    /// through the runtime vtable (`object()`). Strings and byte slices are
    /// copied into buffers owned by the caller's runtime via `write_text` /
    /// `write_bytes`.
    ///
    /// # Arguments
    /// * `t` - Concrete Blowfish IR type of the destination slot.
    /// * `p` - Rust expression yielding `*mut u8` to the destination slot.
    /// * `v` - Rust expression producing the value to store.
    /// * `rust` - When `true`, expects native Rust values (`bool`, `Option`, `Result`);
    ///   when `false`, expects C-ABI values (`u8` for bool, `BfRecord{id}`, fixed arrays).
    fn encode(&mut self, t: &T, p: &str, v: &str, rust: bool) -> String {
        let base = if t.is_boxed() {
            let (off, size) = t.boxed_alloc_metrics(&self.ir.type_defs);
            format!("object({p},{size}).add({off})")
        } else {
            p.into()
        };
        match t {
            T::Unit => String::new(),
            T::Char => format!("put({p},({v}) as u32);"),
            T::Bool if rust => format!("put({p},u8::from({v}));"),
            T::Bool => format!("put({p},u8::from(({v})!=0));"),
            T::Str => format!("write_text({p},&({v}));"),
            T::DynArray(inner) if matches!(**inner, T::Int(bf_hir::IntKind::U8)) => {
                format!("write_bytes({p},&({v}));")
            }
            T::Nullable(inner) if rust => {
                // Destination slots are zero-initialized beforehand, so `None` requires no write.
                let (tag, off) = if inner.uses_null_niche() {
                    (String::new(), 0)
                } else {
                    (format!("put({p},1u8);"), inner.mem_layout().1)
                };
                format!(
                    "if let Some(value)={v}{{{tag}{}}}",
                    self.encode(inner, &format!("{p}.add({off})"), "value", true)
                )
            }
            T::Variant(arms) => {
                let (tag, off) = self.variant(t);
                let obj = if t.is_boxed() {
                    format!(
                        "object({p},{})",
                        t.boxed_alloc_metrics(&self.ir.type_defs).1
                    )
                } else {
                    p.into()
                };
                let ok = self.encode(&arms["Ok"][0], "payload", "value", true);
                let err = self.encode(&arms["Err"][0], "payload", "value", true);
                // Only the active `MaybeUninit` arm from `BfResult` may be assumed initialized and moved out.
                format!(
                    "{{let root={obj};let payload=root.add({off});let result=BfResult::from({v});put(root.add({tag}),result.tag);if result.tag==1{{let value=result.ok.assume_init();{ok}}}else{{let value=result.err.assume_init();{err}}}}}"
                )
            }
            T::Array(elem, _) => {
                let stride = elem.mem_layout().0;
                let item = self.encode(elem, "item", "value", false);
                format!(
                    "{{let base={base};for (j,value) in ({v}).into_iter().enumerate(){{let item=base.add(j*{stride});{item}}}}}"
                )
            }
            T::Nominal(_) => {
                let checks = self.normalize(t, "value");
                format!("{{let mut value={v};{checks}put({base},value);}}")
            }
            _ => {
                let ty = self.ty(t);
                let check = if matches!(t, T::RawPtr(_)) {
                    "assert!(!x.is_null(),\"null foreign pointer\");"
                } else {
                    ""
                };
                format!("{{let x:{ty}={v};{check}put({p},x);}}")
            }
        }
    }

    /// Generates in-place normalization and validation statements for a C-ABI
    /// value expression `v` before writing it into a Blowfish slot.
    ///
    /// Recursively canonicalizes `Bool` bytes to `0`/`1` and asserts that raw
    /// pointer fields are non-null across arrays and nominal records.
    fn normalize(&self, t: &T, v: &str) -> String {
        match t {
            T::Bool => format!("{v}=u8::from({v}!=0);"),
            T::RawPtr(_) => format!("assert!(!{v}.is_null());"),
            T::Array(x, _) => {
                let c = self.normalize(x, "(*item)");
                if c.is_empty() {
                    c
                } else {
                    format!("for item in &mut {v}{{{c}}}")
                }
            }
            T::Nominal(n) => {
                let IrTypeDefKind::Record { fields } = &self.ir.type_defs[n.id.0 as usize].kind
                else {
                    unreachable!()
                };
                fields
                    .iter()
                    .map(|f| self.normalize(&f.ty, &format!("{v}.r#{}", f.name)))
                    .collect()
            }
            _ => String::new(),
        }
    }

    /// Formats the C-ABI parameter list and return type `(a0: ..., ...) -> Ret`
    /// for a foreign function, emitting `*mut` for mutable parameters and `*const`
    /// for read-only by-reference parameters.
    fn signature(&mut self, f: &IrFunction) -> String {
        let ext = f.foreign.as_ref().unwrap();
        let args = f
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mode = if p.is_mut {
                    "*mut "
                } else if ext.refs.contains(&i) {
                    "*const "
                } else {
                    ""
                };
                format!("a{i}: {mode}{}", self.ty(&p.ty))
            })
            .collect::<Vec<_>>()
            .join(",");
        format!("({args})->{}", self.ty(&f.ret_ty))
    }

    /// Emits a `#[unsafe(no_mangle)]` `__bf_import_{i}(slots: *mut *mut u8)` adapter
    /// for the foreign import at index `i` in `self.ir.functions`.
    ///
    /// For Rust imports (`ext.source.is_some()`), calls either the local bridge
    /// module `bf_bridge_{hash}` (when `source == "bridge"`) or the named crate
    /// with `-` replaced by `_`. For C imports, also emits an `extern "C"`
    /// declaration linked by `ext.symbol`.
    ///
    /// The slot array contains parameters at `0..n`, the return value at `n`,
    /// and mutable parameter writebacks sequentially starting at `n + 1`.
    /// Execution is wrapped in `guard(...)` so Rust panics are forwarded to the
    /// Blowfish runtime instead of unwinding across the C boundary.
    ///
    /// # Arguments
    /// * `i` - Index of the foreign import function in `self.ir.functions`.
    /// * `hash` - Package hash suffix used to disambiguate the generated `bf_bridge_{hash}` module.
    ///
    /// # Errors
    /// Currently infallible; returns `Result` for caller uniformity with bridge generation.
    pub fn import(&mut self, i: usize, hash: &str) -> Result<(), String> {
        let f = &self.ir.functions[i];
        let ext = f.foreign.as_ref().unwrap();
        let rust = ext.source.is_some();
        let callee = if let Some(src) = &ext.source {
            let path = if src == "bridge" {
                format!("bf_bridge_{hash}")
            } else {
                src.replace('-', "_")
            };
            format!("{path}::r#{}", ext.symbol)
        } else {
            let sig = self.signature(f);
            writeln!(
                self.code,
                "unsafe extern \"C\" {{#[link_name={:?}]fn foreign_{i}{sig};}}",
                ext.symbol
            )
            .unwrap();
            format!("foreign_{i}")
        };
        let mut pre = String::new();
        let mut args = Vec::new();
        let mut after = String::new();
        // Mutable parameter writeback slots immediately follow parameters (0..n) and the return slot (n).
        let mut update = f.params.len() + 1;
        for (j, p) in f.params.iter().enumerate() {
            let slot = format!("(*slots.add({j}))");
            let by_ref = ext.refs.contains(&j);
            // Zero-copy fast path: read-only flat C values can be borrowed straight from the slot payload.
            if by_ref && !rust && self.flat(&p.ty) {
                args.push(format!("{}.cast()", self.payload(&p.ty, &slot)));
                continue;
            }
            let value = self.decode(&p.ty, &slot, rust);
            let is_rust_slice = |t: &T| {
                matches!(t, T::Str)
                    || matches!(t, T::DynArray(inner) if matches!(**inner, T::Int(bf_hir::IntKind::U8)))
            };
            if p.is_mut {
                // Mutable Rust string/bytes parameters need owned buffers rather than borrowed slot slices.
                let own = if rust && is_rust_slice(&p.ty) {
                    ".to_owned()"
                } else {
                    ""
                };
                writeln!(pre, "let mut v{j}=({value}){own};").unwrap();
                args.push(format!("&mut v{j}"));
                after += &self.encode(
                    &p.ty,
                    &format!("(*slots.add({update}))"),
                    &format!("v{j}"),
                    rust,
                );
                update += 1;
            } else if by_ref && !(rust && is_rust_slice(&p.ty)) {
                args.push(format!("&({value})"))
            } else if rust && is_rust_slice(&p.ty) {
                // `.into()` accommodates Rust functions taking either `&str`/`&[u8]` or owned `String`/`Vec<u8>`.
                args.push(format!("({value}).into()"))
            } else {
                args.push(value)
            }
        }
        let store = self.encode(
            &f.ret_ty,
            &format!("(*slots.add({}))", f.params.len()),
            "result",
            rust,
        );
        let args = args.join(",");
        writeln!(self.code,"#[unsafe(no_mangle)] pub unsafe extern \"C\" fn __bf_import_{i}(slots:*mut *mut u8){{guard(||unsafe{{{pre} let result={callee}({args});{store}{after}}})}}").unwrap();
        Ok(())
    }

    /// Emits a `#[unsafe(export_name = ...)]` C-ABI wrapper `export_{i}` that
    /// adapts external C calls into the Blowfish export thunk `__bf_export_{i}`.
    ///
    /// Allocates zero-initialized 16-byte-aligned `[u128; _]` stack buffers for
    /// all parameter, return, and mutable-writeback slots; initializes the
    /// Blowfish runtime and bridges (`bf_rt::bf_rt_init()` and `init_bridges()`);
    /// encodes incoming C arguments; calls `__bf_export_{i}(slots, 0)` to run
    /// the function; decodes mutable out-parameters and the return value; and
    /// finally calls `__bf_export_{i}(slots, 1)` to release Perceus-managed
    /// objects held in the slot buffers.
    ///
    /// # Arguments
    /// * `i` - Index of the exported foreign function in `self.ir.functions`.
    pub fn export(&mut self, i: usize) {
        let f = &self.ir.functions[i];
        let ext = f.foreign.as_ref().unwrap();
        let sig = self.signature(f);
        let mut pre = String::new();
        let mut post = String::new();
        let mut slots = Vec::new();
        // Slot order matches `__bf_import`: params, return value, then mutable writeback buffers.
        let types = f
            .params
            .iter()
            .map(|p| &p.ty)
            .chain([&f.ret_ty])
            .chain(f.mut_param_indices.iter().map(|&j| &f.params[j].ty));
        for (j, t) in types.enumerate() {
            // Back every slot with `[u128; _]` so buffers are guaranteed zeroed and 16-byte aligned.
            let words = t.mem_layout().0.div_ceil(16).max(1);
            writeln!(
                pre,
                "let mut buf{j}=[0u128;{words}];let p{j}=buf{j}.as_mut_ptr().cast::<u8>();"
            )
            .unwrap();
            slots.push(format!("p{j}"));
        }
        let mut k = f.params.len() + 1;
        for (j, p) in f.params.iter().enumerate() {
            let input = if p.is_mut || ext.refs.contains(&j) {
                format!("*a{j}")
            } else {
                format!("a{j}")
            };
            pre += &self.encode(&p.ty, &format!("p{j}"), &input, false);
            if p.is_mut {
                let value = self.decode(&p.ty, &format!("p{k}"), false);
                writeln!(post, "*a{j}={value};").unwrap();
                k += 1;
            }
        }
        let result = self.decode(&f.ret_ty, &format!("p{}", f.params.len()), false);
        let slots = slots.join(",");
        writeln!(self.code,"unsafe extern \"C\" {{fn __bf_export_{i}(slots:*mut *mut u8,release:usize);}}
 #[unsafe(export_name={:?})] pub unsafe extern \"C\" fn export_{i}{sig}{{
 bf_rt::bf_rt_init();init_bridges();guard(||unsafe{{{pre}let mut slots=[{slots}]; __bf_export_{i}(slots.as_mut_ptr(),0);{post}let result={result};__bf_export_{i}(slots.as_mut_ptr(),1);result}})
 }}",ext.symbol).unwrap();
    }
}
