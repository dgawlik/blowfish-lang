//! Stage 4 Custom Perceus SSA Block-Parameter IR, HIR->IR lowering, Borrow Inference,
//! Perceus RC Insertion, FBIP Reuse Optimization, Pretty-Printer, and RC/Token Verifier.
//!
//! `bf-ir` is the compiler's middle-end bridge between monomorphized Typed HIR (`bf-hir`) and
//! downstream code generation (`bf-codegen`), runtime ABI shims (`bf-rt`), and CLI dump tools
//! (`bf-cli`). It lowers a concrete [`HirProgram`] into a pure SSA IR with typed block parameters
//! (zero PHI nodes) and executes a deterministic, four-stage Perceus pipeline ordered by
//! [`PerceusPass`]:
//!
//! 1. [`lower`] (`pre-rc`): Lowers Typed HIR into SSA IR with explicit left-to-right evaluation,
//!    short-circuiting control flow, and multi-value `mut_outs` returns.
//! 2. [`borrow`] (`post-borrow`): Runs monotonic inter-procedural borrow inference to annotate
//!    RC-typed parameters as [`ParamMode::Borrowed`] or [`ParamMode::Owned`].
//! 3. [`rc`] (`post-rc`): Inserts balanced Perceus reference-counting operations (`dup`/`drop`)
//!    via backward liveness analysis and branch-edge splitting.
//! 4. [`fbip`] (`post-fbip`): Expands explicit `RawValWrite` operations and pairs eligible
//!    intra-block `drop`/allocation sequences into linear `drop_reuse`/`alloc_reuse*` tokens.
//!
//! # Supporting Modules
//!
//! - [`ir`]: Core IR data structures (`IrModule`, `IrFunction`, `IrBlock`, `IrInst`, `IrType`),
//!   re-exported at the crate root for convenience.
//! - [`verify`]: Structural, typing, SSA dominance, RC-balance, and linear FBIP token verifier
//!   parameterized by [`PerceusPass`].
//! - [`pretty`]: Canonical IR formatter backing `bf dump perceus`.
//!
//! # Primary Entry Points
//!
//! Use [`lower_program`] for full compilation through [`PerceusPass::PostFbip`], or
//! [`lower_program_to_pass`] to inspect or verify intermediate stages.

pub mod borrow;
pub mod fbip;
pub mod ir;
pub mod lower;
pub mod pretty;
pub mod rc;
pub mod verify;

pub use ir::*;
pub use lower::{LowerOptions, lower_program_pre_rc};
pub use pretty::{format_function, format_function_to_string, format_module};
pub use verify::{VerifyError, verify_function, verify_function_at_pass, verify_module, verify_module_at_pass};

use bf_hir::HirProgram;

/// Runs the full Stage 4 Perceus pipeline (`pre-rc` -> `post-borrow` -> `post-rc` -> `post-fbip`).
///
/// This is a convenience wrapper around [`lower_program_to_pass`] targeting
/// [`PerceusPass::PostFbip`].
///
/// # Arguments
/// * `hir` - Concrete, monomorphized Stage 3 Typed HIR program to lower.
/// * `opts` - Lowering configuration (such as checked vs. wrapping integer overflow).
///
/// # Returns
/// A fully lowered [`IrModule`] ready for [`verify_module`] and downstream code generation.
pub fn lower_program(hir: &HirProgram, opts: LowerOptions) -> IrModule {
    lower_program_to_pass(hir, opts, PerceusPass::PostFbip)
}

/// Runs Stage 4 lowering and stops right after the requested [`PerceusPass`]
/// (supporting `bf dump perceus --pass=pre-rc|post-borrow|post-rc|post-fbip`).
///
/// Because [`PerceusPass`] variants are ordered sequentially along the pipeline, each optional
/// pass runs cumulatively when `pass` reaches or exceeds its stage.
///
/// # Arguments
/// * `hir` - Concrete, monomorphized Stage 3 Typed HIR program to lower.
/// * `opts` - Lowering configuration (such as checked vs. wrapping integer overflow).
/// * `pass` - Final pipeline stage to execute before returning.
///
/// # Returns
/// The resulting [`IrModule`] at the requested [`PerceusPass`] boundary. Pass the same `pass`
/// value to [`verify_module_at_pass`] if validating an intermediate stage, since RC-balance and
/// token-pairing checks only apply once `post-rc` and `post-fbip` have run.
pub fn lower_program_to_pass(
    hir: &HirProgram,
    opts: LowerOptions,
    pass: PerceusPass,
) -> IrModule {
    let mut module = lower::lower_program_pre_rc(hir, opts);
    // Passes have strict cumulative dependencies: borrow inference reads pre-rc SSA uses,
    // RC insertion relies on finalized parameter modes, and FBIP pairs explicit RC drops
    // with matching allocations.
    if pass >= PerceusPass::PostBorrow {
        borrow::infer_borrows(&mut module);
    }
    if pass >= PerceusPass::PostRc {
        rc::insert_rc(&mut module);
    }
    if pass >= PerceusPass::PostFbip {
        fbip::optimize_fbip(&mut module);
    }
    module
}

