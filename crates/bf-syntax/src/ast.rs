//! Abstract Syntax Tree (AST) for Blowfish.
//!
//! This module defines the untyped syntactic representation produced by
//! `crate::parser` and consumed across downstream compiler stages (`bf-types`,
//! `bf-stdlib`, `bf-analyzer`, and `bf-cli`). All AST nodes derive
//! `serde::Serialize` for structured dumping and carry byte-offset source
//! locations via [`bf_diagnostics::Span`] and [`bf_diagnostics::Spanned`].
//!
//! The tree is organized into four main families:
//!
//! - **Top-level declarations**: [`Program`], [`Item`], [`InterfaceDecl`],
//!   [`ImplDecl`], [`TypeDecl`], [`AliasDecl`], [`ConstDecl`], [`UseDecl`], and
//!   [`FnDecl`] (including [`Foreign`] FFI metadata).
//! - **Type syntax & generics**: [`TypeExpr`], [`TypeParam`], [`TypeArg`],
//!   [`ConstExpr`], and [`EffectSpec`].
//! - **Executable code**: [`Block`], [`Stmt`], [`Place`], [`Expr`],
//!   [`UnaryOp`], and [`BinaryOp`].
//! - **Patterns**: [`Pattern`], [`MatchArm`], and [`RecordPatField`].
//!
//! In addition to node definitions, this module provides deterministic
//! pretty-printing via [`format_program`] and [`fmt_type`] for `bf dump ast`.

use bf_diagnostics::{Span, Spanned};
use serde::Serialize;
use std::fmt::Write as _;

/// Root AST node representing a single parsed Blowfish source file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Program {
    /// Leading module-level doc comments (`//! ...`) collected in source order.
    pub module_docs: Vec<String>,
    /// Top-level declarations in the module, in source order.
    pub items: Vec<Item>,
}

/// A top-level declaration within a [`Program`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Item {
    /// Interface (trait-like) declaration.
    Interface(InterfaceDecl),
    /// Interface implementation block for a target type.
    Impl(ImplDecl),
    /// Module or symbol import declaration (`use ...`).
    Use(UseDecl),
    /// Nominal type declaration (`type Name = ...`).
    Type(TypeDecl),
    /// Transparent type alias declaration (`alias Name = ...`).
    Alias(AliasDecl),
    /// Module-level compile-time constant (`const NAME: T = ...`).
    Const(ConstDecl),
    /// Function, associated function, or foreign (`extern`) declaration.
    Fn(FnDecl),
}

/// Declaration of a Blowfish interface, including super-interfaces, associated
/// types, and method signatures or default implementations.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InterfaceDecl {
    /// Preceding item doc comments (`/// ...`).
    pub docs: Vec<String>,
    /// Whether the interface is exported with `pub`.
    pub is_pub: bool,
    /// Interface identifier with its source span.
    pub name: Spanned<String>,
    /// Generic type, row, or const parameters declared inside `[...]`.
    pub type_params: Vec<TypeParam>,
    /// Super-interface bounds required by any implementing type.
    pub supers: Vec<TypeExpr>,
    /// Associated type declarations as `(name, bounds)` pairs.
    pub associated: Vec<(Spanned<String>, Vec<TypeExpr>)>,
    /// Methods declared on the interface (signature-only or with default bodies).
    pub methods: Vec<FnDecl>,
    /// Full span covering the interface declaration.
    pub span: Span,
}

/// Implementation of an interface for a specific target type.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImplDecl {
    /// Generic parameters introduced by the `impl[...]` header.
    pub type_params: Vec<TypeParam>,
    /// Interface type being implemented (possibly parameterized).
    pub interface: TypeExpr,
    /// Concrete or generic target type receiving the implementation.
    pub target: TypeExpr,
    /// Associated type definitions as `(name, target_type)` pairs.
    pub associated: Vec<(Spanned<String>, TypeExpr)>,
    /// Method implementations fulfilling the interface.
    pub methods: Vec<FnDecl>,
    /// Full span covering the `impl` block.
    pub span: Span,
}

/// A generic parameter declared inside `[...]` on items such as types, aliases,
/// interfaces, impls, and functions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypeParam {
    /// Type parameter (`T` or `T: Bound1 + Bound2`).
    Type {
        /// Parameter name.
        name: Spanned<String>,
        /// Required interface bounds.
        bounds: Vec<TypeExpr>,
        /// Full span covering the parameter and its bounds.
        span: Span,
    },
    /// Row parameter (`r` or `r \ {f, g}` with explicit lacks constraints).
    Row {
        /// Row variable name.
        name: Spanned<String>,
        /// Field or tag labels excluded from this row.
        lacks: Vec<Spanned<String>>,
        /// Full span covering the parameter and any lacks clause.
        span: Span,
    },
    /// Const generic parameter (`const N: usize`).
    Const {
        /// Constant parameter name.
        name: Spanned<String>,
        /// Type annotation constraining the constant parameter.
        ty: TypeExpr,
        /// Full span covering the parameter declaration.
        span: Span,
    },
}

/// Nominal type declaration (`[repr(C)] [pub] [opaque] type Name[...] = Body`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypeDecl {
    /// Whether the type carries `repr(C)`. Type checking requires concrete,
    /// non-recursive records with C-compatible fields.
    pub repr_c: bool,
    /// Preceding item doc comments (`/// ...`).
    pub docs: Vec<String>,
    /// Whether the type is exported with `pub`.
    pub is_pub: bool,
    /// Whether the type's representation is hidden outside its defining module.
    pub is_opaque: bool,
    /// Declared type name.
    pub name: Spanned<String>,
    /// Generic parameters declared inside `[...]`.
    pub type_params: Vec<TypeParam>,
    /// Underlying type expression defining the nominal type's representation.
    pub body: TypeExpr,
    /// Full span covering the type declaration.
    pub span: Span,
}

/// Transparent type alias declaration (`[pub] alias Name[...] = Body`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AliasDecl {
    /// Preceding item doc comments (`/// ...`).
    pub docs: Vec<String>,
    /// Whether the alias is exported with `pub`.
    pub is_pub: bool,
    /// Alias name.
    pub name: Spanned<String>,
    /// Generic parameters declared inside `[...]`.
    pub type_params: Vec<TypeParam>,
    /// Aliased type expression.
    pub body: TypeExpr,
    /// Full span covering the alias declaration.
    pub span: Span,
}

/// Module-level constant declaration (`[pub] const NAME: Type = Expr`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConstDecl {
    /// Preceding item doc comments (`/// ...`).
    pub docs: Vec<String>,
    /// Whether the constant is exported with `pub`.
    pub is_pub: bool,
    /// Constant identifier.
    pub name: Spanned<String>,
    /// Explicit type annotation.
    pub ty: TypeExpr,
    /// Initializer expression.
    pub value: Expr,
    /// Full span covering the constant declaration.
    pub span: Span,
}

