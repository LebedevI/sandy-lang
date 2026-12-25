//! Текстовые проходы по готовому `.asm` (этап 56): анализ чтения/записи
//! регистра в строке NASM и поиск точки вставки отложенного инкремента.
//!
//! **E58-06 (решение, зафиксировано замером): это текстовый этап только
//! AST-кодогена (путь по умолчанию), а не IR-проход.** Функции
//! [`line_rw`]/[`deferred_insert_offset`]/[`stmt_blocks_deferred`] —
//! [super::peephole] — обслуживают единственную оптимизацию
//! `codegen::try_deferred_increment` (этап 30): перенос `add/sub` счётчика
//! цикла после последнего чтения *промотированного регистра* в готовом
//! NASM-тексте. Имена регистров/алиасов и промоция — свойство AST-кодогена;
//! на пути `--ir` этот модуль не используется (там слоты в кадре и нет
//! промоции регистров), а перенос текстового анализа в IR нарушил бы
//! архитектурную нейтральность `src/ir/`.
//!
//! Замер отключения на пути по умолчанию (AST-кодоген, `perf stat -e
//! instructions:u,cycles:u`, `taskset -c 0`, min из 3): `b1_int` —
//! `400 834 919 → 493 983 661` тактов (+23 %, +93 млн), инструкции
//! `1 200 018 327 → 1 200 018 354`; у `b2`–`b7` — шум (изменение 4–6 строк
//! `.asm` у b4–b7, у b2/b3 `.asm` совпадает). Пробный IR-проход перестановки
//! того же инкремента на текущем стековом `--ir`-lowering выигрыша не дал
//! (`b1_int` такты `1 632 735 267 → 1 711 804 685`, инструкции без
//! изменений).
//!
//! Поэтому E58-06 оставляет модуль как **временный текстовый этап
//! AST-кодогена** с явной пометкой «удалить/заменить при E58-07» вместе с
//! удалением старого AST-пути и появлением промоции цикловых слотов в IR.
//! Подробности решения и замер — `docs/plans/stage-58.md` (E58-06),
//! `docs/results.md`.

use crate::ast::{Expr, Stmt};

/// Слова операнда NASM: `qword [rcx+rcx*8]` → "qword", "rcx", "rcx", "8".
pub(super) fn operand_words(opnd: &str) -> impl Iterator<Item = &str> {
    opnd.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// Читает ли операнд один из алиасов регистра (полные и частичные имена).
pub(super) fn operand_mentions(opnd: &str, aliases: &[&str; 4]) -> bool {
    operand_words(opnd).any(|w| aliases.contains(&w))
}

/// Читает/пишет ли строка ассемблера один из алиасов регистра. Консервативно:
/// неизвестная инструкция считается читающей и пишущей все операнды.
///
/// E58-06: текстовый этап AST-кодогена (см. модульный комментарий);
/// на `--ir` не используется, удалить/заменить при E58-07.
pub(super) fn line_rw(line: &str, aliases: &[&str; 4]) -> (bool, bool) {
    let code = line.split(';').next().unwrap_or("").trim();
    if code.is_empty() || code.ends_with(':') {
        return (false, false);
    }
    let all: Vec<&str> = code.split_whitespace().collect();
    let (mnem, skip) = match all.first() {
        Some(&"lock") => (all.get(1).copied().unwrap_or(""), 2), // `lock xadd`
        Some(m) => (*m, 1),
        None => ("", 1),
    };
    let rest = all[skip.min(all.len())..].join(" ");
    let ops: Vec<&str> = rest
        .split(',')
        .map(str::trim)
        .filter(|o| !o.is_empty())
        .collect();
    let first = ops.first().map_or(false, |o| operand_mentions(o, aliases));
    let any = ops.iter().any(|o| operand_mentions(o, aliases));
    let rest_mentions = ops.len() > 1 && any;
    match mnem {
        // запись в op0, чтение op1
        "mov" | "movzx" | "movsx" | "movsxd" | "lea" => (rest_mentions, first),
        // чтение+запись op0
        "neg" | "not" | "inc" | "dec" => (first, first),
        // чтение+запись op0, чтение op1
        "add" | "sub" | "and" | "or" | "xor" | "shl" | "shr" | "sar" | "rol" | "ror" | "xadd" => {
            (any, first)
        }
        // imul rd, rs / imul rd, rs, imm: запись op0, чтение остальных
        "imul" => (rest_mentions, first),
        // только чтение
        "cmp" | "test" | "push" => (any, false),
        // только запись
        "pop" | "sete" | "setne" | "setl" | "setle" | "setg" | "setge" | "seta" | "setae"
        | "setb" | "setbe" => (false, first),
        // cqo портит rax/rdx мимо операндов
        "cqo" => (false, aliases[0] == "rax" || aliases[0] == "rdx"),
        _ => (any, any),
    }
}

/// Точка вставки отложенного инкремента: смещение конца строки с последним
/// ЧТЕНИЕМ алиаса регистра. None, если после неё регистр кто-то пишет
/// (спилл/восстановление вокруг вызова, `syscall` и т.п.) — тогда переносить
/// нельзя: запись затрёт прибавку.
///
/// E58-06: текстовый этап AST-кодогена (`--ir` его не вызывает); удалить/
/// заменить при E58-07.
pub(super) fn deferred_insert_offset(text: &str, aliases: &[&str; 4]) -> Option<usize> {
    let mut last_read_end: Option<usize> = None;
    let mut write_after_read = false;
    let mut pos = 0usize;
    for line in text.split_inclusive('\n') {
        let end = pos + line.len();
        let (r, w) = line_rw(line, aliases);
        if r {
            last_read_end = Some(end);
            write_after_read = false;
        } else if w && last_read_end.is_some() {
            write_after_read = true;
        }
        pos = end;
    }
    if write_after_read {
        None
    } else {
        last_read_end
    }
}

/// Тело пригодно для отложенного инкремента: без ветвлений, возвратов и
/// вызовов, кроме «чистых» встроенных операций (арифметика, векторы, память —
/// их генерация не содержит вызовов и syscall'ов). Всё остальное (print, sys,
/// time, thread, alloc, вызовы функций) запрещает перенос: рядом с ними
/// регистры сохраняются и восстанавливаются, и простой текстовый поиск точки
/// вставки перестаёт быть корректным.
///
/// E58-06: текстовый этап AST-кодогена; удалить/заменить при E58-07.
pub(super) fn stmt_blocks_deferred(s: &Stmt) -> bool {
    match s {
        Stmt::If { .. } | Stmt::While { .. } | Stmt::Ret { .. } => true,
        Stmt::Let { value, .. } | Stmt::Set { value, .. } => expr_blocks_deferred(value),
        Stmt::Expr(e) => expr_blocks_deferred(e),
    }
}

pub(super) fn expr_blocks_deferred(e: &Expr) -> bool {
    match e {
        Expr::Call { op, args, .. } => {
            let pure = matches!(
                op.split('.').next(),
                Some(
                    "i64"
                        | "f32"
                        | "f64"
                        | "avx"
                        | "sse"
                        | "sse4"
                        | "load"
                        | "store"
                        | "atomic"
                        | "ptr"
                        | "aes"
                        | "cpu"
                )
            );
            !pure || args.iter().any(expr_blocks_deferred)
        }
        _ => false,
    }
}
