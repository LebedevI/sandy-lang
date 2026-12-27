//! Верификатор типизированного IR (этап 58, E58-01).
//!
//! Проверяет (детерминированно, в этом порядке):
//! 1) уникальность имён функций (`duplicate_fn`);
//! 2) слоты: плотные id, параметры — первые слоты с `SlotKind::Param`,
//!    типы хранимые (`bad_type`) и поддержанные целью (`type_not_supported`);
//! 3) инструкции: операция есть в `sema::builtin_sig` (`unknown_op`) и не
//!    запрещена целью (`forbidden_op`), арность и типы аргументов совпадают
//!    с сигнатурой точно (`arity_mismatch`/`type_mismatch`), результат:
//!    `void`/`!` — только `Eval`, значение — только `Assign` (`void_in_value`,
//!    `never_in_value`, `unused_value`); константа согласована с типом
//!    (`bad_const`); `Call` — существующая функция (`unknown_fn`), `Spawn` —
//!    воркер вида `(ptr) -> void` (`bad_worker`);
//! 4) терминаторы: цели существуют (`bad_target`), условие `Branch` — `i64`,
//!    `Ret` совпадает с типом функции (`bad_return`), `Unreachable` — только
//!    после `Eval` операции с результатом `!` (`unreachable_without_never`);
//! 5) достижимость: все блоки достижимы из `entry` (`unreachable_block`);
//! 6) определённость: чтение слота до безусловного присваивания на всех
//!    путях (`use_before_def`) — прямой анализ по CFG.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::Span;
use crate::ir::block::{Block, BlockId, Term, reachable};
use crate::ir::inst::{Inst, InstKind, Operand, Rvalue, SlotId, SlotKind};
use crate::ir::types;
use crate::ir::{Func, IrError, Module};
use crate::sema;
use crate::target::TargetDescription;

/// Проверить модуль IR на инварианты.
pub fn verify(module: &Module, target: &TargetDescription) -> Result<(), Vec<IrError>> {
    let signatures = FnSignatures::from_module(module);
    let mut verifier = Verifier::new(target, &signatures);
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for f in &module.fns {
        if !seen.insert(f.name.as_str()) {
            verifier.error(
                "duplicate_fn",
                format!("функция `{}` объявлена дважды", f.name),
                Some(f.span),
            );
        }
    }
    for f in &module.fns {
        verifier.verify_fn(f);
    }
    if verifier.errors.is_empty() {
        Ok(())
    } else {
        Err(verifier.errors)
    }
}

/// Сигнатура функции для проверки межфункциональных ссылок (`Call`/`Spawn`):
/// типы параметров и тип возврата.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FnSig {
    params: Vec<crate::ast::Ty>,
    ret: crate::ast::Ty,
}

impl FnSig {
    fn of(f: &Func) -> Self {
        let params = f
            .params
            .iter()
            .map(|pid| match f.slots.get(pid.0) {
                Some(slot) => slot.ty,
                None => crate::ast::Ty::Void,
            })
            .collect();
        Self { params, ret: f.ret }
    }
}

/// Сигнатуры всех функций модуля: позволяют проверить одну функцию
/// (`verify_func_known`) без клонирования всего модуля (E62-01).
#[derive(Clone, Debug, Default)]
pub(crate) struct FnSignatures {
    fns: BTreeMap<String, FnSig>,
}

impl FnSignatures {
    pub(crate) fn from_module(module: &Module) -> Self {
        let mut fns = BTreeMap::new();
        for f in &module.fns {
            fns.insert(f.name.clone(), FnSig::of(f));
        }
        Self { fns }
    }
}

/// Проверить одну функцию `f` (типы, слоты, CFG, достижимость,
/// `use_before_def`, терминаторы), считая существующими функции из
/// `signatures` — для конвейера проходов с `verify_each_pass` (E62-01).
pub(crate) fn verify_func_known(
    f: &Func,
    signatures: &FnSignatures,
    target: &TargetDescription,
) -> Vec<IrError> {
    let mut verifier = Verifier::new(target, signatures);
    verifier.verify_fn(f);
    verifier.errors
}

struct Verifier<'a> {
    target: &'a TargetDescription,
    fns: BTreeMap<&'a str, &'a FnSig>,
    errors: Vec<IrError>,
}

impl<'a> Verifier<'a> {
    fn new(target: &'a TargetDescription, signatures: &'a FnSignatures) -> Self {
        let fns = signatures
            .fns
            .iter()
            .map(|(name, sig)| (name.as_str(), sig))
            .collect();
        Self {
            target,
            fns,
            errors: Vec::new(),
        }
    }

