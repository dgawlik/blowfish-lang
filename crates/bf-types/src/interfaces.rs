//! Interface declaration checking, implementation expansion, and method dispatch.
//!
//! Interface signatures are instantiated once per implementation. Method bodies
//! then use ordinary function inference, recursion, borrowing and code generation.
//!
//! Within `bf-types`, this module owns the full lifecycle of interfaces:
//! 1. **Expansion (`expand_implementations`)**: Parses built-in [`PRELUDE`]
//!    interfaces, validates user-declared interfaces and inheritance cycles, and
//!    lowers each `impl` method (or default body) into a synthetic top-level
//!    function (`$impl{head}_{method}`) stored alongside user functions.
//! 2. **Coherence & contract checking (`check_impls`)**: Resolves `impl` heads
//!    and associated types, enforces orphan/duplicate/specialization rules and
//!    super-interface obligations, closes generic parameter bounds transitively,
//!    and verifies that each expanded method matches its instantiated contract.
//! 3. **Call & projection resolution**: Resolves dot-syntax (`interface_call`),
//!    qualified (`qualified_method`), dynamic (`dynamic_type` / `dynamic_call`),
//!    and deferred open-receiver (`deferred_call`) calls, and solves
//!    associated-type projections (`projection` / `solve_projections`) after
//!    generic instantiation.
//! 4. **Monomorphization queries**: Exposes `select_impl`, `builtin_bound`,
//!    [`Registry::bounds`], and [`Registry::objects`] to `bf-types::mono` for
//!    specializing deferred dispatches and populating `dyn` vtables.
use super::*;
use ast::{FnDecl, Item, TypeArg, TypeExpr as Type, TypeExprKind as K, TypeParam};

