//! Module verifier (P3 §3.2).
//!
//! The compiler emits bytecode in several independent passes (codegen, EH
//! resolution, binding table). A malformed module used to be discovered only
//! when the VM executed the bad pc — a panic in release (`panic = "abort"`).
//! This module checks the structural invariants once, before `Compiler::compile`
//! returns.

use crate::bytecode::{Instr, Module, Opcode, Role};

/// Verify every function's bytecode. Returns the first violation found.
pub(crate) fn verify(module: &Module) -> Result<(), String> {
    if module.functions.is_empty() {
        return Err("module has no functions".to_string());
    }
    for (id, function) in module.functions.iter().enumerate() {
        let label = if function.name.is_empty() {
            format!("fn {id}")
        } else {
            format!("fn {id} ({})", function.name)
        };
        let len = function.instructions.len();
        if len == 0 {
            return Err(format!("{label}: empty instruction stream"));
        }

        // 1. Terminator: every function must have an explicit exit — `Ret` /
        //    `Halt`, or a suspension (`Yield`/`Await`) for generators. The
        //    *last* instruction need not be it: the CFG appends cleanup blocks.
        if !function.instructions.iter().any(|i| {
            matches!(
                i.opcode(),
                Opcode::Ret
                    | Opcode::Halt
                    | Opcode::Yield
                    | Opcode::Await
                    | Opcode::ThrowExc
            )
        }) {
            return Err(format!("{label}: no explicit exit"));
        }

        // 2. Jump targets: relative targets are interpreted from the instruction
        //    index; absolute targets are direct local pcs. Both must land inside
        //    this function — there is no cross-function pc any more.
        for (pc, inst) in function.instructions.iter().enumerate() {
            for (operand, role) in inst.desc().targets() {
                let Some(raw) = operand.try_immd() else {
                    return Err(format!("{label}: pc {pc} has a non-immediate jump target"));
                };
                let target = match role {
                    Role::RelPc => pc as isize + raw,
                    Role::AbsPc => raw,
                    _ => unreachable!("desc().targets() only returns pc roles"),
                };
                if target < 0 || target >= len as isize {
                    return Err(format!(
                        "{label}: pc {pc} jumps to {target} outside [0, {len})"
                    ));
                }
            }
        }

        // 3. EH regions: every pc in a region belongs to this function.
        for region in &function.eh_regions {
            let mut pcs = vec![region.start];
            pcs.extend(region.exits.iter().copied());
            pcs.extend(region.catch);
            pcs.extend(region.finally);
            for pc in pcs {
                if pc >= len {
                    return Err(format!("{label}: EH region pc {pc} >= {len}"));
                }
            }
        }
        if let Some(exit) = function.exit_pc
            && exit >= len
        {
            return Err(format!("{label}: exit_pc {exit} >= {len}"));
        }

        // 4. Constant / template indices carried by known instructions.
        for (pc, inst) in function.instructions.iter().enumerate() {
            let index = match inst {
                Instr::LoadConst { index, .. } | Instr::MakeTemplate { site: index, .. } => {
                    Some(index.as_immd())
                }
                _ => None,
            };
            if let Some(index) = index {
                let bound = if matches!(inst, Instr::LoadConst { .. }) {
                    module.constants.len()
                } else {
                    module.templates.len()
                };
                if index < 0 || index as usize >= bound {
                    return Err(format!("{label}: pc {pc} constant/template id {index} >= {bound}"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::{Constant, FnFlags, FunctionCode, Module, TemplateSite};

    fn module_with(instructions: Vec<Instr>) -> Module {
        Module::new(
            Some("test".to_string()),
            vec![Constant::from("x")],
            vec![FunctionCode {
                instructions,
                name: "f".to_string(),
                arity: 0,
                flags: FnFlags::default(),
                exit_pc: None,
                source: String::new(),
                eh_regions: Vec::new(),
            }],
            Vec::<TemplateSite>::new(),
            std::collections::HashSet::new(),
            Vec::new(),
        )
    }

    #[test]
    fn rejects_out_of_range_absolute_jump() {
        use crate::bytecode::{AbsPc, Operand};
        let module = module_with(vec![
            Instr::Jump {
                offset: crate::bytecode::RelPc::immediate(1),
            },
            Instr::DelayedJump {
                target: AbsPc::new(Operand::new_immd(99)),
                seh_depth: crate::bytecode::Operand::new_immd(0),
            },
            Instr::Ret {},
        ]);
        let err = verify(&module).expect_err("越界跳转必须被拒绝");
        assert!(err.contains("outside"), "{err}");
    }

    #[test]
    fn rejects_out_of_range_constant_index() {
        let module = module_with(vec![
            Instr::LoadConst {
                dst: crate::bytecode::Operand::new_register(crate::bytecode::Register::R0),
                index: crate::bytecode::Operand::new_immd(42),
            },
            Instr::Ret {},
        ]);
        let err = verify(&module).expect_err("越界常量索引必须被拒绝");
        assert!(err.contains("constant/template"), "{err}");
    }

    #[test]
    fn accepts_well_formed_module() {
        let module = module_with(vec![Instr::Ret {}]);
        verify(&module).expect("合法模块必须通过");
    }
}