    fn error(&mut self, code: &'static str, message: impl Into<String>, span: Option<Span>) {
        self.errors.push(IrError {
            code,
            message: message.into(),
            span,
        });
    }

    fn slot_ty(&mut self, f: &Func, id: SlotId, span: Span, what: &str) -> Option<crate::ast::Ty> {
        match f.slots.get(id.0) {
            Some(slot) => Some(slot.ty),
            None => {
                self.error(
                    "bad_slot",
                    format!("{what}: слот ${} не существует", id.0),
                    Some(span),
                );
                None
            }
        }
    }

    fn operand_ty(
        &mut self,
        f: &Func,
        operand: &Operand,
        span: Span,
        what: &str,
    ) -> Option<crate::ast::Ty> {
        match operand {
            Operand::Slot(id) => self.slot_ty(f, *id, span, what),
            Operand::Const(c) => {
                if c.is_well_typed() {
                    Some(c.ty)
                } else {
                    self.error(
                        "bad_const",
                        format!("{what}: константа не согласована с типом `{}`", c.ty),
                        Some(span),
                    );
                    None
                }
            }
        }
    }

    fn check_ty(
        &mut self,
        got: Option<crate::ast::Ty>,
        want: crate::ast::Ty,
        span: Span,
        what: &str,
    ) {
        if let Some(got) = got {
            if got != want {
                self.error(
                    "type_mismatch",
                    format!("{what}: ожидался тип `{want}`, получен `{got}`"),
                    Some(span),
                );
            }
        }
    }

    fn verify_fn(&mut self, f: &'a Func) {
        for (index, param) in f.params.iter().enumerate() {
            let expected = SlotId(index);
            match f.slots.get(param.0) {
                None => self.error(
                    "bad_slot",
                    format!(
                        "параметр {index} ссылается на несуществующий слот ${}",
                        param.0
                    ),
                    Some(f.span),
                ),
                Some(slot) => {
                    if *param != expected {
                        self.error(
                            "bad_slot",
                            format!(
                                "параметр {index} должен быть слотом ${index}, а указан ${}",
                                param.0
                            ),
                            Some(f.span),
                        );
                    }
                    if slot.kind != SlotKind::Param {
                        self.error(
                            "bad_slot",
                            format!("слот ${} в списке параметров не помечен как param", param.0),
                            Some(slot.span),
                        );
                    }
                }
            }
        }

        for (index, slot) in f.slots.iter().enumerate() {
            if slot.id != SlotId(index) {
                self.error(
                    "bad_slot",
                    format!("слот ${index}: id ${} не совпадает с индексом", slot.id.0),
                    Some(slot.span),
                );
            }
            if !types::is_storable(slot.ty) {
                self.error(
                    "bad_type",
                    format!("слот ${index} имеет недопустимый тип `{}`", slot.ty),
                    Some(slot.span),
                );
                continue;
            }
            if !types::type_supported_on_target(slot.ty, self.target) {
                self.error(
                    "type_not_supported",
                    format!(
                        "тип `{}` слота ${index} не поддержан целью (ширина вектора {} бит)",
                        slot.ty, self.target.vector_width_bits
                    ),
                    Some(slot.span),
                );
            }
            if slot.kind == SlotKind::Param && index >= f.params.len() {
                self.error(
                    "bad_slot",
                    format!("слот ${index} помечен param, но отсутствует в params"),
                    Some(slot.span),
                );
            }
        }

        if f.ret == crate::ast::Ty::Never {
            self.error(
                "bad_return",
                "тип возврата функции не может быть `!`".to_string(),
                Some(f.span),
            );
        } else if types::is_storable(f.ret) && !types::type_supported_on_target(f.ret, self.target)
        {
            self.error(
                "type_not_supported",
                format!("тип возврата `{}` не поддержан целью", f.ret),
                Some(f.span),
            );
        }

        if f.blocks.is_empty() {
            self.error(
                "bad_block",
                format!("функция `{}` без блоков", f.name),
                Some(f.span),
            );
            return;
        }
        if f.entry.0 >= f.blocks.len() {
            self.error(
                "bad_block",
                format!(
                    "входной блок bb{} не существует в функции `{}`",
                    f.entry.0, f.name
                ),
                Some(f.span),
            );
            return;
        }
        for (index, block) in f.blocks.iter().enumerate() {
            if block.id != BlockId(index) {
                self.error(
                    "bad_block",
                    format!(
                        "блок bb{index}: id bb{} не совпадает с индексом",
                        block.id.0
                    ),
                    Some(block.term.span()),
                );
            }
        }

        for block in &f.blocks {
            for inst in &block.insts {
                self.verify_inst(f, inst);
            }
            self.verify_term(f, block);
        }

        let reachable_set = reachable(&f.blocks, f.entry);
        for block in &f.blocks {
            if !reachable_set.contains(&block.id) {
                self.error(
                    "unreachable_block",
                    format!(
                        "блок {} недостижим из входа функции `{}`",
                        block.label, f.name
                    ),
                    Some(block.term.span()),
                );
            }
        }

        self.verify_definite_assignment(f, &reachable_set);
    }