/// Unit tests exercising the Stage 4 verifier invariants and end-to-end FBIP reuse fusion.
#[cfg(test)]
mod tests {
    use super::*;
    use bf_hir::{EffectSet, IntKind};

    /// Ensures the verifier rejects non-dominating value uses across diverging branches and
    /// jump edges whose argument count does not match the target block's parameter list.
    #[test]
    fn verifier_catches_dominance_and_arity_bugs() {
        // `%v1` is defined only on the `then` branch (`bb1`), so returning it from the merge
        // block (`bb2`) violates strict SSA dominance.
        let bad_dom = IrFunction {
            foreign: None,
            module: "main".into(),
            name: "bad_dom".into(),
            is_test: false,
            is_closure: false,
            capture_tys: vec![],
            params: vec![IrParam {
                value: ValueId(0),
                mode: ParamMode::Borrowed,
                is_mut: false,
                ty: IrType::Bool,
            }],
            mut_param_indices: vec![],
            ret_ty: IrType::Int(IntKind::I64),
            is_effectful: false,
            effects: EffectSet::new(),
            blocks: vec![
                IrBlock {
                    id: BlockId(0),
                    params: vec![(ValueId(0), IrType::Bool)],
                    insts: vec![],
                    terminator: IrTerminator::BrIf {
                        cond: ValueId(0),
                        then_bb: BlockId(1),
                        then_args: vec![],
                        else_bb: BlockId(2),
                        else_args: vec![],
                    },
                },
                IrBlock {
                    id: BlockId(1),
                    params: vec![],
                    insts: vec![IrInst::ConstInt {
                        dst: ValueId(1),
                        ty: IrType::Int(IntKind::I64),
                        val: 42,
                    }],
                    terminator: IrTerminator::Jump {
                        target: BlockId(2),
                        args: vec![],
                    },
                },
                IrBlock {
                    id: BlockId(2),
                    params: vec![],
                    insts: vec![],
                    terminator: IrTerminator::Return {
                        val: Some(ValueId(1)),
                        mut_outs: vec![],
                    },
                },
            ],
        };
        let module = IrModule {
            type_defs: vec![],
            const_table: vec![],
            functions: vec![bad_dom],
            main_fn: None,
            expect_exit_thunks: vec![],
            string_table: vec![],
            bytes_table: vec![],
        };
        let errs = verify_module(&module).expect_err("dominance violation must fail");
        assert!(errs.iter().any(|e| e.message.contains("dominance")));

        let bad_arity = IrFunction {
            foreign: None,
            module: "main".into(),
            name: "bad_arity".into(),
            is_test: false,
            is_closure: false,
            capture_tys: vec![],
            params: vec![],
            mut_param_indices: vec![],
            ret_ty: IrType::Unit,
            is_effectful: false,
            effects: EffectSet::new(),
            blocks: vec![
                IrBlock {
                    id: BlockId(0),
                    params: vec![],
                    insts: vec![],
                    terminator: IrTerminator::Jump {
                        target: BlockId(1),
                        args: vec![],
                    },
                },
                IrBlock {
                    id: BlockId(1),
                    params: vec![(ValueId(0), IrType::Int(IntKind::I64))],
                    insts: vec![],
                    terminator: IrTerminator::Return {
                        val: None,
                        mut_outs: vec![],
                    },
                },
            ],
        };
        let module2 = IrModule {
            type_defs: vec![],
            const_table: vec![],
            functions: vec![bad_arity],
            main_fn: None,
            expect_exit_thunks: vec![],
            string_table: vec![],
            bytes_table: vec![],
        };
        let errs2 = verify_module(&module2).expect_err("arity mismatch must fail");
        assert!(errs2.iter().any(|e| e.message.contains("passes 0 args")));
    }

