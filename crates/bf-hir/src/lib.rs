//! Stage 3 Typed HIR: concrete resolved types, inferred effect sets, explicit widening/downcast
//! operations, resolved local variable IDs, and deterministic pretty-printing (`bf dump hir`).

use bf_diagnostics::Span;
use serde::Serialize;
use std::collections::BTreeSet;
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

/// Concrete resolved Blowfish types supported in Sprint 1 HIR.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum HirType {
    Int(IntKind),
    Float(FloatKind),
    Bool,
    Char,
    Str,
    Unit,
    Never,
    /// `[#Ok(T) | #Overflow]` checked-downcast result variant.
    CheckedOverflow(Box<HirType>),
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
}

impl fmt::Display for HirType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HirType::Int(k) => write!(f, "{k}"),
            HirType::Float(k) => write!(f, "{k}"),
            HirType::Bool => f.write_str("Bool"),
            HirType::Char => f.write_str("Char"),
            HirType::Str => f.write_str("Str"),
            HirType::Unit => f.write_str("Unit"),
            HirType::Never => f.write_str("Never"),
            HirType::CheckedOverflow(inner) => write!(f, "[#Ok({inner}) | #Overflow]"),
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
    While {
        cond: HirExpr,
        body: HirBlock,
        span: Span,
    },
    Expr(HirExpr),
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
    UnitLit,
    Local(LocalId, String),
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
        args: Vec<HirExpr>,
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
    /// Scalar equality dispatch (`match` on integers/bools/chars).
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
            HirStmt::While { cond, body, .. } => {
                out.push_str("while ");
                fmt_expr(cond, indent + 1, out);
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
        HirExprKind::UnitLit => out.push_str("()"),
        HirExprKind::Local(id, name) => {
            let _ = write!(out, "{name}#{}", id.0);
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
                fmt_expr(a, indent, out);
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
