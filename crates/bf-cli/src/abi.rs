//! Generate Rust ABI adapters from the same concrete layouts as Cranelift.
//! Only the adapter's public edge uses native aggregate classification.
//! Its private edge is an array of addresses into aligned Blowfish slots.
use bf_hir::layout::align_up;
use bf_ir::{IrFunction, IrModule, IrType as T, IrTypeDefKind};
use std::collections::BTreeSet;
use std::fmt::Write;
pub const API: &str = include_str!("../../bf-rt/src/ffi_api.rs");
pub const PRELUDE: &str = include_str!("bridge_prelude.txt");

pub struct Emitter<'a> {
    ir: &'a IrModule,
    records: BTreeSet<usize>,
    pub code: String,
}
impl<'a> Emitter<'a> {
    pub fn new(ir: &'a IrModule) -> Self {
        Self {
            ir,
            records: BTreeSet::new(),
            code: format!("{API}\n{PRELUDE}\n"),
        }
    }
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
    // True when a read-only pointer can point straight into the source payload.
    fn flat(&self, t: &T) -> bool {
        match t {
            T::Nominal(n) => self.ir.type_defs[n.id.0 as usize].repr_c,
            T::Array(v, _) => !v.is_boxed() && self.flat(v),
            _ => true,
        }
    }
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
    fn decode(&mut self, t: &T, p: &str, rust: bool) -> String {
        let base = self.payload(t, p);
        match t {
            T::Str => format!("text({p})"),
            T::Bytes => format!("bytes({p})"),
            T::Char => format!("char::from_u32(read({p})).unwrap()"),
            T::Bool if rust => format!("read::<u8>({p})!=0"),
            T::Bool => format!("u8::from(read::<u8>({p})!=0)"),
            T::Unit => "()".into(),
            T::Nullable(v) if rust => {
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
                let item = self.decode(v, "item", false);
                format!(
                    "{{let start={base}; let a:{name}=std::array::from_fn::<_,{len},_>(|j|{{let item=start.add(j*{size});{item}}});a}}"
                )
            }
            T::Nominal(_) => format!("read::<{}>({base})", self.ty(t)),
            _ => format!("read::<{}>({p})", self.ty(t)),
        }
    }
    fn variant(&self, t: &T) -> (usize, usize) {
        if t.is_boxed() {
            (8, t.boxed_alloc_metrics(&self.ir.type_defs).0)
        } else {
            (0, align_up(1, t.mem_layout().1.max(8)))
        }
    }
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
            T::Bytes => format!("write_bytes({p},&({v}));"),
            T::Nullable(inner) if rust => {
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
        let mut update = f.params.len() + 1;
        for (j, p) in f.params.iter().enumerate() {
            let slot = format!("(*slots.add({j}))");
            let by_ref = ext.refs.contains(&j);
            if by_ref && !rust && self.flat(&p.ty) {
                args.push(format!("{}.cast()", self.payload(&p.ty, &slot)));
                continue;
            }
            let value = self.decode(&p.ty, &slot, rust);
            if p.is_mut {
                let own = if rust && matches!(p.ty, T::Bytes | T::Str) {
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
            } else if by_ref && !(rust && matches!(p.ty, T::Bytes | T::Str)) {
                args.push(format!("&({value})"))
            } else if rust && matches!(p.ty, T::Bytes | T::Str) {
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
    pub fn export(&mut self, i: usize) {
        let f = &self.ir.functions[i];
        let ext = f.foreign.as_ref().unwrap();
        let sig = self.signature(f);
        let mut pre = String::new();
        let mut post = String::new();
        let mut slots = Vec::new();
        let types = f
            .params
            .iter()
            .map(|p| &p.ty)
            .chain([&f.ret_ty])
            .chain(f.mut_param_indices.iter().map(|&j| &f.params[j].ty));
        for (j, t) in types.enumerate() {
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