    fn verify_inst(&mut self, f: &'a Func, inst: &Inst) {
        match &inst.kind {
            InstKind::Assign { dst, value } => {
                let dst_ty = self.slot_ty(f, *dst, inst.span, "dst");
                self.verify_rvalue(f, value, dst_ty, true, inst.span);
            }
            InstKind::Eval { value } => {
                self.verify_rvalue(f, value, None, false, inst.span);
            }
        }
    }

    fn verify_rvalue(
        &mut self,
        f: &'a Func,
        value: &Rvalue,
        dst_ty: Option<crate::ast::Ty>,
        assigned: bool,
        span: Span,
    ) {
        match value {
            Rvalue::Const(c) => {
                if !assigned {
                    self.error(
                        "bad_eval",
                        "Eval константы не имеет эффекта".to_string(),
                        Some(span),
                    );
                    return;
                }
                if !c.is_well_typed() {
                    self.error(
                        "bad_const",
                        format!("константа не согласована с типом `{}`", c.ty),
                        Some(span),
                    );
                    return;
                }
                if let Some(dst) = dst_ty {
                    if dst != c.ty {
                        self.error(
                            "type_mismatch",
                            format!("константа типа `{}` присваивается слоту типа `{dst}`", c.ty),
                            Some(span),
                        );
                    }
                }
            }
            Rvalue::Copy(src) => {
                if !assigned {
                    self.error(
                        "bad_eval",
                        "Eval копии слота не имеет эффекта".to_string(),
                        Some(span),
                    );
                    return;
                }
                let src_ty = self.slot_ty(f, *src, span, "copy");
                if let (Some(src_ty), Some(dst_ty)) = (src_ty, dst_ty) {
                    if src_ty != dst_ty {
                        self.error(
                            "type_mismatch",
                            format!(
                                "copy: слот ${} типа `{src_ty}` в слот типа `{dst_ty}`",
                                src.0
                            ),
                            Some(span),
                        );
                    }
                }
            }
            Rvalue::Builtin { op, args } => {
                self.verify_builtin(f, op, args, dst_ty, assigned, span);
            }
            Rvalue::Call { callee, args } => {
                self.verify_call(f, callee, args, dst_ty, assigned, span);
            }
            Rvalue::Spawn {
                worker,
                stack_top,
                arg,
            } => {
                self.verify_spawn(f, worker, stack_top, arg, dst_ty, assigned, span);
            }
            Rvalue::Select {
                cond,
                then_value,
                else_value,
            } => {
                if !assigned {
                    self.error(
                        "bad_eval",
                        "Eval выбора не имеет эффекта".to_string(),
                        Some(span),
                    );
                    return;
                }
                let cond_ty = self.operand_ty(f, cond, span, "условие select");
                self.check_ty(cond_ty, crate::ast::Ty::I64, span, "условие select");
                match dst_ty {
                    Some(dst) if matches!(dst, crate::ast::Ty::I64 | crate::ast::Ty::U64) => {
                        for (what, op) in [
                            ("then-ветвь select", then_value),
                            ("else-ветвь select", else_value),
                        ] {
                            let ty = self.operand_ty(f, op, span, what);
                            self.check_ty(ty, dst, span, what);
                        }
                    }
                    Some(dst) => self.error(
                        "type_mismatch",
                        format!("select: недопустимый тип приёмника `{dst}`"),
                        Some(span),
                    ),
                    None => {}
                }
            }
            Rvalue::MulAddConst { x, mul, add } => {
                if !assigned {
                    self.error(
                        "bad_eval",
                        "Eval линейного выражения не имеет эффекта".to_string(),
                        Some(span),
                    );
                    return;
                }
                let x_ty = self.operand_ty(f, x, span, "аргумент muladd");
                self.check_ty(x_ty, crate::ast::Ty::I64, span, "аргумент muladd");
                if let Some(dst) = dst_ty {
                    if dst != crate::ast::Ty::I64 {
                        self.error(
                            "type_mismatch",
                            format!("muladd: тип приёмника `{dst}`, ожидался `i64`"),
                            Some(span),
                        );
                    }
                }
                if !matches!(mul, 3 | 5 | 9) {
                    self.error(
                        "bad_const",
                        format!("muladd: множитель {mul} не из {{3,5,9}}"),
                        Some(span),
                    );
                }
                if i32::try_from(*add).is_err() {
                    self.error(
                        "bad_const",
                        format!("muladd: смещение {add} не влезает в 32 бита"),
                        Some(span),
                    );
                }
            }
        }
    }

