//! Canonical Perceus SSA IR pretty-printer (`bf dump perceus`).

use crate::ir::*;
use std::fmt::Write as _;

pub fn format_module(module: &IrModule, fn_filter: Option<&dyn Fn(&str) -> bool>) -> String {
    let mut out = String::new();
    for (idx, f) in module.functions.iter().enumerate() {
        if let Some(filter) = fn_filter
            && !filter(&f.name)
        {
            continue;
        }
        if idx > 0 && !out.is_empty() {
            out.push('\n');
        }
        format_function(f, &module.string_table, &mut out);
    }
    out
}

pub fn format_function_to_string(f: &IrFunction, string_table: &[String]) -> String {
    let mut out = String::new();
    format_function(f, string_table, &mut out);
    out
}

pub fn format_function(f: &IrFunction, string_table: &[String], out: &mut String) {
    if f.is_effectful {
        let tags: Vec<&str> = f.effects.iter().map(|e| e.as_str()).collect();
        let _ = write!(out, "effect<{}> ", tags.join(", "));
    }
    let _ = write!(out, "fn {}(", f.name);
    for (i, p) in f.params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{} {}: {}", p.mode, p.value, p.ty);
    }
    let _ = writeln!(out, ") -> {}:", f.ret_ty);

    for bb in &f.blocks {
        let _ = write!(out, "  {}(", bb.id);
        for (i, (v, ty)) in bb.params.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{v}: {ty}");
        }
        out.push_str("):\n");

        for inst in &bb.insts {
            out.push_str("    ");
            format_inst(inst, string_table, out);
            out.push('\n');
        }

        out.push_str("    ");
        format_term(&bb.terminator, out);
        out.push('\n');
    }
}

fn format_inst(inst: &IrInst, string_table: &[String], out: &mut String) {
    match inst {
        IrInst::ConstInt { dst, ty, val } => {
            let _ = write!(out, "{dst} = const.{ty} {val}");
        }
        IrInst::ConstUint { dst, ty, val } => {
            let _ = write!(out, "{dst} = const.{ty} {val}");
        }
        IrInst::ConstFloat { dst, ty, val } => {
            let _ = write!(out, "{dst} = const.{ty} {val:?}");
        }
        IrInst::ConstBool { dst, val } => {
            let _ = write!(out, "{dst} = const.bool {val}");
        }
        IrInst::ConstChar { dst, val } => {
            let _ = write!(out, "{dst} = const.char {val:?}");
        }
        IrInst::ConstStr { dst, str_id } => {
            let text = string_table
                .get(str_id.0 as usize)
                .map(|s| s.as_str())
                .unwrap_or("");
            let _ = write!(out, "{dst} = const.str {text:?}");
        }
        IrInst::ConstUnit { dst } => {
            let _ = write!(out, "{dst} = const.unit");
        }
        IrInst::Unary {
            dst,
            op,
            ty,
            operand,
            checked,
        } => {
            let name = match op {
                IrUnaryOp::Neg => {
                    if *checked && ty.is_int() {
                        "neg.checked"
                    } else {
                        "neg"
                    }
                }
                IrUnaryOp::Not => "not",
            };
            let _ = write!(out, "{dst} = {name} {ty} {operand}");
        }
        IrInst::Binary {
            dst,
            op,
            ty,
            lhs,
            rhs,
            checked,
        } => {
            let base = match op {
                IrBinOp::Add => "add",
                IrBinOp::Sub => "sub",
                IrBinOp::Mul => "mul",
                IrBinOp::Div => "div",
                IrBinOp::Rem => "rem",
            };
            let suffix = if *checked && ty.is_int() {
                ".checked"
            } else {
                ""
            };
            let _ = write!(out, "{dst} = {base}{suffix} {ty} {lhs}, {rhs}");
        }
        IrInst::Cmp {
            dst,
            op,
            ty,
            lhs,
            rhs,
        } => {
            let pred = match op {
                IrCmpOp::Eq => "eq",
                IrCmpOp::Ne => "ne",
                IrCmpOp::Lt => "lt",
                IrCmpOp::Le => "le",
                IrCmpOp::Gt => "gt",
                IrCmpOp::Ge => "ge",
            };
            let _ = write!(out, "{dst} = cmp.{pred} {ty} {lhs}, {rhs}");
        }
        IrInst::Widen {
            dst,
            from_ty,
            to_ty,
            val,
        } => {
            let _ = write!(out, "{dst} = widen {from_ty} -> {to_ty} {val}");
        }
        IrInst::TruncCast {
            dst,
            from_ty,
            to_ty,
            val,
        } => {
            let _ = write!(out, "{dst} = trunc {from_ty} -> {to_ty} {val}");
        }
        IrInst::TryCast {
            dst,
            from_ty,
            to_ty,
            val,
        } => {
            let _ = write!(out, "{dst} = try_cast {from_ty} -> {to_ty} {val}");
        }
        IrInst::CheckedIsOk { dst, val } => {
            let _ = write!(out, "{dst} = checked_is_ok {val}");
        }
        IrInst::CheckedUnwrap {
            dst,
            inner_ty,
            val,
        } => {
            let _ = write!(out, "{dst} = checked_unwrap.{inner_ty} {val}");
        }
        IrInst::Call {
            dst,
            callee_name,
            args,
            ret_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = call @{callee_name}(");
            fmt_val_list(args, out);
            let _ = write!(out, ") -> {ret_ty}");
        }
        IrInst::CallIntrinsic {
            dst,
            intrinsic,
            args,
            ret_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = intrinsic @{intrinsic}(");
            fmt_val_list(args, out);
            let _ = write!(out, ") -> {ret_ty}");
        }
    }
}

fn format_term(term: &IrTerminator, out: &mut String) {
    match term {
        IrTerminator::Jump { target, args } => {
            let _ = write!(out, "jump {target}(");
            fmt_val_list(args, out);
            out.push(')');
        }
        IrTerminator::BrIf {
            cond,
            then_bb,
            then_args,
            else_bb,
            else_args,
        } => {
            let _ = write!(out, "br_if {cond}, {then_bb}(");
            fmt_val_list(then_args, out);
            let _ = write!(out, "), {else_bb}(");
            fmt_val_list(else_args, out);
            out.push(')');
        }
        IrTerminator::Return { val } => match val {
            Some(v) => {
                let _ = write!(out, "return {v}");
            }
            None => out.push_str("return"),
        },
        IrTerminator::Unreachable => out.push_str("unreachable"),
    }
}

fn fmt_val_list(vals: &[ValueId], out: &mut String) {
    for (i, v) in vals.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{v}");
    }
}
