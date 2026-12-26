//! Структурированные исправления диагностик (этап 49, схема отчёта 3).
//!
//! `suggestions_for(code, details)` — чистая детерминированная функция:
//! читает только `code` и `details` (текст `message` и `span` не
//! используются), возвращает 1–3 предложения в фиксированном порядке.
//! Компилятор никогда не изменяет исходник и не применяет правки
//! автоматически: `safe` лишь помечает правки, не меняющие наблюдаемую
//! семантику, а `certainty` отличает однозначное действие от эвристики.

use std::collections::BTreeMap;

use crate::ast::Ty;
use crate::diagnostic::{DiagnosticCode, recommendation_for};
use crate::sema::BUILTIN_OPS;

/// Закрытый перечень видов исправлений (SPEC.md §9.1, `SuggestionKind::ALL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionKind {
    CheckCliArguments,
    CheckPath,
    RemoveInvalidChar,
    FixNumberLiteral,
    CloseStringLiteral,
    UseValidEscape,
    FixSyntax,
    UseKnownType,
    DeclareName,
    RenameName,
    RenameDuplicate,
    FixTypeMismatch,
    AdjustArguments,
    UseKnownOperation,
    UseSupportedOperation,
    FixControlFlow,
    FixInlineFunction,
    FixDeclaration,
    FixArgument,
    InspectInternalError,
    CheckToolchain,
}

impl SuggestionKind {
    pub const ALL: &'static [SuggestionKind] = &[
        SuggestionKind::CheckCliArguments,
        SuggestionKind::CheckPath,
        SuggestionKind::RemoveInvalidChar,
        SuggestionKind::FixNumberLiteral,
        SuggestionKind::CloseStringLiteral,
        SuggestionKind::UseValidEscape,
        SuggestionKind::FixSyntax,
        SuggestionKind::UseKnownType,
        SuggestionKind::DeclareName,
        SuggestionKind::RenameName,
        SuggestionKind::RenameDuplicate,
        SuggestionKind::FixTypeMismatch,
        SuggestionKind::AdjustArguments,
        SuggestionKind::UseKnownOperation,
        SuggestionKind::UseSupportedOperation,
        SuggestionKind::FixControlFlow,
        SuggestionKind::FixInlineFunction,
        SuggestionKind::FixDeclaration,
        SuggestionKind::FixArgument,
        SuggestionKind::InspectInternalError,
        SuggestionKind::CheckToolchain,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SuggestionKind::CheckCliArguments => "check_cli_arguments",
            SuggestionKind::CheckPath => "check_path",
            SuggestionKind::RemoveInvalidChar => "remove_invalid_char",
            SuggestionKind::FixNumberLiteral => "fix_number_literal",
            SuggestionKind::CloseStringLiteral => "close_string_literal",
            SuggestionKind::UseValidEscape => "use_valid_escape",
            SuggestionKind::FixSyntax => "fix_syntax",
            SuggestionKind::UseKnownType => "use_known_type",
            SuggestionKind::DeclareName => "declare_name",
            SuggestionKind::RenameName => "rename_name",
            SuggestionKind::RenameDuplicate => "rename_duplicate",
            SuggestionKind::FixTypeMismatch => "fix_type_mismatch",
            SuggestionKind::AdjustArguments => "adjust_arguments",
            SuggestionKind::UseKnownOperation => "use_known_operation",
            SuggestionKind::UseSupportedOperation => "use_supported_operation",
            SuggestionKind::FixControlFlow => "fix_control_flow",
            SuggestionKind::FixInlineFunction => "fix_inline_function",
            SuggestionKind::FixDeclaration => "fix_declaration",
            SuggestionKind::FixArgument => "fix_argument",
            SuggestionKind::InspectInternalError => "inspect_internal_error",
            SuggestionKind::CheckToolchain => "check_toolchain",
        }
    }
}

/// Одно структурированное предложение; порядок полей в JSON:
/// `kind`, `description`, `safe`, `certainty`, `example`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub kind: SuggestionKind,
    pub description: String,
    pub safe: bool,
    /// `"certain"` (действие однозначно следует из `code` + `details`) или
    /// `"speculative"` (выбор/эвристика).
    pub certainty: &'static str,
    /// Короткая подсказка-пример или `None`; не обязана компилироваться
    /// целиком, но упомянутые операции/типы обязаны существовать.
    pub example: Option<String>,
}