    /// Verifies post-FBIP ownership and linear token diagnostics: unfreed owned parameters
    /// (RC leaks), duplicate drops on the same SSA value, and unconsumed `drop_reuse` tokens.
    #[test]
    fn verifier_catches_rc_leak_use_after_drop_and_fbip_token_bugs() {
        // 1. RC leak: owned `Str` param never dropped before return.
        let leak_fn = IrFunction {
            foreign: None,
            module: "main".into(),
            name: "leak".into(),
            is_test: false,
            is_closure: false,
            capture_tys: vec![],
            params: vec![IrParam {
                value: ValueId(0),
                mode: ParamMode::Owned,
                is_mut: false,
                ty: IrType::Str,
            }],
            mut_param_indices: vec![],
            ret_ty: IrType::Unit,
            is_effectful: false,
            effects: EffectSet::new(),
            blocks: vec![IrBlock {
                id: BlockId(0),
                params: vec![(ValueId(0), IrType::Str)],
                insts: vec![],
                terminator: IrTerminator::Return {
                    val: None,
                    mut_outs: vec![],
                },
            }],
        };
        let m_leak = IrModule {
            type_defs: vec![],
            const_table: vec![],
            functions: vec![leak_fn],
            main_fn: None,
            expect_exit_thunks: vec![],
            string_table: vec![],
            bytes_table: vec![],
        };
        let errs = verify_module(&m_leak).expect_err("RC leak must be caught");
        assert!(errs.iter().any(|e| e.message.contains("RC leak")));

        // 2. Use-after-drop / double-drop.
        let uad_fn = IrFunction {
            foreign: None,
            module: "main".into(),
            name: "uad".into(),
            is_test: false,
            is_closure: false,
            capture_tys: vec![],
            params: vec![IrParam {
                value: ValueId(0),
                mode: ParamMode::Owned,
                is_mut: false,
                ty: IrType::Str,
            }],
            mut_param_indices: vec![],
            ret_ty: IrType::Unit,
            is_effectful: false,
            effects: EffectSet::new(),
            blocks: vec![IrBlock {
                id: BlockId(0),
                params: vec![(ValueId(0), IrType::Str)],
                insts: vec![
                    IrInst::Drop {
                        val: ValueId(0),
                        ty: IrType::Str,
                    },
                    IrInst::Drop {
                        val: ValueId(0),
                        ty: IrType::Str,
                    },
                ],
                terminator: IrTerminator::Return {
                    val: None,
                    mut_outs: vec![],
                },
            }],
        };
        let m_uad = IrModule {
            type_defs: vec![],
            const_table: vec![],
            functions: vec![uad_fn],
            main_fn: None,
            expect_exit_thunks: vec![],
            string_table: vec![],
            bytes_table: vec![],
        };
        let errs2 = verify_module(&m_uad).expect_err("double-drop must be caught");
        assert!(errs2.iter().any(|e| e.message.contains("double-drop")));

        // 3. Leaked FBIP reuse token (`drop_reuse` without matching `alloc_reuse`).
        let tok_leak_fn = IrFunction {
            foreign: None,
            module: "main".into(),
            name: "tok_leak".into(),
            is_test: false,
            is_closure: false,
            capture_tys: vec![],
            params: vec![IrParam {
                value: ValueId(0),
                mode: ParamMode::Owned,
                is_mut: false,
                ty: IrType::RawVal(Box::new(IrType::Int(IntKind::I64))),
            }],
            mut_param_indices: vec![],
            ret_ty: IrType::Unit,
            is_effectful: false,
            effects: EffectSet::new(),
            blocks: vec![IrBlock {
                id: BlockId(0),
                params: vec![(
                    ValueId(0),
                    IrType::RawVal(Box::new(IrType::Int(IntKind::I64))),
                )],
                insts: vec![IrInst::DropReuse {
                    observer_write: false,
                    dst: ValueId(1),
                    val: ValueId(0),
                    ty: IrType::RawVal(Box::new(IrType::Int(IntKind::I64))),
                }],
                terminator: IrTerminator::Return {
                    val: None,
                    mut_outs: vec![],
                },
            }],
        };
        let m_tok = IrModule {
            type_defs: vec![],
            const_table: vec![],
            functions: vec![tok_leak_fn],
            main_fn: None,
            expect_exit_thunks: vec![],
            string_table: vec![],
            bytes_table: vec![],
        };
        let errs3 = verify_module(&m_tok).expect_err("leaked reuse token must be caught");
        assert!(errs3.iter().any(|e| e.message.contains("FBIP token leak")));
    }

