use std::collections::BTreeMap;

use crate::ast::Span;
use crate::optnote::OptimizationNote;
use crate::suggestions::{Suggestion, suggestions_for};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Cli,
    Io,
    Lex,
    Parse,
    Sema,
    Codegen,
    Assemble,
    Link,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Cli => "cli",
            Stage::Io => "io",
            Stage::Lex => "lex",
            Stage::Parse => "parse",
            Stage::Sema => "sema",
            Stage::Codegen => "codegen",
            Stage::Assemble => "assemble",
            Stage::Link => "link",
        }
    }
}

/// Важность диагностики (этап 44). Пока только ошибки: предупреждения в
/// контракт не входят, но перечисление делает поле `severity` явным.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
}

impl Severity {
    pub const ALL: &'static [Severity] = &[Severity::Error];

    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
        }
    }
}

/// Семантический тип диагностики (этап 44): стабильная машинная категория,
/// не зависящая от текста сообщения и от конкретного кода.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    CliUsage,
    CliConflict,
    Io,
    Lexical,
    UnknownType,
    Syntax,
    UnknownName,
    DuplicateName,
    TypeMismatch,
    ArityMismatch,
    UnknownOperation,
    UnsupportedInstruction,
    InvalidControlFlow,
    InvalidInline,
    InvalidDeclaration,
    InvalidArgument,
    Codegen,
    ToolNotFound,
    ToolFailed,
}

impl DiagnosticKind {
    pub const ALL: &'static [DiagnosticKind] = &[
        DiagnosticKind::CliUsage,
        DiagnosticKind::CliConflict,
        DiagnosticKind::Io,
        DiagnosticKind::Lexical,
        DiagnosticKind::UnknownType,
        DiagnosticKind::Syntax,
        DiagnosticKind::UnknownName,
        DiagnosticKind::DuplicateName,
        DiagnosticKind::TypeMismatch,
        DiagnosticKind::ArityMismatch,
        DiagnosticKind::UnknownOperation,
        DiagnosticKind::UnsupportedInstruction,
        DiagnosticKind::InvalidControlFlow,
        DiagnosticKind::InvalidInline,
        DiagnosticKind::InvalidDeclaration,
        DiagnosticKind::InvalidArgument,
        DiagnosticKind::Codegen,
        DiagnosticKind::ToolNotFound,
        DiagnosticKind::ToolFailed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DiagnosticKind::CliUsage => "cli_usage",
            DiagnosticKind::CliConflict => "cli_conflict",
            DiagnosticKind::Io => "io",
            DiagnosticKind::Lexical => "lexical",
            DiagnosticKind::UnknownType => "unknown_type",
            DiagnosticKind::Syntax => "syntax",
            DiagnosticKind::UnknownName => "unknown_name",
            DiagnosticKind::DuplicateName => "duplicate_name",
            DiagnosticKind::TypeMismatch => "type_mismatch",
            DiagnosticKind::ArityMismatch => "arity_mismatch",
            DiagnosticKind::UnknownOperation => "unknown_operation",
            DiagnosticKind::UnsupportedInstruction => "unsupported_instruction",
            DiagnosticKind::InvalidControlFlow => "invalid_control_flow",
            DiagnosticKind::InvalidInline => "invalid_inline",
            DiagnosticKind::InvalidDeclaration => "invalid_declaration",
            DiagnosticKind::InvalidArgument => "invalid_argument",
            DiagnosticKind::Codegen => "codegen",
            DiagnosticKind::ToolNotFound => "tool_not_found",
            DiagnosticKind::ToolFailed => "tool_failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticCode {
    CliUsage,
    CliConflict,
    Io,
    LexInvalidChar,
    LexInvalidNumber,
    LexUnterminatedString,
    LexInvalidEscape,
    ParseUnexpectedToken,
    ParseUnknownType,
    ParseInvalidForm,
    SemaUnknownName,
    SemaDuplicateName,
    SemaTypeMismatch,
    SemaArityMismatch,
    SemaUnknownOperation,
    SemaUnsupportedInstruction,
    SemaInvalidControlFlow,
    SemaInvalidInline,
    SemaInvalidDeclaration,
    SemaInvalidArgument,
    Codegen,
    ToolNotFound,
    ToolFailed,
}