/// Single entry inside a grouped `use` import list (e.g., `Map as HashMap`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UseImportItem {
    /// Imported symbol name within the parent module path.
    pub name: Spanned<String>,
    /// Optional local rename introduced with `as`.
    pub alias: Option<Spanned<String>>,
}

/// Module or symbol import declaration (`[pub] use path[::group | as alias]`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UseDecl {
    /// Whether the import is re-exported with `pub`.
    pub is_pub: bool,
    /// Colon-separated module or item path segments.
    pub path: Vec<Spanned<String>>,
    /// Optional alias for a non-grouped import (`use a::b as c`).
    pub alias: Option<Spanned<String>>,
    /// Non-empty for grouped imports such as `use std::collections::{Vec, Map}`.
    pub group: Vec<UseImportItem>,
    /// Full span covering the `use` declaration.
    pub span: Span,
}

/// Effect annotation on a function declaration, closure, or function type.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EffectSpec {
    /// `None` for bare `effect fn` (infers any subset); `Some(tags)` for `effect<io, ...> fn`.
    pub explicit_tags: Option<Vec<Spanned<String>>>,
    /// Full span covering the `effect` annotation.
    pub span: Span,
}

/// Single parameter in a function declaration or closure parameter list.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Param {
    /// Whether the parameter is declared `mut`.
    pub is_mut: bool,
    /// Parameter binding name.
    pub name: Spanned<String>,
    /// Optional type annotation (omitted only where inference is allowed, such as closures).
    pub ty: Option<TypeExpr>,
    /// Full span covering the parameter.
    pub span: Span,
}

/// Foreign Function Interface (FFI) metadata attached to an `extern` [`FnDecl`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Foreign {
    /// Calling convention / ABI identifier (e.g., `"C"` or `"rust"`).
    pub abi: String,
    /// Optional library or source module name (`from "..."`).
    /// When present, type checking requires ASCII alphanumerics, `-`, or `_`.
    pub source: Option<String>,
    /// `true` if this Blowfish function is exported to foreign code; `false` if imported.
    pub export: bool,
}
/// Function, method, associated function, or foreign declaration.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FnDecl {
    /// Present for `extern` declarations (imports or exports).
    pub foreign: Option<Foreign>,
    /// Zero-based indices into `params` marked with `ref` (valid only on `extern`
    /// functions and required to be disjoint from `Param::is_mut`).
    pub refs: Vec<usize>,
    /// `true` when the declaration omits a body (e.g., interface requirements or foreign imports).
    pub signature_only: bool,
    /// Preceding item doc comments (`/// ...`).
    pub docs: Vec<String>,
    /// Whether the function is exported with `pub`.
    pub is_pub: bool,
    /// Optional `effect` annotation; `None` denotes a pure function.
    pub effect: Option<EffectSpec>,
    /// Optional associated type path for `fn Type.func[...](...)` (`LANGUAGE.md §3.6`).
    pub assoc_type: Option<Vec<Spanned<String>>>,
    /// Function identifier.
    pub name: Spanned<String>,
    /// Generic type, row, or const parameters declared inside `[...]`.
    pub type_params: Vec<TypeParam>,
    /// Ordered list of formal parameters.
    pub params: Vec<Param>,
    /// Optional explicit return type annotation (`-> T`); omitted means `()`.
    pub ret_type: Option<TypeExpr>,
    /// Function body block. For `signature_only` declarations, this is an empty placeholder block.
    pub body: Block,
    /// Full span covering the function declaration.
    pub span: Span,
}

/// Compile-time constant expression used in `[T; ConstExpr]`, `[val; ConstExpr]`, and `TypeArgs`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConstExpr {
    /// Syntactic form of the constant expression.
    pub kind: ConstExprKind,
    /// Source span of the constant expression.
    pub span: Span,
}

/// Syntactic variants allowed inside a [`ConstExpr`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ConstExprKind {
    /// Unsigned integer literal value.
    IntLit(u128),
    /// Qualified or unqualified path referencing a const parameter or constant.
    Path(Vec<String>),
    /// Unary operator applied to a constant sub-expression.
    Unary {
        op: UnaryOp,
        expr: Box<ConstExpr>,
    },
    /// Binary operator applied to two constant sub-expressions.
    Binary {
        op: BinaryOp,
        lhs: Box<ConstExpr>,
        rhs: Box<ConstExpr>,
    },
}

/// Generic argument inside `[...]`: a type expression, a const expression, or an effect row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypeArg {
    /// Type argument.
    Type(TypeExpr),
    /// Compile-time constant argument.
    Const(ConstExpr),
    /// Explicit effect row argument (`<tag1, tag2, ...>`).
    EffectRow {
        tags: Vec<Spanned<String>>,
        span: Span,
    },
}

impl TypeArg {
    /// Returns the source [`Span`] covering this generic argument.
    pub fn span(&self) -> Span {
        match self {
            TypeArg::Type(t) => t.span,
            TypeArg::Const(c) => c.span,
            TypeArg::EffectRow { span, .. } => *span,
        }
    }

    /// Returns the inner [`TypeExpr`] if this argument is [`TypeArg::Type`], or `None` otherwise.
    pub fn as_type(&self) -> Option<&TypeExpr> {
        match self {
            TypeArg::Type(t) => Some(t),
            _ => None,
        }
    }
}

/// Single field entry within a structural record type expression (`{ name[?]: T }`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordTypeField {
    /// Preceding field doc comments (`/// ...`).
    pub docs: Vec<String>,
    /// Field label.
    pub name: Spanned<String>,
    /// Whether the field is optional (`field?: T`).
    pub optional: bool,
    /// Field type expression.
    pub ty: TypeExpr,
    /// Full span covering the field declaration.
    pub span: Span,
}

/// A spanned type expression node.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypeExpr {
    /// Syntactic form of the type expression.
    pub kind: TypeExprKind,
    /// Source span covering the entire type expression.
    pub span: Span,
}

/// Syntactic forms of Blowfish type expressions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypeExprKind {
    /// Existential interface object type (`dyn Bound` or `dyn (A + B)`).
    Dyn(Vec<TypeExpr>),
    /// Named type or type parameter path with optional generic arguments (`Vec[Int]`).
    Named {
        path: Vec<String>,
        args: Vec<TypeArg>,
    },
    /// Unit type (`()`).
    Unit,
    /// Tuple type (`(T1, T2, ...)` or single-element `(T,)`).
    Tuple(Vec<TypeExpr>),
    /// Fixed-size array type (`[T; N]`).
    Array {
        elem: Box<TypeExpr>,
        len: ConstExpr,
    },
    /// Structural record type (`{ f: T, ..r }`).
    Record {
        fields: Vec<RecordTypeField>,
        /// Optional open row tail (`..r`).
        tail: Option<Spanned<String>>,
    },
    /// Nullable wrapper type (`T?`).
    Nullable(Box<TypeExpr>),
    /// Structural polymorphic variant type (`[#A(T) | #B | ..r]`).
    Variant {
        arms: Vec<VariantTypeArm>,
        /// Optional open variant row tail (`| ..r`).
        tail: Option<Spanned<String>>,
    },
    /// Function or closure type (`[effect] fn([mut] T1, T2) [-> R]`).
    Fn {
        /// Whether the parameter list began with `mut` (indicating a leading mutable parameter).
        inout: bool,
        /// Optional effect annotation on the function type.
        effect: Option<EffectSpec>,
        /// Parameter types in order.
        params: Vec<TypeExpr>,
        /// Optional return type; `None` denotes `()`.
        ret: Option<Box<TypeExpr>>,
    },
}