    /// Confirms that running `borrow` -> `rc` -> `fbip` on a functional update of a Perceus-boxed
    /// record (>32 bytes inline) fuses the dropped input cell into a single in-place reuse pair
    /// and passes full post-FBIP verification.
    #[test]
    fn fbip_fuses_boxed_record_and_variant_updates() {
        use std::collections::BTreeMap;

        // 5 x i64 = 40 bytes > 32B -> Perceus-boxed record eligible for null-niche & FBIP reuse.
        let mut rec_fields = BTreeMap::new();
        for k in ["a", "b", "c", "d", "e"] {
            rec_fields.insert(k.to_string(), IrType::Int(IntKind::I64));
        }
        let rec_ty = IrType::Record(rec_fields);
        assert!(rec_ty.is_boxed());
        assert!(rec_ty.is_rc());
        assert!(rec_ty.uses_null_niche());

        let f = IrFunction {
            foreign: None,
            module: "main".into(),
            name: "bump_a".into(),
            is_test: false,
            is_closure: false,
            capture_tys: vec![],
            params: vec![IrParam {
                value: ValueId(0),
                mode: ParamMode::Owned,
                is_mut: false,
                ty: rec_ty.clone(),
            }],
            mut_param_indices: vec![],
            ret_ty: rec_ty.clone(),
            is_effectful: false,
            effects: EffectSet::new(),
            blocks: vec![IrBlock {
                id: BlockId(0),
                params: vec![(ValueId(0), rec_ty.clone())],
                insts: vec![
                    IrInst::ConstInt {
                        dst: ValueId(1),
                        ty: IrType::Int(IntKind::I64),
                        val: 99,
                    },
                    IrInst::RecordField {
                        dst: ValueId(2),
                        val: ValueId(0),
                        container_ty: rec_ty.clone(),
                        field_idx: 1,
                        field_ty: IrType::Int(IntKind::I64),
                    },
                    IrInst::RecordField {
                        dst: ValueId(3),
                        val: ValueId(0),
                        container_ty: rec_ty.clone(),
                        field_idx: 2,
                        field_ty: IrType::Int(IntKind::I64),
                    },
                    IrInst::RecordField {
                        dst: ValueId(4),
                        val: ValueId(0),
                        container_ty: rec_ty.clone(),
                        field_idx: 3,
                        field_ty: IrType::Int(IntKind::I64),
                    },
                    IrInst::RecordField {
                        dst: ValueId(5),
                        val: ValueId(0),
                        container_ty: rec_ty.clone(),
                        field_idx: 4,
                        field_ty: IrType::Int(IntKind::I64),
                    },
                    IrInst::AllocBoxedRecord {
                        dst: ValueId(6),
                        ty: rec_ty.clone(),
                        fields: vec![
                            (ValueId(1), IrType::Int(IntKind::I64)),
                            (ValueId(2), IrType::Int(IntKind::I64)),
                            (ValueId(3), IrType::Int(IntKind::I64)),
                            (ValueId(4), IrType::Int(IntKind::I64)),
                            (ValueId(5), IrType::Int(IntKind::I64)),
                        ],
                    },
                ],
                terminator: IrTerminator::Return {
                    val: Some(ValueId(6)),
                    mut_outs: vec![],
                },
            }],
        };

        let mut module = IrModule {
            type_defs: vec![],
            const_table: vec![],
            functions: vec![f],
            main_fn: None,
            expect_exit_thunks: vec![],
            string_table: vec![],
            bytes_table: vec![],
        };
        borrow::infer_borrows(&mut module);
        rc::insert_rc(&mut module);
        fbip::optimize_fbip(&mut module);
        verify_module(&module).expect("post-fbip boxed record module must verify cleanly");
        assert_eq!(module.functions[0].stats().fbip_reuse_count, 1);
    }
}