impl DiagnosticCode {
    pub const ALL: &'static [DiagnosticCode] = &[
        DiagnosticCode::CliUsage,
        DiagnosticCode::CliConflict,
        DiagnosticCode::Io,
        DiagnosticCode::LexInvalidChar,
        DiagnosticCode::LexInvalidNumber,
        DiagnosticCode::LexUnterminatedString,
        DiagnosticCode::LexInvalidEscape,
        DiagnosticCode::ParseUnexpectedToken,
        DiagnosticCode::ParseUnknownType,
        DiagnosticCode::ParseInvalidForm,
        DiagnosticCode::SemaUnknownName,
        DiagnosticCode::SemaDuplicateName,
        DiagnosticCode::SemaTypeMismatch,
        DiagnosticCode::SemaArityMismatch,
        DiagnosticCode::SemaUnknownOperation,
        DiagnosticCode::SemaUnsupportedInstruction,
        DiagnosticCode::SemaInvalidControlFlow,
        DiagnosticCode::SemaInvalidInline,
        DiagnosticCode::SemaInvalidDeclaration,
        DiagnosticCode::SemaInvalidArgument,
        DiagnosticCode::Codegen,
        DiagnosticCode::ToolNotFound,
        DiagnosticCode::ToolFailed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DiagnosticCode::CliUsage => "E_CLI_USAGE",
            DiagnosticCode::CliConflict => "E_CLI_CONFLICT",
            DiagnosticCode::Io => "E_IO",
            DiagnosticCode::LexInvalidChar => "E_LEX_INVALID_CHAR",
            DiagnosticCode::LexInvalidNumber => "E_LEX_INVALID_NUMBER",
            DiagnosticCode::LexUnterminatedString => "E_LEX_UNTERMINATED_STRING",
            DiagnosticCode::LexInvalidEscape => "E_LEX_INVALID_ESCAPE",
            DiagnosticCode::ParseUnexpectedToken => "E_PARSE_UNEXPECTED_TOKEN",
            DiagnosticCode::ParseUnknownType => "E_PARSE_UNKNOWN_TYPE",
            DiagnosticCode::ParseInvalidForm => "E_PARSE_INVALID_FORM",
            DiagnosticCode::SemaUnknownName => "E_SEMA_UNKNOWN_NAME",
            DiagnosticCode::SemaDuplicateName => "E_SEMA_DUPLICATE_NAME",
            DiagnosticCode::SemaTypeMismatch => "E_SEMA_TYPE_MISMATCH",
            DiagnosticCode::SemaArityMismatch => "E_SEMA_ARITY_MISMATCH",
            DiagnosticCode::SemaUnknownOperation => "E_SEMA_UNKNOWN_OPERATION",
            DiagnosticCode::SemaUnsupportedInstruction => "E_SEMA_UNSUPPORTED_INSTRUCTION",
            DiagnosticCode::SemaInvalidControlFlow => "E_SEMA_INVALID_CONTROL_FLOW",
            DiagnosticCode::SemaInvalidInline => "E_SEMA_INVALID_INLINE",
            DiagnosticCode::SemaInvalidDeclaration => "E_SEMA_INVALID_DECLARATION",
            DiagnosticCode::SemaInvalidArgument => "E_SEMA_INVALID_ARGUMENT",
            DiagnosticCode::Codegen => "E_CODEGEN",
            DiagnosticCode::ToolNotFound => "E_TOOL_NOT_FOUND",
            DiagnosticCode::ToolFailed => "E_TOOL_FAILED",
        }
    }

    /// Семантический тип диагностики (этап 44): каждый код отображается
    /// ровно в один `DiagnosticKind`.
    pub fn kind(self) -> DiagnosticKind {
        match self {
            DiagnosticCode::CliUsage => DiagnosticKind::CliUsage,
            DiagnosticCode::CliConflict => DiagnosticKind::CliConflict,
            DiagnosticCode::Io => DiagnosticKind::Io,
            DiagnosticCode::LexInvalidChar
            | DiagnosticCode::LexInvalidNumber
            | DiagnosticCode::LexUnterminatedString
            | DiagnosticCode::LexInvalidEscape => DiagnosticKind::Lexical,
            DiagnosticCode::ParseUnknownType => DiagnosticKind::UnknownType,
            DiagnosticCode::ParseUnexpectedToken | DiagnosticCode::ParseInvalidForm => {
                DiagnosticKind::Syntax
            }
            DiagnosticCode::SemaUnknownName => DiagnosticKind::UnknownName,
            DiagnosticCode::SemaDuplicateName => DiagnosticKind::DuplicateName,
            DiagnosticCode::SemaTypeMismatch => DiagnosticKind::TypeMismatch,
            DiagnosticCode::SemaArityMismatch => DiagnosticKind::ArityMismatch,
            DiagnosticCode::SemaUnknownOperation => DiagnosticKind::UnknownOperation,
            DiagnosticCode::SemaUnsupportedInstruction => DiagnosticKind::UnsupportedInstruction,
            DiagnosticCode::SemaInvalidControlFlow => DiagnosticKind::InvalidControlFlow,
            DiagnosticCode::SemaInvalidInline => DiagnosticKind::InvalidInline,
            DiagnosticCode::SemaInvalidDeclaration => DiagnosticKind::InvalidDeclaration,
            DiagnosticCode::SemaInvalidArgument => DiagnosticKind::InvalidArgument,
            DiagnosticCode::Codegen => DiagnosticKind::Codegen,
            DiagnosticCode::ToolNotFound => DiagnosticKind::ToolNotFound,
            DiagnosticCode::ToolFailed => DiagnosticKind::ToolFailed,
        }
    }

    /// Основная стадия кода для каталога `--dump-spec`. У `E_TOOL_*` в
    /// конкретном отчёте стадия уточняется (`assemble` для `nasm`, `link`
    /// для `ld`), поэтому в каталоге указана первая из них — `assemble`.
    pub fn stage(self) -> Stage {
        match self {
            DiagnosticCode::CliUsage | DiagnosticCode::CliConflict => Stage::Cli,
            DiagnosticCode::Io => Stage::Io,
            DiagnosticCode::LexInvalidChar
            | DiagnosticCode::LexInvalidNumber
            | DiagnosticCode::LexUnterminatedString
            | DiagnosticCode::LexInvalidEscape => Stage::Lex,
            DiagnosticCode::ParseUnexpectedToken
            | DiagnosticCode::ParseUnknownType
            | DiagnosticCode::ParseInvalidForm => Stage::Parse,
            DiagnosticCode::SemaUnknownName
            | DiagnosticCode::SemaDuplicateName
            | DiagnosticCode::SemaTypeMismatch
            | DiagnosticCode::SemaArityMismatch
            | DiagnosticCode::SemaUnknownOperation
            | DiagnosticCode::SemaUnsupportedInstruction
            | DiagnosticCode::SemaInvalidControlFlow
            | DiagnosticCode::SemaInvalidInline
            | DiagnosticCode::SemaInvalidDeclaration
            | DiagnosticCode::SemaInvalidArgument => Stage::Sema,
            DiagnosticCode::Codegen => Stage::Codegen,
            DiagnosticCode::ToolNotFound | DiagnosticCode::ToolFailed => Stage::Assemble,
        }
    }

    pub fn severity(self) -> Severity {
        Severity::Error
    }
}