/// Поддерживаемые пользовательские типы (как в `SPEC.md` §9.2).
pub const KNOWN_TYPES: &[&str] = &[
    "void", "i64", "u64", "f32", "f64", "ptr", "vec4i", "vec4f", "vec8f", "vec4d",
];

fn detail<'a>(details: &'a BTreeMap<&'static str, String>, key: &str) -> Option<&'a str> {
    details.get(key).map(|value| value.as_str())
}

/// Расстояние Левенштейна по символам UTF-8 (не по байтам).
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Единственный ближайший кандидат с расстоянием 1..=2 (ничья/нет → None).
/// Детерминирован: кандидаты сортируются перед поиском.
pub fn nearest<'a>(candidates: &[&'a str], target: &str) -> Option<&'a str> {
    let mut sorted: Vec<&str> = candidates.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut best: Option<(usize, &str)> = None;
    let mut best_count = 0usize;
    for candidate in sorted {
        let distance = levenshtein(target, candidate);
        if !(1..=2).contains(&distance) {
            continue;
        }
        match best {
            Some((best_distance, _)) if distance > best_distance => {}
            Some((best_distance, _)) if distance == best_distance => best_count += 1,
            _ => {
                best = Some((distance, candidate));
                best_count = 1;
            }
        }
    }
    match (best, best_count) {
        (Some((_, candidate)), 1) => Some(candidate),
        _ => None,
    }
}

/// Ближайшая операция из `BUILTIN_OPS` (расстояние 1..=2, единственный
/// ближайший кандидат).
pub fn nearest_operation(target: &str) -> Option<String> {
    let names: Vec<&str> = BUILTIN_OPS.iter().map(|builtin| builtin.name).collect();
    nearest(&names, target).map(str::to_string)
}

/// Операция явной конверсии из `BUILTIN_OPS` для пары типов (если есть).
pub fn conversion_op(expected: &str, actual: &str) -> Option<&'static str> {
    let expected_ty = Ty::from_name(expected)?;
    let actual_ty = Ty::from_name(actual)?;
    let name: &'static str = match (actual_ty, expected_ty) {
        (Ty::F32, Ty::F64) => "f32.to_f64",
        (Ty::F32, Ty::I64) => "f32.to_i64",
        (Ty::F64, Ty::F32) => "f64.to_f32",
        (Ty::F64, Ty::I64) => "f64.to_i64",
        (Ty::I64, Ty::F32) => "i64.to_f32",
        (Ty::I64, Ty::F64) => "i64.to_f64",
        _ => return None,
    };
    // Источник истины — таблица sema: конверсия обязана быть в BUILTIN_OPS.
    BUILTIN_OPS
        .iter()
        .find(|builtin| builtin.name == name)
        .map(|builtin| builtin.name)
}

fn cli_usage_description(details: &BTreeMap<&'static str, String>) -> String {
    let reason = detail(details, "reason");
    let option = detail(details, "option");
    let argument = detail(details, "argument");
    let value = detail(details, "value");
    match reason {
        Some("unknown_option") => match option {
            Some(option) => format!(
                "Уберите или исправьте неизвестную опцию `{option}`: список опций — в `sandyc --help`."
            ),
            None => recommendation_for(DiagnosticCode::CliUsage, details),
        },
        Some("missing_value") => match option {
            Some(option) => {
                format!("Укажите значение для `{option}` (формат — в `sandyc --help`).")
            }
            None => recommendation_for(DiagnosticCode::CliUsage, details),
        },
        Some("invalid_value") => match (option, value) {
            (Some(option), Some(value)) => format!(
                "Исправьте значение `{value}` для `{option}`: допустимый диапазон/формат — в `sandyc --help`."
            ),
            _ => recommendation_for(DiagnosticCode::CliUsage, details),
        },
        Some("extra_argument") => match argument {
            Some(argument) => format!(
                "Передайте ровно один входной файл `.sl`: лишний аргумент `{argument}` уберите."
            ),
            None => recommendation_for(DiagnosticCode::CliUsage, details),
        },
        Some("missing_context") => {
            "Добавьте `--context` к `--token-budget` или уберите `--token-budget`.".into()
        }
        Some("missing_input") => {
            "Укажите входной файл `.sl` или одну из команд `--dump-spec`, `--dump-capabilities`, `--context`.".into()
        }
        _ => recommendation_for(DiagnosticCode::CliUsage, details),
    }
}

