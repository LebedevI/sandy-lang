//! Построение типизированного IR из AST (`AST → IR`, этап 58, E58-01).
//!
//! Builder запускается после `sema` (и, в конвейере, после `inline`/
//! `vectorize`) и сохраняет семантику языка:
//! * выражения вычисляются слева направо; результат вложенного вызова — новый
//!   временный слот (`$tN`), литералы и идентификаторы — операнды без слотов;
//! * типы `Const` выбираются по типу ожидания (`let`/`set`/`ret`, параметры
//!   операции/функции, условие `if`/`while`), потому что целочисленный
//!   литерал в языке допустим и в `u64`/`ptr` (неотрицательный);
//! * `let`/`set` пишут прямо в слот переменной; операнды инструкции читаются
//!   до записи, поэтому `(set v (op v ...))` выражается одной инструкцией;
//! * `if`/`while` — базовые блоки с `Term::Branch`/`Term::Jump`;
//! * операция с результатом `!` (`sys.exit`) даёт `Eval` + `Term::Unreachable`
//!   и останавливает построение текущего блока;
//! * недостижимые блоки (например, точка слияния `if`, обе ветви которого
//!   расходятся) удаляются с перенумерацией; метка блока — `bb<id>`.
//!
//! Ошибки builder — только нарушение внутренних инвариантов (после успешной
//! `sema` их быть не должно): `unknown_slot`, `duplicate_slot`, `unknown_op`,
//! `forbidden_op`, `unknown_fn`, `arity_mismatch`, `void_in_value`,
//! `never_in_value`, `bad_call_form`, `bad_worker`, `bad_type`,
//! `bad_return`, `missing_terminator`, `bad_target`.

use std::collections::BTreeMap;

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};
use crate::ir::block::{Block, BlockId, Term};
use crate::ir::inst::{Const, Inst, InstKind, Operand, Rvalue, Slot, SlotId, SlotKind};
use crate::ir::types;
use crate::ir::{Func, IrError, Module};
use crate::sema;

/// Построить IR всей программы.
pub fn build(prog: &Program) -> Result<Module, Vec<IrError>> {
    let table: BTreeMap<&str, &FnDef> = prog.fns.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut fns = Vec::with_capacity(prog.fns.len());
    let mut errors = Vec::new();
    for f in &prog.fns {
        let builder = FnBuilder::new(f, &table);
        match builder.build() {
            Ok(func) => fns.push(func),
            Err(mut errs) => errors.append(&mut errs),
        }
    }
    if errors.is_empty() {
        Ok(Module { fns })
    } else {
        Err(errors)
    }
}

/// Результат понижения выражения/оператора.
#[derive(Clone, Debug)]
enum Outcome {
    /// Значение-операнд (слот или константа).
    Value(Operand),
    /// Управление продолжается, значения нет (`void`/оператор).
    Unit,
    /// Управление не продолжается (`ret`, `sys.exit`, расходящаяся ветвь).
    Diverge,
}

/// Куда положить результат выражения.
#[derive(Clone, Copy, Debug)]
enum Place {
    /// Значение нужно в операнде (создаётся temp) или не нужно (вызов-оператор).
    Discard,
    /// Записать результат прямо в слот (`let`/`set`).
    Slot(SlotId),
}

/// Строящийся блок (терминатор появляется позже).
struct PendingBlock {
    insts: Vec<Inst>,
    term: Option<Term>,
}

struct FnBuilder<'a> {
    f: &'a FnDef,
    fns: &'a BTreeMap<&'a str, &'a FnDef>,
    slots: Vec<Slot>,
    vars: BTreeMap<String, SlotId>,
    temps: usize,
    blocks: Vec<PendingBlock>,
    cur: BlockId,
    errors: Vec<IrError>,
}

impl<'a> FnBuilder<'a> {
    fn new(f: &'a FnDef, fns: &'a BTreeMap<&'a str, &'a FnDef>) -> Self {
        let mut builder = FnBuilder {
            f,
            fns,
            slots: Vec::new(),
            vars: BTreeMap::new(),
            temps: 0,
            blocks: vec![PendingBlock {
                insts: Vec::new(),
                term: None,
            }],
            cur: BlockId(0),
            errors: Vec::new(),
        };
        for param in &f.params {
            let id = builder.alloc_slot(param.name.clone(), param.ty, SlotKind::Param, param.span);
            builder.vars.insert(param.name.clone(), id);
        }
        builder
    }

