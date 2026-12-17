//! Canonical Perceus SSA IR pretty-printer (`bf dump perceus`).

use crate::ir::*;
use std::fmt::Write as _;

pub fn format_module(module: &IrModule, fn_filter: Option<&dyn Fn(&str) -> bool>) -> String {
    let mut out = String::new();
    if fn_filter.is_none() && !module.type_defs.is_empty() {
        for td in &module.type_defs {
            let opaque = if td.is_opaque { "opaque " } else { "" };
            let boxed = if td.is_boxed { "boxed" } else { "unboxed" };
            let _ = writeln!(
                out,
                "{opaque}type nom#{} ({}) [size={}, align={}, {boxed}]",
                td.id.0, td.name, td.size, td.align
            );
        }
        out.push('\n');
    }
    for (idx, f) in module.functions.iter().enumerate() {
        // Hide internal `testing.expect_exit` thunks from normal dumps unless explicitly filtered.
        if fn_filter.is_none() && f.name.starts_with("__bf_expect_exit_thunk_") {
            continue;
        }
        if let Some(filter) = fn_filter
            && !filter(&f.name)
        {
            continue;
        }
        if idx > 0 && !out.is_empty() {
            out.push('\n');
        }
        format_function(f, &module.string_table, &module.bytes_table, &mut out);
    }
    out
}

pub fn format_function_to_string(
    f: &IrFunction,
    string_table: &[String],
    bytes_table: &[Vec<u8>],
) -> String {
    let mut out = String::new();
    format_function(f, string_table, bytes_table, &mut out);
    out
}

pub fn format_function(
    f: &IrFunction,
    string_table: &[String],
    bytes_table: &[Vec<u8>],
    out: &mut String,
) {
    if f.is_effectful {
        let tags: Vec<&str> = f.effects.iter().map(|e| e.as_str()).collect();
        let _ = write!(out, "effect<{}> ", tags.join(", "));
    }
    let _ = write!(out, "fn {}(", f.name);
    for (i, p) in f.params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let mut_kw = if p.is_mut { "mut " } else { "" };
        let _ = write!(out, "{} {mut_kw}{}: {}", p.mode, p.value, p.ty);
    }
    if f.mut_param_indices.is_empty() {
        let _ = writeln!(out, ") -> {}:", f.ret_ty);
    } else {
        let mut rets = vec![f.ret_ty.to_string()];
        for &idx in &f.mut_param_indices {
            rets.push(f.params[idx].ty.to_string());
        }
        let _ = writeln!(out, ") -> ({}):", rets.join(", "));
    }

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
            format_inst(inst, string_table, bytes_table, out);
            out.push('\n');
        }

        out.push_str("    ");
        format_term(&bb.terminator, out);
        out.push('\n');
    }
}