fn cli_conflict_description(details: &BTreeMap<&'static str, String>) -> String {
    match (detail(details, "flag"), detail(details, "conflicts_with")) {
        (Some(flag), Some(other)) => {
            format!("Уберите несовместимую комбинацию флагов `{flag}` и `{other}`.")
        }
        _ => recommendation_for(DiagnosticCode::CliConflict, details),
    }
}

fn io_description(details: &BTreeMap<&'static str, String>) -> String {
    match detail(details, "reason") {
        Some("too_large") => match detail(details, "limit") {
            Some(limit) => format!(
                "Файл превышает лимит {limit} байт: уменьшите исходник `.sl` (предел размера входа действует всегда)."
            ),
            None => recommendation_for(DiagnosticCode::Io, details),
        },
        Some("invalid_utf8") => {
            "Файл не является корректным UTF-8: перекодируйте исходник и повторите запуск."
                .to_string()
        }
        Some("not_found") => match detail(details, "path") {
            Some(path) => format!("Файл `{path}` не найден: проверьте путь к исходнику."),
            None => recommendation_for(DiagnosticCode::Io, details),
        },
        Some("permission_denied") => match detail(details, "path") {
            Some(path) => format!("Нет прав на чтение `{path}`: проверьте права доступа."),
            None => recommendation_for(DiagnosticCode::Io, details),
        },
        _ => match (detail(details, "operation"), detail(details, "path")) {
            (Some(operation), Some(path)) => {
                format!("Проверьте путь `{path}` и права доступа ({operation}) и повторите запуск.")
            }
            _ => recommendation_for(DiagnosticCode::Io, details),
        },
    }
}

fn syntax_description(details: &BTreeMap<&'static str, String>) -> String {
    if let Some(max_depth) = detail(details, "max_depth") {
        let depth = detail(details, "depth").unwrap_or("?");
        return format!(
            "Уменьшите вложенность до {max_depth} (сейчас {depth}): вынесите часть выражения в `let` или отдельную функцию."
        );
    }
    match (detail(details, "expected"), detail(details, "found")) {
        (Some(expected), Some(found)) => format!(
            "В позиции `{found}` ожидалась конструкция `{expected}`: исправьте синтаксис формы (каждая форма — `(...)`, альтернатива `if` — только `(else ...)`)."
        ),
        _ => recommendation_for(DiagnosticCode::ParseUnexpectedToken, details),
    }
}

fn type_mismatch_description(details: &BTreeMap<&'static str, String>) -> String {
    let expected = detail(details, "expected");
    let actual = detail(details, "actual");
    let conversion = expected
        .zip(actual)
        .and_then(|(expected, actual)| conversion_op(expected, actual));
    let hint = match conversion {
        Some(op) => format!("явная конверсия `{op}`"),
        None => "явная конверсия (если она есть для этой пары типов) или исправление типа".into(),
    };
    if let (Some(op), Some(exp), Some(act)) = (detail(details, "operation"), expected, actual) {
        let position = detail(details, "argument").unwrap_or("?");
        return format!(
            "Приведите аргумент {position} операции `{op}` к `{exp}` (получен `{act}`): {hint}."
        );
    }
    if let (Some(function), Some(exp), Some(act)) = (detail(details, "function"), expected, actual)
    {
        return format!(
            "Приведите аргумент функции `{function}` к `{exp}` (получен `{act}`): {hint}."
        );
    }
    if let (Some(exp), Some(act)) = (expected, actual) {
        let subject = match (detail(details, "context"), detail(details, "name")) {
            (Some(context), Some(name)) => format!("{context} `{name}`"),
            (Some(context), None) => context.to_string(),
            _ => "значение".to_string(),
        };
        return format!("Приведите {subject} к `{exp}` (получен `{act}`): {hint}.");
    }
    recommendation_for(DiagnosticCode::SemaTypeMismatch, details)
}