    fn error(&mut self, code: &'static str, message: impl Into<String>, span: Span) {
        self.errors.push(IrError {
            code,
            message: message.into(),
            span: Some(span),
        });
    }

    fn alloc_slot(&mut self, name: String, ty: Ty, kind: SlotKind, span: Span) -> SlotId {
        let id = SlotId(self.slots.len());
        self.slots.push(Slot {
            id,
            name,
            ty,
            kind,
            span,
        });
        id
    }

    fn fresh_temp(&mut self, ty: Ty, span: Span) -> SlotId {
        let name = format!("$t{}", self.temps);
        self.temps += 1;
        self.alloc_slot(name, ty, SlotKind::Temp, span)
    }

    /// Слот локальной переменной по имени.
    ///
    /// В исходнике `sema` запрещает повторные объявления, но `vectorize`
    /// (AST→AST) кладёт одноимённые `let` в непересекающиеся блоки
    /// (векторное тело и скалярный хвост) — кодоген раскладывает слоты плоско
    /// по имени и использует для обоих объявлений один слот. IR повторяет
    /// это поведение: одноимённый `let` с тем же типом переиспользует слот;
    /// другой тип — внутренняя ошибка `duplicate_slot`.
    fn local_for_let(&mut self, name: &str, ty: Ty, span: Span) -> SlotId {
        if let Some(&id) = self.vars.get(name) {
            if self.slots[id.0].ty != ty {
                self.error(
                    "duplicate_slot",
                    format!(
                        "слот `{name}` уже объявлен с типом `{}`, повторно объявлен как `{ty}`",
                        self.slots[id.0].ty
                    ),
                    span,
                );
            }
            return id;
        }
        let id = self.alloc_slot(name.to_string(), ty, SlotKind::Local, span);
        self.vars.insert(name.to_string(), id);
        id
    }

    fn terminated(&self) -> bool {
        self.blocks[self.cur.0].term.is_some()
    }

    fn emit(&mut self, inst: Inst) {
        if self.terminated() {
            return;
        }
        self.blocks[self.cur.0].insts.push(inst);
    }

    fn set_term(&mut self, term: Term) {
        self.blocks[self.cur.0].term = Some(term);
    }

    /// Пометить корневую инструкцию оператора позицией самого оператора
    /// (E58-05): IR-анализ циклов отличает `let`/`set` и позиции отказа от
    /// позиций вложенных выражений.
    fn mark_stmt_root(&mut self, block: BlockId, start: usize, span: Span) {
        if let Some(block) = self.blocks.get_mut(block.0) {
            if block.insts.len() > start {
                let last = block.insts.len() - 1;
                block.insts[last].stmt_span = Some(span);
            }
        }
    }

    fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len());
        self.blocks.push(PendingBlock {
            insts: Vec::new(),
            term: None,
        });
        id
    }

    fn build(mut self) -> Result<Func, Vec<IrError>> {
        let f = self.f;
        let flow = self.lower_body(&f.body);
        if matches!(flow, Outcome::Unit) && !self.terminated() {
            if f.ret == Ty::Void {
                self.set_term(Term::Ret {
                    value: None,
                    span: f.span,
                });
            } else {
                self.error(
                    "missing_terminator",
                    format!("функция `{}` не завершается `ret`", f.name),
                    f.span,
                );
            }
        }
        if !self.errors.is_empty() {
            return Err(self.errors);
        }
        self.finish()
    }

    /// Удаление недостижимых блоков, проверка терминаторов и перенумерация.
    fn finish(mut self) -> Result<Func, Vec<IrError>> {
        let pending = std::mem::take(&mut self.blocks);
        let n = pending.len();
        let mut seen = vec![false; n];
        if n > 0 {
            seen[0] = true;
            let mut stack = vec![BlockId(0)];
            while let Some(id) = stack.pop() {
                if let Some(term) = &pending[id.0].term {
                    for succ in pending_targets(term) {
                        if succ.0 < n && !seen[succ.0] {
                            seen[succ.0] = true;
                            stack.push(succ);
                        }
                    }
                }
            }
        }
        let mut map: BTreeMap<BlockId, BlockId> = BTreeMap::new();
        for (index, keep) in seen.iter().enumerate() {
            if *keep {
                map.insert(BlockId(index), BlockId(map.len()));
            }
        }
        let mut blocks = Vec::new();
        let mut errors = Vec::new();
        for (index, pending_block) in pending.into_iter().enumerate() {
            if !seen[index] {
                continue;
            }
            let new_id = map[&BlockId(index)];
            let Some(term) = pending_block.term else {
                errors.push(IrError {
                    code: "missing_terminator",
                    message: format!("блок bb{index} без терминатора в функции `{}`", self.f.name),
                    span: Some(self.f.span),
                });
                continue;
            };
            let Some(term) = remap_term(term, &map) else {
                errors.push(IrError {
                    code: "bad_target",
                    message: format!(
                        "терминатор блока bb{index} ссылается на удалённый блок в функции `{}`",
                        self.f.name
                    ),
                    span: Some(self.f.span),
                });
                continue;
            };
            blocks.push(Block {
                id: new_id,
                label: format!("bb{}", new_id.0),
                insts: pending_block.insts,
                term,
            });
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(Func {
            name: self.f.name.clone(),
            params: (0..self.f.params.len()).map(SlotId).collect(),
            ret: self.f.ret,
            slots: self.slots,
            blocks,
            entry: BlockId(0),
            span: self.f.span,
            inline: self.f.inline,
        })
    }

    fn lower_body(&mut self, body: &[Stmt]) -> Outcome {
        for stmt in body {
            if matches!(self.lower_stmt(stmt), Outcome::Diverge) {
                return Outcome::Diverge;
            }
        }
        Outcome::Unit
    }

    fn lower_stmt(&mut self, stmt: &Stmt) -> Outcome {
        match stmt {
            Stmt::Let {
                name,
                ty,
                value,
                span,
            } => {
                if !types::is_storable(*ty) {
                    self.error(
                        "bad_type",
                        format!("нельзя объявить слот `{name}` типа `{ty}`"),
                        *span,
                    );
                    return Outcome::Unit;
                }
                let id = self.local_for_let(name, *ty, *span);
                let start = self.blocks[self.cur.0].insts.len();
                let flow = self.lower_expr(value, *ty, Place::Slot(id));
                self.mark_stmt_root(self.cur, start, *span);
                flow
            }
            Stmt::Set { name, value, span } => {
                let Some(&id) = self.vars.get(name) else {
                    self.error(
                        "unknown_slot",
                        format!("переменная `{name}` не найдена"),
                        *span,
                    );
                    return Outcome::Unit;
                };
                let ty = self.slots[id.0].ty;
                let start = self.blocks[self.cur.0].insts.len();
                let flow = self.lower_expr(value, ty, Place::Slot(id));
                self.mark_stmt_root(self.cur, start, *span);
                flow
            }
            Stmt::Ret { value, span } => self.lower_ret(value.as_ref(), *span),
            Stmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => self.lower_if(cond, then_body, else_body.as_deref(), *span),
            Stmt::While { cond, body, span } => self.lower_while(cond, body, *span),
            Stmt::Expr(e) => {
                if matches!(e, Expr::Call { .. }) {
                    let start = self.blocks[self.cur.0].insts.len();
                    let flow = self.lower_expr(e, Ty::I64, Place::Discard);
                    self.mark_stmt_root(self.cur, start, e.span());
                    flow
                } else {
                    // Литерал/имя в позиции оператора не имеет эффекта.
                    Outcome::Unit
                }
            }
        }
    }

    fn lower_ret(&mut self, value: Option<&Expr>, span: Span) -> Outcome {
        let ret = self.f.ret;
        match (ret, value) {
            (Ty::Void, None) => {
                self.set_term(Term::Ret { value: None, span });
                Outcome::Diverge
            }
            (Ty::Void, Some(v)) => match self.lower_expr(v, Ty::Void, Place::Discard) {
                Outcome::Diverge => Outcome::Diverge,
                _ => {
                    self.error(
                        "bad_return",
                        format!(
                            "функция `{}` объявлена как void, но возвращает значение",
                            self.f.name
                        ),
                        span,
                    );
                    self.set_term(Term::Ret { value: None, span });
                    Outcome::Diverge
                }
            },
            (_, None) => {
                self.error(
                    "bad_return",
                    format!(
                        "функция `{}` должна вернуть значение типа `{ret}`",
                        self.f.name
                    ),
                    span,
                );
                self.set_term(Term::Ret { value: None, span });
                Outcome::Diverge
            }
            (ret, Some(v)) => match self.lower_expr(v, ret, Place::Discard) {
                Outcome::Value(operand) => {
                    self.set_term(Term::Ret {
                        value: Some(operand),
                        span,
                    });
                    Outcome::Diverge
                }
                Outcome::Unit => {
                    self.error(
                        "bad_return",
                        format!(
                            "`ret` без значения в функции `{}` типа `{ret}`",
                            self.f.name
                        ),
                        span,
                    );
                    Outcome::Unit
                }
                Outcome::Diverge => Outcome::Diverge,
            },
        }
    }

    fn lower_if(
        &mut self,
        cond: &Expr,
        then_body: &[Stmt],
        else_body: Option<&[Stmt]>,
        span: Span,
    ) -> Outcome {
        let cond_operand = match self.lower_expr(cond, Ty::I64, Place::Discard) {
            Outcome::Value(operand) => operand,
            Outcome::Unit => {
                self.error(
                    "void_in_value",
                    "условие `if` не даёт значения".to_string(),
                    cond.span(),
                );
                Operand::Const(int_const(0, Ty::I64))
            }
            Outcome::Diverge => return Outcome::Diverge,
        };
        let then_bb = self.new_block();
        let merge_bb = self.new_block();
        let else_bb = if else_body.is_some() {
            self.new_block()
        } else {
            merge_bb
        };
        self.set_term(Term::Branch {
            cond: cond_operand,
            then_bb,
            else_bb,
            span,
        });

        self.cur = then_bb;
        let then_flow = self.lower_body(then_body);
        let then_falls = matches!(then_flow, Outcome::Unit);
        if then_falls {
            self.set_term(Term::Jump {
                target: merge_bb,
                span,
            });
        }

        let else_falls = if let Some(body) = else_body {
            self.cur = else_bb;
            let else_flow = self.lower_body(body);
            let falls = matches!(else_flow, Outcome::Unit);
            if falls {
                self.set_term(Term::Jump {
                    target: merge_bb,
                    span,
                });
            }
            falls
        } else {
            true
        };

        self.cur = merge_bb;
        if then_falls || else_falls {
            Outcome::Unit
        } else {
            Outcome::Diverge
        }
    }

    fn lower_while(&mut self, cond: &Expr, body: &[Stmt], span: Span) -> Outcome {
        let cond_bb = self.new_block();
        let body_bb = self.new_block();
        let exit_bb = self.new_block();
        self.set_term(Term::Jump {
            target: cond_bb,
            span,
        });
        self.cur = cond_bb;
        let cond_operand = match self.lower_expr(cond, Ty::I64, Place::Discard) {
            Outcome::Value(operand) => operand,
            Outcome::Unit => {
                self.error(
                    "void_in_value",
                    "условие `while` не даёт значения".to_string(),
                    cond.span(),
                );
                Operand::Const(int_const(0, Ty::I64))
            }
            Outcome::Diverge => {
                // Условие расходится: тело и выход недостижимы, но sema
                // считает код после цикла достижимым — следующий код
                // строится в exit_bb и отсекается как недостижимый.
                self.cur = exit_bb;
                return Outcome::Unit;
            }
        };
        self.set_term(Term::Branch {
            cond: cond_operand,
            then_bb: body_bb,
            else_bb: exit_bb,
            span,
        });
        self.cur = body_bb;
        let body_flow = self.lower_body(body);
        if matches!(body_flow, Outcome::Unit) {
            self.set_term(Term::Jump {
                target: cond_bb,
                span,
            });
        }
        self.cur = exit_bb;
        Outcome::Unit
    }

    fn lower_expr(&mut self, expr: &Expr, expected: Ty, place: Place) -> Outcome {
        match expr {
            Expr::Int { value, span } => {
                let constant = int_const(*value, expected);
                self.place_const(constant, *span, place)
            }
            Expr::Float { value, span } => self.place_const(Const::float(*value), *span, place),
            Expr::Float32 { value, span } => self.place_const(Const::float32(*value), *span, place),
            Expr::Str { value, span } => self.place_const(Const::str(value.clone()), *span, place),
            Expr::Ident { name, span } => {
                let Some(&id) = self.vars.get(name) else {
                    self.error(
                        "unknown_slot",
                        format!("переменная `{name}` не найдена"),
                        *span,
                    );
                    return Outcome::Unit;
                };
                match place {
                    Place::Discard => Outcome::Value(Operand::Slot(id)),
                    Place::Slot(dst) => {
                        if dst != id {
                            self.emit(Inst {
                                kind: InstKind::Assign {
                                    dst,
                                    value: Rvalue::Copy(id),
                                },
                                span: *span,
                                stmt_span: None,
                                arg_spans: Vec::new(),
                            });
                        }
                        Outcome::Value(Operand::Slot(dst))
                    }
                }
            }
            Expr::Call { op, args, span } => {
                if op == "call" {
                    self.lower_user_call(args, *span, place)
                } else if op == "thread.spawn" {
                    self.lower_spawn(args, *span, place)
                } else {
                    self.lower_builtin(op, args, *span, place, expected)
                }
            }
        }
    }

    /// Тип выражения в контексте ожидания `hint` (после успешной `sema`).
    ///
    /// Нужен только для специализации переносимых `vec.*` (E59-02): в IR
    /// остаётся переносимая операция `vec.*`, а `T` выбирается по типу
    /// векторного операнда или по контексту (`let`/`set`/`ret`/аргумент).
    fn infer_ty(&self, e: &Expr, hint: Ty) -> Option<Ty> {
        match e {
            Expr::Int { .. } => Some(match hint {
                Ty::U64 => Ty::U64,
                Ty::Ptr => Ty::Ptr,
                _ => Ty::I64,
            }),
            Expr::Float { .. } => Some(Ty::F64),
            Expr::Float32 { .. } => Some(Ty::F32),
            Expr::Str { .. } => Some(Ty::Ptr),
            Expr::Ident { name, .. } => self.vars.get(name).map(|id| self.slots[id.0].ty),
            Expr::Call { op, args, .. } => {
                if op == "call" {
                    let Expr::Ident { name, .. } = args.first()? else {
                        return None;
                    };
                    self.fns.get(name.as_str()).map(|f| f.ret)
                } else if op == "thread.spawn" {
                    Some(Ty::I64)
                } else if let Some(kind) = crate::vec::vec_op(op) {
                    self.infer_vec_ty(kind, args, hint)
                } else {
                    sema::builtin_sig(op).map(|s| s.ret)
                }
            }
        }
    }

    /// Специализация `T` для `vec.*` по операндам и контексту.
    fn infer_vec_ty(&self, kind: crate::vec::VecOp, args: &[Expr], hint: Ty) -> Option<Ty> {
        use crate::vec::{self, VecOp};
        let hint_vec = if vec::is_vec_ty(hint) {
            Some(hint)
        } else {
            None
        };
        match kind {
            VecOp::Add | VecOp::Mul => {
                let t0 = args
                    .first()
                    .and_then(|a| self.infer_ty(a, hint_vec.unwrap_or(hint)));
                let hint1 = hint_vec.or_else(|| t0.filter(|t| vec::is_vec_ty(*t)));
                let t1 = args
                    .get(1)
                    .and_then(|a| self.infer_ty(a, hint1.unwrap_or(hint)));
                t0.filter(|t| vec::is_vec_ty(*t))
                    .or_else(|| t1.filter(|t| vec::is_vec_ty(*t)))
                    .or(hint_vec)
            }
            VecOp::Splat => match hint_vec {
                Some(ty) => Some(ty),
                None => {
                    let t = self.infer_ty(args.first()?, hint)?;
                    vec::vec_ty_for_scalar(t)
                }
            },
            VecOp::Load => hint_vec,
            VecOp::Store => {
                let t = self.infer_ty(args.get(2)?, hint)?;
                if vec::is_vec_ty(t) { Some(t) } else { None }
            }
        }
    }

    fn place_const(&mut self, constant: Const, span: Span, place: Place) -> Outcome {
        match place {
            Place::Discard => Outcome::Value(Operand::Const(constant)),
            Place::Slot(dst) => {
                self.emit(Inst {
                    kind: InstKind::Assign {
                        dst,
                        value: Rvalue::Const(constant),
                    },
                    span,
                    stmt_span: None,
                    arg_spans: Vec::new(),
                });
                Outcome::Value(Operand::Slot(dst))
            }
        }
    }

    fn lower_builtin(
        &mut self,
        op: &str,
        args: &[Expr],
        span: Span,
        place: Place,
        expected: Ty,
    ) -> Outcome {
        // Переносимые `vec.*` (E59-02): специализация T по операндам/контексту,
        // в IR остаётся переносимая операция (её понижает backend).
        if let Some(kind) = crate::vec::vec_op(op) {
            let Some(ty) = self.infer_vec_ty(kind, args, expected) else {
                self.error(
                    "bad_type",
                    format!("операция `{op}`: тип вектора T не определён (нет векторных операндов и контекста)"),
                    span,
                );
                return Outcome::Unit;
            };
            let Some((params, n, ret)) = crate::vec::concrete_sig(kind, ty) else {
                self.error(
                    "bad_type",
                    format!("операция `{op}`: `{ty}` — не векторный тип"),
                    span,
                );
                return Outcome::Unit;
            };
            if args.len() != n {
                self.error(
                    "arity_mismatch",
                    format!("операция `{op}` ожидает {n} арг., получено {}", args.len()),
                    span,
                );
                return Outcome::Unit;
            }
            let arg_spans: Vec<Span> = args.iter().map(|a| a.span()).collect();
            let mut operands = Vec::with_capacity(args.len());
            for (index, arg) in args.iter().enumerate() {
                match self.lower_expr(arg, params[index], Place::Discard) {
                    Outcome::Value(operand) => operands.push(operand),
                    Outcome::Unit => {
                        self.error(
                            "void_in_value",
                            format!("аргумент {} операции `{op}` не даёт значения", index + 1),
                            arg.span(),
                        );
                        return Outcome::Unit;
                    }
                    Outcome::Diverge => return Outcome::Diverge,
                }
            }
            let value = Rvalue::Builtin {
                op: op.to_string(),
                args: operands,
            };
            return self.emit_rvalue(value, ret, span, place, arg_spans);
        }
        let Some(sig) = sema::builtin_sig(op) else {
            let (code, message) = match sema::unsupported_feature(op) {
                Some(feature) => (
                    "forbidden_op",
                    format!("операция `{op}` запрещена целью (набор {feature})"),
                ),
                None => ("unknown_op", format!("неизвестная операция `{op}`")),
            };
            self.error(code, message, span);
            return Outcome::Unit;
        };
        if args.len() != sig.params.len() {
            self.error(
                "arity_mismatch",
                format!(
                    "операция `{op}` ожидает {} арг., получено {}",
                    sig.params.len(),
                    args.len()
                ),
                span,
            );
            return Outcome::Unit;
        }
        let arg_spans: Vec<Span> = args.iter().map(|a| a.span()).collect();
        let mut operands = Vec::with_capacity(args.len());
        for (index, (arg, want)) in args.iter().zip(sig.params.iter()).enumerate() {
            match self.lower_expr(arg, *want, Place::Discard) {
                Outcome::Value(operand) => operands.push(operand),
                Outcome::Unit => {
                    self.error(
                        "void_in_value",
                        format!("аргумент {} операции `{op}` не даёт значения", index + 1),
                        arg.span(),
                    );
                    return Outcome::Unit;
                }
                Outcome::Diverge => return Outcome::Diverge,
            }
        }
        let value = Rvalue::Builtin {
            op: op.to_string(),
            args: operands,
        };
        self.emit_rvalue(value, sig.ret, span, place, arg_spans)
    }

    fn lower_user_call(&mut self, args: &[Expr], span: Span, place: Place) -> Outcome {
        let fns = self.fns;
        let Some(Expr::Ident {
            name,
            span: name_span,
        }) = args.first()
        else {
            self.error(
                "bad_call_form",
                "`call` требует имя функции первым аргументом".to_string(),
                span,
            );
            return Outcome::Unit;
        };
        let Some(callee) = fns.get(name.as_str()).copied() else {
            self.error(
                "unknown_fn",
                format!("функция `{name}` не найдена"),
                *name_span,
            );
            return Outcome::Unit;
        };
        let given = &args[1..];
        if given.len() != callee.params.len() {
            self.error(
                "arity_mismatch",
                format!(
                    "функция `{name}` ожидает {} арг., передано {}",
                    callee.params.len(),
                    given.len()
                ),
                span,
            );
            return Outcome::Unit;
        }
        let arg_spans: Vec<Span> = given.iter().map(|a| a.span()).collect();
        let mut operands = Vec::with_capacity(given.len());
        for (index, (arg, param)) in given.iter().zip(callee.params.iter()).enumerate() {
            match self.lower_expr(arg, param.ty, Place::Discard) {
                Outcome::Value(operand) => operands.push(operand),
                Outcome::Unit => {
                    self.error(
                        "void_in_value",
                        format!("аргумент {} функции `{name}` не даёт значения", index + 1),
                        arg.span(),
                    );
                    return Outcome::Unit;
                }
                Outcome::Diverge => return Outcome::Diverge,
            }
        }
        let value = Rvalue::Call {
            callee: name.clone(),
            args: operands,
        };
        let ret = callee.ret;
        self.emit_rvalue(value, ret, span, place, arg_spans)
    }

    fn lower_spawn(&mut self, args: &[Expr], span: Span, place: Place) -> Outcome {
        let fns = self.fns;
        if args.len() != 3 {
            self.error(
                "arity_mismatch",
                format!(
                    "`thread.spawn` ожидает 3 аргумента (fn stack_top arg), получено {}",
                    args.len()
                ),
                span,
            );
            return Outcome::Unit;
        }
        let Expr::Ident {
            name: worker,
            span: worker_span,
        } = &args[0]
        else {
            self.error(
                "bad_call_form",
                "первый аргумент `thread.spawn` должен быть именем функции".to_string(),
                args[0].span(),
            );
            return Outcome::Unit;
        };
        let Some(callee) = fns.get(worker.as_str()).copied() else {
            self.error(
                "unknown_fn",
                format!("функция `{worker}` не найдена"),
                *worker_span,
            );
            return Outcome::Unit;
        };
        if callee.params.len() != 1 || callee.params[0].ty != Ty::Ptr || callee.ret != Ty::Void {
            self.error(
                "bad_worker",
                format!("воркер `{worker}` должен иметь вид `(fn {worker} ((arg ptr)) void ...)`"),
                *worker_span,
            );
        }
        let stack_top = match self.lower_expr(&args[1], Ty::Ptr, Place::Discard) {
            Outcome::Value(operand) => operand,
            Outcome::Unit => {
                self.error(
                    "void_in_value",
                    "аргумент 2 `thread.spawn` не даёт значения".to_string(),
                    args[1].span(),
                );
                return Outcome::Unit;
            }
            Outcome::Diverge => return Outcome::Diverge,
        };
        let arg = match self.lower_expr(&args[2], Ty::Ptr, Place::Discard) {
            Outcome::Value(operand) => operand,
            Outcome::Unit => {
                self.error(
                    "void_in_value",
                    "аргумент 3 `thread.spawn` не даёт значения".to_string(),
                    args[2].span(),
                );
                return Outcome::Unit;
            }
            Outcome::Diverge => return Outcome::Diverge,
        };
        let value = Rvalue::Spawn {
            worker: worker.clone(),
            stack_top,
            arg,
        };
        let arg_spans = vec![args[1].span(), args[2].span()];
        self.emit_rvalue(value, Ty::I64, span, place, arg_spans)
    }

    fn emit_rvalue(
        &mut self,
        value: Rvalue,
        ret: Ty,
        span: Span,
        place: Place,
        arg_spans: Vec<Span>,
    ) -> Outcome {
        match ret {
            Ty::Void => {
                if let Place::Slot(dst) = place {
                    self.error(
                        "void_in_value",
                        format!("результат `void` не присваивается слоту ${}", dst.0),
                        span,
                    );
                }
                self.emit(Inst {
                    kind: InstKind::Eval { value },
                    span,
                    stmt_span: None,
                    arg_spans,
                });
                Outcome::Unit
            }
            Ty::Never => {
                if let Place::Slot(dst) = place {
                    self.error(
                        "never_in_value",
                        format!("результат `!` не присваивается слоту ${}", dst.0),
                        span,
                    );
                }
                self.emit(Inst {
                    kind: InstKind::Eval { value },
                    span,
                    stmt_span: None,
                    arg_spans,
                });
                self.set_term(Term::Unreachable { span });
                Outcome::Diverge
            }
            ret => {
                let dst = match place {
                    Place::Slot(dst) => dst,
                    Place::Discard => self.fresh_temp(ret, span),
                };
                self.emit(Inst {
                    kind: InstKind::Assign { dst, value },
                    span,
                    stmt_span: None,
                    arg_spans,
                });
                Outcome::Value(Operand::Slot(dst))
            }
        }
    }
}