/// Single tagged constructor arm within a [`TypeExprKind::Variant`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VariantTypeArm {
    /// Tag identifier without the leading `#`.
    pub tag: String,
    /// Positional payload types; empty for nullary tags.
    pub payload: Vec<TypeExpr>,
    /// Source span covering the variant arm.
    pub span: Span,
}

/// A braced block of statements with an optional trailing result expression.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Block {
    /// Ordered sequence of statements executed before the tail expression.
    pub stmts: Vec<Stmt>,
    /// Optional final expression whose value becomes the value of the block.
    pub tail_expr: Option<Box<Expr>>,
    /// Span covering the opening `{` through the closing `}`.
    pub span: Span,
}

/// A spanned statement node inside a [`Block`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stmt {
    /// Syntactic form of the statement.
    pub kind: StmtKind,
    /// Source span covering the statement.
    pub span: Span,
}

/// Assignable place path (`ident`, `a[i]`, `a.b`, etc.).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Place {
    /// Root variable name being assigned into.
    pub base: Spanned<String>,
    /// Chained field, tuple-index, or array-index projections applied to `base`.
    pub projections: Vec<PlaceProj>,
    /// Full span covering the place expression.
    pub span: Span,
}

/// A single projection step in an assignable [`Place`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum PlaceProj {
    /// Named record/struct field projection (`.field`).
    Field(Spanned<String>),
    /// Positional tuple projection (`.0`).
    TupleIndex(Spanned<usize>),
    /// Index projection (`[expr]`).
    Index(Expr),
}

/// Syntactic forms of statements allowed inside a [`Block`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum StmtKind {
    /// Local binding (`let [mut] pattern[: T] = expr`).
    Let {
        is_mut: bool,
        pattern: Pattern,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    /// Assignment to an existing mutable [`Place`] (`target = value`).
    Assign {
        target: Place,
        value: Expr,
    },
    /// Condition-controlled loop (`while cond { ... }`).
    While {
        cond: Expr,
        body: Block,
    },
    /// Pattern-controlled loop (`while let pattern = scrutinee { ... }`).
    WhileLet {
        pattern: Pattern,
        scrutinee: Expr,
        body: Block,
    },
    /// Iterator loop (`for pattern in iter { ... }`).
    For {
        pattern: Pattern,
        iter: Expr,
        body: Block,
    },
    /// Expression evaluated as a statement (its result is discarded).
    Expr(Expr),
}

/// Unary prefix operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum UnaryOp {
    /// Arithmetic negation (`-x`).
    Neg,
    /// Logical negation (`not x`).
    Not,
}

/// Binary infix operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum BinaryOp {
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

/// A spanned expression node.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Expr {
    /// Syntactic form of the expression.
    pub kind: ExprKind,
    /// Source span covering the expression.
    pub span: Span,
}

/// Single segment of an interpolated string literal (`LANGUAGE.md §2.1`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum InterpPart {
    /// Unescaped literal text segment.
    Literal(String),
    /// Embedded expression evaluated and formatted into the string.
    Expr(Expr),
}

/// Argument passed to a function, method, or tag constructor; supports explicit call-site `mut`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CallArg {
    /// Whether the caller explicitly marked this argument `mut`.
    pub is_mut: bool,
    /// Argument expression.
    pub expr: Expr,
    /// Full span covering the argument (including any leading `mut`).
    pub span: Span,
}

/// Single `name: expr` field initializer inside a record literal.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordLitField {
    /// Field label.
    pub name: Spanned<String>,
    /// Value expression assigned to the field.
    pub value: Expr,
    /// Full span covering the field initializer.
    pub span: Span,
}