fn control_flow_description(details: &BTreeMap<&'static str, String>) -> String {
    match (
        detail(details, "after_line"),
        detail(details, "after_column"),
    ) {
        (Some(line), Some(column)) => format!(
            "Удалите недостижимый код после позиции {line}:{column} (выполнение уже завершено) или измените ветвление."
        ),
        _ => {
            "Уберите операторы после `ret`, `sys.exit` или расходящейся ветви `if`: код недостижим."
                .into()
        }
    }
}

fn inline_description(details: &BTreeMap<&'static str, String>) -> String {
    let function = detail(details, "function").unwrap_or("?");
    match detail(details, "reason") {
        Some("start_inline") => {
            "Уберите `inline` у `_start`: точка входа вызывается ядром, а не из кода.".into()
        }
        Some("reserved_function_name") => format!(
            "Переименуйте функцию `{function}`: префикс `__inl_` зарезервирован за встраиванием."
        ),
        Some("worker_inline") => {
            format!("Уберите `inline` у воркера `{function}`: `thread.spawn` берёт адрес функции.")
        }
        Some("while_condition") => {
            "Вынесите вызов `inline fn` из условия `while` в тело цикла.".into()
        }
        Some("multiple_returns") => format!(
            "Уберите `inline` у `{function}` или оставьте один `ret` последним оператором тела."
        ),
        Some("uses_alloc_aligned") => format!(
            "Уберите `inline` у `{function}`: `alloc_aligned` в inline-функции не допускается."
        ),
        Some("recursive") => {
            format!("Уберите `inline` у рекурсивной функции `{function}`: встраивание невозможно.")
        }
        _ => recommendation_for(DiagnosticCode::SemaInvalidInline, details),
    }
}

fn declaration_description(details: &BTreeMap<&'static str, String>) -> String {
    let function = detail(details, "function");
    let name = detail(details, "name");
    match detail(details, "reason") {
        Some("start_params") => {
            "Уберите параметры у `_start`: ядро передаёт argc/argv в стеке.".into()
        }
        Some("void_variable") => {
            "Уберите объявление переменной типа `void`/`!` или задайте конкретный тип.".into()
        }
        Some("reserved_variable_name") => match name {
            Some(name) => format!(
                "Переименуйте `{name}`: префиксы `__inl_` и `__vec_` зарезервированы компилятором."
            ),
            None => recommendation_for(DiagnosticCode::SemaInvalidDeclaration, details),
        },
        Some("param_void_type") => match name {
            Some(name) => format!("Задайте параметру `{name}` конкретный тип вместо `void`."),
            None => recommendation_for(DiagnosticCode::SemaInvalidDeclaration, details),
        },
        Some("too_many_params") => {
            "Сократите число параметров до лимита System V AMD64 (6 целых / 8 векторных): передайте базовый указатель.".into()
        }
        Some("empty_function_body") => match function {
            Some(function) => format!(
                "Добавьте тело функции `{function}` (для `void` достаточно `(ret)`)."
            ),
            None => recommendation_for(DiagnosticCode::SemaInvalidDeclaration, details),
        },
        Some("missing_return") => match function {
            Some(function) => format!(
                "Завершите функцию `{function}` оператором `ret` или расходящимся `sys.exit`."
            ),
            None => recommendation_for(DiagnosticCode::SemaInvalidDeclaration, details),
        },
        Some("empty_if") => {
            "Добавьте хотя бы одну ветвь/оператор в форму `if` (пустой блок недопустим).".into()
        }
        Some("empty_while") => {
            "Добавьте тело цикла `while` (пустой блок недопустим).".into()
        }
        Some("call_without_name") => {
            "Передайте имя функции первым аргументом `call`: `(call имя ...)`.".into()
        }
        Some("spawn_without_name") => {
            "Передайте имя функции-воркера первым аргументом `thread.spawn`: `(thread.spawn имя стек arg)`.".into()
        }
        Some("spawn_bad_worker") => {
            "Объявите воркер как `(fn имя ((arg ptr)) void ...)`.".into()
        }
        _ => recommendation_for(DiagnosticCode::SemaInvalidDeclaration, details),
    }
}

fn argument_description(details: &BTreeMap<&'static str, String>) -> String {
    match (
        detail(details, "operation"),
        detail(details, "argument"),
        detail(details, "expected"),
    ) {
        (Some(op), Some(position), Some(expected)) => {
            format!("Исправьте аргумент {position} операции `{op}`: требуется {expected}.")
        }
        _ => recommendation_for(DiagnosticCode::SemaInvalidArgument, details),
    }
}

