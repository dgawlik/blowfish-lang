//! Abstract Syntax Tree (AST) for Blowfish.

use bf_diagnostics::{Span, Spanned};
use serde::Serialize;
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Program {
    pub module_docs: Vec<String>,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Item {
    Interface(InterfaceDecl),
    Impl(ImplDecl),
    Use(UseDecl),
    Type(TypeDecl),
    Alias(AliasDecl),
    Const(ConstDecl),
    Fn(FnDecl),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InterfaceDecl {
    pub docs: Vec<String>,
    pub is_pub: bool,
    pub name: Spanned<String>,
    pub type_params: Vec<TypeParam>,
    pub supers: Vec<TypeExpr>,
    pub associated: Vec<(Spanned<String>, Vec<TypeExpr>)>,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImplDecl {
    pub type_params: Vec<TypeParam>,
    pub interface: TypeExpr,
    pub target: TypeExpr,
    pub associated: Vec<(Spanned<String>, TypeExpr)>,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypeParam {
    /// Type parameter (`T` or `T: Bound1 + Bound2`).
    Type {
        name: Spanned<String>,
        bounds: Vec<TypeExpr>,
        span: Span,
    },
    /// Row parameter (`r` or `r \ {f, g}` with explicit lacks constraints).
    Row {
        name: Spanned<String>,
        lacks: Vec<Spanned<String>>,
        span: Span,
    },
    /// Const generic parameter (`const N: usize`).
    Const {
        name: Spanned<String>,
        ty: TypeExpr,
        span: Span,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypeDecl {
    pub repr_c: bool,
    pub docs: Vec<String>,
    pub is_pub: bool,
    pub is_opaque: bool,
    pub name: Spanned<String>,
    pub type_params: Vec<TypeParam>,
    pub body: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AliasDecl {
    pub docs: Vec<String>,
    pub is_pub: bool,
    pub name: Spanned<String>,
    pub type_params: Vec<TypeParam>,
    pub body: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConstDecl {
    pub docs: Vec<String>,
    pub is_pub: bool,
    pub name: Spanned<String>,
    pub ty: TypeExpr,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UseImportItem {
    pub name: Spanned<String>,
    pub alias: Option<Spanned<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UseDecl {
    pub is_pub: bool,
    pub path: Vec<Spanned<String>>,
    pub alias: Option<Spanned<String>>,
    /// Non-empty for grouped imports such as `use std::collections::{Vec, Map}`.
    pub group: Vec<UseImportItem>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EffectSpec {
    /// `None` for bare `effect fn` (infers any subset); `Some(tags)` for `effect<io, ...> fn`.
    pub explicit_tags: Option<Vec<Spanned<String>>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Param {
    pub is_mut: bool,
    pub name: Spanned<String>,
    pub ty: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Foreign {
    pub abi: String,
    pub source: Option<String>,
    pub export: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FnDecl {
    pub foreign: Option<Foreign>,
    pub refs: Vec<usize>,
    pub signature_only: bool,
    pub docs: Vec<String>,
    pub is_pub: bool,
    pub effect: Option<EffectSpec>,
    /// Optional associated type path for `fn Type.func[...](...)` (`LANGUAGE.md §3.6`).
    pub assoc_type: Option<Vec<Spanned<String>>>,
    pub name: Spanned<String>,
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret_type: Option<TypeExpr>,
    pub body: Block,
    pub span: Span,
}

/// Compile-time constant expression used in `[T; ConstExpr]`, `[val; ConstExpr]`, and `TypeArgs`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConstExpr {
    pub kind: ConstExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ConstExprKind {
    IntLit(u128),
    Path(Vec<String>),
    Unary {
        op: UnaryOp,
        expr: Box<ConstExpr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<ConstExpr>,
        rhs: Box<ConstExpr>,
    },
}

/// Generic argument inside `[...]`: a type expression, a const expression, or an effect row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypeArg {
    Type(TypeExpr),
    Const(ConstExpr),
    EffectRow {
        tags: Vec<Spanned<String>>,
        span: Span,
    },
}

impl TypeArg {
    pub fn span(&self) -> Span {
        match self {
            TypeArg::Type(t) => t.span,
            TypeArg::Const(c) => c.span,
            TypeArg::EffectRow { span, .. } => *span,
        }
    }

    pub fn as_type(&self) -> Option<&TypeExpr> {
        match self {
            TypeArg::Type(t) => Some(t),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordTypeField {
    pub docs: Vec<String>,
    pub name: Spanned<String>,
    pub optional: bool,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypeExpr {
    pub kind: TypeExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypeExprKind {
    Dyn(Vec<TypeExpr>),
    Named {
        path: Vec<String>,
        args: Vec<TypeArg>,
    },
    Unit,
    Tuple(Vec<TypeExpr>),
    Array {
        elem: Box<TypeExpr>,
        len: ConstExpr,
    },
    Record {
        fields: Vec<RecordTypeField>,
        /// Optional open row tail (`..r`).
        tail: Option<Spanned<String>>,
    },
    Nullable(Box<TypeExpr>),
    Variant {
        arms: Vec<VariantTypeArm>,
        /// Optional open variant row tail (`| ..r`).
        tail: Option<Spanned<String>>,
    },
    Fn {
        inout: bool,
        effect: Option<EffectSpec>,
        params: Vec<TypeExpr>,
        ret: Option<Box<TypeExpr>>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VariantTypeArm {
    pub tag: String,
    pub payload: Vec<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail_expr: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

/// Assignable place path (`ident`, `a[i]`, `a.b`, etc.).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Place {
    pub base: Spanned<String>,
    pub projections: Vec<PlaceProj>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum PlaceProj {
    Field(Spanned<String>),
    TupleIndex(Spanned<usize>),
    Index(Expr),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum StmtKind {
    Let {
        is_mut: bool,
        pattern: Pattern,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    Assign {
        target: Place,
        value: Expr,
    },
    While {
        cond: Expr,
        body: Block,
    },
    WhileLet {
        pattern: Pattern,
        scrutinee: Expr,
        body: Block,
    },
    For {
        pattern: Pattern,
        iter: Expr,
        body: Block,
    },
    Expr(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum UnaryOp {
    Neg,
    Not,
}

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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

/// Single segment of an interpolated string literal (`LANGUAGE.md §2.1`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum InterpPart {
    Literal(String),
    Expr(Expr),
}

/// Argument passed to a function, method, or tag constructor; supports explicit call-site `mut`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CallArg {
    pub is_mut: bool,
    pub expr: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordLitField {
    pub name: Spanned<String>,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ExprKind {
    IntLit(u128),
    FloatLit(f64),
    BoolLit(bool),
    CharLit(char),
    StrLit(String),
    BytesLit(Vec<u8>),
    InterpStr(Vec<InterpPart>),
    NullLit,
    UnitLit,
    Ident(String),
    Path(Vec<String>),
    /// Type reference expression for associated functions (`Vec.new[Int]()`, `Bytes.from(s)`),
    /// nominal tuple/ADT constructors (`UserId(42)`, `Shape(#Circle(3.0))`), or `const` paths.
    TypeRef {
        path: Vec<String>,
        type_args: Vec<TypeArg>,
    },
    Tag {
        name: String,
        args: Vec<Expr>,
    },
    TupleLit(Vec<Expr>),
    ArrayLit(Vec<Expr>),
    ArrayRepeat {
        elem: Box<Expr>,
        count: ConstExpr,
    },
    RecordLit {
        base: Option<Box<Expr>>,
        fields: Vec<RecordLitField>,
    },
    NominalRecordLit {
        path: Vec<String>,
        type_args: Vec<TypeArg>,
        base: Option<Box<Expr>>,
        fields: Vec<RecordLitField>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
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
    Index {
        receiver: Box<Expr>,
        index: Box<Expr>,
    },
    /// Postfix error propagation (`expr?`).
    Try(Box<Expr>),
    Call {
        callee: Box<Expr>,
        type_args: Vec<TypeArg>,
        args: Vec<CallArg>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: Spanned<String>,
        type_args: Vec<TypeArg>,
        args: Vec<CallArg>,
    },
    FieldAccess {
        receiver: Box<Expr>,
        field: Spanned<String>,
    },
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
    Spawn {
        fallible: bool,
        inbox: Option<Spanned<String>>,
        capacity: Option<Box<Expr>>,
        body: Block,
    },
    Closure {
        effect: Option<EffectSpec>,
        params: Vec<Param>,
        ret_type: Option<TypeExpr>,
        body: Block,
    },
    Block(Block),
    If {
        cond: Box<Expr>,
        then_block: Block,
        else_branch: Option<Box<Expr>>,
    },
    IfLet {
        pattern: Pattern,
        scrutinee: Box<Expr>,
        then_block: Block,
        else_branch: Option<Box<Expr>>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Loop {
        body: Block,
    },
    Break {
        value: Option<Box<Expr>>,
    },
    Continue,
    Return {
        value: Option<Box<Expr>>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordPatField {
    pub is_mut: bool,
    pub name: Spanned<String>,
    /// `None` for shorthand `{ host }` or `{ mut host }`.
    pub pattern: Option<Pattern>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum PatternKind {
    Wildcard,
    Binding {
        is_mut: bool,
        name: String,
    },
    IntLit {
        neg: bool,
        val: u128,
    },
    FloatLit {
        neg: bool,
        val: f64,
    },
    BoolLit(bool),
    CharLit(char),
    StrLit(String),
    NullLit,
    UnitLit,
    ConstPath(Vec<String>),
    Tag {
        name: String,
        args: Vec<Pattern>,
    },
    NominalTuple {
        path: Vec<String>,
        args: Vec<Pattern>,
    },
    NominalRecord {
        path: Vec<String>,
        fields: Vec<RecordPatField>,
        has_rest: bool,
    },
    Record {
        fields: Vec<RecordPatField>,
        has_rest: bool,
    },
    Tuple(Vec<Pattern>),
    Array {
        elems: Vec<Pattern>,
        /// `Some(None)` for `..`, `Some(Some(ident))` for `..rest`, `None` for exact length.
        rest: Option<Option<Spanned<String>>>,
    },
    Or(Vec<Pattern>),
}

/// Formats the AST into a deterministic, human-readable text dump for `bf dump ast`.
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

fn fmt_methods(methods: &[FnDecl], out: &mut String) {
    let program = Program {
        module_docs: vec![],
        items: methods.iter().cloned().map(Item::Fn).collect(),
    };
    for line in format_program(&program, None).lines() {
        let _ = writeln!(out, "  {}", line.trim_end());
    }
    out.push_str("}\n");
}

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