/// Syntactic forms of Blowfish expressions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ExprKind {
    /// Unsigned integer literal (negation is represented as [`ExprKind::Unary`]).
    IntLit(u128),
    /// Floating-point literal.
    FloatLit(f64),
    /// Boolean literal (`true` or `false`).
    BoolLit(bool),
    /// Unicode scalar character literal.
    CharLit(char),
    /// Plain string literal.
    StrLit(String),
    /// Raw byte string literal (`b"..."`).
    BytesLit(Vec<u8>),
    /// Interpolated string literal composed of literal and expression parts.
    InterpStr(Vec<InterpPart>),
    /// Null literal (`null`).
    NullLit,
    /// Unit value literal (`()`).
    UnitLit,
    /// Unqualified variable or function identifier.
    Ident(String),
    /// Module-qualified value path (`a::b::c`).
    Path(Vec<String>),
    /// Type reference expression for associated functions (`Vec.new[Int]()`, `Bytes.from(s)`),
    /// nominal tuple/ADT constructors (`UserId(42)`, `Shape(#Circle(3.0))`), or `const` paths.
    TypeRef {
        path: Vec<String>,
        type_args: Vec<TypeArg>,
    },
    /// Polymorphic variant tag constructor (`#Tag` or `#Tag(a, b)`).
    Tag {
        name: String,
        args: Vec<Expr>,
    },
    /// Tuple literal (`(a, b)` or single-element `(a,)`).
    TupleLit(Vec<Expr>),
    /// Array literal (`[a, b, c]`).
    ArrayLit(Vec<Expr>),
    /// Repeated-element array literal (`[elem; count]`).
    ArrayRepeat {
        elem: Box<Expr>,
        count: ConstExpr,
    },
    /// Structural record literal with optional spread base (`{ ..base, f: v }`).
    RecordLit {
        base: Option<Box<Expr>>,
        fields: Vec<RecordLitField>,
    },
    /// Nominal record literal (`Path[Args] { ..base, f: v }`).
    NominalRecordLit {
        path: Vec<String>,
        type_args: Vec<TypeArg>,
        base: Option<Box<Expr>>,
        fields: Vec<RecordLitField>,
    },
    /// Unary prefix operation.
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    /// Binary infix operation.
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// Right-associative null-coalescing (`a ?? b`).
    Coalesce {
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// First-class range expression (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`).
    Range {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    /// Indexing expression (`receiver[index]`).
    Index {
        receiver: Box<Expr>,
        index: Box<Expr>,
    },
    /// Postfix error propagation (`expr?`).
    Try(Box<Expr>),
    /// Direct function, closure, or constructor call (`callee[T](args)`).
    Call {
        callee: Box<Expr>,
        type_args: Vec<TypeArg>,
        args: Vec<CallArg>,
    },
    /// Method call (`receiver.method[T](args)`).
    MethodCall {
        receiver: Box<Expr>,
        method: Spanned<String>,
        type_args: Vec<TypeArg>,
        args: Vec<CallArg>,
    },
    /// Named field access (`receiver.field`).
    FieldAccess {
        receiver: Box<Expr>,
        field: Spanned<String>,
    },
    /// Positional tuple access (`receiver.0`).
    TupleIndex {
        receiver: Box<Expr>,
        index: Spanned<usize>,
    },
    /// Short-circuiting null-safe field access (`x?.field`).
    OptFieldAccess {
        receiver: Box<Expr>,
        field: Spanned<String>,
    },
    /// Short-circuiting null-safe tuple index (`x?.0`).
    OptTupleIndex {
        receiver: Box<Expr>,
        index: Spanned<usize>,
    },
    /// Short-circuiting null-safe method call (`x?.method(args)`).
    OptMethodCall {
        receiver: Box<Expr>,
        method: Spanned<String>,
        type_args: Vec<TypeArg>,
        args: Vec<CallArg>,
    },
    /// Worker/actor spawn expression (`spawn` or `try_spawn`).
    ///
    /// When `inbox` is `None`, the worker runs as a fork-join task with message
    /// type `Never`; when `Some(name)`, it receives an `Inbox` handle with an
    /// optional bounded `capacity`.
    Spawn {
        /// `true` for `try_spawn` (returns a fallible variant), `false` for `spawn`.
        fallible: bool,
        /// Optional mailbox handle binding name inside `body`.
        inbox: Option<Spanned<String>>,
        /// Optional mailbox capacity expression (`usize`).
        capacity: Option<Box<Expr>>,
        /// Worker body executed concurrently.
        body: Block,
    },
    /// Anonymous function / closure literal (`[effect] fn(params) [-> ret] { body }`).
    Closure {
        effect: Option<EffectSpec>,
        params: Vec<Param>,
        ret_type: Option<TypeExpr>,
        body: Block,
    },
    /// Block expression evaluating to its tail expression or `()`.
    Block(Block),
    /// Conditional expression (`if cond { ... } [else ...]`).
    If {
        cond: Box<Expr>,
        then_block: Block,
        else_branch: Option<Box<Expr>>,
    },
    /// Pattern-matching conditional (`if let pat = scrutinee { ... } [else ...]`).
    IfLet {
        pattern: Pattern,
        scrutinee: Box<Expr>,
        then_block: Block,
        else_branch: Option<Box<Expr>>,
    },
    /// Exhaustive pattern match expression (`match scrutinee { ... }`).
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    /// Infinite loop expression (`loop { ... }`), exited via `break`.
    Loop {
        body: Block,
    },
    /// Loop exit expression (`break [value]`).
    Break {
        value: Option<Box<Expr>>,
    },
    /// Skip to the next iteration of the enclosing loop.
    Continue,
    /// Early return from the enclosing function or closure (`return [value]`).
    Return {
        value: Option<Box<Expr>>,
    },
}

/// Single arm within an [`ExprKind::Match`] expression (`pattern [if guard] => body`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MatchArm {
    /// Pattern matched against the scrutinee.
    pub pattern: Pattern,
    /// Optional boolean guard evaluated after `pattern` matches.
    pub guard: Option<Expr>,
    /// Expression evaluated when this arm is selected.
    pub body: Expr,
    /// Full span covering the match arm.
    pub span: Span,
}

/// Single field entry within a record or nominal record destructuring pattern.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordPatField {
    /// Whether shorthand binding (`{ mut host }`) binds mutably.
    pub is_mut: bool,
    /// Matched field label.
    pub name: Spanned<String>,
    /// `None` for shorthand `{ host }` or `{ mut host }`.
    pub pattern: Option<Pattern>,
    /// Full span covering the field pattern.
    pub span: Span,
}

/// A spanned pattern node used in bindings, loops, conditionals, and `match` arms.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pattern {
    /// Syntactic form of the pattern.
    pub kind: PatternKind,
    /// Source span covering the pattern.
    pub span: Span,
}

/// Syntactic forms of Blowfish patterns.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum PatternKind {
    /// Wildcard pattern (`_`) that matches anything without binding.
    Wildcard,
    /// Variable binding (`x` or `mut x`).
    Binding {
        is_mut: bool,
        name: String,
    },
    /// Signed integer literal pattern.
    IntLit {
        neg: bool,
        val: u128,
    },
    /// Signed floating-point literal pattern.
    FloatLit {
        neg: bool,
        val: f64,
    },
    /// Boolean literal pattern.
    BoolLit(bool),
    /// Character literal pattern.
    CharLit(char),
    /// String literal pattern.
    StrLit(String),
    /// Null literal pattern (`null`).
    NullLit,
    /// Unit literal pattern (`()`).
    UnitLit,
    /// Qualified or uppercase constant path pattern matched by value equality.
    ConstPath(Vec<String>),
    /// Polymorphic variant tag pattern (`#Tag` or `#Tag(p1, p2)`).
    Tag {
        name: String,
        args: Vec<Pattern>,
    },
    /// Nominal tuple/newtype destructuring pattern (`Path(p1, p2)`).
    NominalTuple {
        path: Vec<String>,
        args: Vec<Pattern>,
    },
    /// Nominal record destructuring pattern (`Path { f, .. }`).
    NominalRecord {
        path: Vec<String>,
        fields: Vec<RecordPatField>,
        has_rest: bool,
    },
    /// Structural record destructuring pattern (`{ f, .. }`).
    Record {
        fields: Vec<RecordPatField>,
        has_rest: bool,
    },
    /// Tuple destructuring pattern (`(p1, p2)` or single-element `(p,)`).
    Tuple(Vec<Pattern>),
    /// Array/slice destructuring pattern with optional rest capture.
    Array {
        elems: Vec<Pattern>,
        /// `Some(None)` for `..`, `Some(Some(ident))` for `..rest`, `None` for exact length.
        rest: Option<Option<Spanned<String>>>,
    },
    /// Alternation pattern (`p1 | p2 | ...`).
    Or(Vec<Pattern>),
}

