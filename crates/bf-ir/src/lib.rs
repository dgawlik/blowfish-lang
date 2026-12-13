//! Stage 4 Custom Perceus SSA Block-Parameter IR, HIR->IR lowering, pretty-printer, and verifier.

pub mod ir;
pub mod lower;
pub mod pretty;
pub mod verify;

pub use ir::*;
pub use lower::{LowerOptions, lower_program};
pub use pretty::{format_function, format_function_to_string, format_module};
pub use verify::{VerifyError, verify_function, verify_module};

#[cfg(test)]
mod tests {
    use super::*;
    use bf_hir::{EffectSet, IntKind};

    #[test]
    fn verifier_catches_dominance_and_arity_bugs() {
        // Construct a deliberately invalid IR function where bb2 uses %v1 defined only in bb1
        // (bb1 does not dominate bb2 because bb0 branches to both bb1 and bb2).
        let bad_dom = IrFunction {
            name: "bad_dom".into(),
            params: vec![IrParam {
                value: ValueId(0),
                mode: ParamMode::Borrowed,
                ty: IrType::Bool,
            }],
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
                    },
                },
            ],
        };
        let module = IrModule {
            functions: vec![bad_dom],
            main_fn: None,
            string_table: vec![],
        };
        let errs = verify_module(&module).expect_err("dominance violation must fail");
        assert!(errs.iter().any(|e| e.message.contains("dominance")));

        // Construct an invalid IR function with mismatched block-param arity on `jump`.
        let bad_arity = IrFunction {
            name: "bad_arity".into(),
            params: vec![],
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
                    terminator: IrTerminator::Return { val: None },
                },
            ],
        };
        let module2 = IrModule {
            functions: vec![bad_arity],
            main_fn: None,
            string_table: vec![],
        };
        let errs2 = verify_module(&module2).expect_err("arity mismatch must fail");
        assert!(errs2.iter().any(|e| e.message.contains("passes 0 args")));
    }
}
