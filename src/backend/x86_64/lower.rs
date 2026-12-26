//! Понижение типизированного IR → NASM (x86-64), этап 58; кодоген этапа 61
//! (E61-04).
//!
//! Вход — `ir::Module` (после `sema` → IR-инлайн → IR-векторизация и
//! верификатора), выход — `.asm`: заголовок, `.text` с функциями,
//! рантайм-хелперы [`Codegen::emit_runtime`], данные [`Codegen::emit_data`] и
//! `.note.GNU-stack`.
//!
//! [`generate_ir`] применяет IR-проходы оптимизации и вызывает эмиттер по
//! `RegAllocMap` ([`super::emit_ra::emit_module_ra`]): регистры
//! распределяет глобальный Linear Scan по live-интервалам
//! (`regalloc.rs`/`liveness.rs`), а не по расписанию продвижения слотов.
//! Здесь остались только [`compute_layout`] (порядок базовых блоков) и вход
//! в эмиттер.
//!
//! E58-07: старый AST-кодоген и его AST-оптимизации удалены. E61-04b: удалён
//! прежний путь понижения по расписанию `CAP_SCHEDULE` (продвижение слотов в
//! постоянные регистры, свёртка временных слотов и LIFO-скретч-пул).

use std::collections::{BTreeMap, BTreeSet};

use super::{CodegenConfig, CodegenError};
use super::{codegen_error_reason, emit_ra};
use crate::ast::Span;
use crate::ir::block::reachable;
use crate::ir::{self, BlockId, Term};

/// Порядок эмиссии блоков: вход в цикл идёт через заголовок (однако тело
/// размещается перед заголовком), поэтому горячее тело проваливается в
/// условие без безусловного перехода — как во вращённом AST-цикле.
pub(crate) fn compute_layout(f: &ir::Func) -> Vec<usize> {
    use crate::ir::block::predecessors;
    let n = f.blocks.len();
    let index_of = |id: BlockId| -> Option<usize> { f.blocks.iter().position(|b| b.id == id) };
    // Естественные циклы: заголовок -> (множество блоков, вход тела, выход).
    let reach = reachable(&f.blocks, f.entry);
    let preds = predecessors(&f.blocks);
    // Доминаторы.
    let mut dom: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    for b in &f.blocks {
        if !reach.contains(&b.id) {
            continue;
        }
        if b.id == f.entry {
            dom[b.id.0].insert(b.id.0);
        } else {
            for other in &f.blocks {
                if reach.contains(&other.id) {
                    dom[b.id.0].insert(other.id.0);
                }
            }
        }
    }
    loop {
        let mut changed = false;
        for b in &f.blocks {
            if !reach.contains(&b.id) || b.id == f.entry {
                continue;
            }
            let mut new: Option<BTreeSet<usize>> = None;
            if let Some(ps) = preds.get(&b.id) {
                for p in ps {
                    if !reach.contains(p) {
                        continue;
                    }
                    new = Some(match new {
                        None => dom[p.0].clone(),
                        Some(cur) => cur.intersection(&dom[p.0]).copied().collect(),
                    });
                }
            }
            let mut new = new.unwrap_or_default();
            new.insert(b.id.0);
            if new != dom[b.id.0] {
                dom[b.id.0] = new;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    struct LoopInfo {
        set: BTreeSet<usize>,
        body: Option<usize>,
    }
    let mut headers: BTreeMap<usize, LoopInfo> = BTreeMap::new();
    for b in &f.blocks {
        if !reach.contains(&b.id) {
            continue;
        }
        for succ in b.successors() {
            if dom[b.id.0].contains(&succ.0) && succ != b.id {
                let mut set = BTreeSet::new();
                set.insert(succ.0);
                set.insert(b.id.0);
                let mut work = vec![b.id];
                while let Some(node) = work.pop() {
                    if let Some(ps) = preds.get(&node) {
                        for p in ps {
                            if reach.contains(p) && set.insert(p.0) {
                                work.push(*p);
                            }
                        }
                    }
                }
                let header_idx = succ.0;
                let body = match &f.blocks[header_idx].term {
                    Term::Branch {
                        then_bb, else_bb, ..
                    } => {
                        let then_idx = index_of(*then_bb);
                        let else_idx = index_of(*else_bb);
                        let cand = [then_idx, else_idx]
                            .into_iter()
                            .flatten()
                            .find(|c| set.contains(c) && *c != header_idx);
                        cand
                    }
                    _ => None,
                };
                match headers.get_mut(&header_idx) {
                    Some(info) => {
                        if set.len() > info.set.len() {
                            info.set = set;
                            info.body = body;
                        }
                    }
                    None => {
                        headers.insert(header_idx, LoopInfo { set, body });
                    }
                }
            }
        }
    }
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut visited = vec![false; n];
    fn place(
        idx: usize,
        f: &ir::Func,
        headers: &BTreeMap<usize, LoopInfo>,
        visited: &mut Vec<bool>,
        order: &mut Vec<usize>,
    ) {
        if visited[idx] {
            return;
        }
        visited[idx] = true;
        order.push(idx);
        let this_in_loop_of = |h: usize| headers.get(&h).is_some_and(|lp| lp.set.contains(&idx));
        let mut targets: Vec<usize> = Vec::new();
        match &f.blocks[idx].term {
            Term::Jump { target, .. } => {
                if let Some(t) = f.blocks.iter().position(|b| b.id == *target) {
                    targets.push(t);
                }
            }
            Term::Branch {
                then_bb, else_bb, ..
            } => {
                if let Some(t) = f.blocks.iter().position(|b| b.id == *then_bb) {
                    targets.push(t);
                }
                if let Some(t) = f.blocks.iter().position(|b| b.id == *else_bb) {
                    targets.push(t);
                }
            }
            _ => {}
        }
        for t in targets {
            if visited[t] {
                continue;
            }
            if let Some(lp) = headers.get(&t) {
                if !this_in_loop_of(t) {
                    // Вход в цикл снаружи: сначала тело, затем заголовок.
                    if let Some(body) = lp.body {
                        let body = body;
                        if !visited[body] && body != t {
                            place(body, f, headers, visited, order);
                        }
                    }
                }
            }
            place(t, f, headers, visited, order);
        }
    }
    let entry_idx = index_of(f.entry).unwrap_or(0);
    place(entry_idx, f, &headers, &mut visited, &mut order);
    for idx in 0..n {
        if !visited[idx] {
            place(idx, f, &headers, &mut visited, &mut order);
        }
    }
    order
}

/// Понижение `ir::Module` в NASM с теми же настройками, что у прежнего
/// AST-кодогена.
///
/// Перед понижением к копии модуля применяются IR-проходы
/// [`crate::ir::opt::optimize_opts`] (детерминированно, по одной функции) и
/// повторная верификация результата.
pub fn generate_ir(module: &ir::Module, cfg: CodegenConfig) -> Result<String, Vec<CodegenError>> {
    let mut module = module.clone();
    crate::ir::opt::optimize_opts(
        &mut module,
        crate::ir::opt::OptOptions {
            bounds_check: cfg.bounds_check,
        },
    );
    if let Err(errors) = crate::ir::verify(&module, crate::target::active()) {
        let error = &errors[0];
        return Err(vec![codegen_error_reason(
            "ir_verify_failed",
            format!(
                "IR после оптимизации не прошёл верификацию: {}",
                error.message
            ),
            error.span.unwrap_or_else(|| Span::new(1, 1)),
        )]);
    }
    emit_ra::emit_module_ra(&module, &cfg)
}