/// Formats the AST into a deterministic, human-readable text dump for `bf dump ast`.
///
/// # Arguments
///
/// * `program` - Parsed AST to serialize into readable source-like text.
/// * `fn_filter` - Optional predicate selecting which functions to emit. When
///   `Some`, non-function declarations (`use`, `type`, `alias`, `const`) are
///   skipped, and [`Item::Fn`] entries are kept if either their qualified name
///   (`Type.name`) or bare name satisfies the predicate. [`Item::Interface`]
///   and [`Item::Impl`] blocks are always emitted in full.
///
/// # Returns
///
/// A formatted string representation of the selected AST items.
pub fn format_program(program: &Program, fn_filter: Option<&dyn Fn(&str) -> bool>) -> String {
    let mut out = String::new();
    for doc in &program.module_docs {
        let _ = writeln!(out, "//! {doc}");
    }
    for item in &program.items {
        match item {
            Item::Use(u) => {
                if fn_filter.is_some() {
                    continue;
                }
                let vis = if u.is_pub { "pub " } else { "" };
                let path: Vec<&str> = u.path.iter().map(|s| s.node.as_str()).collect();
                let _ = write!(out, "{vis}use {}", path.join("::"));
                if !u.group.is_empty() {
                    out.push_str("::{");
                    for (i, item) in u.group.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        out.push_str(&item.name.node);
                        if let Some(a) = &item.alias {
                            let _ = write!(out, " as {}", a.node);
                        }
                    }
                    out.push('}');
                } else if let Some(alias) = &u.alias {
                    let _ = write!(out, " as {}", alias.node);
                }
                out.push('\n');
            }
            Item::Type(t) => {
                if fn_filter.is_some() {
                    continue;
                }
                for doc in &t.docs {
                    let _ = writeln!(out, "/// {doc}");
                }
                let vis = if t.is_pub { "pub " } else { "" };
                if t.repr_c {
                    out.push_str("repr(C) ");
                }
                let opq = if t.is_opaque { "opaque " } else { "" };
                let _ = write!(out, "{vis}{opq}type {}", t.name.node);
                fmt_type_params(&t.type_params, &mut out);
                out.push_str(" = ");
                fmt_type(&t.body, &mut out);
                out.push('\n');
            }
            Item::Alias(a) => {
                if fn_filter.is_some() {
                    continue;
                }
                for doc in &a.docs {
                    let _ = writeln!(out, "/// {doc}");
                }
                let vis = if a.is_pub { "pub " } else { "" };
                let _ = write!(out, "{vis}alias {}", a.name.node);
                fmt_type_params(&a.type_params, &mut out);
                out.push_str(" = ");
                fmt_type(&a.body, &mut out);
                out.push('\n');
            }
            Item::Const(c) => {
                if fn_filter.is_some() {
                    continue;
                }
                for doc in &c.docs {
                    let _ = writeln!(out, "/// {doc}");
                }
                let vis = if c.is_pub { "pub " } else { "" };
                let _ = write!(out, "{vis}const {}: ", c.name.node);
                fmt_type(&c.ty, &mut out);
                out.push_str(" = ");
                fmt_expr(&c.value, 0, &mut out);
                out.push('\n');
            }
            Item::Interface(i) => {
                if i.is_pub {
                    out.push_str("pub ");
                }
                // Writing to `String` is infallible.
                write!(out, "interface {}", i.name.node).unwrap();
                fmt_type_params(&i.type_params, &mut out);
                for (j, b) in i.supers.iter().enumerate() {
                    out.push_str(if j == 0 { ": " } else { " + " });
                    fmt_type(b, &mut out);
                }
                out.push_str(" {\n");
                for (n, bs) in &i.associated {
                    write!(out, "  type {}", n.node).unwrap();
                    for (j, b) in bs.iter().enumerate() {
                        out.push_str(if j == 0 { ": " } else { " + " });
                        fmt_type(b, &mut out);
                    }
                    out.push('\n');
                }
                fmt_methods(&i.methods, &mut out);
            }
            Item::Impl(i) => {
                out.push_str("impl");
                fmt_type_params(&i.type_params, &mut out);
                out.push(' ');
                fmt_type(&i.interface, &mut out);
                out.push_str(" for ");
                fmt_type(&i.target, &mut out);
                out.push_str(" {\n");
                for (n, t) in &i.associated {
                    write!(out, "  type {} = ", n.node).unwrap();
                    fmt_type(t, &mut out);
                    out.push('\n');
                }
                fmt_methods(&i.methods, &mut out);
            }
            Item::Fn(f) => {
                let full_name = match &f.assoc_type {
                    Some(path) => {
                        let p: Vec<&str> = path.iter().map(|s| s.node.as_str()).collect();
                        format!("{}.{}", p.join("::"), f.name.node)
                    }
                    None => f.name.node.clone(),
                };
                if let Some(filter) = fn_filter
                    && !filter(&full_name)
                    && !filter(&f.name.node)
                {
                    continue;
                }
                for doc in &f.docs {
                    let _ = writeln!(out, "/// {doc}");
                }
                let vis = if f.is_pub { "pub " } else { "" };
                let eff = match &f.effect {
                    None => String::new(),
                    Some(e) => match &e.explicit_tags {
                        None => "effect ".to_string(),
                        Some(tags) => {
                            let names: Vec<&str> = tags.iter().map(|t| t.node.as_str()).collect();
                            format!("effect<{}> ", names.join(", "))
                        }
                    },
                };
                if let Some(ext) = &f.foreign {
                    let _ = write!(out, "{vis}extern {:?}", ext.abi);
                    if let Some(src) = &ext.source {
                        let _ = write!(out, " from {src:?}");
                    }
                    // Foreign imports are rendered inside a single-item `{ ... }` block.
                    if !ext.export {
                        out.push_str(" {");
                    }
                    let _ = write!(out, " {eff}fn {full_name}");
                } else {
                    let _ = write!(out, "{vis}{eff}fn {full_name}");
                }
                fmt_type_params(&f.type_params, &mut out);
                out.push('(');
                for (idx, p) in f.params.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    if f.refs.contains(&idx) {
                        out.push_str("ref ");
                    }
                    if p.is_mut {
                        out.push_str("mut ");
                    }
                    out.push_str(&p.name.node);
                    if let Some(ty) = &p.ty {
                        out.push_str(": ");
                        fmt_type(ty, &mut out);
                    }
                }
                out.push(')');
                if let Some(ret) = &f.ret_type {
                    out.push_str(" -> ");
                    fmt_type(ret, &mut out);
                }
                out.push(' ');
                if !f.signature_only {
                    fmt_block(&f.body, 0, &mut out);
                } else if f.foreign.is_some() {
                    out.push('}');
                }
                out.push('\n');
            }
        }
    }
    out
}

/// Formats interface or `impl` methods indented by two spaces and appends the closing `}`.
fn fmt_methods(methods: &[FnDecl], out: &mut String) {
    // Reuse `format_program` so method signatures and bodies stay identical to top-level functions.
    let program = Program {
        module_docs: vec![],
        items: methods.iter().cloned().map(Item::Fn).collect(),
    };
    for line in format_program(&program, None).lines() {
        let _ = writeln!(out, "  {}", line.trim_end());
    }
    out.push_str("}\n");
}

/// Appends a bracketed generic parameter list (`[...]`) to `out` when `params` is non-empty.
fn fmt_type_params(params: &[TypeParam], out: &mut String) {
    if params.is_empty() {
        return;
    }
    out.push('[');
    for (i, p) in params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        match p {
            TypeParam::Type { name, bounds, .. } => {
                out.push_str(&name.node);
                if !bounds.is_empty() {
                    out.push_str(": ");
                    for (j, b) in bounds.iter().enumerate() {
                        if j > 0 {
                            out.push_str(" + ");
                        }
                        fmt_type(b, out);
                    }
                }
            }
            TypeParam::Row { name, lacks, .. } => {
                out.push_str(&name.node);
                if !lacks.is_empty() {
                    out.push_str(" \\ {");
                    for (j, f) in lacks.iter().enumerate() {
                        if j > 0 {
                            out.push_str(", ");
                        }
                        out.push_str(&f.node);
                    }
                    out.push('}');
                }
            }
            TypeParam::Const { name, ty, .. } => {
                let _ = write!(out, "const {}: ", name.node);
                fmt_type(ty, out);
            }
        }
    }
    out.push(']');
}