fn detail<'a>(details: &'a BTreeMap<&'static str, String>, key: &str) -> Option<&'a str> {
    details.get(key).map(|value| value.as_str())
}

/// Детерминированная рекомендация по коду и структурированным `details`
/// (этап 44). Текст `message` не читается и не разбирается; для пустых
/// `details` возвращается базовая строка, совпадающая с `--dump-spec`.
pub fn recommendation_for(
    code: DiagnosticCode,
    details: &BTreeMap<&'static str, String>,
) -> String {
    let operation = detail(details, "operation");
    let expected = detail(details, "expected");
    let actual = detail(details, "actual");
    match code {
        DiagnosticCode::CliUsage => {
            "Проверьте аргументы командной строки (`sandyc --help`): нужен один входной файл `.sl` и известные опции.".into()
        }
        DiagnosticCode::CliConflict => {
            "Уберите несовместимые флаги: `--check` несовместим с `-S` и `-o`; `--dump-spec` — с входным файлом, `-o`, `-S`, `--check` и флагами оптимизаций; `--llm` — с `--diagnostics=text`.".into()
        }
        DiagnosticCode::Io => match detail(details, "reason") {
            Some("too_large") => match detail(details, "limit") {
                Some(limit) => format!(
                    "Файл больше лимита {limit} байт: уменьшите исходник `.sl` (жёсткий предел размера входа)."
                ),
                None => "Файл больше допустимого лимита: уменьшите исходник `.sl`.".into(),
            },
            Some("invalid_utf8") => {
                "Файл не является корректным UTF-8: перекодируйте исходник в UTF-8 и повторите запуск."
                    .into()
            }
            Some("not_found") => "Файл не найден: проверьте путь к исходнику.".into(),
            Some("permission_denied") => "Нет прав на чтение файла: проверьте права доступа.".into(),
            _ => "Проверьте путь и права доступа к файлу и повторите запуск.".into(),
        },
        DiagnosticCode::LexInvalidChar => match detail(details, "character") {
            Some(ch) => format!(
                "Удалите или замените недопустимый символ `{ch}`: вне строк и комментариев разрешены скобки, идентификаторы, числа и `;`-комментарии."
            ),
            None => "Удалите или замените недопустимый символ: вне строк и комментариев разрешены скобки, идентификаторы, числа и `;`-комментарии.".into(),
        },
        DiagnosticCode::LexInvalidNumber => match detail(details, "literal") {
            Some(lit) => format!(
                "Исправьте числовой литерал `{lit}`: допустимы десятичные, `0x`/`0b` целые в диапазоне i64 и дробные литералы вида `1.5`."
            ),
            None => "Исправьте числовой литерал: допустимы десятичные, `0x`/`0b` целые в диапазоне i64 и дробные литералы вида `1.5`.".into(),
        },
        DiagnosticCode::LexUnterminatedString => {
            "Закройте строковый литерал: после открывающей `\"` нужна закрывающая `\"`.".into()
        }
        DiagnosticCode::LexInvalidEscape => match detail(details, "escape") {
            Some(esc) => format!(
                "Неизвестная escape-последовательность `{esc}`: допустимы только \\n, \\t, \\r, \\\\ и \\\"."
            ),
            None => "Используйте только допустимые escape-последовательности: \\n, \\t, \\r, \\\\ и \\\".".into(),
        },
        DiagnosticCode::ParseUnexpectedToken => {
            "Проверьте синтаксис формы: каждая форма — вызов в скобках `(...)`; альтернатива `if` пишется только как `(else ...)`, а отдельный литерал или идентификатор должен быть частью формы (например, `(set x x)`).".into()
        }
        DiagnosticCode::ParseUnknownType => match detail(details, "type") {
            Some(ty) => format!(
                "Замените неизвестный тип `{ty}` на один из поддерживаемых: void, i64, u64, f32, f64, ptr, vec4i, vec4f, vec8f, vec4d."
            ),
            None => "Укажите один из поддерживаемых типов: void, i64, u64, f32, f64, ptr, vec4i, vec4f, vec8f, vec4d.".into(),
        },
        DiagnosticCode::ParseInvalidForm => {
            "Верхний уровень программы состоит из определений `(fn имя ((параметр тип) ...) тип_возврата операторы...)`; проверьте баланс скобок и ключевое слово `fn`.".into()
        }
        DiagnosticCode::SemaUnknownName => {
            let name = detail(details, "name");
            let namespace = detail(details, "namespace");
            match (namespace, name) {
                (Some("function"), Some("_start")) => {
                    "Добавьте точку входа `(fn _start () void ...)`: программа обязана содержать функцию `_start`.".into()
                }
                (Some("function"), Some(name)) => format!(
                    "Объявите функцию `{name}` на верхнем уровне или проверьте имя в `call`/`thread.spawn`."
                ),
                (Some("variable"), Some(name)) => format!(
                    "Объявите переменную `{name}` через `(let (имя тип) ...)` до первого использования или исправьте опечатку в имени."
                ),
                _ => "Проверьте имя: переменная должна быть объявлена через `let` или параметр до использования, функция — определена на верхнем уровне.".into(),
            }
        }
        DiagnosticCode::SemaDuplicateName => {
            let name = detail(details, "name");
            match (detail(details, "namespace"), name) {
                (Some("function"), Some(name)) => format!(
                    "Переименуйте функцию `{name}`: имена функций на верхнем уровне должны быть уникальны."
                ),
                (Some("variable"), Some(name)) => format!(
                    "Переименуйте `{name}`: повтор в одном блоке и затенение запрещены, в непересекающихся ветках if одинаковые имена допустимы."
                ),
                _ => "Сделайте все имена уникальными: функции на верхнем уровне и переменные внутри функции не могут объявляться повторно.".into(),
            }
        }
        DiagnosticCode::SemaTypeMismatch => {
            if let (Some(op), Some(exp), Some(act)) = (operation, expected, actual) {
                let position = detail(details, "argument").unwrap_or("?");
                format!(
                    "Исправьте аргумент {position} операции `{op}`: ожидается тип `{exp}`, получен `{act}`; неявных приведений в SandyLang нет."
                )
            } else if let Some(function) = detail(details, "function") {
                if let (Some(exp), Some(act)) = (expected, actual) {
                    if let Some(parameter) = detail(details, "parameter") {
                        let position = detail(details, "argument").unwrap_or("?");
                        format!(
                            "Исправьте аргумент {position} вызова функции `{function}` (параметр `{parameter}`): ожидается тип `{exp}`, получен `{act}`."
                        )
                    } else {
                        format!(
                            "Проверьте функцию `{function}`: ожидается тип `{exp}`, получен `{act}`; добавьте явную конверсию или измените тип."
                        )
                    }
                } else {
                    "Проверьте типы в объявлении и теле функции: SandyLang не делает неявных приведений; добавьте явную конверсию.".into()
                }
            } else if let (Some(exp), Some(act)) = (expected, actual) {
                let subject = match (detail(details, "context"), detail(details, "name")) {
                    (Some(context), Some(name)) => format!("{context} `{name}`"),
                    (Some(context), None) => context.to_string(),
                    _ => "значения".to_string(),
                };
                format!(
                    "Проверьте тип {subject}: ожидается `{exp}`, получен `{act}`; при необходимости добавьте явную конверсию."
                )
            } else {
                "Проверьте типы операндов: SandyLang не делает неявных приведений (кроме целого литерала >= 0 в позиции u64/ptr); добавьте явную конверсию или измените тип.".into()
            }
        }
        DiagnosticCode::SemaArityMismatch => {
            if let (Some(op), Some(exp), Some(act)) = (operation, expected, actual) {
                format!(
                    "Передайте ровно {exp} аргумент(ов) в `{op}`: сейчас передано {act}."
                )
            } else if let (Some(function), Some(exp), Some(act)) =
                (detail(details, "function"), expected, actual)
            {
                format!(
                    "Передайте ровно {exp} аргумент(ов) в вызов функции `{function}`: сейчас передано {act}."
                )
            } else {
                "Передайте ровно столько аргументов, сколько объявлено в сигнатуре операции или функции (см. `operations` в `sandyc --dump-spec`).".into()
            }
        }
        DiagnosticCode::SemaUnknownOperation => match operation {
            Some(op) => format!(
                "Замените операцию `{op}` на существующую из `operations` в `sandyc --dump-spec`; проверьте написание имени."
            ),
            None => "Проверьте написание имени операции по `operations` в `sandyc --dump-spec`; возможно, такой операции в языке нет.".into(),
        },
        DiagnosticCode::SemaUnsupportedInstruction => {
            let target = crate::target::active();
            let name = target.microarch_display;
            match detail(details, "feature") {
                Some("avx2") => format!(
                    "{name} не поддерживает AVX2: используйте SSE/AVX 1.0 (`vec4i`, `vec8f`, `vec4d`); 256-битные целочисленные операции запрещены."
                ),
                Some("fma") => format!(
                    "{name} не поддерживает FMA3/FMA4: разложите `a*b+c` на отдельные умножение и сложение."
                ),
                Some("bmi") => format!(
                    "{name} не поддерживает BMI1/BMI2: используйте `i64.shl`/`i64.shr`/`i64.sar` и явные маски."
                ),
                Some("avx512") => format!(
                    "{name} не поддерживает AVX-512: используйте 128/256-битные SSE/AVX-операции (`vec4i`, `vec8f`, `vec4d`)."
                ),
                _ => format!(
                    "Операция не поддерживается {name}: выберите допустимую из `operations` в `sandyc --dump-spec` (запрещены AVX2, FMA, BMI1/BMI2, AVX-512, VAES)."
                ),
            }
        }
        DiagnosticCode::SemaInvalidControlFlow => {
            "Уберите операторы после `ret`, `sys.exit` или расходящейся ветви `if`: код после точки завершения недостижим.".into()
        }
        DiagnosticCode::SemaInvalidInline => {
            "Соблюдайте правила `inline fn`: один `ret` последним оператором, без рекурсии и `alloc_aligned`; `_start` и воркер `thread.spawn` не могут быть `inline fn`; в условии `while` вызов `inline fn` запрещён.".into()
        }
        DiagnosticCode::SemaInvalidDeclaration => {
            "Проверьте объявление: `_start` не имеет параметров и возвращает `void`; функция с не-void типом должна заканчиваться на `ret`; тело не может быть пустым; допустимо не больше 6 целочисленных и 8 векторных параметров.".into()
        }
        DiagnosticCode::SemaInvalidArgument => match operation {
            Some(op) => {
                let position = detail(details, "argument").unwrap_or("?");
                format!(
                    "Исправьте аргумент {position} операции `{op}`: проверьте ограничения (`alloc_aligned` принимает только целые константы > 0, размер >= выравнивания, выравнивание — степень двойки; `str.*` и `print.str` — только строковый литерал)."
                )
            }
            None => "Проверьте аргументы операции: `alloc_aligned` принимает только целые константы > 0 (размер >= выравнивания, выравнивание — степень двойки), `str.*` и `print.str` — только строковый литерал.".into(),
        },
        DiagnosticCode::Codegen => {
            "Упростите выражение или разбейте функцию на несколько: исчерпан пул скретч-регистров (одновременно живых переменных и временных слишком много); режим спилинга включён — уменьшите глубину одного выражения.".into()
        }
        DiagnosticCode::ToolNotFound => match detail(details, "tool") {
            Some(tool) => {
                let env = if tool == "nasm" { "SANDY_NASM" } else { "SANDY_LD" };
                format!(
                    "Установите инструмент `{tool}` или укажите путь к нему в переменной окружения {env}."
                )
            }
            None => "Установите `nasm` и `ld` (binutils) или укажите пути к ним в SANDY_NASM и SANDY_LD.".into(),
        },
        DiagnosticCode::ToolFailed => match detail(details, "tool") {
            Some(tool) => match detail(details, "exit_code") {
                Some(exit_code) => format!(
                    "Инструмент `{tool}` завершился с кодом {exit_code}: исправьте ошибку по его выводу в `message` и повторите сборку."
                ),
                None => format!(
                    "Не удалось запустить `{tool}`: проверьте путь в SANDY_NASM/SANDY_LD и права на исполнение."
                ),
            },
            None => "Проверьте вывод инструмента (`nasm`/`ld`) в `message`, исправьте ошибку и повторите сборку.".into(),
        },
    }
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub code: DiagnosticCode,
    pub stage: Stage,
    pub span: Option<Span>,
    pub message: String,
    pub details: BTreeMap<&'static str, String>,
}