    fn verify_builtin(
        &mut self,
        f: &'a Func,
        op: &str,
        args: &[Operand],
        dst_ty: Option<crate::ast::Ty>,
        assigned: bool,
        span: Span,
    ) {
        if let Some(kind) = crate::vec::vec_op(op) {
            self.verify_vec_builtin(f, op, kind, args, dst_ty, assigned, span);
            return;
        }
        let Some(sig) = sema::builtin_sig(op) else {
            let (code, message) = match sema::unsupported_feature(op) {
                Some(feature) => (
                    "forbidden_op",
                    format!("операция `{op}` запрещена целью (набор {feature})"),
                ),
                None => ("unknown_op", format!("неизвестная операция `{op}`")),
            };
            self.error(code, message, Some(span));
            return;
        };
        if args.len() != sig.params.len() {
            self.error(
                "arity_mismatch",
                format!(
                    "операция `{op}` ожидает {} аргументов, получено {}",
                    sig.params.len(),
                    args.len()
                ),
                Some(span),
            );
            return;
        }
        for (index, (arg, want)) in args.iter().zip(sig.params.iter()).enumerate() {
            let what = format!("аргумент {} операции `{op}`", index + 1);
            let got = self.operand_ty(f, arg, span, &what);
            self.check_ty(got, *want, span, &what);
        }
        self.check_result(sig.ret, dst_ty, assigned, span, &format!("операция `{op}`"));
    }

    /// Проверка переносимой векторной операции `vec.*` (E59-02): все
    /// векторные операнды имеют один и тот же тип `T` из `vec4i/vec4f/vec8f/
    /// vec4d`, результат специализации согласован с `dst_ty`.
    fn verify_vec_builtin(
        &mut self,
        f: &'a Func,
        op: &str,
        kind: crate::vec::VecOp,
        args: &[Operand],
        dst_ty: Option<crate::ast::Ty>,
        assigned: bool,
        span: Span,
    ) {
        use crate::ast::Ty;
        use crate::vec::{self, VecOp};
        let want = vec::arity(kind);
        if args.len() != want {
            self.error(
                "arity_mismatch",
                format!(
                    "операция `{op}` ожидает {want} аргументов, получено {}",
                    args.len()
                ),
                Some(span),
            );
            return;
        }
        let arg_ty = |this: &mut Self, i: usize| {
            let what = format!("аргумент {} операции `{op}`", i + 1);
            this.operand_ty(f, &args[i], span, &what)
        };
        let what = format!("операция `{op}`");
        match kind {
            VecOp::Add | VecOp::Mul => {
                let t0 = arg_ty(self, 0);
                let t1 = arg_ty(self, 1);
                let ty = match (t0, t1) {
                    (Some(t0), _) if vec::is_vec_ty(t0) => Some(t0),
                    (_, Some(t1)) if vec::is_vec_ty(t1) => Some(t1),
                    _ => None,
                };
                let Some(ty) = ty else {
                    self.error(
                        "type_mismatch",
                        format!("{what}: нужен векторный операнд (vec4i/vec4f/vec8f/vec4d)"),
                        Some(span),
                    );
                    return;
                };
                self.check_ty(t0, ty, span, "аргумент 1 операции `vec.*`");
                self.check_ty(t1, ty, span, "аргумент 2 операции `vec.*`");
                self.check_result(ty, dst_ty, assigned, span, &what);
            }
            VecOp::Splat => {
                let Some(dst) = dst_ty.filter(|t| vec::is_vec_ty(*t)) else {
                    self.error(
                        "type_mismatch",
                        format!("{what}: тип приёмника должен быть векторным"),
                        Some(span),
                    );
                    return;
                };
                let elem = vec::elem_ty(dst).unwrap_or(Ty::I64);
                let got = arg_ty(self, 0);
                self.check_ty(got, elem, span, "аргумент 1 операции `vec.splat`");
                if !assigned {
                    self.error(
                        "unused_value",
                        format!("{what}: результат типа `{dst}` не может быть отброшен"),
                        Some(span),
                    );
                }
            }
            VecOp::Load => {
                let Some(dst) = dst_ty.filter(|t| vec::is_vec_ty(*t)) else {
                    self.error(
                        "type_mismatch",
                        format!("{what}: тип приёмника должен быть векторным"),
                        Some(span),
                    );
                    return;
                };
                let got0 = arg_ty(self, 0);
                let got1 = arg_ty(self, 1);
                self.check_ty(got0, Ty::Ptr, span, "аргумент 1 операции `vec.load`");
                self.check_ty(got1, Ty::I64, span, "аргумент 2 операции `vec.load`");
                if !assigned {
                    self.error(
                        "unused_value",
                        format!("{what}: результат типа `{dst}` не может быть отброшен"),
                        Some(span),
                    );
                }
            }
            VecOp::Store => {
                let got0 = arg_ty(self, 0);
                let got1 = arg_ty(self, 1);
                self.check_ty(got0, Ty::Ptr, span, "аргумент 1 операции `vec.store`");
                self.check_ty(got1, Ty::I64, span, "аргумент 2 операции `vec.store`");
                let value_ty = arg_ty(self, 2);
                if let Some(t) = value_ty {
                    if !vec::is_vec_ty(t) {
                        self.error(
                            "type_mismatch",
                            format!("{what}: аргумент 3 должен быть вектором, получен `{t}`"),
                            Some(span),
                        );
                    }
                }
                self.check_result(Ty::Void, dst_ty, assigned, span, &what);
            }
        }
    }