/// Built-in interface definitions parsed once during [`expand_implementations`]
/// with `owner == None`.
///
/// Prelude interfaces bypass user-module ownership checks, participate in the
/// orphan rule as foreign interfaces, and may be satisfied automatically by
/// [`TypeChecker::builtin_bound`].
const PRELUDE: &str = r#"
interface From[S] { fn from(src:S) -> Self }
interface Eq { fn eq(self, other:Self) -> Bool }
interface Ord { fn cmp(self, other:Self) -> [#Less | #Equal | #Greater] }
interface Display { fn to_str(self) -> Str }
interface Hashable { fn hash(self) -> u64 }
interface Index[Idx] { type Output
 fn index(self, idx:Idx) -> Self::Output }
interface IndexMut[Idx]: Index[Idx] {
 fn index_set(mut self, idx:Idx, val:Self::Output)
 effect fn index_modify[R,e](mut self, idx:Idx, f:effect<e> fn(mut Self::Output) -> R) -> R
}
"#;

/// Central registry of interface definitions, implementations, bounds, and
/// dynamic object layouts accumulated for a compilation unit.
#[derive(Default)]
pub(super) struct Registry {
    /// Inference variables representing associated-type projections, keyed by
    /// `(type_var_id, associated_type_name)`. Shared across a signature and body
    /// so every occurrence of `T::Item` unifies to the same variable.
    pub projections: HashMap<(u32, String), Ty>,
    /// Ordered vtable layouts for `dyn` object types, keyed by the canonical
    /// `" + "`-joined spelling of the object's bound list.
    pub objects: HashMap<String, Vec<ObjectMethod>>,
    /// First `DefId` value reserved for user-defined nominal types. Any nominal
    /// with `def_id.0 as usize >= builtin_count` is considered local for the
    /// orphan rule in [`TypeChecker::check_impls`].
    pub builtin_count: usize,
    /// All known interface declarations keyed by short name, paired with their
    /// defining module (`None` for [`PRELUDE`] interfaces).
    pub defs: BTreeMap<String, (Option<ModuleId>, ast::InterfaceDecl)>,
    /// Expanded implementation methods keyed by their global function index in
    /// the compiler's flat function table (`fn_sigs`).
    pub methods: BTreeMap<usize, Method>,
    /// Resolved metadata for every `impl` block, indexed by `head` ID.
    pub heads: Vec<Head>,
    /// Transitively closed interface bounds per function index, stored as
    /// `(type_var, interface_name, resolved_interface_args)`.
    pub bounds: HashMap<usize, Vec<(Ty, String, Vec<Ty>)>>,
}

/// Single entry in the ordered vtable layout of a `dyn` interface object.
#[derive(Clone)]
pub(super) struct ObjectMethod {
    /// Name of the interface (or super-interface) declaring this method.
    pub interface: String,
    /// Resolved interface type arguments fixed by the `dyn` bound (excluding `Self`).
    pub arguments: Vec<Ty>,
    /// Method signature instantiated with the interface's type arguments.
    pub signature: FnDecl,
}

/// Metadata linking an expanded synthetic `$impl{head}_{method}` function back
/// to its originating `impl` block and instantiated interface contract.
pub(super) struct Method {
    /// A default body keeps its lexical module even when its receiver type
    /// and implementation signature are supplied by another module.
    pub default_module: Option<ModuleId>,
    /// Unmangled method name as declared in the interface.
    pub name: String,
    /// Index into [`Registry::heads`] for the owning `impl` block.
    pub head: usize,
    /// Interface method signature instantiated with `Self`, interface arguments,
    /// and associated types for this implementation.
    pub contract: FnDecl,
}

/// Resolved representation of a single `impl` block.
///
/// The AST declaration is captured during [`expand_implementations`], while
/// `tuple`, `associated`, and `requirements` are populated during
/// [`TypeChecker::check_impls`] once nominal types and generic scopes exist.
pub(super) struct Head {
    /// Short name of the implemented interface.
    pub interface: String,
    /// Module containing the `impl` declaration.
    pub module: ModuleId,
    /// Original parsed `impl` AST declaration.
    pub decl: ast::ImplDecl,
    /// Resolved head type tuple `[Self, arg_0, arg_1, ...]`.
    pub tuple: Vec<Ty>,
    /// Resolved associated-type bindings defined on this `impl`.
    pub associated: BTreeMap<String, Ty>,
    /// Super-interface and associated-type bound obligations as `(interface, tuple)`.
    pub requirements: Vec<(String, Vec<Ty>)>,
}

/// Extracts the final path segment and type arguments from a named type expression.
///
/// Returns `("", &[])` for non-named types (tuples, functions, records, etc.).
pub(super) fn named(t: &Type) -> (&str, &[TypeArg]) {
    if let K::Named { path, args } = &t.kind {
        (path.last().map(String::as_str).unwrap_or(""), args)
    } else {
        ("", &[])
    }
}

/// Formats a syntactic type expression into its canonical string spelling.
pub(super) fn spelling(t: &Type) -> String {
    let mut s = String::new();
    ast::fmt_type(t, &mut s);
    s
}

/// Recursively substitutes named type paths matching entries in `env` (keyed by
/// `"::"`-joined path) throughout a syntactic type expression.
///
/// When a `Named` node matches `env` directly, it is replaced wholesale without
/// recursing into the original arguments.
fn substitute_type(t: &mut Type, env: &HashMap<String, Type>) {
    match &mut t.kind {
        K::Named { path, args } => {
            if let Some(v) = env.get(&path.join("::")) {
                *t = v.clone();
                return;
            }
            for a in args {
                if let TypeArg::Type(t) = a {
                    substitute_type(t, env)
                }
            }
        }
        K::Dyn(ts) | K::Tuple(ts) => {
            for t in ts {
                substitute_type(t, env)
            }
        }
        K::Nullable(t) | K::Array { elem: t, .. } => substitute_type(t, env),
        K::Record { fields, .. } => {
            for f in fields {
                substitute_type(&mut f.ty, env)
            }
        }
        K::Variant { arms, .. } => {
            for a in arms {
                for t in &mut a.payload {
                    substitute_type(t, env)
                }
            }
        }
        K::Fn { params, ret, .. } => {
            for t in params {
                substitute_type(t, env)
            }
            if let Some(t) = ret {
                substitute_type(t, env)
            }
        }
        K::Unit => {}
    }
}

/// Instantiates a method declaration's parameter and return types using `env`.
///
/// An unannotated `self` receiver receives `env["Self"]` when present, and an
/// omitted return type is normalized to `K::Unit`.
fn instantiate_signature(f: &mut FnDecl, env: &HashMap<String, Type>) {
    for p in &mut f.params {
        if p.name.node == "self" && p.ty.is_none() {
            p.ty = env.get("Self").cloned();
        } else if let Some(t) = &mut p.ty {
            substitute_type(t, env)
        }
    }
    if let Some(t) = &mut f.ret_type {
        substitute_type(t, env)
    } else {
        f.ret_type = Some(Type {
            kind: K::Unit,
            span: f.span,
        });
    }
}

/// Registers prelude and user interface declarations, validates the inheritance
/// graph, and expands all `impl` methods into synthetic top-level functions.
///
/// # Arguments
/// * `mods` - Parsed input modules in compilation order.
/// * `d` - Diagnostic sink receiving interface, cycle, arity, visibility,
///   associated-type, and method-signature errors.
///
/// # Returns
/// A populated [`Registry`] alongside cloned module [`ast::Program`]s with each
/// expanded implementation method appended as `Item::Fn("$impl{head}_{name}")`.
///
/// # Panics
/// In debug builds, panics if the built-in [`PRELUDE`] fails to parse cleanly.
pub(super) fn expand_implementations(
    mods: &[ModuleInput],
    d: &mut DiagnosticBag,
) -> (Registry, Vec<ast::Program>) {
    let mut reg = Registry::default();
    let mut db = bf_diagnostics::SourceDb::new();
    let id = db.add_str("interfaces", PRELUDE);
    let mut errors = DiagnosticBag::new();
    for item in bf_syntax::parse_source(&db, id, &mut errors).items {
        if let Item::Interface(i) = item {
            reg.defs.insert(i.name.node.clone(), (None, i));
        }
    }
    debug_assert!(!errors.has_errors(), "{}", errors.render_all(&db));
    for (m, module) in mods.iter().enumerate() {
        let mut names = HashSet::new();
        for item in &module.program.items {
            let name = match item {
                Item::Interface(i) => {
                    let mut seen = HashSet::new();
                    for f in &i.methods {
                        if f.assoc_type.is_some()
                            || f.params.iter().enumerate().any(|(idx, p)| {
                                p.ty.is_none() && (idx != 0 || p.name.node != "self")
                            })
                        {
                            d.error(
                                "E_INTERFACE_SIGNATURE",
                                "interface method parameters other than self require annotations",
                                f.span,
                            );
                        }
                        if let Some(tags) = f.effect.as_ref().and_then(|e| e.explicit_tags.as_ref())
                        {
                            for t in tags {
                                let variable = f.type_params.iter().any(|param| match param {
                                    TypeParam::Row { name, .. } => name.node == t.node,
                                    _ => false,
                                });
                                if EffectTag::from_name(&t.node).is_none() && !variable {
                                    d.error("E_UNKNOWN_EFFECT", "unknown method effect", t.span);
                                }
                            }
                        }
                    }
                    for n in i
                        .methods
                        .iter()
                        .map(|f| &f.name)
                        .chain(i.associated.iter().map(|(n, _)| n))
                    {
                        if !seen.insert(&n.node) {
                            d.error("E_DUPLICATE_MEMBER", "duplicate interface member", n.span);
                        }
                    }
                    // Coherence currently identifies interfaces by their short name.
                    // Never let module load order replace an existing contract.
                    if reg.defs.contains_key(&i.name.node) {
                        d.error(
                            "E_DUPLICATE_TYPE",
                            format!("interface '{}' is already defined in the loaded modules or prelude", i.name.node),
                            i.name.span,
                        );
                        continue;
                    }
                    reg.defs
                        .insert(i.name.node.clone(), (Some(ModuleId(m as u32)), i.clone()));
                    &i.name
                }
                Item::Type(t) => &t.name,
                Item::Alias(a) => &a.name,
                _ => continue,
            };
            if !names.insert(&name.node) {
                d.error("E_DUPLICATE_TYPE", "duplicate type or interface", name.span);
            }
        }
    }
    // Validate the inheritance graph even for unimplemented interfaces.
    for (key, (_, def)) in &reg.defs {
        let mut todo = def.supers.clone();
        let mut visited = HashSet::new();
        while let Some(s) = todo.pop() {
            let (parent, args) = named(&s);
            if parent == key {
                d.error(
                    "E_INTERFACE_CYCLE",
                    "cyclic super-interface requirement",
                    def.span,
                );
                break;
            }
            if !visited.insert(parent.to_owned()) {
                continue;
            }
            if let Some((_, sup)) = reg.defs.get(parent) {
                if args.len() != sup.type_params.len() {
                    d.error(
                        "E_TYPE_ARITY",
                        "wrong super-interface argument count",
                        s.span,
                    );
                }
                todo.extend(sup.supers.clone());
            } else {
                d.error(
                    "E_UNKNOWN_INTERFACE",
                    format!("unknown super-interface {parent}"),
                    s.span,
                );
            }
        }
    }
    let mut programs = vec![];
    // Tracks the next global function index matching the flat order in which
    // `bf-types` collects `Item::Fn` declarations across all expanded programs.
    let mut idx = 0;
    for (m, module) in mods.iter().enumerate() {
        let mut prog = module.program.clone();
        idx += prog
            .items
            .iter()
            .filter(|x| matches!(x, Item::Fn(_)))
            .count();
        for item in &module.program.items {
            let Item::Impl(i) = item else { continue };
            let (key, args) = named(&i.interface);
            let Some((owner, def)) = reg.defs.get(key) else {
                d.error(
                    "E_UNKNOWN_INTERFACE",
                    format!("unknown interface `{key}`"),
                    i.span,
                );
                continue;
            };
            if owner.is_some_and(|o| o.0 as usize != m) && !def.is_pub {
                d.error("E_PRIVATE_ITEM", "private interface", i.span);
            }
            if args.len() != def.type_params.len() {
                d.error("E_TYPE_ARITY", "wrong interface argument count", i.span);
                continue;
            }
            let mut env = HashMap::from([("Self".into(), i.target.clone())]);
            for (p, a) in def.type_params.iter().zip(args) {
                if let (TypeParam::Type { name, .. }, TypeArg::Type(t)) = (p, a) {
                    env.insert(name.node.clone(), t.clone());
                } else {
                    d.error("E_TYPE_ARITY", "expected interface type argument", i.span);
                }
            }
            for (n, t) in &i.associated {
                if !def.associated.iter().any(|(a, _)| a.node == n.node)
                    || env.insert(format!("Self::{}", n.node), t.clone()).is_some()
                {
                    d.error(
                        "E_ASSOC_TYPE",
                        "unknown or duplicate associated type",
                        n.span,
                    );
                }
            }
            for (n, _) in &def.associated {
                if !env.contains_key(&format!("Self::{}", n.node)) {
                    d.error(
                        "E_ASSOC_TYPE",
                        format!("missing associated type {}", n.node),
                        i.span,
                    );
                }
            }
            // Pull associated types from super-interface impls on the same target
            // spelling so sub-interface signatures referencing `Self::Assoc` instantiate.
            for sup in &def.supers {
                for candidate in mods.iter().flat_map(|m| &m.program.items) {
                    if let Item::Impl(s) = candidate
                        && named(&s.interface).0 == named(sup).0
                        && spelling(&s.target) == spelling(&i.target)
                    {
                        for (n, t) in &s.associated {
                            env.insert(format!("Self::{}", n.node), t.clone());
                        }
                    }
                }
            }
            let head = reg.heads.len();
            reg.heads.push(Head {
                interface: key.into(),
                module: ModuleId(m as u32),
                decl: i.clone(),
                tuple: vec![],
                associated: BTreeMap::new(),
                requirements: vec![],
            });
            let mut seen = HashSet::new();
            for f in &i.methods {
                if !seen.insert(&f.name.node)
                    || !def.methods.iter().any(|g| g.name.node == f.name.node)
                {
                    d.error(
                        "E_IMPL_METHOD",
                        "duplicate or unknown implementation method",
                        f.span,
                    );
                }
            }
            for sig in &def.methods {
                let mut contract = sig.clone();
                instantiate_signature(&mut contract, &env);
                let mut f =
                    if let Some(body) = i.methods.iter().find(|f| f.name.node == sig.name.node) {
                        let mut f = body.clone();
                        for (a, b) in f.params.iter().zip(&contract.params) {
                            if a.name.node == "self" && a.ty.is_none() {
                                continue;
                            }
                            if a.ty.is_none() && b.ty.is_some() {
                                d.error("E_IMPL_SIGNATURE", "missing parameter type", a.span);
                            }
                        }
                        if f.ret_type.is_none() {
                            f.ret_type = contract.ret_type.clone();
                        }
                        instantiate_signature(&mut f, &env);
                        f
                    } else if !sig.signature_only {
                        contract.clone()
                    } else {
                        d.error(
                            "E_MISSING_METHOD",
                            format!("missing method `{}`", sig.name.node),
                            i.span,
                        );
                        continue;
                    };
                if f.effect.is_some() && sig.effect.is_none() {
                    d.error(
                        "E_IMPL_EFFECT",
                        "effectful implementation of a pure method",
                        f.span,
                    );
                }
                if f.assoc_type.is_some()
                    || f.type_params.len() != sig.type_params.len()
                    || f.params.len() != sig.params.len()
                    || f.params
                        .iter()
                        .zip(&sig.params)
                        .any(|(a, b)| a.is_mut != b.is_mut)
                {
                    d.error("E_IMPL_SIGNATURE", "method signature mismatch", f.span);
                }
                reg.methods.insert(
                    idx,
                    Method {
                        default_module: if i.methods.iter().any(|f| f.name.node == sig.name.node) {
                            None
                        } else {
                            *owner
                        },
                        name: sig.name.node.clone(),
                        head,
                        contract,
                    },
                );
                // Prepend the `impl`'s type parameters so the synthetic function
                // can be type-checked and monomorphized like a regular generic fn.
                f.type_params.splice(0..0, i.type_params.clone());
                f.name.node = format!("$impl{head}_{}", sig.name.node);
                f.assoc_type = None;
                prog.items.push(Item::Fn(f));
                idx += 1;
            }
        }
        programs.push(prog);
    }
    (reg, programs)
}

/// Borrowed call-site context shared across interface method resolution helpers.
struct MethodCall<'a> {
    /// Original receiver AST expression (used for mutable-receiver checks).
    receiver: &'a ast::Expr,
    /// Already type-checked receiver expression.
    recv: &'a TypedExpr,
    /// Called method name (e.g., `"eq"`, `"to"`, or `"index_modify"`).
    name: &'a str,
    /// Call arguments excluding the receiver.
    args: &'a [ast::CallArg],
    /// Source span covering the method call expression.
    span: Span,
}

impl TypeChecker<'_> {
    /// Constructs and caches the [`HirType::Dyn`] object layout for `bounds`.
    ///
    /// Object layout is fixed by the ordered bound list, followed by its
    /// super-interfaces in breadth-first order. A diamond contributes its common
    /// parent only once.
    ///
    /// Enforces object-safety rules: interfaces must be visible, fully applied,
    /// free of associated types, and non-empty; methods must be unambiguously
    /// named, take `self`, carry no extra type parameters or `mut` non-`self`
    /// arguments, avoid `Self` outside the receiver, and declare closed effect
    /// ceilings when effectful.
    pub(super) fn dynamic_type(&mut self, bounds: &[Type], span: Span) -> Ty {
        let key = bounds.iter().map(spelling).collect::<Vec<_>>().join(" + ");
        let mut queue = bounds.to_vec();
        let mut visited = HashSet::new();
        let mut methods = vec![];
        let mut names = HashSet::new();
        let mut pos = 0;
        while pos < queue.len() {
            let t = &queue[pos];
            pos += 1;
            let (name, args) = named(t);
            if !visited.insert(name.to_string()) {
                continue;
            }
            let Some((owner, def)) = self.interfaces.defs.get(name).cloned() else {
                self.diags
                    .error("E_UNKNOWN_INTERFACE", "unknown dynamic interface", span);
                continue;
            };
            if owner.is_some_and(|id| id != self.cur_module_id) && !def.is_pub {
                self.diags
                    .error("E_PRIVATE_ITEM", "private interface", span);
            }
            if args.len() != def.type_params.len() || !def.associated.is_empty() {
                self.diags.error(
                    "E_DYN_OBJECT_SAFETY",
                    "dynamic interface requires fully determined argument and associated types",
                    span,
                );
                continue;
            }
            let mut env = HashMap::new();
            for (param, arg) in def.type_params.iter().zip(args) {
                if let (TypeParam::Type { name, .. }, TypeArg::Type(t)) = (param, arg) {
                    env.insert(name.node.clone(), t.clone());
                }
            }
            let arguments: Vec<_> = args
                .iter()
                .map(|a| self.resolve_type_arg_as_type(a))
                .collect();
            for mut f in def.methods {
                instantiate_signature(&mut f, &env);
                if !names.insert(f.name.node.clone()) {
                    self.diags
                        .error("E_AMBIGUOUS_CALL", "ambiguous dynamic method", span);
                }
                if f.effect.as_ref().is_some_and(|e| {
                    e.explicit_tags.as_ref().is_none_or(|tags| {
                        tags.iter().any(|t| EffectTag::from_name(&t.node).is_none())
                    })
                }) {
                    self.diags.error(
                        "E_DYN_EFFECT_CEILING",
                        "dynamic methods require closed effect ceilings",
                        span,
                    );
                }
                if f.params.first().is_none_or(|p| p.name.node != "self")
                    || f.params.iter().skip(1).any(|p| p.is_mut)
                    || !f.type_params.is_empty()
                    || f.params
                        .iter()
                        .skip(1)
                        .filter_map(|p| p.ty.as_ref())
                        .chain(&f.ret_type)
                        .any(|t| spelling(t).contains("Self"))
                {
                    self.diags.error(
                        "E_DYN_OBJECT_SAFETY",
                        "dynamic method requires a receiver, fixed types and by-value arguments",
                        span,
                    );
                }
                methods.push(ObjectMethod {
                    interface: name.to_string(),
                    arguments: arguments.clone(),
                    signature: f,
                });
            }
            for mut sup in def.supers {
                substitute_type(&mut sup, &env);
                queue.push(sup);
            }
        }
        if methods.is_empty() {
            self.diags
                .error("E_DYN_OBJECT_SAFETY", "no object-safe methods", span);
        }
        self.interfaces.objects.insert(key.clone(), methods);
        Ty::Concrete(HirType::Dyn(key))
    }