impl Diagnostic {
    pub fn new(
        code: DiagnosticCode,
        stage: Stage,
        span: Option<Span>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            stage,
            span,
            message: message.into(),
            details: BTreeMap::new(),
        }
    }

    pub fn source(
        code: DiagnosticCode,
        stage: Stage,
        span: Span,
        message: impl Into<String>,
    ) -> Self {
        Self::new(code, stage, Some(span), message)
    }

    pub fn with_detail(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.details.insert(key, value.into());
        self
    }

    pub fn kind(&self) -> DiagnosticKind {
        self.code.kind()
    }

    pub fn severity(&self) -> Severity {
        self.code.severity()
    }

    pub fn recommendation(&self) -> String {
        recommendation_for(self.code, &self.details)
    }

    pub fn suggestions(&self) -> Vec<Suggestion> {
        suggestions_for(self.code, &self.details)
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.span {
            Some(span) => write!(f, "{} (позиция {})", self.message, span),
            None => f.write_str(&self.message),
        }
    }
}

pub fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{00}'..='\u{1f}' => {
                use std::fmt::Write as _;
                write!(out, "\\u{:04x}", c as u32).expect("запись в String");
            }
            _ => out.push(c),
        }
    }
    out
}

pub fn render_span(span: Option<Span>) -> String {
    match span {
        Some(span) => format!("{{\"line\":{},\"column\":{}}}", span.line, span.col),
        None => "null".into(),
    }
}