    fn verify_call(
        &mut self,
        f: &'a Func,
        callee_name: &str,
        args: &[Operand],
        dst_ty: Option<crate::ast::Ty>,
        assigned: bool,
        span: Span,
    ) {
        let Some(callee) = self.fns.get(callee_name).copied() else {
            self.error(
                "unknown_fn",
                format!("функция `{callee_name}` не найдена"),
                Some(span),
            );
            return;
        };
        let param_tys = &callee.params;
        if args.len() != param_tys.len() {
            self.error(
                "arity_mismatch",
                format!(
                    "функция `{callee_name}` ожидает {} аргументов, передано {}",
                    param_tys.len(),
                    args.len()
                ),
                Some(span),
            );
            return;
        }
        for (index, (arg, want)) in args.iter().zip(param_tys.iter()).enumerate() {
            let what = format!("аргумент {} функции `{callee_name}`", index + 1);
            let got = self.operand_ty(f, arg, span, &what);
            self.check_ty(got, *want, span, &what);
        }
        self.check_result(
            callee.ret,
            dst_ty,
            assigned,
            span,
            &format!("функция `{callee_name}`"),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_spawn(
        &mut self,
        f: &'a Func,
        worker: &str,
        stack_top: &Operand,
        arg: &Operand,
        dst_ty: Option<crate::ast::Ty>,
        assigned: bool,
        span: Span,
    ) {
        match self.fns.get(worker).copied() {
            None => self.error(
                "unknown_fn",
                format!("функция `{worker}` не найдена"),
                Some(span),
            ),
            Some(callee) => {
                let param_ty = callee.params.first().copied();
                if callee.params.len() != 1
                    || param_ty != Some(crate::ast::Ty::Ptr)
                    || callee.ret != crate::ast::Ty::Void
                {
                    self.error(
                        "bad_worker",
                        format!("воркер `{worker}` должен иметь вид `(fn {worker} ((arg ptr)) void ...)`"),
                        Some(span),
                    );
                }
            }
        }
        let ty = self.operand_ty(f, stack_top, span, "stack_top `thread.spawn`");
        self.check_ty(ty, crate::ast::Ty::Ptr, span, "stack_top `thread.spawn`");
        let ty = self.operand_ty(f, arg, span, "arg `thread.spawn`");
        self.check_ty(ty, crate::ast::Ty::Ptr, span, "arg `thread.spawn`");
        self.check_result(
            crate::ast::Ty::I64,
            dst_ty,
            assigned,
            span,
            "`thread.spawn`",
        );
    }

    fn check_result(
        &mut self,
        ret: crate::ast::Ty,
        dst_ty: Option<crate::ast::Ty>,
        assigned: bool,
        span: Span,
        what: &str,
    ) {
        match (ret, assigned) {
            (crate::ast::Ty::Void, true) => self.error(
                "void_in_value",
                format!("{what}: результат `void` присваивается слоту"),
                Some(span),
            ),
            (crate::ast::Ty::Never, true) => self.error(
                "never_in_value",
                format!("{what}: результат `!` присваивается слоту"),
                Some(span),
            ),
            (crate::ast::Ty::Void, false) | (crate::ast::Ty::Never, false) => {}
            (ret, false) => self.error(
                "unused_value",
                format!("{what}: результат типа `{ret}` не может быть отброшен через Eval"),
                Some(span),
            ),
            (ret, true) => {
                if let Some(dst) = dst_ty {
                    if dst != ret {
                        self.error(
                            "type_mismatch",
                            format!("{what}: результат `{ret}` присваивается слоту типа `{dst}`"),
                            Some(span),
                        );
                    }
                }
            }
        }
    }

    fn verify_term(&mut self, f: &'a Func, block: &Block) {
        let nblocks = f.blocks.len();
        match &block.term {
            Term::Jump { target, span } => {
                if target.0 >= nblocks {
                    self.error(
                        "bad_target",
                        format!("jump на несуществующий блок bb{}", target.0),
                        Some(*span),
                    );
                }
            }
            Term::Branch {
                cond,
                then_bb,
                else_bb,
                span,
            } => {
                let ty = self.operand_ty(f, cond, *span, "условие branch");
                self.check_ty(ty, crate::ast::Ty::I64, *span, "условие branch");
                for (name, target) in [("then", then_bb), ("else", else_bb)] {
                    if target.0 >= nblocks {
                        self.error(
                            "bad_target",
                            format!("branch ({name}) на несуществующий блок bb{}", target.0),
                            Some(*span),
                        );
                    }
                }
            }
            Term::Ret { value, span } => match (f.ret, value) {
                (crate::ast::Ty::Void, None) => {}
                (crate::ast::Ty::Void, Some(_)) => self.error(
                    "bad_return",
                    format!(
                        "функция `{}` возвращает void, но у ret есть значение",
                        f.name
                    ),
                    Some(*span),
                ),
                (_, None) => self.error(
                    "bad_return",
                    format!("функция `{}` должна вернуть `{}`", f.name, f.ret),
                    Some(*span),
                ),
                (ret, Some(op)) => {
                    let ty = self.operand_ty(f, op, *span, "ret");
                    self.check_ty(ty, ret, *span, "ret");
                }
            },
            Term::Unreachable { span } => {
                let last_never = block.insts.last().is_some_and(|inst| match &inst.kind {
                    InstKind::Eval { value } => self.is_never_rvalue(value),
                    _ => false,
                });
                if !last_never {
                    self.error(
                        "unreachable_without_never",
                        "Term::Unreachable допустим только после Eval операции с результатом `!`",
                        Some(*span),
                    );
                }
            }
        }
    }

    fn is_never_rvalue(&self, value: &Rvalue) -> bool {
        match value {
            Rvalue::Builtin { op, .. } => {
                sema::builtin_sig(op).is_some_and(|sig| sig.ret == crate::ast::Ty::Never)
            }
            Rvalue::Call { callee, .. } => self
                .fns
                .get(callee.as_str())
                .is_some_and(|callee| callee.ret == crate::ast::Ty::Never),
            _ => false,
        }
    }

    /// Анализ «must be defined»: in[b] = пересечение out предшественников,
    /// in[entry] = параметры; в блоке использование проверяется до добавления dst.
    fn verify_definite_assignment(&mut self, f: &'a Func, reachable_set: &BTreeSet<BlockId>) {
        let nslots = f.slots.len();
        let nblocks = f.blocks.len();
        let all: BTreeSet<SlotId> = (0..nslots).map(SlotId).collect();
        let params: BTreeSet<SlotId> = f
            .params
            .iter()
            .copied()
            .filter(|id| id.0 < nslots)
            .collect();

        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nblocks];
        for block in &f.blocks {
            for succ in block.successors() {
                if succ.0 < nblocks {
                    preds[succ.0].push(block.id.0);
                }
            }
        }
        let defs: Vec<BTreeSet<SlotId>> = f
            .blocks
            .iter()
            .map(|block| {
                block
                    .insts
                    .iter()
                    .filter_map(|inst| match &inst.kind {
                        InstKind::Assign { dst, .. } if dst.0 < nslots => Some(*dst),
                        _ => None,
                    })
                    .collect()
            })
            .collect();

        let mut in_sets: Vec<BTreeSet<SlotId>> = vec![all.clone(); nblocks];
        let mut out_sets: Vec<BTreeSet<SlotId>> = vec![all.clone(); nblocks];
        if f.entry.0 < nblocks {
            in_sets[f.entry.0] = params.clone();
            out_sets[f.entry.0] = params.union(&defs[f.entry.0]).copied().collect();
        }
        loop {
            let mut changed = false;
            for index in 0..nblocks {
                let new_in = if index == f.entry.0 {
                    params.clone()
                } else if preds[index].is_empty() {
                    all.clone()
                } else {
                    let mut iter = preds[index].iter();
                    let first = *iter.next().unwrap();
                    let mut acc = out_sets[first].clone();
                    for &pred in iter {
                        acc = acc.intersection(&out_sets[pred]).copied().collect();
                    }
                    acc
                };
                let new_out: BTreeSet<SlotId> = new_in.union(&defs[index]).copied().collect();
                if new_in != in_sets[index] || new_out != out_sets[index] {
                    in_sets[index] = new_in;
                    out_sets[index] = new_out;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        for (index, block) in f.blocks.iter().enumerate() {
            if !reachable_set.contains(&block.id) {
                continue;
            }
            let mut defined = in_sets[index].clone();
            for inst in &block.insts {
                match &inst.kind {
                    InstKind::Assign { dst, value } => {
                        self.check_uses(f, value, &defined, inst.span);
                        if dst.0 < nslots {
                            defined.insert(*dst);
                        }
                    }
                    InstKind::Eval { value } => self.check_uses(f, value, &defined, inst.span),
                }
            }
            match &block.term {
                Term::Branch { cond, .. } => {
                    self.check_operand_use(f, cond, &defined, block.term.span())
                }
                Term::Ret {
                    value: Some(operand),
                    ..
                } => self.check_operand_use(f, operand, &defined, block.term.span()),
                _ => {}
            }
        }
    }

    fn check_uses(&mut self, f: &Func, value: &Rvalue, defined: &BTreeSet<SlotId>, span: Span) {
        match value {
            Rvalue::Const(_) => {}
            Rvalue::Copy(src) => self.check_slot_use(f, *src, defined, span),
            Rvalue::Builtin { args, .. } | Rvalue::Call { args, .. } => {
                for arg in args {
                    self.check_operand_use(f, arg, defined, span);
                }
            }
            Rvalue::Spawn { stack_top, arg, .. } => {
                self.check_operand_use(f, stack_top, defined, span);
                self.check_operand_use(f, arg, defined, span);
            }
            Rvalue::Select {
                cond,
                then_value,
                else_value,
            } => {
                self.check_operand_use(f, cond, defined, span);
                self.check_operand_use(f, then_value, defined, span);
                self.check_operand_use(f, else_value, defined, span);
            }
            Rvalue::MulAddConst { x, .. } => self.check_operand_use(f, x, defined, span),
        }
    }

    fn check_operand_use(
        &mut self,
        f: &Func,
        operand: &Operand,
        defined: &BTreeSet<SlotId>,
        span: Span,
    ) {
        if let Operand::Slot(id) = operand {
            self.check_slot_use(f, *id, defined, span);
        }
    }

    fn check_slot_use(&mut self, f: &Func, id: SlotId, defined: &BTreeSet<SlotId>, span: Span) {
        if id.0 >= f.slots.len() {
            return;
        }
        if !defined.contains(&id) {
            let name = &f.slots[id.0].name;
            self.error(
                "use_before_def",
                format!("слот ${} (`{name}`) используется до присваивания", id.0),
                Some(span),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{build, inst::Const};
    use crate::target;
    use crate::{lexer, parser, sema};

    fn module(src: &str) -> Module {
        let tokens = lexer::tokenize(src).expect("лексер");
        let prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        build(&prog).expect("build")
    }

    fn codes(module: &Module) -> Vec<&'static str> {
        match verify(module, target::active()) {
            Ok(()) => Vec::new(),
            Err(errors) => errors.into_iter().map(|e| e.code).collect(),
        }
    }

    #[test]
    fn verifier_accepts_valid_module() {
        let module = module("(fn _start () void (let (x i64) 1) (sys.exit x))");
        assert_eq!(codes(&module), Vec::<&'static str>::new());
    }

    #[test]
    fn verifier_reports_type_and_def_errors() {
        // Неизвестная операция и неверный тип аргумента.
        let mut broken = module("(fn _start () void (let (x i64) (i64.add 1 2)) (sys.exit x))");
        let entry = &mut broken.fns[0].blocks[0];
        if let InstKind::Assign {
            value: Rvalue::Builtin { op, .. },
            ..
        } = &mut entry.insts[0].kind
        {
            *op = "i64.nope".to_string();
        }
        assert!(codes(&broken).contains(&"unknown_op"));

        // Запрещённая для цели операция.
        let mut forbidden = module("(fn _start () void (let (x i64) (i64.add 1 2)) (sys.exit x))");
        let entry = &mut forbidden.fns[0].blocks[0];
        if let InstKind::Assign {
            value: Rvalue::Builtin { op, .. },
            ..
        } = &mut entry.insts[0].kind
        {
            *op = "avx2.add_epi32".to_string();
        }
        assert!(codes(&forbidden).contains(&"forbidden_op"));

        // Константа не согласована с типом слота (u64 не может быть отрицательным).
        let mut bad_const = module("(fn _start () void (let (x i64) 1) (sys.exit x))");
        let entry = &mut bad_const.fns[0].blocks[0];
        if let InstKind::Assign {
            value: Rvalue::Const(c),
            ..
        } = &mut entry.insts[0].kind
        {
            *c = Const::int(-1, crate::ast::Ty::U64);
        }
        let found = codes(&bad_const);
        assert!(found.contains(&"bad_const"), "{found:?}");

        // Чтение слота до присваивания: self-copy первым оператором.
        let mut undef = module(
            "(fn f () i64 (let (x i64) 5) (ret x))\n\
             (fn _start () void (sys.exit (call f)))",
        );
        let entry = &mut undef.fns[0].blocks[0];
        entry.insts[0].kind = InstKind::Assign {
            dst: SlotId(0),
            value: Rvalue::Copy(SlotId(0)),
        };
        let found = codes(&undef);
        assert!(found.contains(&"use_before_def"), "{found:?}");
    }

    #[test]
    fn verifier_checks_target_vector_width() {
        let module = module(
            "(fn _start () void\n\
               (let (v vec8f) (avx.broadcast_ss (i64.to_f32 0)))\n\
               (let (p ptr) (alloc_aligned 64 64))\n\
               (avx.store_ps p 0 v)\n\
               (sys.exit 0))",
        );
        assert_eq!(codes(&module), Vec::<&'static str>::new());
        // ADR-001 (E59-02): vec8f/vec4d — типы языка и на 128-битной цели
        // (легализация расщеплением в lowering); запрет — только без
        // векторных регистров (< 128 бит).
        let mut narrow = *target::active();
        narrow.vector_width_bits = 128;
        assert!(verify(&module, &narrow).is_ok());
        let mut scalar_only = *target::active();
        scalar_only.vector_width_bits = 64;
        let errors = verify(&module, &scalar_only).expect_err("вектор без векторных регистров");
        assert!(
            errors.iter().any(|e| e.code == "type_not_supported"),
            "{errors:?}"
        );
    }

    #[test]
    fn verify_func_known_accepts_valid_function_with_calls() {
        let module = module(
            "(fn f ((n i64)) i64 (ret (i64.add n 1)))\n\
             (fn _start () void (let (x i64) (call f 3)) (sys.exit x))",
        );
        let signatures = FnSignatures::from_module(&module);
        for f in &module.fns {
            let errors = verify_func_known(f, &signatures, target::active());
            assert!(errors.is_empty(), "{errors:?}");
        }
    }

    #[test]
    fn verify_func_known_reports_broken_function() {
        let module = module(
            "(fn f ((n i64)) i64 (ret (i64.add n 1)))\n\
             (fn _start () void (let (x i64) (call f 3)) (sys.exit x))",
        );
        let signatures = FnSignatures::from_module(&module);

        // Несуществующая цель `Call` (`unknown_fn`) — проверяется по
        // сигнатурам модуля, без самого вызываемого `Func`.
        let mut bad_call = module.clone();
        for block in &mut bad_call.fns[1].blocks {
            for inst in &mut block.insts {
                if let InstKind::Assign {
                    value: Rvalue::Call { callee, .. },
                    ..
                } = &mut inst.kind
                {
                    *callee = "nope".to_string();
                }
            }
        }
        let errors = verify_func_known(&bad_call.fns[1], &signatures, target::active());
        assert!(errors.iter().any(|e| e.code == "unknown_fn"), "{errors:?}");

        // Битая цель ветвления (`bad_target`).
        let mut bad_branch = module.clone();
        bad_branch.fns[1].blocks[0].term = Term::Branch {
            cond: Operand::Const(Const::int(1, crate::ast::Ty::I64)),
            then_bb: BlockId(99),
            else_bb: BlockId(0),
            span: Span::default(),
        };
        let errors = verify_func_known(&bad_branch.fns[1], &signatures, target::active());
        assert!(errors.iter().any(|e| e.code == "bad_target"), "{errors:?}");

        // Чтение слота до присваивания (`use_before_def`).
        let mut undef = module;
        undef.fns[0].blocks[0].insts[0].kind = InstKind::Assign {
            dst: SlotId(0),
            value: Rvalue::Copy(SlotId(0)),
        };
        let errors = verify_func_known(&undef.fns[0], &signatures, target::active());
        assert!(
            errors.iter().any(|e| e.code == "use_before_def"),
            "{errors:?}"
        );
    }
}