fn toolchain_description(details: &BTreeMap<&'static str, String>) -> String {
    let tool = detail(details, "tool").unwrap_or("nasm/ld");
    let env = detail(details, "env").unwrap_or("SANDY_NASM/SANDY_LD");
    match detail(details, "reason") {
        Some("nonzero_exit") => format!(
            "Исправьте ошибки, которые `{tool}` вывел в `message`, и повторите сборку (путь к инструменту — {env})."
        ),
        Some("spawn_failed") => {
            format!("Проверьте путь к `{tool}` в {env} и права на исполнение бинарника.")
        }
        _ => format!("Установите `{tool}` или укажите путь к нему в `{env}` и повторите сборку."),
    }
}

fn build(
    kind: SuggestionKind,
    description: String,
    details: &BTreeMap<&'static str, String>,
) -> Suggestion {
    let reason = detail(details, "reason");
    let (safe, certainty) = match kind {
        SuggestionKind::FixInlineFunction => match reason {
            Some("start_inline")
            | Some("worker_inline")
            | Some("multiple_returns")
            | Some("uses_alloc_aligned")
            | Some("recursive") => (true, "certain"),
            _ => (false, "speculative"),
        },
        SuggestionKind::CheckCliArguments
        | SuggestionKind::CheckPath
        | SuggestionKind::CloseStringLiteral
        | SuggestionKind::DeclareName
        | SuggestionKind::AdjustArguments
        | SuggestionKind::FixControlFlow
        | SuggestionKind::FixArgument
        | SuggestionKind::CheckToolchain => (false, "certain"),
        _ => (false, "speculative"),
    };
    let example = match kind {
        SuggestionKind::FixTypeMismatch => detail(details, "expected")
            .zip(detail(details, "actual"))
            .and_then(|(expected, actual)| conversion_op(expected, actual))
            .map(|op| format!("({op} x)")),
        SuggestionKind::RenameName
        | SuggestionKind::UseKnownOperation
        | SuggestionKind::UseKnownType => detail(details, "did_you_mean").map(str::to_string),
        SuggestionKind::DeclareName => {
            match (detail(details, "namespace"), detail(details, "name")) {
                (Some("function"), Some("_start")) => {
                    Some("(fn _start () void (sys.exit 0))".to_string())
                }
                _ => None,
            }
        }
        _ => None,
    };
    // Страховка размера контракта (SPEC §9.1: description <= 300 байт).
    let description = truncate_chars(&description, 300);
    Suggestion {
        kind,
        description,
        safe,
        certainty,
        example,
    }
}