fn render_suggestions(suggestions: &[Suggestion]) -> String {
    suggestions
        .iter()
        .map(|suggestion| {
            let example = match &suggestion.example {
                Some(example) => format!("\"{}\"", escape_json(example)),
                None => "null".into(),
            };
            format!(
                "{{\"kind\":\"{}\",\"description\":\"{}\",\"safe\":{},\"certainty\":\"{}\",\"example\":{}}}",
                suggestion.kind.as_str(),
                escape_json(&suggestion.description),
                suggestion.safe,
                suggestion.certainty,
                example
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn render_diagnostic(diagnostic: &Diagnostic) -> String {
    let details = diagnostic
        .details
        .iter()
        .map(|(key, value)| format!("\"{}\":\"{}\"", key, escape_json(value)))
        .collect::<Vec<_>>()
        .join(",");
    let suggestions = render_suggestions(&diagnostic.suggestions());
    format!(
        "{{\"code\":\"{}\",\"kind\":\"{}\",\"severity\":\"{}\",\"stage\":\"{}\",\"message\":\"{}\",\"span\":{},\"details\":{{{}}},\"recommendation\":\"{}\",\"suggestions\":[{}]}}",
        diagnostic.code.as_str(),
        diagnostic.kind().as_str(),
        diagnostic.severity().as_str(),
        diagnostic.stage.as_str(),
        escape_json(&diagnostic.message),
        render_span(diagnostic.span),
        details,
        escape_json(&diagnostic.recommendation()),
        suggestions
    )
}

/// Массив диагностик схемы 3 (без внешних `[` `]`): переиспользуется отчётом
/// сборки и контекстом этапа 48, формат полей не меняется.
pub fn render_diagnostics(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(render_diagnostic)
        .collect::<Vec<_>>()
        .join(",")
}

pub fn render_report(
    file: &str,
    artifact: Option<&str>,
    diagnostics: &[Diagnostic],
    optimizations: &[OptimizationNote],
) -> String {
    let diagnostics = render_diagnostics(diagnostics);
    let optimizations = optimizations
        .iter()
        .map(|note| {
            format!(
                "{{\"function\":\"{}\",\"span\":{},\"loop_span\":{},\"pass\":\"{}\",\"status\":\"{}\",\"reason\":\"{}\",\"category\":\"{}\"}}",
                escape_json(&note.function),
                render_span(Some(note.span)),
                render_span(Some(note.loop_span)),
                note.pass,
                note.status.as_str(),
                note.reason.as_str(),
                note.category().as_str()
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"schema_version\":3,\"status\":\"{}\",\"file\":\"{}\",\"artifact\":{},\"diagnostics\":[{}],\"optimizations\":[{}]}}",
        if diagnostics.is_empty() {
            "ok"
        } else {
            "error"
        },
        escape_json(file),
        artifact.map_or_else(
            || "null".into(),
            |path| format!("\"{}\"", escape_json(path))
        ),
        diagnostics,
        optimizations
    )
}

#[cfg(test)]
mod tests {
    use super::{
        DiagnosticCode, DiagnosticKind, Severity, escape_json, recommendation_for, render_report,
    };
    use std::collections::BTreeMap;

    #[test]
    fn json_escapes_controls_and_unicode() {
        assert_eq!(
            escape_json("привет \"x\" \\\n\r\t\u{0}\u{1f}"),
            "привет \\\"x\\\" \\\\\\n\\r\\t\\u0000\\u001f"
        );
    }

    #[test]
    fn every_code_has_kind_severity_and_recommendation() {
        assert_eq!(DiagnosticCode::ALL.len(), 23);
        assert_eq!(DiagnosticKind::ALL.len(), 19);
        assert_eq!(Severity::ALL, &[Severity::Error]);
        let empty = BTreeMap::new();
        for code in DiagnosticCode::ALL {
            assert_eq!(code.severity(), Severity::Error);
            assert_eq!(code.severity().as_str(), "error");
            assert_eq!(code.kind().as_str(), code.kind().as_str());
            let recommendation = recommendation_for(*code, &empty);
            assert!(
                !recommendation.trim().is_empty(),
                "пустая рекомендация для {}",
                code.as_str()
            );
            assert_eq!(code.kind().as_str().is_empty(), false);
        }
        // Все 19 семантических типов достижимы ровно одним или более кодом.
        for kind in DiagnosticKind::ALL {
            assert!(
                DiagnosticCode::ALL.iter().any(|code| code.kind() == *kind),
                "тип {} не отображён ни на один код",
                kind.as_str()
            );
        }
    }

    #[test]
    fn recommendation_uses_details_not_message() {
        let mut details = BTreeMap::new();
        details.insert("operation", "i64.add".to_string());
        details.insert("argument", "2".to_string());
        details.insert("expected", "i64".to_string());
        details.insert("actual", "vec8f".to_string());
        let builtin = recommendation_for(DiagnosticCode::SemaTypeMismatch, &details);
        assert!(builtin.contains("i64.add"));
        assert!(builtin.contains("vec8f"));
        assert!(builtin.contains("аргумент 2"));

        let mut details = BTreeMap::new();
        details.insert("function", "foo".to_string());
        details.insert("parameter", "x".to_string());
        details.insert("argument", "1".to_string());
        details.insert("expected", "f64".to_string());
        details.insert("actual", "i64".to_string());
        let user = recommendation_for(DiagnosticCode::SemaTypeMismatch, &details);
        assert!(user.contains("foo"));
        assert!(user.contains("f64"));
        assert_ne!(builtin, user);

        let mut details = BTreeMap::new();
        details.insert("feature", "avx2".to_string());
        let unsupported = recommendation_for(DiagnosticCode::SemaUnsupportedInstruction, &details);
        assert!(unsupported.contains(crate::target::active().microarch_display));
        assert!(unsupported.contains("AVX2"));
    }

    #[test]
    fn report_v3_field_order_and_recommendation_escaping() {
        let diagnostic = super::Diagnostic::new(
            DiagnosticCode::Io,
            super::Stage::Io,
            None,
            "не удалось \"прочитать\" файл",
        );
        let report = render_report("prog\"s.sl", None, &[diagnostic], &[]);
        let prefix = "{\"schema_version\":3,\"status\":\"error\",\"file\":\"prog\\\"s.sl\",\"artifact\":null,\"diagnostics\":[{\"code\":\"E_IO\",\"kind\":\"io\",\"severity\":\"error\",\"stage\":\"io\",\"message\":\"не удалось \\\"прочитать\\\" файл\",\"span\":null,\"details\":{},\"recommendation\":\"";
        assert!(report.starts_with(prefix), "{report}");
        assert!(
            report.contains("\"recommendation\":\"Проверьте путь и права доступа к файлу и повторите запуск.\",\"suggestions\":[{\"kind\":\"check_path\""),
            "{report}"
        );
    }
}