/// Тип целочисленной константы по типу ожидания.
fn int_const(value: i64, expected: Ty) -> Const {
    let ty = match expected {
        Ty::U64 => Ty::U64,
        Ty::Ptr => Ty::Ptr,
        _ => Ty::I64,
    };
    Const::int(value, ty)
}

fn pending_targets(term: &Term) -> Vec<BlockId> {
    match term {
        Term::Jump { target, .. } => vec![*target],
        Term::Branch {
            then_bb, else_bb, ..
        } => vec![*then_bb, *else_bb],
        Term::Ret { .. } | Term::Unreachable { .. } => Vec::new(),
    }
}

fn remap_term(term: Term, map: &BTreeMap<BlockId, BlockId>) -> Option<Term> {
    Some(match term {
        Term::Jump { target, span } => Term::Jump {
            target: *map.get(&target)?,
            span,
        },
        Term::Branch {
            cond,
            then_bb,
            else_bb,
            span,
        } => Term::Branch {
            cond,
            then_bb: *map.get(&then_bb)?,
            else_bb: *map.get(&else_bb)?,
            span,
        },
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::verify;
    use crate::target;
    use crate::{lexer, parser, sema};

    fn parse(src: &str) -> Program {
        let tokens = lexer::tokenize(src).expect("лексер");
        let prog = parser::parse(&tokens).expect("парсер");
        sema::check(&prog).expect("sema");
        prog
    }

    #[test]
    fn builder_lowers_call_defaults_and_spawn() {
        let prog = parse(
            "(fn add ((a i64) (b i64)) i64 (ret (i64.add a b)))\n\
             (fn _start () void\n\
               (let (x i64) (call add 1 2))\n\
               (sys.exit x))\n",
        );
        let module = build(&prog).expect("build");
        assert_eq!(module.fns.len(), 2);
        verify(&module, target::active()).expect("verify");
        let add = &module.fns[0];
        assert_eq!(add.params, vec![SlotId(0), SlotId(1)]);
        assert_eq!(add.blocks.len(), 1);
        assert!(matches!(
            add.blocks[0].term,
            Term::Ret { value: Some(_), .. }
        ));
        let start = &module.fns[1];
        assert_eq!(start.slots.len(), 1);
        assert_eq!(start.slots[0].kind, SlotKind::Local);
        let inst = &start.blocks[0].insts[0];
        match &inst.kind {
            InstKind::Assign {
                dst,
                value: Rvalue::Call { callee, args },
            } => {
                assert_eq!(*dst, SlotId(0));
                assert_eq!(callee, "add");
                assert_eq!(args.len(), 2);
                assert!(matches!(args[0], Operand::Const(_)));
            }
            other => panic!("ожидался call, получено {other:?}"),
        }
        assert!(matches!(start.blocks[0].term, Term::Unreachable { .. }));
    }

    #[test]
    fn builder_if_without_else_and_diverging_if() {
        let prog = parse("(fn _start () void (if (i64.lt 1 2) (sys.exit 3)) (ret))");
        let module = build(&prog).expect("build");
        verify(&module, target::active()).expect("verify");
        let start = &module.fns[0];
        assert_eq!(start.blocks.len(), 3, "entry + then + merge");
        assert!(matches!(start.blocks[0].term, Term::Branch { .. }));
        assert!(matches!(start.blocks[2].term, Term::Ret { .. }));

        // Обе ветви расходятся: точка слияния недостижима и удаляется.
        let prog = parse(
            "(fn f () i64 (if (i64.lt 1 2) (ret 1) (else (sys.exit 2))))\n\
             (fn _start () void (sys.exit (call f)))",
        );
        let module = build(&prog).expect("build");
        verify(&module, target::active()).expect("verify");
        let f = &module.fns[0];
        assert_eq!(f.blocks.len(), 3, "слияние удалено");
        assert!(
            f.blocks
                .iter()
                .all(|b| !matches!(b.term, Term::Ret { value: None, .. }))
        );
    }

    #[test]
    fn builder_while_has_preheader_cond_body_exit() {
        let prog = parse(
            "(fn _start () void\n\
               (let (i i64) 0)\n\
               (while (i64.lt i 10) (set i (i64.add i 1)))\n\
               (sys.exit i))",
        );
        let module = build(&prog).expect("build");
        verify(&module, target::active()).expect("verify");
        let start = &module.fns[0];
        assert_eq!(start.blocks.len(), 4);
        assert!(matches!(
            start.blocks[0].term,
            Term::Jump {
                target: BlockId(1),
                ..
            }
        ));
        assert!(matches!(start.blocks[1].term, Term::Branch { .. }));
        assert!(matches!(
            start.blocks[2].term,
            Term::Jump {
                target: BlockId(1),
                ..
            }
        ));
    }
}