/// Appends a parenthesized representation of a compile-time constant expression to `out`.
fn fmt_const_expr(c: &ConstExpr, out: &mut String) {
    match &c.kind {
        ConstExprKind::IntLit(v) => {
            let _ = write!(out, "{v}");
        }
        ConstExprKind::Path(p) => out.push_str(&p.join("::")),
        ConstExprKind::Unary { op, expr } => {
            match op {
                UnaryOp::Neg => out.push('-'),
                UnaryOp::Not => out.push_str("not "),
            }
            out.push('(');
            fmt_const_expr(expr, out);
            out.push(')');
        }
        ConstExprKind::Binary { op, lhs, rhs } => {
            out.push('(');
            fmt_const_expr(lhs, out);
            // Non-arithmetic operators are invalid in const expressions and render as `?`.
            let sym = match op {
                BinaryOp::Add => " + ",
                BinaryOp::Sub => " - ",
                BinaryOp::Mul => " * ",
                BinaryOp::Div => " / ",
                BinaryOp::Rem => " % ",
                _ => " ? ",
            };
            out.push_str(sym);
            fmt_const_expr(rhs, out);
            out.push(')');
        }
    }
}

/// Appends a bracketed generic argument list (`[...]`) to `out` when `args` is non-empty.
fn fmt_type_args(args: &[TypeArg], out: &mut String) {
    if args.is_empty() {
        return;
    }
    out.push('[');
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        match a {
            TypeArg::Type(t) => fmt_type(t, out),
            TypeArg::Const(c) => fmt_const_expr(c, out),
            TypeArg::EffectRow { tags, .. } => {
                out.push('<');
                for (j, tag) in tags.iter().enumerate() {
                    if j > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&tag.node);
                }
                out.push('>');
            }
        }
    }
    out.push(']');
}

/// Appends a deterministic, human-readable rendering of `ty` to `out`.
///
/// # Arguments
///
/// * `ty` - Type expression AST node to format.
/// * `out` - Destination buffer receiving the formatted text.
pub fn fmt_type(ty: &TypeExpr, out: &mut String) {
    match &ty.kind {
        TypeExprKind::Unit => out.push_str("()"),
        TypeExprKind::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_type(e, out);
            }
            // Single-element tuples require a trailing comma to stay distinct from `(T)`.
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        TypeExprKind::Array { elem, len } => {
            out.push('[');
            fmt_type(elem, out);
            out.push_str("; ");
            fmt_const_expr(len, out);
            out.push(']');
        }
        TypeExprKind::Record { fields, tail } => {
            out.push_str("{ ");
            for (i, f) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&f.name.node);
                if f.optional {
                    out.push('?');
                }
                out.push_str(": ");
                fmt_type(&f.ty, out);
            }
            if let Some(t) = tail {
                if !fields.is_empty() {
                    out.push_str(", ");
                }
                let _ = write!(out, "..{}", t.node);
            }
            out.push_str(" }");
        }
        TypeExprKind::Nullable(inner) => {
            fmt_type(inner, out);
            out.push('?');
        }
        TypeExprKind::Dyn(bounds) => {
            out.push_str("dyn ");
            if bounds.len() > 1 {
                out.push('(');
            }
            for (i, b) in bounds.iter().enumerate() {
                if i > 0 {
                    out.push_str(" + ");
                }
                fmt_type(b, out);
            }
            if bounds.len() > 1 {
                out.push(')');
            }
        }
        TypeExprKind::Fn {
            effect,
            params,
            ret,
            inout,
        } => {
            if let Some(e) = effect {
                match &e.explicit_tags {
                    None => out.push_str("effect "),
                    Some(tags) => {
                        let names: Vec<&str> = tags.iter().map(|t| t.node.as_str()).collect();
                        let _ = write!(out, "effect<{}> ", names.join(", "));
                    }
                }
            }
            out.push_str("fn(");
            if *inout {
                out.push_str("mut ");
            }
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_type(p, out);
            }
            out.push(')');
            if let Some(r) = ret {
                out.push_str(" -> ");
                fmt_type(r, out);
            }
        }
        TypeExprKind::Named { path, args } => {
            out.push_str(&path.join("::"));
            fmt_type_args(args, out);
        }
        TypeExprKind::Variant { arms, tail } => {
            out.push('[');
            for (i, arm) in arms.iter().enumerate() {
                if i > 0 {
                    out.push_str(" | ");
                }
                let _ = write!(out, "#{}", arm.tag);
                if !arm.payload.is_empty() {
                    out.push('(');
                    for (j, p) in arm.payload.iter().enumerate() {
                        if j > 0 {
                            out.push_str(", ");
                        }
                        fmt_type(p, out);
                    }
                    out.push(')');
                }
            }
            if let Some(t) = tail {
                if !arms.is_empty() {
                    out.push_str(" | ");
                }
                let _ = write!(out, "..{}", t.node);
            }
            out.push(']');
        }
    }
}

/// Appends a braced, indented block of statements and optional tail expression to `out`.
fn fmt_block(block: &Block, indent: usize, out: &mut String) {
    out.push_str("{\n");
    let pad = "  ".repeat(indent + 1);
    for stmt in &block.stmts {
        out.push_str(&pad);
        match &stmt.kind {
            StmtKind::Let {
                is_mut,
                pattern,
                ty,
                value,
            } => {
                out.push_str("let ");
                // Avoid emitting `let mut mut x` when mutability is already recorded on the binding pattern.
                if *is_mut && !matches!(pattern.kind, PatternKind::Binding { is_mut: true, .. }) {
                    out.push_str("mut ");
                }
                fmt_pattern(pattern, out);
                if let Some(t) = ty {
                    out.push_str(": ");
                    fmt_type(t, out);
                }
                out.push_str(" = ");
                fmt_expr(value, indent + 1, out);
            }
            StmtKind::Assign { target, value } => {
                fmt_place(target, indent + 1, out);
                out.push_str(" = ");
                fmt_expr(value, indent + 1, out);
            }
            StmtKind::While { cond, body } => {
                out.push_str("while ");
                fmt_expr(cond, indent + 1, out);
                out.push(' ');
                fmt_block(body, indent + 1, out);
            }
            StmtKind::WhileLet {
                pattern,
                scrutinee,
                body,
            } => {
                out.push_str("while let ");
                fmt_pattern(pattern, out);
                out.push_str(" = ");
                fmt_expr(scrutinee, indent + 1, out);
                out.push(' ');
                fmt_block(body, indent + 1, out);
            }
            StmtKind::For { pattern, iter, body } => {
                out.push_str("for ");
                fmt_pattern(pattern, out);
                out.push_str(" in ");
                fmt_expr(iter, indent + 1, out);
                out.push(' ');
                fmt_block(body, indent + 1, out);
            }
            StmtKind::Expr(e) => fmt_expr(e, indent + 1, out),
        }
        out.push('\n');
    }
    if let Some(tail) = &block.tail_expr {
        out.push_str(&pad);
        fmt_expr(tail, indent + 1, out);
        out.push('\n');
    }
    out.push_str(&"  ".repeat(indent));
    out.push('}');
}

