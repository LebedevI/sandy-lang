//! Детерминированный текстовый дамп IR (отладка и тесты).
//!
//! Формат стабилен для одного бинарника и не зависит от порядка обхода
//! (все структуры — векторы и `BTreeMap`): `fn имя (параметры) -> тип`,
//! слоты, блоки `bbN` с инструкциями и терминаторами, позиции `@line:col`.
//! Это не машинный контракт (схемы JSON не вводятся), а читаемый слепок для
//! сравнения «до/после» и проверки детерминизма.

use std::fmt::Write;

use crate::ir::block::Term;
use crate::ir::inst::{Const, ConstValue, Inst, InstKind, Operand, Rvalue};
use crate::ir::{Func, Module};

/// Дамп всего модуля.
pub fn dump(module: &Module) -> String {
    let mut out = String::new();
    for (index, func) in module.fns.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        dump_fn(func, &mut out);
    }
    out
}

fn dump_fn(func: &Func, out: &mut String) {
    let params: Vec<String> = func.params.iter().map(|id| format!("${}", id.0)).collect();
    let inline = if func.inline { " inline" } else { "" };
    let _ = writeln!(
        out,
        "fn {}{} ({}) -> {} @{} {{",
        func.name,
        inline,
        params.join(", "),
        func.ret,
        func.span
    );
    let _ = writeln!(out, "  slots:");
    for slot in &func.slots {
        let _ = writeln!(
            out,
            "    ${} {} {} {} @{}",
            slot.id.0,
            slot.kind.name(),
            slot.ty,
            slot.name,
            slot.span
        );
    }
    for block in &func.blocks {
        let _ = writeln!(out, "  {}:", block.label);
        for inst in &block.insts {
            let _ = writeln!(out, "    {} @{}", dump_inst(inst), inst.span);
        }
        let _ = writeln!(out, "    {}", dump_term(&block.term));
    }
    let _ = writeln!(out, "}}");
}

fn dump_inst(inst: &Inst) -> String {
    match &inst.kind {
        InstKind::Assign { dst, value } => format!("${} = {}", dst.0, dump_rvalue(value)),
        InstKind::Eval { value } => format!("eval {}", dump_rvalue(value)),
    }
}

fn dump_operand(operand: &Operand) -> String {
    match operand {
        Operand::Slot(id) => format!("${}", id.0),
        Operand::Const(constant) => dump_const(constant),
    }
}

fn dump_const(constant: &Const) -> String {
    let ty = constant.ty.name();
    match &constant.value {
        ConstValue::Int(value) => format!("{ty} {value}"),
        ConstValue::Float(value) => format!("{ty} {value:?}"),
        ConstValue::Float32(value) => format!("{ty} {value:?}"),
        ConstValue::Str(value) => format!("{ty} {value:?}"),
    }
}

fn dump_args(args: &[Operand]) -> String {
    args.iter().map(dump_operand).collect::<Vec<_>>().join(", ")
}

fn dump_rvalue(value: &Rvalue) -> String {
    match value {
        Rvalue::Const(constant) => format!("const {}", dump_const(constant)),
        Rvalue::Copy(src) => format!("copy ${}", src.0),
        Rvalue::Builtin { op, args } => format!("builtin {} ({})", op, dump_args(args)),
        Rvalue::Call { callee, args } => format!("call {} ({})", callee, dump_args(args)),
        Rvalue::Spawn {
            worker,
            stack_top,
            arg,
        } => format!(
            "spawn {} {}, {}",
            worker,
            dump_operand(stack_top),
            dump_operand(arg)
        ),
        Rvalue::Select {
            cond,
            then_value,
            else_value,
        } => format!(
            "select {} ? {} : {}",
            dump_operand(cond),
            dump_operand(then_value),
            dump_operand(else_value)
        ),
        Rvalue::MulAddConst { x, mul, add } => {
            format!("muladd {} * {mul} + {add}", dump_operand(x))
        }
    }
}

fn dump_term(term: &Term) -> String {
    match term {
        Term::Jump { target, .. } => format!("jump bb{}", target.0),
        Term::Branch {
            cond,
            then_bb,
            else_bb,
            ..
        } => format!(
            "branch {} ? bb{} : bb{}",
            dump_operand(cond),
            then_bb.0,
            else_bb.0
        ),
        Term::Ret { value: None, .. } => "ret".to_string(),
        Term::Ret {
            value: Some(operand),
            ..
        } => format!("ret {}", dump_operand(operand)),
        Term::Unreachable { .. } => "unreachable".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::build;
    use crate::{lexer, parser, sema};

    #[test]
    fn dump_is_stable_and_complete() {
        let src = "(fn f () i64 (ret 7))\n\
                     (fn _start () void\n\
                     (let (i i64) 0)\n\
                     (while (i64.lt i 3) (set i (i64.add i 1)))\n\
                     (sys.exit i))\n";
        let tokens = lexer::tokenize(src).expect("лексер");
        let prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        let first = dump(&build(&prog).expect("build"));
        let second = dump(&build(&prog).expect("build"));
        assert_eq!(first, second);
        for needle in [
            "fn _start () -> void",
            "slots:",
            "bb0:",
            "branch",
            "jump bb1",
            "builtin i64.add",
            "builtin sys.exit",
            "unreachable",
            "ret",
        ] {
            assert!(first.contains(needle), "в дампе нет `{needle}`:\n{first}");
        }
        assert!(first.contains("fn f () -> i64 @1:1"), "{first}");
        assert_eq!(first.matches("fn ").count(), 2);
    }
}