fn truncate_chars(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Главная функция: детерминированный список предложений для диагностики.
/// Всегда возвращает непустой вектор (в v3 — для всех 23 кодов).
pub fn suggestions_for(
    code: DiagnosticCode,
    details: &BTreeMap<&'static str, String>,
) -> Vec<Suggestion> {
    let operation = detail(details, "operation");
    let name = detail(details, "name");
    let function = detail(details, "function");
    let did = detail(details, "did_you_mean");

    let suggestion = match code {
        DiagnosticCode::CliUsage => build(
            SuggestionKind::CheckCliArguments,
            cli_usage_description(details),
            details,
        ),
        DiagnosticCode::CliConflict => build(
            SuggestionKind::CheckCliArguments,
            cli_conflict_description(details),
            details,
        ),
        DiagnosticCode::Io => build(SuggestionKind::CheckPath, io_description(details), details),
        DiagnosticCode::LexInvalidChar => build(
            SuggestionKind::RemoveInvalidChar,
            match detail(details, "character") {
                Some(ch) => format!(
                    "Удалите или замените недопустимый символ `{ch}`: вне строк и комментариев допустимы скобки, идентификаторы, числа и `;`-комментарии."
                ),
                None => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::LexInvalidNumber => build(
            SuggestionKind::FixNumberLiteral,
            match detail(details, "literal") {
                Some(literal) => format!(
                    "Исправьте числовой литерал `{literal}`: допустимы десятичные, `0x`/`0b` целые в диапазоне i64 и дробные вида `1.5`."
                ),
                None => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::LexUnterminatedString => build(
            SuggestionKind::CloseStringLiteral,
            match detail(details, "prefix") {
                Some(prefix) if !prefix.is_empty() => format!(
                    "Закройте строковый литерал (начало: `{prefix}`): добавьте закрывающую `\"`."
                ),
                _ => "Закройте строковый литерал: добавьте закрывающую `\"`.".into(),
            },
            details,
        ),
        DiagnosticCode::LexInvalidEscape => build(
            SuggestionKind::UseValidEscape,
            match detail(details, "escape") {
                Some(escape) => format!(
                    "Замените escape `{escape}` допустимым (`\\n`, `\\t`, `\\r`, `\\\\`, `\\\"`) согласно намерению."
                ),
                None => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::ParseUnexpectedToken | DiagnosticCode::ParseInvalidForm => build(
            SuggestionKind::FixSyntax,
            syntax_description(details),
            details,
        ),
        DiagnosticCode::ParseUnknownType => build(
            SuggestionKind::UseKnownType,
            match (detail(details, "type"), did) {
                (Some(ty), Some(candidate)) => {
                    format!("Замените неизвестный тип `{ty}` на `{candidate}`.")
                }
                (Some(ty), None) => format!(
                    "Замените неизвестный тип `{ty}` одним из: void, i64, u64, f32, f64, ptr, vec4i, vec4f, vec8f, vec4d."
                ),
                _ => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::SemaUnknownName => match (did, detail(details, "namespace"), name) {
            (Some(candidate), _, Some(name)) => build(
                SuggestionKind::RenameName,
                format!("Замените имя `{name}` на `{candidate}`: это ближайшее известное имя."),
                details,
            ),
            (None, Some("function"), Some(name)) if name == "_start" => build(
                SuggestionKind::DeclareName,
                "Добавьте точку входа `(fn _start () void (sys.exit 0))`: программа обязана содержать `_start`.".into(),
                details,
            ),
            (None, Some("function"), Some(name)) => build(
                SuggestionKind::DeclareName,
                format!(
                    "Объявите функцию `{name}` на верхнем уровне или исправьте имя в `call`/`thread.spawn`."
                ),
                details,
            ),
            (None, _, Some(name)) => build(
                SuggestionKind::DeclareName,
                format!(
                    "Объявите переменную `{name}` через `(let (имя тип) ...)` до первого использования."
                ),
                details,
            ),
            _ => build(
                SuggestionKind::DeclareName,
                recommendation_for(code, details),
                details,
            ),
        },
        DiagnosticCode::SemaDuplicateName => build(
            SuggestionKind::RenameDuplicate,
            match (name, detail(details, "first_line"), detail(details, "first_column")) {
                (Some(name), Some(line), Some(column)) => format!(
                    "Переименуйте повторное объявление `{name}` (первое — строка {line}, колонка {column})."
                ),
                (Some(name), _, _) => format!(
                    "Переименуйте повторное объявление `{name}`: в одной области имена должны быть уникальны, затенение запрещено."
                ),
                _ => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::SemaTypeMismatch => build(
            SuggestionKind::FixTypeMismatch,
            type_mismatch_description(details),
            details,
        ),
        DiagnosticCode::SemaArityMismatch => build(
            SuggestionKind::AdjustArguments,
            match (operation.or(function), detail(details, "expected"), detail(details, "actual")) {
                (Some(subject), Some(expected), Some(actual)) => format!(
                    "Измените число аргументов `{subject}`: нужно {expected}, сейчас {actual}."
                ),
                _ => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::SemaUnknownOperation => build(
            SuggestionKind::UseKnownOperation,
            match (operation, did) {
                (Some(op), Some(candidate)) => format!(
                    "Замените операцию `{op}` на `{candidate}` (ближайшая из `--dump-spec.operations`)."
                ),
                (Some(op), None) => format!(
                    "Замените операцию `{op}` существующей из `sandyc --dump-spec.operations`."
                ),
                _ => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::SemaUnsupportedInstruction => build(
            SuggestionKind::UseSupportedOperation,
            match detail(details, "feature") {
                Some("avx2") => format!(
                    "Замените `{}` допустимой на {} операцией: используйте 128-битные `vec4i`/`vec4f` или скалярные `i64`-операции.",
                    operation.unwrap_or("операцию"),
                    crate::target::active().microarch_display
                ),
                Some("fma") => format!(
                    "Замените `{}` отдельными умножением и сложением: FMA на {} запрещена.",
                    operation.unwrap_or("операцию"),
                    crate::target::active().microarch_display
                ),
                Some("bmi") => format!(
                    "Замените `{}` комбинацией `i64.shl`/`i64.shr`/`i64.sar` и масок: BMI1/BMI2 запрещены.",
                    operation.unwrap_or("операцию")
                ),
                Some("avx512") => format!(
                    "Замените `{}` операцией SSE/AVX 1.0 (`vec4i`/`vec8f`/`vec4d`): AVX-512 запрещён.",
                    operation.unwrap_or("операцию")
                ),
                _ => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::SemaInvalidControlFlow => build(
            SuggestionKind::FixControlFlow,
            control_flow_description(details),
            details,
        ),
        DiagnosticCode::SemaInvalidInline => {
            if detail(details, "reason") == Some("reserved_function_name") {
                let function = function.unwrap_or("?");
                build(
                    SuggestionKind::RenameName,
                    format!(
                        "Переименуйте функцию `{function}`: префикс `__inl_` зарезервирован за встраиванием."
                    ),
                    details,
                )
            } else {
                build(
                    SuggestionKind::FixInlineFunction,
                    inline_description(details),
                    details,
                )
            }
        }
        DiagnosticCode::SemaInvalidDeclaration => build(
            SuggestionKind::FixDeclaration,
            declaration_description(details),
            details,
        ),
        DiagnosticCode::SemaInvalidArgument => build(
            SuggestionKind::FixArgument,
            argument_description(details),
            details,
        ),
        DiagnosticCode::Codegen => build(
            SuggestionKind::InspectInternalError,
            match detail(details, "reason") {
                Some(reason) => format!(
                    "Внутренняя ошибка кодогенерации `{reason}`: упростите выражение или разбейте функцию; автоматического исправления нет."
                ),
                None => recommendation_for(code, details),
            },
            details,
        ),
        DiagnosticCode::ToolNotFound | DiagnosticCode::ToolFailed => build(
            SuggestionKind::CheckToolchain,
            toolchain_description(details),
            details,
        ),
    };
    vec![suggestion]
}

#[cfg(test)]
mod tests {
    use super::{
        KNOWN_TYPES, SuggestionKind, conversion_op, levenshtein, nearest, nearest_operation,
        suggestions_for,
    };
    use crate::diagnostic::DiagnosticCode;
    use std::collections::BTreeMap;

    #[test]
    fn kind_catalog_is_closed_and_unique() {
        assert_eq!(SuggestionKind::ALL.len(), 21);
        let mut names: Vec<&str> = SuggestionKind::ALL
            .iter()
            .map(|kind| kind.as_str())
            .collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn levenshtein_and_nearest_are_deterministic() {
        assert_eq!(levenshtein("i64.ad", "i64.add"), 1);
        assert_eq!(nearest(&["i64.add", "i64.sub"], "i64.ad"), Some("i64.add"));
        assert_eq!(nearest(&["aa", "bb"], "ab"), None, "ничья не выбирается");
        assert_eq!(
            nearest(&["i64.add"], "i64.add"),
            None,
            "точное совпадение не кандидат"
        );
        assert_eq!(
            nearest_operation("i64.rem"),
            Some("i64.rem".into()).filter(|_| false)
        );
        assert_eq!(nearest_operation("i64.mul").is_some(), true);
        assert_eq!(conversion_op("i64", "f64"), Some("f64.to_i64"));
        assert_eq!(conversion_op("ptr", "i64"), None);
        assert_eq!(KNOWN_TYPES.len(), 10);
    }

    #[test]
    fn every_code_gets_a_suggestion() {
        let empty = BTreeMap::new();
        for code in DiagnosticCode::ALL {
            let suggestions = suggestions_for(*code, &empty);
            assert_eq!(suggestions.len(), 1, "{}", code.as_str());
            let suggestion = &suggestions[0];
            assert!(!suggestion.description.is_empty());
            assert!(suggestion.description.len() <= 300);
            assert!(matches!(suggestion.certainty, "certain" | "speculative"));
            assert!(
                !suggestion.safe,
                "{}: пустые details не дают safe",
                code.as_str()
            );
        }
    }
}