/// Appends an assignable [`Place`] path and its chained projections to `out`.
fn fmt_place(place: &Place, indent: usize, out: &mut String) {
    out.push_str(&place.base.node);
    for proj in &place.projections {
        match proj {
            PlaceProj::Field(f) => {
                out.push('.');
                out.push_str(&f.node);
            }
            PlaceProj::TupleIndex(idx) => {
                let _ = write!(out, ".{}", idx.node);
            }
            PlaceProj::Index(idx) => {
                out.push('[');
                fmt_expr(idx, indent, out);
                out.push(']');
            }
        }
    }
}

/// Appends a deterministic, fully parenthesized (for unary/binary/range/coalesce)
/// rendering of `expr` to `out`, using `indent` for nested blocks and `match` arms.
fn fmt_expr(expr: &Expr, indent: usize, out: &mut String) {
    match &expr.kind {
        ExprKind::IntLit(v) => {
            let _ = write!(out, "{v}");
        }
        ExprKind::FloatLit(v) => {
            let _ = write!(out, "{v:?}");
        }
        ExprKind::BoolLit(b) => {
            let _ = write!(out, "{b}");
        }
        ExprKind::CharLit(c) => {
            let _ = write!(out, "{c:?}");
        }
        ExprKind::StrLit(s) => {
            let _ = write!(out, "{s:?}");
        }
        ExprKind::BytesLit(b) => {
            out.push_str("b\"");
            for &byte in b {
                // Keep printable ASCII readable and hex-escape all other bytes deterministically.
                if byte.is_ascii_graphic() || byte == b' ' {
                    out.push(byte as char);
                } else {
                    let _ = write!(out, "\\x{byte:02x}");
                }
            }
            out.push('"');
        }
        ExprKind::InterpStr(parts) => {
            out.push('"');
            for part in parts {
                match part {
                    InterpPart::Literal(s) => out.push_str(&s.escape_default().to_string()),
                    InterpPart::Expr(e) => {
                        out.push('{');
                        fmt_expr(e, indent, out);
                        out.push('}');
                    }
                }
            }
            out.push('"');
        }
        ExprKind::NullLit => out.push_str("null"),
        ExprKind::UnitLit => out.push_str("()"),
        ExprKind::Ident(s) => out.push_str(s),
        ExprKind::Path(parts) => out.push_str(&parts.join("::")),
        ExprKind::TypeRef { path, type_args } => {
            out.push_str(&path.join("::"));
            fmt_type_args(type_args, out);
        }
        ExprKind::Tag { name, args } => {
            let _ = write!(out, "#{name}");
            if !args.is_empty() {
                out.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    fmt_expr(a, indent, out);
                }
                out.push(')');
            }
        }
        ExprKind::TupleLit(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(e, indent, out);
            }
            // Single-element tuples require a trailing comma to distinguish from grouping parens.
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        ExprKind::ArrayLit(elems) => {
            out.push('[');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(e, indent, out);
            }
            out.push(']');
        }
        ExprKind::ArrayRepeat { elem, count } => {
            out.push('[');
            fmt_expr(elem, indent, out);
            out.push_str("; ");
            fmt_const_expr(count, out);
            out.push(']');
        }
        ExprKind::RecordLit { base, fields } => {
            out.push_str("{ ");
            if let Some(b) = base {
                out.push_str("..");
                fmt_expr(b, indent, out);
                if !fields.is_empty() {
                    out.push_str(", ");
                }
            }
            for (i, f) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{}: ", f.name.node);
                fmt_expr(&f.value, indent, out);
            }
            out.push_str(" }");
        }
        ExprKind::NominalRecordLit {
            path,
            type_args,
            base,
            fields,
        } => {
            out.push_str(&path.join("::"));
            fmt_type_args(type_args, out);
            out.push_str(" { ");
            if let Some(b) = base {
                out.push_str("..");
                fmt_expr(b, indent, out);
                if !fields.is_empty() {
                    out.push_str(", ");
                }
            }
            for (i, f) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{}: ", f.name.node);
                fmt_expr(&f.value, indent, out);
            }
            out.push_str(" }");
        }
        ExprKind::Unary { op, expr } => {
            match op {
                UnaryOp::Neg => out.push('-'),
                UnaryOp::Not => out.push_str("not "),
            }
            out.push('(');
            fmt_expr(expr, indent, out);
            out.push(')');
        }
        ExprKind::Binary { op, lhs, rhs } => {
            out.push('(');
            fmt_expr(lhs, indent, out);
            let sym = match op {
                BinaryOp::Add => " + ",
                BinaryOp::Sub => " - ",
                BinaryOp::Mul => " * ",
                BinaryOp::Div => " / ",
                BinaryOp::Rem => " % ",
                BinaryOp::Eq => " == ",
                BinaryOp::Ne => " != ",
                BinaryOp::Lt => " < ",
                BinaryOp::Le => " <= ",
                BinaryOp::Gt => " > ",
                BinaryOp::Ge => " >= ",
                BinaryOp::And => " and ",
                BinaryOp::Or => " or ",
            };
            out.push_str(sym);
            fmt_expr(rhs, indent, out);
            out.push(')');
        }
        ExprKind::Coalesce { lhs, rhs } => {
            out.push('(');
            fmt_expr(lhs, indent, out);
            out.push_str(" ?? ");
            fmt_expr(rhs, indent, out);
            out.push(')');
        }
        ExprKind::Range {
            start,
            end,
            inclusive,
        } => {
            out.push('(');
            if let Some(s) = start {
                fmt_expr(s, indent, out);
            }
            out.push_str(if *inclusive { "..=" } else { ".." });
            if let Some(e) = end {
                fmt_expr(e, indent, out);
            }
            out.push(')');
        }
        ExprKind::Index { receiver, index } => {
            fmt_expr(receiver, indent, out);
            out.push('[');
            fmt_expr(index, indent, out);
            out.push(']');
        }
        ExprKind::Try(inner) => {
            fmt_expr(inner, indent, out);
            out.push('?');
        }
        ExprKind::Call {
            callee,
            type_args,
            args,
        } => {
            fmt_expr(callee, indent, out);
            fmt_type_args(type_args, out);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if a.is_mut {
                    out.push_str("mut ");
                }
                fmt_expr(&a.expr, indent, out);
            }
            out.push(')');
        }
        ExprKind::MethodCall {
            receiver,
            method,
            type_args,
            args,
        } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, ".{}", method.node);
            fmt_type_args(type_args, out);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if a.is_mut {
                    out.push_str("mut ");
                }
                fmt_expr(&a.expr, indent, out);
            }
            out.push(')');
        }
        ExprKind::Spawn {
            fallible,
            inbox,
            capacity,
            body,
        } => {
            out.push_str(if *fallible { "try_spawn" } else { "spawn" });
            if let Some(name) = inbox {
                out.push('(');
                out.push_str(&name.node);
                if let Some(cap) = capacity {
                    out.push_str(", cap: ");
                    fmt_expr(cap, indent, out);
                }
                out.push(')');
            }
            out.push(' ');
            fmt_block(body, indent, out);
        }
        ExprKind::Closure {
            effect,
            params,
            ret_type,
            body,
        } => {
            if let Some(e) = effect {
                match &e.explicit_tags {
                    None => out.push_str("effect "),
                    Some(tags) => {
                        let names: Vec<&str> = tags.iter().map(|t| t.node.as_str()).collect();
                        let _ = write!(out, "effect<{}> ", names.join(", "));
                    }
                }
            }
            out.push_str("fn(");
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if p.is_mut {
                    out.push_str("mut ");
                }
                out.push_str(&p.name.node);
                if let Some(ty) = &p.ty {
                    out.push_str(": ");
                    fmt_type(ty, out);
                }
            }
            out.push(')');
            if let Some(r) = ret_type {
                out.push_str(" -> ");
                fmt_type(r, out);
            }
            out.push(' ');
            fmt_block(body, indent, out);
        }
        ExprKind::FieldAccess { receiver, field } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, ".{}", field.node);
        }
        ExprKind::TupleIndex { receiver, index } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, ".{}", index.node);
        }
        ExprKind::OptFieldAccess { receiver, field } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, "?.{}", field.node);
        }
        ExprKind::OptTupleIndex { receiver, index } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, "?.{}", index.node);
        }
        ExprKind::OptMethodCall {
            receiver,
            method,
            type_args,
            args,
        } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, "?.{}", method.node);
            fmt_type_args(type_args, out);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if a.is_mut {
                    out.push_str("mut ");
                }
                fmt_expr(&a.expr, indent, out);
            }
            out.push(')');
        }
        ExprKind::Block(b) => fmt_block(b, indent, out),
        ExprKind::If {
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
        ExprKind::IfLet {
            pattern,
            scrutinee,
            then_block,
            else_branch,
        } => {
            out.push_str("if let ");
            fmt_pattern(pattern, out);
            out.push_str(" = ");
            fmt_expr(scrutinee, indent, out);
            out.push(' ');
            fmt_block(then_block, indent, out);
            if let Some(el) = else_branch {
                out.push_str(" else ");
                fmt_expr(el, indent, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            out.push_str("match ");
            fmt_expr(scrutinee, indent, out);
            out.push_str(" {\n");
            let pad = "  ".repeat(indent + 1);
            for arm in arms {
                out.push_str(&pad);
                fmt_pattern(&arm.pattern, out);
                if let Some(g) = &arm.guard {
                    out.push_str(" if ");
                    fmt_expr(g, indent + 1, out);
                }
                out.push_str(" => ");
                fmt_expr(&arm.body, indent + 1, out);
                out.push('\n');
            }
            out.push_str(&"  ".repeat(indent));
            out.push('}');
        }
        ExprKind::Loop { body } => {
            out.push_str("loop ");
            fmt_block(body, indent, out);
        }
        ExprKind::Break { value } => {
            out.push_str("break");
            if let Some(v) = value {
                out.push(' ');
                fmt_expr(v, indent, out);
            }
        }
        ExprKind::Continue => out.push_str("continue"),
        ExprKind::Return { value } => {
            out.push_str("return");
            if let Some(v) = value {
                out.push(' ');
                fmt_expr(v, indent, out);
            }
        }
    }
}

/// Appends a human-readable rendering of `pat` to `out`.
fn fmt_pattern(pat: &Pattern, out: &mut String) {
    match &pat.kind {
        PatternKind::Wildcard => out.push('_'),
        PatternKind::Binding { is_mut, name } => {
            if *is_mut {
                out.push_str("mut ");
            }
            out.push_str(name);
        }
        PatternKind::IntLit { neg, val } => {
            if *neg {
                out.push('-');
            }
            let _ = write!(out, "{val}");
        }
        PatternKind::FloatLit { neg, val } => {
            if *neg {
                out.push('-');
            }
            let _ = write!(out, "{val:?}");
        }
        PatternKind::BoolLit(b) => {
            let _ = write!(out, "{b}");
        }
        PatternKind::CharLit(c) => {
            let _ = write!(out, "{c:?}");
        }
        PatternKind::StrLit(s) => {
            let _ = write!(out, "{s:?}");
        }
        PatternKind::NullLit => out.push_str("null"),
        PatternKind::UnitLit => out.push_str("()"),
        PatternKind::ConstPath(parts) => out.push_str(&parts.join("::")),
        PatternKind::Tag { name, args } => {
            let _ = write!(out, "#{name}");
            if !args.is_empty() {
                out.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    fmt_pattern(a, out);
                }
                out.push(')');
            }
        }
        PatternKind::NominalTuple { path, args } => {
            out.push_str(&path.join("::"));
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_pattern(a, out);
            }
            out.push(')');
        }
        PatternKind::NominalRecord {
            path,
            fields,
            has_rest,
        } => {
            out.push_str(&path.join("::"));
            out.push_str(" { ");
            fmt_record_pat_fields(fields, *has_rest, out);
            out.push_str(" }");
        }
        PatternKind::Record { fields, has_rest } => {
            out.push_str("{ ");
            fmt_record_pat_fields(fields, *has_rest, out);
            out.push_str(" }");
        }
        PatternKind::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_pattern(e, out);
            }
            // Single-element tuple patterns require a trailing comma.
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        PatternKind::Array { elems, rest } => {
            out.push('[');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_pattern(e, out);
            }
            if let Some(r) = rest {
                if !elems.is_empty() {
                    out.push_str(", ");
                }
                out.push_str("..");
                if let Some(name) = r {
                    out.push_str(&name.node);
                }
            }
            out.push(']');
        }
        PatternKind::Or(pats) => {
            for (i, p) in pats.iter().enumerate() {
                if i > 0 {
                    out.push_str(" | ");
                }
                fmt_pattern(p, out);
            }
        }
    }
}

/// Appends comma-separated record pattern fields and an optional trailing `..` to `out`.
fn fmt_record_pat_fields(fields: &[RecordPatField], has_rest: bool, out: &mut String) {
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if f.is_mut {
            out.push_str("mut ");
        }
        out.push_str(&f.name.node);
        if let Some(pat) = &f.pattern {
            out.push_str(": ");
            fmt_pattern(pat, out);
        }
    }
    if has_rest {
        if !fields.is_empty() {
            out.push_str(", ");
        }
        out.push_str("..");
    }
}