fn format_inst(
    inst: &IrInst,
    string_table: &[String],
    bytes_table: &[Vec<u8>],
    out: &mut String,
) {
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
        IrInst::ConstBytes { dst, bytes_id } => {
            let len = bytes_table
                .get(bytes_id.0 as usize)
                .map(|b| b.len())
                .unwrap_or(0);
            let _ = write!(out, "{dst} = const.bytes len={len}");
        }
        IrInst::ConstData { dst, const_id, ty } => {
            let _ = write!(out, "{dst} = const.rodata @const#{const_id} : {ty}");
        }
        IrInst::ConstNull { dst, inner_ty } => {
            let _ = write!(out, "{dst} = const.null {inner_ty}?");
        }
        IrInst::ConstUnit { dst } => {
            let _ = write!(out, "{dst} = const.unit");
        }
        IrInst::MarkShared { val, ty } => {
            let _ = write!(out, "mark_shared {val}, {ty}");
        }
        IrInst::ReplyNew {
            dst,
            waiter,
            worker,
            ..
        } => {
            let _ = write!(out, "{dst}, {waiter} = reply_new {worker}");
        }
        IrInst::WeakNew { dst, val, target } => {
            let _ = write!(out, "{dst} = weak_new {val}, {target}");
        }
        IrInst::WeakUpgrade { dst, val, target } => {
            let _ = write!(out, "{dst} = weak_upgrade {val}, {target}");
        }
        IrInst::WeakIsAlive { dst, val } => {
            let _ = write!(out, "{dst} = weak_is_alive {val}");
        }
        IrInst::WeakDup { val, ty } => {
            let _ = write!(out, "weak_dup {val}, {ty}");
        }
        IrInst::WeakDrop { val, ty } => {
            let _ = write!(out, "weak_drop {val}, {ty}");
        }
        IrInst::Dup { val, ty } => {
            let _ = write!(out, "dup {val}, {ty}");
        }
        IrInst::Drop { val, ty } => {
            let _ = write!(out, "drop {val}, {ty}");
        }
        IrInst::IsUnique { dst, val, ty } => {
            let _ = write!(out, "{dst} = is_unique {val}, {ty}");
        }
        IrInst::DropReuse {
            dst,
            val,
            ty,
            observer_write,
        } => {
            let mode = if *observer_write { "_write" } else { "" };
            let _ = write!(out, "{dst} = drop_reuse{mode} {val}, {ty}");
        }
        IrInst::AllocBox { dst, elem_ty, val } => {
            let _ = write!(out, "{dst} = alloc_box rawval<{elem_ty}>({val})");
        }
        IrInst::AllocReuse {
            dst,
            token,
            elem_ty,
            val,
        } => {
            let _ = write!(out, "{dst} = alloc_reuse {token}, rawval<{elem_ty}>({val})");
        }
        IrInst::MakeSome { dst, inner_ty, val } => {
            let _ = write!(out, "{dst} = make_some.{inner_ty} {val}");
        }
        IrInst::NullableIsSome { dst, inner_ty, val } => {
            let _ = write!(out, "{dst} = is_some.{inner_ty} {val}");
        }
        IrInst::NullableUnwrap { dst, inner_ty, val } => {
            let _ = write!(out, "{dst} = unwrap.{inner_ty} {val}");
        }
        IrInst::MakeRange {
            dst,
            kind,
            start,
            end,
            ..
        } => {
            let _ = write!(out, "{dst} = make_range.{kind:?}(");
            if let Some(s) = start {
                let _ = write!(out, "{s}");
            }
            out.push_str("..");
            if let Some(e) = end {
                let _ = write!(out, "{e}");
            }
            out.push(')');
        }
        IrInst::RangeStart { dst, range, .. } => {
            let _ = write!(out, "{dst} = range_start {range}");
        }
        IrInst::RangeEnd { dst, range, .. } => {
            let _ = write!(out, "{dst} = range_end {range}");
        }
        IrInst::MakeVariant {
            dst,
            ty,
            tag_idx,
            payloads,
        } => {
            let _ = write!(out, "{dst} = make_variant {ty} tag={tag_idx}");
            if !payloads.is_empty() {
                out.push('(');
                for (i, (pv, _)) in payloads.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{pv}");
                }
                out.push(')');
            }
        }
        IrInst::AllocBoxedVariant {
            dst,
            ty,
            tag_idx,
            payloads,
        } => {
            let _ = write!(out, "{dst} = alloc_boxed_variant {ty} tag={tag_idx}");
            if !payloads.is_empty() {
                out.push('(');
                for (i, (pv, _)) in payloads.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{pv}");
                }
                out.push(')');
            }
        }
        IrInst::AllocReuseVariant {
            dst,
            token,
            ty,
            tag_idx,
            payloads,
        } => {
            let _ = write!(out, "{dst} = alloc_reuse_variant {token}, {ty} tag={tag_idx}");
            if !payloads.is_empty() {
                out.push('(');
                for (i, (pv, _)) in payloads.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{pv}");
                }
                out.push(')');
            }
        }
        IrInst::VariantTag { dst, val, .. } => {
            let _ = write!(out, "{dst} = variant_tag {val}");
        }
        IrInst::VariantPayload {
            dst,
            tag_idx,
            payload_idx,
            payload_ty,
            val,
            ..
        } => {
            if *payload_idx == 0 {
                let _ = write!(out, "{dst} = variant_payload.{payload_ty} {val} tag={tag_idx}");
            } else {
                let _ = write!(
                    out,
                    "{dst} = variant_payload.{payload_ty} {val} tag={tag_idx} idx={payload_idx}"
                );
            }
        }
        IrInst::MakeRecord { dst, ty, fields } => {
            let _ = write!(out, "{dst} = make_record {ty}(");
            for (i, (fv, _)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{fv}");
            }
            out.push(')');
        }
        IrInst::AllocBoxedRecord { dst, ty, fields } => {
            let _ = write!(out, "{dst} = alloc_boxed_record {ty}(");
            for (i, (fv, _)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{fv}");
            }
            out.push(')');
        }
        IrInst::AllocReuseRecord {
            dst,
            token,
            ty,
            fields,
        } => {
            let _ = write!(out, "{dst} = alloc_reuse_record {token}, {ty}(");
            for (i, (fv, _)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{fv}");
            }
            out.push(')');
        }
        IrInst::RecordField {
            dst,
            val,
            field_idx,
            field_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = record_field.{field_ty} {val}[{field_idx}]");
        }
        IrInst::MakeTuple { dst, ty, elems } => {
            let _ = write!(out, "{dst} = make_tuple {ty}(");
            for (i, (ev, _)) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{ev}");
            }
            out.push(')');
        }
        IrInst::TupleField {
            dst,
            val,
            index,
            elem_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = tuple_field.{elem_ty} {val}.{index}");
        }
        IrInst::MakeArray { dst, ty, elems, .. } => {
            let _ = write!(out, "{dst} = make_array {ty}[");
            fmt_val_list(elems, out);
            out.push(']');
        }
        IrInst::MakeArrayRepeat {
            dst,
            ty,
            elem,
            count,
            ..
        } => {
            let _ = write!(out, "{dst} = make_array_repeat {ty}[{elem}; {count}]");
        }
        IrInst::ArraySlice {
            dst,
            val,
            start,
            dst_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = array_slice {val}[{start}..] -> {dst_ty}");
        }
        IrInst::MakeClosure {
            dst,
            ty,
            fn_idx,
            vtable,
            captures,
        } => {
            if let Some((id, fs)) = vtable {
                let _ = write!(out, "{dst} = make_dyn {ty} meta#{id} vtable{fs:?}(");
            } else {
                let _ = write!(out, "{dst} = make_closure {ty} @fn#{fn_idx}(");
            }
            for (i, (c, _)) in captures.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{c}");
            }
            out.push(')');
        }
        IrInst::FnValue {
            dst,
            ty,
            fn_idx,
            name_str_id,
        } => {
            let _ = write!(
                out,
                "{dst} = fn_value {ty} @fn#{fn_idx}, @str#{}",
                name_str_id.0
            );
        }
        IrInst::LoadCapture {
            dst,
            env,
            index,
            offset,
            ty,
        } => {
            let _ = write!(
                out,
                "{dst} = load_capture {env}[#{index} @{offset}] -> {ty}"
            );
        }
        IrInst::CallIndirect {
            dst,
            callee,
            args,
            ret_ty,
            slot,
            mut_out,
            ..
        } => {
            if let Some((updated, _)) = mut_out {
                let _ = write!(out, "{updated}, ");
            }
            let _ = write!(out, "{dst} = call_indirect {callee}");
            if let Some(slot) = slot {
                let _ = write!(out, ".vtable[{slot}]");
            }
            out.push('(');
            fmt_val_list(args, out);
            let _ = write!(out, ") -> {ret_ty}");
        }
        IrInst::ArrayElem {
            dst,
            val,
            index,
            elem_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = array_elem.{elem_ty} {val}[{index}]");
        }
        IrInst::WrapNominal {
            dst,
            from_ty,
            to_ty,
            val,
        } => {
            let _ = write!(out, "{dst} = wrap_nominal {from_ty} -> {to_ty} {val}");
        }
        IrInst::UnwrapNominal {
            dst,
            from_ty,
            to_ty,
            val,
        } => {
            let _ = write!(out, "{dst} = unwrap_nominal {from_ty} -> {to_ty} {val}");
        }
        IrInst::StrConcat { dst, lhs, rhs } => {
            let _ = write!(out, "{dst} = str_concat {lhs}, {rhs}");
        }
        IrInst::ToStr { dst, val, ty } => {
            let _ = write!(out, "{dst} = to_str.{ty} {val}");
        }
        IrInst::Hash { dst, val, ty } => {
            let _ = write!(out, "{dst} = hash.{ty} {val}");
        }
        IrInst::StructField {
            dst,
            val,
            field_idx,
            field_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = struct_field.{field_ty} {val}[{field_idx}]");
        }
        IrInst::CtorCall {
            dst,
            op,
            args,
            ret_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = ctor @{op:?}(");
            fmt_val_list(args, out);
            let _ = write!(out, ") -> {ret_ty}");
        }
        IrInst::ReadMethod {
            dst,
            op,
            receiver,
            args,
            ret_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = method @{op:?}({receiver}");
            if !args.is_empty() {
                out.push_str(", ");
                fmt_val_list(args, out);
            }
            let _ = write!(out, ") -> {ret_ty}");
        }
        IrInst::MutMethod {
            dst,
            new_recv,
            op,
            receiver,
            args,
            ret_ty,
            ..
        } => {
            let _ = write!(out, "({dst}, {new_recv}) = mut_method @{op:?}({receiver}");
            if !args.is_empty() {
                out.push_str(", ");
                fmt_val_list(args, out);
            }
            let _ = write!(out, ") -> {ret_ty}");
        }
        IrInst::IndexRead {
            dst,
            receiver,
            index,
            elem_ty,
            ..
        } => {
            let _ = write!(out, "{dst} = index_read {receiver}[{index}] -> {elem_ty}");
        }
        IrInst::IndexWrite {
            new_recv,
            receiver,
            index,
            val,
            ..
        } => {
            let _ = write!(out, "{new_recv} = index_write {receiver}[{index}] = {val}");
        }
        IrInst::TestingAssert { dst, cond, msg } => {
            let _ = write!(out, "{dst} = testing.assert({cond}");
            if let Some(m) = msg {
                let _ = write!(out, ", {m}");
            }
            out.push(')');
        }
        IrInst::TestingAssertEq {
            dst,
            actual,
            expected,
            negate,
            ..
        } => {
            let name = if *negate { "assert_ne" } else { "assert_eq" };
            let _ = write!(out, "{dst} = testing.{name}({actual}, {expected})");
        }
        IrInst::TestingFail { dst, msg } => {
            let _ = write!(out, "{dst} = testing.fail({msg})");
        }
        IrInst::TestingExpectExit {
            dst,
            expected_code,
            thunk_id,
        } => {
            let _ = write!(out, "{dst} = testing.expect_exit({expected_code}, thunk#{thunk_id})");
        }
        IrInst::RcRawSnapshot { dst } => {
            let _ = write!(out, "{dst} = rc_raw_snapshot()");
        }
        IrInst::RcStatsDiff { dst, before, after } => {
            let _ = write!(out, "{dst} = rc_stats_diff({before}, {after})");
        }
        IrInst::TestingCheckNoLeaks { dst, stats } => {
            let _ = write!(out, "{dst} = testing.check_no_leaks({stats})");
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
            mut_outs,
            callee_name,
            args,
            ret_ty,
            ..
        } => {
            if mut_outs.is_empty() {
                let _ = write!(out, "{dst} = call @{callee_name}(");
            } else {
                let _ = write!(out, "({dst}");
                for (mv, _) in mut_outs {
                    let _ = write!(out, ", {mv}");
                }
                let _ = write!(out, ") = call @{callee_name}(");
            }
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
        IrTerminator::Return { val, mut_outs } => {
            if mut_outs.is_empty() {
                match val {
                    Some(v) => {
                        let _ = write!(out, "return {v}");
                    }
                    None => out.push_str("return"),
                }
            } else {
                out.push_str("return (");
                let mut first = true;
                if let Some(v) = val {
                    let _ = write!(out, "{v}");
                    first = false;
                }
                for mv in mut_outs {
                    if !first {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{mv}");
                    first = false;
                }
                out.push(')');
            }
        }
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
