//! Abstract Syntax Tree (AST) for Blowfish Sprint 1 (scalars, control flow, functions, effects,
//! checked/truncating downcasts, and minimal `#Tag` matching for `try_to_*`).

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
    Use(UseDecl),
    Fn(FnDecl),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UseDecl {
    pub is_pub: bool,
    pub path: Vec<Spanned<String>>,
    pub alias: Option<Spanned<String>>,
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
pub struct FnDecl {
    pub docs: Vec<String>,
    pub is_pub: bool,
    pub effect: Option<EffectSpec>,
    pub name: Spanned<String>,
    pub params: Vec<Param>,
    pub ret_type: Option<TypeExpr>,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypeExpr {
    pub kind: TypeExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypeExprKind {
    Named {
        path: Vec<String>,
        args: Vec<TypeExpr>,
    },
    Unit,
    Variant {
        arms: Vec<VariantTypeArm>,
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum StmtKind {
    Let {
        is_mut: bool,
        name: Spanned<String>,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    Assign {
        target: Spanned<String>,
        value: Expr,
    },
    While {
        cond: Expr,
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ExprKind {
    IntLit(u128),
    FloatLit(f64),
    BoolLit(bool),
    CharLit(char),
    StrLit(String),
    UnitLit,
    Ident(String),
    Path(Vec<String>),
    Tag {
        name: String,
        args: Vec<Expr>,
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
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: Spanned<String>,
        args: Vec<Expr>,
    },
    FieldAccess {
        receiver: Box<Expr>,
        field: Spanned<String>,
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
    pub body: Expr,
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
    BoolLit(bool),
    CharLit(char),
    Tag {
        name: String,
        args: Vec<Pattern>,
    },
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
                if let Some(alias) = &u.alias {
                    let _ = write!(out, " as {}", alias.node);
                }
                out.push('\n');
            }
            Item::Fn(f) => {
                if let Some(filter) = fn_filter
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
                let _ = write!(out, "{vis}{eff}fn {}(", f.name.node);
                for (idx, p) in f.params.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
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
                fmt_block(&f.body, 0, &mut out);
                out.push('\n');
            }
        }
    }
    out
}

fn fmt_type(ty: &TypeExpr, out: &mut String) {
    match &ty.kind {
        TypeExprKind::Unit => out.push_str("()"),
        TypeExprKind::Named { path, args } => {
            out.push_str(&path.join("::"));
            if !args.is_empty() {
                out.push('[');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    fmt_type(a, out);
                }
                out.push(']');
            }
        }
        TypeExprKind::Variant { arms } => {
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
                name,
                ty,
                value,
            } => {
                out.push_str("let ");
                if *is_mut {
                    out.push_str("mut ");
                }
                out.push_str(&name.node);
                if let Some(t) = ty {
                    out.push_str(": ");
                    fmt_type(t, out);
                }
                out.push_str(" = ");
                fmt_expr(value, indent + 1, out);
            }
            StmtKind::Assign { target, value } => {
                out.push_str(&target.node);
                out.push_str(" = ");
                fmt_expr(value, indent + 1, out);
            }
            StmtKind::While { cond, body } => {
                out.push_str("while ");
                fmt_expr(cond, indent + 1, out);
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
        ExprKind::UnitLit => out.push_str("()"),
        ExprKind::Ident(s) => out.push_str(s),
        ExprKind::Path(parts) => out.push_str(&parts.join("::")),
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
        ExprKind::Call { callee, args } => {
            fmt_expr(callee, indent, out);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(a, indent, out);
            }
            out.push(')');
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, ".{}(", method.node);
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                fmt_expr(a, indent, out);
            }
            out.push(')');
        }
        ExprKind::FieldAccess { receiver, field } => {
            fmt_expr(receiver, indent, out);
            let _ = write!(out, ".{}", field.node);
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
        PatternKind::BoolLit(b) => {
            let _ = write!(out, "{b}");
        }
        PatternKind::CharLit(c) => {
            let _ = write!(out, "{c:?}");
        }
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
    }
}