    /// Returns the shared type variable for the associated-type projection
    /// `(v, name)` (e.g. `T::Item`), allocating a fresh variable on first use.
    ///
    /// A projection variable is shared by every `T::Item` in a signature and
    /// body. Resolve it only after the call has instantiated `T` and the bound
    /// via [`Self::solve_projections`].
    pub(super) fn projection(&mut self, v: u32, name: &str) -> Ty {
        self.interfaces
            .projections
            .entry((v, name.to_string()))
            .or_insert_with(|| self.subst.fresh_var())
            .clone()
    }

    /// Resolves and unifies associated-type projections at a call to generic
    /// function `idx` after its type variables have been instantiated in `inst`.
    ///
    /// For each bound recorded in [`Registry::bounds`], resolves associated
    /// types via a chained projection variable (when the receiver is still a
    /// type variable), the selected `impl` head, or built-in `Index` mappings,
    /// reporting `E_ASSOC_TYPE` on mismatch.
    pub(super) fn solve_projections(&mut self, idx: usize, inst: &CallInst, span: Span) {
        let Some(bounds) = self.interfaces.bounds.get(&idx).cloned() else {
            return;
        };
        let mut subst: HashMap<u32, Ty> = HashMap::new();
        for (v, ty) in &inst.type_vars {
            subst.insert(*v, ty.clone());
            if let Ty::Var(root) = self.subst.resolve(&Ty::Var(*v)) {
                subst.insert(root, ty.clone());
            }
        }
        let empty = HashMap::new();
        for (t, k, args) in bounds {
            let Ty::Var(v) = self.subst.resolve(&t) else {
                continue;
            };
            let Some(recv) = subst.get(&v).map(|t| self.subst.resolve(t)) else {
                continue;
            };
            let mut tuple = vec![recv.clone()];
            for arg in args {
                tuple.push(self.subst.resolve(&self.apply_scheme_subst(
                    &arg,
                    &subst,
                    &HashMap::new(),
                    &empty,
                    &empty,
                    &empty,
                )));
            }
            let key = k.as_str();
            let names: Vec<_> = self.interfaces.defs[key]
                .1
                .associated
                .iter()
                .map(|(n, _)| n.node.clone())
                .collect();
            for name in names {
                let Some(proj) = self.interfaces.projections.get(&(v, name.clone())) else {
                    continue;
                };
                let out =
                    self.apply_scheme_subst(proj, &subst, &HashMap::new(), &empty, &empty, &empty);
                let actual = if let Ty::Var(id) = recv {
                    Some(self.projection(id, &name))
                } else if let Some(head) = self.select_impl(key, &tuple, span) {
                    let h = &self.interfaces.heads[head];
                    h.associated.get(&name).and_then(|a| {
                        let (tv, cv) = self.bindings(&h.tuple, &tuple)?;
                        Some(self.apply_scheme_subst(a, &tv, &cv, &empty, &empty, &empty))
                    })
                } else if key == "Index" {
                    match &recv {
                        Ty::DynArray(t) | Ty::Array(t, _) => Some(*t.clone()),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(t) = actual
                    && self.unify_types(&t, &out, span).is_err()
                {
                    self.diags
                        .error("E_ASSOC_TYPE", "incompatible associated type", span);
                }
            }
        }
    }

    /// Validates all `impl` heads, records transitive generic bounds, and checks
    /// expanded method signatures against their instantiated contracts.
    ///
    /// Runs in three passes:
    /// 1. Resolves each `Head`'s `tuple`, `associated` types, and `requirements`,
    ///    enforcing the orphan rule (`E_ORPHAN_IMPL`), duplicate-head rejection
    ///    (`E_DUPLICATE_IMPL`), and associated-type invariance across
    ///    specializations (`E_ASSOC_TYPE_OVERRIDE`).
    /// 2. Checks that every head's super-interface and associated-type bound
    ///    requirements are satisfied by an `impl` head or [`Self::builtin_bound`].
    /// 3. Registers transitive bounds for every function in `asts` and verifies
    ///    expanded implementation methods against their [`Method::contract`].
    pub(super) fn check_impls(&mut self, asts: &[(ModuleId, &FnDecl)]) {
        for id in 0..self.interfaces.heads.len() {
            let h = &self.interfaces.heads[id];
            self.cur_module_id = h.module;
            let i = h.decl.clone();
            let key = h.interface.clone();
            self.type_param_scope = TypeParamScope::default();
            for p in &i.type_params {
                match p {
                    TypeParam::Type { name, .. } => {
                        self.type_param_scope
                            .type_vars
                            .insert(name.node.clone(), self.subst.fresh_var_id());
                    }
                    TypeParam::Const { name, .. } => {
                        self.type_param_scope
                            .const_vars
                            .insert(name.node.clone(), self.subst.fresh_var_id());
                    }
                    TypeParam::Row { name, lacks, .. } => {
                        self.type_param_scope.record_rows.insert(
                            name.node.clone(),
                            self.subst
                                .fresh_record_row(lacks.iter().map(|s| s.node.clone()).collect()),
                        );
                    }
                }
            }
            let mut tuple = vec![self.resolve_type_expr(&i.target)];
            tuple.extend(
                named(&i.interface)
                    .1
                    .iter()
                    .map(|a| self.resolve_type_arg_as_type(a)),
            );
            // A covered parameter under a constructor does not count as an uncovered T.
            let local_before_uncovered = tuple
                .iter()
                .take_while(|ty| !matches!(ty, Ty::Var(_)))
                .any(|ty| match ty {
                    Ty::Nominal { def_id, .. } => {
                        def_id.0 as usize >= self.interfaces.builtin_count
                    }
                    _ => false,
                });
            let open_row = matches!(tuple[0], Ty::Record { tail: Some(_), .. });
            if self.interfaces.defs[&key].0.is_none() && (open_row || !local_before_uncovered) {
                self.diags.error(
                    "E_ORPHAN_IMPL",
                    "foreign interface requires a local nominal before any uncovered parameter",
                    i.span,
                );
            }
            let associated: BTreeMap<_, _> = i
                .associated
                .iter()
                .map(|(n, t)| (n.node.clone(), self.resolve_type_expr(t)))
                .collect();
            let def = self.interfaces.defs[&key].1.clone();
            let mut env = HashMap::from([("Self".into(), i.target.clone())]);
            for (param, arg) in def.type_params.iter().zip(named(&i.interface).1) {
                if let (TypeParam::Type { name, .. }, TypeArg::Type(t)) = (param, arg) {
                    env.insert(name.node.clone(), t.clone());
                }
            }
            let mut requirements = vec![];
            for (target, bounds) in std::iter::once((&tuple[0], &def.supers)).chain(
                def.associated
                    .iter()
                    .filter_map(|(n, bs)| associated.get(&n.node).map(|t| (t, bs))),
            ) {
                for bound in bounds {
                    let mut b = bound.clone();
                    substitute_type(&mut b, &env);
                    let (name, args) = named(&b);
                    let mut types = vec![target.clone()];
                    types.extend(args.iter().map(|a| self.resolve_type_arg_as_type(a)));
                    requirements.push((name.to_string(), types));
                }
            }
            self.interfaces.heads[id].requirements = requirements;
            for other in &self.interfaces.heads[..id] {
                if other.interface != key {
                    continue;
                }
                let a = self.includes(&other.tuple, &tuple);
                let b = self.includes(&tuple, &other.tuple);
                if a && b {
                    self.diags.error(
                        "E_DUPLICATE_IMPL",
                        "equivalent implementation heads",
                        i.span,
                    );
                }
                let mismatch = if a {
                    !self.assoc_matches(&other.tuple, &other.associated, &tuple, &associated)
                } else if b {
                    !self.assoc_matches(&tuple, &associated, &other.tuple, &other.associated)
                } else {
                    false
                };
                if mismatch {
                    self.diags.error(
                        "E_ASSOC_TYPE_OVERRIDE",
                        "specialization cannot change an associated type",
                        i.span,
                    );
                }
            }
            self.interfaces.heads[id].tuple = tuple;
            self.interfaces.heads[id].associated = associated;
        }
        for h in &self.interfaces.heads {
            for (name, tuple) in &h.requirements {
                if !self
                    .interfaces
                    .heads
                    .iter()
                    .any(|s| s.interface == *name && self.includes(&s.tuple, tuple))
                    && !self.builtin_bound(name, tuple)
                {
                    self.diags.error(
                        "E_SUPER_INTERFACE",
                        format!("missing super-interface `{name}`"),
                        h.decl.span,
                    );
                }
            }
        }
        for (idx, (m, f)) in asts.iter().enumerate() {
            self.cur_module_id = *m;
            self.type_param_scope = TypeParamScope::default();
            let sig = self.fn_sigs[idx].clone();
            for gp in &sig.explicit_params {
                match gp {
                    GenericParamSpec::Type { name, var } => {
                        self.type_param_scope.type_vars.insert(name.clone(), *var);
                    }
                    GenericParamSpec::Row { name, var, .. } => {
                        self.type_param_scope.record_rows.insert(name.clone(), *var);
                        self.type_param_scope.effect_rows.insert(
                            name.clone(),
                            self.subst.fresh_effect_row_open(EffectSet::new()),
                        );
                    }
                    GenericParamSpec::Const { name, var } => {
                        self.type_param_scope.const_vars.insert(name.clone(), *var);
                    }
                    _ => {}
                }
            }
            for p in &f.type_params {
                if let TypeParam::Type { name, bounds, .. } = p
                    && let Some(&v) = self.type_param_scope.type_vars.get(&name.node)
                {
                    self.register_bounds(idx, v, bounds);
                }
            }
            if let Some(method) = self.interfaces.methods.get(&idx) {
                let c = method.contract.clone();
                for (p, (_, _, _, actual)) in c.params.iter().zip(&sig.params) {
                    if let Some(t) = &p.ty {
                        self.check_contract(t, actual, f.span);
                    }
                }
                if let Some(t) = &c.ret_type {
                    self.check_contract(t, &sig.ret_ty, f.span);
                }
            }
        }
        // Leave the checker without a dangling generic parameter scope.
        self.type_param_scope = TypeParamScope::default();
    }

    /// Closes a parameter's obligations transitively and appends them to
    /// [`Registry::bounds`] for function `idx`.
    ///
    /// Substitutes arguments on each edge (a super-interface may reorder or fix
    /// type arguments) and deduplicates visited interfaces by short name.
    fn register_bounds(&mut self, idx: usize, variable: u32, bounds: &[Type]) {
        let mut pending = bounds.to_vec();
        let mut seen = HashSet::new();
        while let Some(bound) = pending.pop() {
            let (key, args) = named(&bound);
            let Some((_, def)) = self.interfaces.defs.get(key) else {
                self.diags.error(
                    "E_UNKNOWN_INTERFACE",
                    format!("unknown bound {key}"),
                    bound.span,
                );
                continue;
            };
            if args.len() != def.type_params.len() {
                self.diags.error(
                    "E_TYPE_ARITY",
                    "wrong number of interface bound arguments",
                    bound.span,
                );
                continue;
            }
            if !seen.insert(key.to_string()) {
                continue;
            }
            let env = def
                .type_params
                .iter()
                .zip(args)
                .filter_map(|(p, a)| {
                    if let (TypeParam::Type { name, .. }, TypeArg::Type(t)) = (p, a) {
                        Some((name.node.clone(), t.clone()))
                    } else {
                        None
                    }
                })
                .collect();
            for mut parent in def.supers.clone() {
                substitute_type(&mut parent, &env);
                pending.push(parent);
            }
            let types = args
                .iter()
                .map(|a| self.resolve_type_arg_as_type(a))
                .collect();
            self.interfaces.bounds.entry(idx).or_default().push((
                Ty::Var(variable),
                key.into(),
                types,
            ));
        }
    }

    /// Verifies that an implementation method's resolved parameter or return type
    /// matches its instantiated interface contract `t`.
    ///
    /// Function types compare effect rows structurally (ignoring fresh row var
    /// IDs), and open record rows are accepted when mutually subsuming.
    fn check_contract(&mut self, t: &Type, actual: &Ty, span: Span) {
        let expected = self.resolve_type_expr(t);
        if let (
            Ty::Fn {
                inout: a,
                params: ps,
                ret: r,
                effect: e,
            },
            Ty::Fn {
                inout: b,
                params: qs,
                ret: s,
                effect: f,
            },
        ) = (&expected, actual)
            && a == b
            && ps == qs
            && r == s
            && self.subst.effect_row_info(*e) == self.subst.effect_row_info(*f)
        {
            return;
        }
        let equivalent_rows = matches!(actual, Ty::Record { tail: Some(_), .. })
            && matches!(expected, Ty::Record { tail: Some(_), .. })
            && overload::subsumes(&self.subst, &self.nominal_defs, actual, &expected)
            && overload::subsumes(&self.subst, &self.nominal_defs, &expected, actual);
        if expected != *actual && !equivalent_rows {
            self.diags.error(
                "E_IMPL_SIGNATURE",
                format!("implementation must use `{}`", spelling(t)),
                span,
            );
        }
    }

    /// Reports whether prelude interface `key` has a compiler-provided
    /// implementation for the resolved type `tuple`.
    ///
    /// Always returns `false` for user-defined interfaces.
    pub(super) fn builtin_bound(&self, key: &str, tuple: &[Ty]) -> bool {
        if !self
            .interfaces
            .defs
            .get(key)
            .is_some_and(|(o, _)| o.is_none())
        {
            return false;
        }
        let Some(t) = tuple.first() else { return false };
        match key {
            "Eq" | "Hashable" => {
                !self.contains_fn_type(t)
                    && self.find_foreign_opaque_for_iface(t, Some(key)).is_none()
            }
            "Display" => true,
            "Ord" => matches!(
                t,
                Ty::Concrete(HirType::Char | HirType::Str | HirType::Int(_) | HirType::Float(_))
            ),
            "Index" | "IndexMut" => match t {
                Ty::DynArray(_) | Ty::Array(..) => {
                    tuple.get(1) == Some(&Ty::int(IntKind::Usize))
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Computes a shared substitution witnessing that `actual` matches `pattern`.
    ///
    /// Subsumption checks the shape of every component. Sharing a single
    /// substitution across them preserves constraints such as `(T,T) < (T,U)`.
    fn bindings(
        &self,
        pattern: &[Ty],
        actual: &[Ty],
    ) -> Option<(HashMap<u32, Ty>, HashMap<u32, ConstDim>)> {
        let mut tv = HashMap::new();
        let mut cv = HashMap::new();
        if pattern.len() != actual.len() {
            return None;
        }
        for (p, a) in pattern.iter().zip(actual) {
            if a != p && !overload::subsumes(&self.subst, &self.nominal_defs, a, p) {
                return None;
            }
            if !overload::match_ty(&self.subst, &self.nominal_defs, a, p, &mut tv, &mut cv)
                && a != p
            {
                return None;
            }
        }
        Some((tv, cv))
    }

    /// Returns `true` if `pattern` subsumes `actual` under a single consistent
    /// type/const substitution.
    pub(super) fn includes(&self, pattern: &[Ty], actual: &[Ty]) -> bool {
        self.bindings(pattern, actual).is_some()
    }

    /// Checks whether a specialization's associated types `special` equal the
    /// general head's associated types `assoc` after instantiating `head` to `actual`.
    fn assoc_matches(
        &self,
        head: &[Ty],
        assoc: &BTreeMap<String, Ty>,
        actual: &[Ty],
        special: &BTreeMap<String, Ty>,
    ) -> bool {
        let Some((tv, cv)) = self.bindings(head, actual) else {
            return false;
        };
        let empty = HashMap::new();
        assoc.len() == special.len()
            && assoc.iter().all(|(k, t)| {
                special.get(k)
                    == Some(&self.apply_scheme_subst(t, &tv, &cv, &empty, &empty, &empty))
            })
    }

    /// Selects the most specific `impl` head in [`Registry::heads`] matching
    /// `(key, tuple)`.
    ///
    /// A head is eliminated when another matching head is strictly more specific.
    /// If multiple incomparable minimal heads remain, emits `E_AMBIGUOUS_CALL`
    /// and returns the first candidate to allow checking to continue.
    pub(super) fn select_impl(&mut self, key: &str, tuple: &[Ty], span: Span) -> Option<usize> {
        let matching: Vec<_> = self
            .interfaces
            .heads
            .iter()
            .enumerate()
            .filter(|(_, h)| h.interface == key && self.includes(&h.tuple, tuple))
            .collect();
        let mut best = matching.iter().filter(|(_, h)| {
            !matching.iter().any(|(_, other)| {
                self.includes(&h.tuple, &other.tuple) && !self.includes(&other.tuple, &h.tuple)
            })
        });
        let id = best.next()?.0;
        if best.next().is_some() {
            self.diags.error(
                "E_AMBIGUOUS_CALL",
                format!("incomparable implementations of {key}"),
                span,
            );
        }
        Some(id)
    }

    /// Resolves an unqualified method-syntax call (`receiver.name[targs](args)`).
    ///
    /// Returns `None` if no visible interface provides a matching method.
    pub(super) fn interface_call(
        &mut self,
        receiver: &ast::Expr,
        recv: &TypedExpr,
        name: &str,
        targs: &[TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        let call = MethodCall {
            receiver,
            recv,
            name,
            args,
            span,
        };
        self.resolve_method(call, targs, None)
    }

    /// Resolves an interface-qualified call (`Interface::name[targs](recv, args)`).
    ///
    /// Type-checks the first argument as the receiver and restricts lookup to
    /// `interface`. Returns `None` if `args` is empty or no matching method exists.
    pub(super) fn qualified_method(
        &mut self,
        interface: &str,
        name: &str,
        targs: &[TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        let (first, rest) = args.split_first()?;
        let recv = self.check_expr(&first.expr, None);
        let call = MethodCall {
            receiver: &first.expr,
            recv: &recv,
            name,
            args: rest,
            span,
        };
        self.resolve_method(call, targs, Some(interface))
    }

    /// Core resolver for static, `dyn`, and deferred interface method calls.
    ///
    /// Handles literal defaulting (`IntLit` -> `i64`, `FloatLit` -> `f64`),
    /// immediate `dyn` vtable dispatch, module visibility/import checks, the
    /// `From::to[T]` sugar (which swaps `Self` and `T` and dispatches to `from`),
    /// interface type-argument inference with contextual unsuffixed integer hints,
    /// deferred dispatch on open receivers, and concrete static calls.
    fn resolve_method(
        &mut self,
        call: MethodCall<'_>,
        targs: &[TypeArg],
        qualified: Option<&str>,
    ) -> Option<TypedExpr> {
        let MethodCall {
            receiver,
            recv,
            name,
            args,
            span,
        } = call;
        let ty = match self.subst.resolve(&recv.ty) {
            Ty::IntLit(_) => Ty::int(IntKind::I64),
            Ty::FloatLit(_) => Ty::float(FloatKind::F64),
            ty => ty,
        };
        if let Ty::Concrete(HirType::Dyn(key)) = &ty {
            return self.dynamic_call(key, receiver, recv, name, args, span);
        }
        let mut selected = None;
        let mut deferred = None;
        let keys: Vec<_> = self
            .interfaces
            .defs
            .iter()
            .filter(|(_, (_, def))| {
                def.methods.iter().any(|m| m.name.node == name)
                    || name == "to" && def.name.node == "From"
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            if qualified.is_some_and(|q| q != key) {
                continue;
            }
            let (owner, def) = &self.interfaces.defs[&key];
            if owner.is_some_and(|id| id != self.cur_module_id)
                && (!def.is_pub
                    || !self.imported_items[self.cur_module_id.0 as usize].contains_key(&key))
                && !self
                    .interfaces
                    .methods
                    .get(&self.cur_fn_idx)
                    .is_some_and(|m| self.interfaces.heads[m.head].interface == key)
            {
                continue;
            }
            let bound_args = self
                .interfaces
                .bounds
                .get(&self.cur_fn_idx)
                .and_then(|bs| {
                    bs.iter()
                        .find(|(t, k, _)| self.subst.resolve(t) == ty && k == &key)
                })
                .map(|(_, _, args)| args.clone());
            let mut tuple = vec![ty.clone()];
            // `x.to[T]()` desugars to `From[typeof(x)]::from(x) -> T`, placing
            // the target type `T` in the `Self` slot of `tuple`.
            let method = if key == "From" && name == "to" {
                if targs.len() != 1 || !args.is_empty() {
                    continue;
                }
                tuple.insert(0, self.resolve_type_arg_as_type(&targs[0]));
                "from"
            } else {
                let (_, def) = &self.interfaces.defs[&key];
                if !def.methods.iter().any(|m| {
                    m.name.node == name && m.params.first().is_some_and(|p| p.name.node == "self")
                }) {
                    continue;
                }
                let count = def.type_params.len();
                if count > 0
                    && bound_args.is_none()
                    && !self
                        .interfaces
                        .heads
                        .iter()
                        .any(|h| h.interface == key && self.includes(&h.tuple[..1], &tuple))
                {
                    continue;
                }
                if count > 0 {
                    if let Some(bs) = &bound_args {
                        tuple.extend(bs.clone());
                    } else if targs.len() == count {
                        tuple.extend(targs.iter().map(|a| self.resolve_type_arg_as_type(a)));
                    } else if args.len() >= count {
                        let pattern = def.methods.iter().find(|f| f.name.node == name)?.clone();
                        let generics = def.type_params.clone();
                        for (pos, param) in generics.iter().enumerate() {
                            let TypeParam::Type { name, .. } = param else {
                                continue;
                            };
                            let arg_pos = pattern
                                .params
                                .iter()
                                .skip(1)
                                .position(|p| {
                                    p.ty.as_ref().is_some_and(|t| named(t).0 == name.node)
                                })
                                .unwrap_or(pos);
                            let a = args.get(arg_pos)?;
                            let val = self.check_expr(&a.expr, None);
                            let actual = self.subst.resolve(&val.ty);
                            // If the receiver fixes an index type, give unsuffixed indices its context.
                            let mut fixed = self
                                .interfaces
                                .heads
                                .iter()
                                .filter(|h| {
                                    h.interface == key && self.includes(&h.tuple[..1], &tuple[..1])
                                })
                                .filter_map(|h| h.tuple.get(pos + 1));
                            let only = fixed.next().filter(|first| fixed.all(|t| t == *first));
                            tuple.push(match (actual, only) {
                                (Ty::IntLit(_), Some(t @ Ty::Concrete(HirType::Int(_)))) => {
                                    t.clone()
                                }
                                (Ty::IntLit(_), _) => Ty::int(IntKind::I64),
                                (Ty::FloatLit(_), _) => Ty::float(FloatKind::F64),
                                (t, _) => t,
                            });
                        }
                    } else {
                        continue;
                    }
                }
                name
            };
            // Open receivers retain the interface obligation. Choosing the blanket
            // method here would leak its effects and freeze specialization too early.
            if matches!(ty, Ty::Var(_) | Ty::Record { tail: Some(_), .. }) && key != "From" {
                let bounded = bound_args.is_some();
                let general = self.select_impl(&key, &tuple, span);
                if bounded || general.is_some() {
                    if selected.is_some() || deferred.is_some() {
                        self.diags.error(
                            "E_AMBIGUOUS_CALL",
                            "multiple applicable interface methods",
                            span,
                        );
                    }
                    deferred = Some((key, tuple, general));
                    continue;
                }
            }
            if let Some(head) = self.select_impl(&key, &tuple, span)
                && let Some((&idx, _)) = self
                    .interfaces
                    .methods
                    .iter()
                    .find(|(_, m)| m.head == head && m.name == method)
            {
                if selected.is_some() || deferred.is_some() {
                    self.diags.error(
                        "E_AMBIGUOUS_CALL",
                        "multiple applicable interface methods",
                        span,
                    );
                }
                selected = Some(idx);
            }
        }
        if let Some((key, tuple, general)) = deferred {
            return self.deferred_call(key, tuple, general, call);
        }
        let idx = selected?;
        let is_mut = self.fn_sigs[idx].params.first().is_some_and(|p| p.2);
        let mut full = vec![ast::CallArg {
            expr: receiver.clone(),
            span: receiver.span,
            is_mut,
        }];
        full.extend_from_slice(args);
        Some(self.check_user_fn_call_inner(
            FnId(idx as u32),
            name,
            &[],
            &full,
            Some((receiver, recv.clone(), is_mut)),
            span,
        ))
    }

    /// Type-checks a method call against a `dyn` object's cached vtable layout.
    ///
    /// Enforces effect ceilings in pure callers, records explicit effect tags,
    /// checks arity and argument coercions, validates mutable receivers, and
    /// emits [`TypedExprKind::DynCall`] with a 1-based vtable slot index
    /// (`slot + 1`).
    fn dynamic_call(
        &mut self,
        key: &str,
        receiver: &ast::Expr,
        recv: &TypedExpr,
        name: &str,
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        let (slot, method) = self
            .interfaces
            .objects
            .get(key)?
            .iter()
            .enumerate()
            .find(|(_, m)| m.signature.name.node == name)?;
        let f = method.signature.clone();
        if let Some(e) = &f.effect {
            if !self.cur_is_effectful() {
                self.diags.error(
                    "E_EFFECT_IN_PURE_FN",
                    "effectful dynamic call in pure function",
                    span,
                );
            }
            for tag in e.explicit_tags.iter().flatten() {
                if let Some(tag) = EffectTag::from_name(&tag.node) {
                    self.record_direct_effect(tag);
                }
            }
        }
        self.check_arity(name, args.len(), f.params.len().saturating_sub(1), span);
        let mut checked = vec![];
        for (arg, p) in args.iter().zip(f.params.iter().skip(1)) {
            let t =
                p.ty.as_ref()
                    .map(|t| self.resolve_type_expr(t))
                    .unwrap_or_else(|| self.subst.fresh_var());
            let v = self.check_expr(&arg.expr, Some(&t));
            self.coerce_or_error(&v.ty, &t, arg.span);
            checked.push((v, t));
        }
        let ret = f
            .ret_type
            .as_ref()
            .map(|t| self.resolve_type_expr(t))
            .unwrap_or_else(Ty::unit);
        return Some(TypedExpr {
            kind: TypedExprKind::DynCall {
                mut_local: if f.params.first().is_some_and(|p| p.is_mut) {
                    Some(self.require_mut_receiver(receiver, name, span).0)
                } else {
                    None
                },
                receiver: Box::new(recv.clone()),
                slot: slot + 1,
                args: checked,
            },
            ty: ret,
            span,
        });
    }

    /// Type-checks an interface method call on an open receiver (type variable
    /// or open record row) without committing to a concrete implementation yet.
    ///
    /// Substitutes `Self`, interface type arguments, and `Self::Assoc`
    /// projections (preferring the general matching impl head `general` before
    /// falling back to [`Self::projection`]), then emits
    /// [`TypedExprKind::Dispatch`] for monomorphization to resolve.
    fn deferred_call(
        &mut self,
        key: String,
        tuple: Vec<Ty>,
        general: Option<usize>,
        call: MethodCall<'_>,
    ) -> Option<TypedExpr> {
        let MethodCall {
            receiver,
            recv,
            name,
            args,
            span,
        } = call;
        let ty = tuple[0].clone();
        let def = self.interfaces.defs[&key].1.clone();
        let sig = def.methods.iter().find(|f| f.name.node == name)?;
        self.check_arity(name, args.len(), sig.params.len().saturating_sub(1), span);
        let mut_local = if sig.params[0].is_mut {
            Some(self.require_mut_receiver(receiver, name, span).0)
        } else {
            None
        };
        let mut full = vec![TypedCallArg {
            expr: recv.clone(),
            param_ty: ty.clone(),
            mut_local,
        }];
        let resolve = |tc: &mut Self, t: &Type| {
            let n = named(t).0;
            if let K::Named { path, .. } = &t.kind
                && path.len() == 2
                && path[0] == "Self"
                && let Some(id) = general
            {
                let head = &tc.interfaces.heads[id];
                if let Some(assoc) = head.associated.get(n)
                    && let Some((tv, cv)) = tc.bindings(&head.tuple, &tuple)
                {
                    let empty = HashMap::new();
                    return tc.apply_scheme_subst(assoc, &tv, &cv, &empty, &empty, &empty);
                }
            }
            if let K::Named { path, .. } = &t.kind
                && path.len() == 2
                && path[0] == "Self"
                && let Ty::Var(v) = ty
            {
                return tc.projection(v, n);
            }
            if n == "Self" {
                return ty.clone();
            }
            for (p, a) in def.type_params.iter().zip(&tuple[1..]) {
                if let TypeParam::Type { name, .. } = p
                    && name.node == n
                {
                    return a.clone();
                }
            }
            tc.resolve_type_expr(t)
        };
        for (p, a) in sig.params[1..].iter().zip(args) {
            let exp =
                p.ty.as_ref()
                    .map(|t| resolve(self, t))
                    .unwrap_or_else(|| self.subst.fresh_var());
            let expr = self.check_expr(&a.expr, Some(&exp));
            self.coerce_or_error(&expr.ty, &exp, a.span);
            full.push(TypedCallArg {
                expr,
                param_ty: exp,
                mut_local: None,
            });
        }
        let ret = sig
            .ret_type
            .as_ref()
            .map(|t| resolve(self, t))
            .unwrap_or_else(Ty::unit);
        return Some(TypedExpr {
            kind: TypedExprKind::Dispatch {
                interface: key,
                params: tuple[1..].to_vec(),
                method: name.into(),
                args: full,
            },
            ty: ret,
            span,
        });
    }
}
