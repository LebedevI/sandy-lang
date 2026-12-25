//! Базовые блоки и CFG типизированного IR.
//!
//! Блок — линейный список инструкций и обязательный терминатор ([`Term`]).
//! Обходы CFG детерминированы (`BTreeMap`/`BTreeSet`, порядок — по `BlockId`),
//! потому что результат влияет на кодоген и должен повторяться побайтово.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::Span;
use crate::ir::inst::{Inst, Operand};

/// Идентификатор базового блока (индекс в `Func::blocks`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(pub usize);

/// Терминатор блока: всегда последняя точка управления.
#[derive(Clone, Debug, PartialEq)]
pub enum Term {
    /// Безусловный переход.
    Jump { target: BlockId, span: Span },
    /// Ветвление по `i64`-условию (ненулевое — `then_bb`).
    Branch {
        cond: Operand,
        then_bb: BlockId,
        else_bb: BlockId,
        span: Span,
    },
    /// Возврат из функции (`value` есть только у не-`void` функции).
    Ret { value: Option<Operand>, span: Span },
    /// Недостижимое завершение блока: после операции с результатом `!`
    /// (`sys.exit`). Обязан стоять только после `Eval` такой операции.
    Unreachable { span: Span },
}

impl Term {
    pub fn span(&self) -> Span {
        match self {
            Term::Jump { span, .. }
            | Term::Branch { span, .. }
            | Term::Ret { span, .. }
            | Term::Unreachable { span } => *span,
        }
    }
}

/// Базовый блок: метка, инструкции, терминатор.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub id: BlockId,
    /// Метка для дампа и будущих ассемблерных меток (`bb<id>`).
    pub label: String,
    pub insts: Vec<Inst>,
    pub term: Term,
}

impl Block {
    /// Блоки-преемники в порядке появления (для `Branch` — then, else).
    pub fn successors(&self) -> Vec<BlockId> {
        match &self.term {
            Term::Jump { target, .. } => vec![*target],
            Term::Branch {
                then_bb, else_bb, ..
            } => vec![*then_bb, *else_bb],
            Term::Ret { .. } | Term::Unreachable { .. } => Vec::new(),
        }
    }
}

/// Множество блоков, достижимых из `entry` (DFS, детерминированно).
pub fn reachable(blocks: &[Block], entry: BlockId) -> BTreeSet<BlockId> {
    let mut seen = BTreeSet::new();
    if entry.0 >= blocks.len() {
        return seen;
    }
    let mut stack = vec![entry];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(block) = blocks.get(id.0) {
            let mut succ = block.successors();
            succ.reverse();
            for next in succ {
                if !seen.contains(&next) {
                    stack.push(next);
                }
            }
        }
    }
    seen
}

/// Карта предшественников: блок → отсортированный список блоков, которые в
/// него переходят (цели за пределами `blocks` пропускаются).
pub fn predecessors(blocks: &[Block]) -> BTreeMap<BlockId, Vec<BlockId>> {
    let mut preds: BTreeMap<BlockId, BTreeSet<BlockId>> = BTreeMap::new();
    for block in blocks {
        for succ in block.successors() {
            if succ.0 < blocks.len() {
                preds.entry(succ).or_default().insert(block.id);
            }
        }
    }
    preds
        .into_iter()
        .map(|(id, set)| (id, set.into_iter().collect()))
        .collect()
}

/// Обратный порядок пост-обхода (RPO) от `entry`.
///
/// Детерминирован: преемники обходятся в порядке `successors()`.
pub fn rpo(blocks: &[Block], entry: BlockId) -> Vec<BlockId> {
    if entry.0 >= blocks.len() {
        return Vec::new();
    }
    let mut post = Vec::new();
    let mut seen = BTreeSet::new();
    // Стек кадров: (блок, следующий индекс преемника).
    let mut stack: Vec<(BlockId, usize)> = vec![(entry, 0)];
    seen.insert(entry);
    while let Some((id, index)) = stack.pop() {
        let succ = blocks.get(id.0).map(Block::successors).unwrap_or_default();
        if index < succ.len() {
            stack.push((id, index + 1));
            let next = succ[index];
            if next.0 < blocks.len() && seen.insert(next) {
                stack.push((next, 0));
            }
        } else {
            post.push(id);
        }
    }
    post.reverse();
    post
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cfg_helpers_are_deterministic() {
        let ret = Term::Ret {
            value: None,
            span: Span::new(1, 1),
        };
        let blocks = vec![
            Block {
                id: BlockId(0),
                label: "bb0".into(),
                insts: Vec::new(),
                term: Term::Branch {
                    cond: Operand::Const(crate::ir::Const::int(1, crate::ast::Ty::I64)),
                    then_bb: BlockId(1),
                    else_bb: BlockId(2),
                    span: Span::new(1, 1),
                },
            },
            Block {
                id: BlockId(1),
                label: "bb1".into(),
                insts: Vec::new(),
                term: Term::Jump {
                    target: BlockId(2),
                    span: Span::new(1, 1),
                },
            },
            Block {
                id: BlockId(2),
                label: "bb2".into(),
                insts: Vec::new(),
                term: ret,
            },
        ];
        assert_eq!(
            rpo(&blocks, BlockId(0)),
            vec![BlockId(0), BlockId(1), BlockId(2)]
        );
        let preds = predecessors(&blocks);
        assert_eq!(preds.get(&BlockId(2)), Some(&vec![BlockId(0), BlockId(1)]));
        assert_eq!(reachable(&blocks, BlockId(0)).len(), 3);
        assert!(reachable(&blocks, BlockId(9)).is_empty());
    }
}
