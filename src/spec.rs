//! Машинная спецификация языка (`sandyc --dump-spec`, схема 3) и построители
//! её секций для контекстной помощи (`src/context.rs`, этап 48).
//!
//! Единственный источник истины — Rust-структуры и перечисления компилятора
//! (`sema::BUILTIN_OPS`, `DiagnosticCode`, `OptimizationReason`, константы
//! лимитов). Экспорт не дублирует таблицы операций/кодов/причин и проверяется
//! тестами на согласованность с компилятором и `SPEC.md` (этап 47).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::ast::Ty;
use crate::codegen::MMAP_CAP;
use crate::diagnostic::{DiagnosticCode, escape_json, recommendation_for};
use crate::interp::{DEFAULT_MAX_STEPS, MAX_CALL_DEPTH};
use crate::limits::MAX_SOURCE_BYTES;
use crate::memory::MAX_MEMORY;
use crate::optnote::{OptimizationCategory, OptimizationReason};
use crate::parser::MAX_NESTING;
use crate::sema::{BUILTIN_OPS, BuiltinOp, MAX_INT_PARAMS, MAX_VEC_PARAMS};

pub const SPEC_VERSION: u32 = 5;
pub const REPORT_SCHEMA_VERSION: u32 = 3;

/// Дефолты CLI-инструментов модели (используются `slref`/`sldiff` и экспортом).
pub const DEFAULT_SLDIFF_MAX_STEPS: u64 = 5_000_000;
pub const DEFAULT_SLDIFF_TIMEOUT_MS: u64 = 5000;

/// Дефолты и диапазоны лимитов верификатора (`--llm --verify`, этап 50).
pub const VERIFY_COMPILE_TIMEOUT_MS_DEFAULT: u64 = 10_000;
pub const VERIFY_COMPILE_TIMEOUT_MS_MIN: u64 = 1;
pub const VERIFY_COMPILE_TIMEOUT_MS_MAX: u64 = 600_000;
pub const VERIFY_COMPILE_MEMORY_BYTES_DEFAULT: u64 = 536_870_912;
pub const VERIFY_MEMORY_BYTES_DEFAULT: u64 = 268_435_456;
pub const VERIFY_MEMORY_BYTES_MIN: u64 = 1;
pub const VERIFY_MEMORY_BYTES_MAX: u64 = 8_589_934_592;
pub const VERIFY_TIMEOUT_MS_DEFAULT: u64 = 5_000;
pub const VERIFY_TIMEOUT_MS_MIN: u64 = 1;
pub const VERIFY_TIMEOUT_MS_MAX: u64 = 600_000;
pub const VERIFY_MAX_STEPS_DEFAULT: u64 = 5_000_000;
pub const VERIFY_MAX_STEPS_MIN: u64 = 1;
pub const VERIFY_MAX_STEPS_MAX: u64 = 1_000_000_000;
pub const VERIFY_MAX_OUTPUT_BYTES_DEFAULT: u64 = 1_048_576;
pub const VERIFY_MAX_OUTPUT_BYTES_MIN: u64 = 1;
pub const VERIFY_MAX_OUTPUT_BYTES_MAX: u64 = 67_108_864;

/// Уровни эталонной модели и генератора (единый источник для `capabilities`
/// и отчёта верификации).
pub const MODEL_LEVELS: &[&str] = &["L1", "L2", "L3", "L4", "L5"];
pub const GENERATOR_LEVELS: &[&str] = &["L1", "L2", "L3", "L4", "L5", "L6"];

const TYPES: &[Ty] = &[
    Ty::Void,
    Ty::I64,
    Ty::U64,
    Ty::F32,
    Ty::F64,
    Ty::Ptr,
    Ty::Vec4i,
    Ty::Vec4f,
    Ty::Vec8f,
    Ty::Vec4d,
    Ty::Never,
];

/// Фиксированный словарь категорий операций (состав закреплён тестом).
pub const OP_CATEGORIES: &[&str] = &[
    "int",
    "float",
    "conversion",
    "vector",
    "memory",
    "atomic",
    "sync",
    "syscall",
    "string",
    "io",
    "time",
    "thread",
    "aes",
    "crc",
    "runtime",
];

const GRAMMAR_FORMS: &[(&str, &str, &str)] = &[
    (
        "fn",
        "(fn <имя> ((<параметр> <тип>)...) <тип_возврата> <stmt>*)",
        "определение функции",
    ),
    (
        "inline_fn",
        "(inline fn <имя> ((<параметр> <тип>)...) <тип_возврата> <stmt>*)",
        "встраиваемая функция; ограничения — в semantics",
    ),
    (
        "const",
        "(const <имя> <int-литерал>)",
        "целочисленная константа верхнего уровня; подставляется в выражения до sema",
    ),
    (
        "import",
        "(import \"<относительный путь>\")",
        "подключение файла верхнего уровня; путь относительно каталога файла, однократное включение",
    ),
    (
        "let",
        "(let (<имя> <тип>) <expr>)",
        "объявление локальной переменной; инициализатор обязателен",
    ),
    (
        "set",
        "(set <имя> <expr>)",
        "присваивание существующей переменной",
    ),
    (
        "ret",
        "(ret <expr>?)",
        "возврат из функции; в void-функции без выражения",
    ),
    (
        "if",
        "(if <expr> <stmt>* (else <stmt>*)?)",
        "ветвление; альтернатива пишется только как (else ...)",
    ),
    ("else", "(else <stmt>*)", "альтернативная ветвь if"),
    ("while", "(while <expr> <stmt>*)", "цикл с предусловием"),
    (
        "call",
        "(call <имя_функции> <expr>*)",
        "вызов пользовательской функции",
    ),
    (
        "op_call",
        "(<операция> <expr>*)",
        "вызов встроенной операции из operations",
    ),
];

const GRAMMAR_EXPRESSIONS: &[&str] = &["int", "float", "str", "ident", "call", "op_call"];

const GRAMMAR_RESERVED: &[&str] = &[
    "fn", "inline", "const", "import", "let", "set", "ret", "if", "else", "while", "call",
];

const GRAMMAR_ESCAPES: &[&str] = &["\\n", "\\t", "\\r", "\\\\", "\\\""];

const GRAMMAR_RESERVED_PREFIXES: &[&str] = &["__inl_", "__vec_"];

const SEMANTIC_RULES: &[(&str, &str, &str)] = &[
    (
        "entry_point",
        "обязательна (fn _start ((...)) void ...) без параметров и с типом возврата void",
        "E_SEMA_INVALID_DECLARATION,E_SEMA_TYPE_MISMATCH",
    ),
    (
        "unique_function_names",
        "имена функций уникальны",
        "E_SEMA_DUPLICATE_NAME",
    ),
    (
        "no_shadowing",
        "имена переменных уникальны в видимой области; if-ветки можно",
        "E_SEMA_DUPLICATE_NAME",
    ),
    (
        "const_literal_only",
        "значение const — целочисленный литерал; константы подставляются в выражения до sema",
        "E_PARSE_UNEXPECTED_TOKEN,E_SEMA_DUPLICATE_NAME",
    ),
    (
        "condition_type_i64",
        "условия if и while строго типа i64 (0 = ложь, иначе истина)",
        "E_SEMA_TYPE_MISMATCH",
    ),
    (
        "let_requires_initializer",
        "инициализатор let обязателен",
        "E_PARSE_UNEXPECTED_TOKEN",
    ),
    (
        "return_required",
        "функция с типом возврата != void заканчивается ret или расходящейся конструкцией",
        "E_SEMA_INVALID_DECLARATION",
    ),
    (
        "unreachable_code",
        "код после ret или sys.exit запрещён",
        "E_SEMA_INVALID_CONTROL_FLOW",
    ),
    (
        "inline_single_ret_last",
        "inline fn содержит ровно один ret — последним оператором тела",
        "E_SEMA_INVALID_INLINE",
    ),
    (
        "inline_not_recursive",
        "inline fn не может быть рекурсивной (прямо или через обычные функции)",
        "E_SEMA_INVALID_INLINE",
    ),
    (
        "inline_not_in_while_condition",
        "вызов inline fn недопустим в условии while",
        "E_SEMA_INVALID_INLINE",
    ),
    (
        "inline_not_start",
        "inline fn не может быть _start",
        "E_SEMA_INVALID_INLINE",
    ),
    (
        "inline_no_alloc_aligned",
        "alloc_aligned в inline fn запрещён (статический буфер на место вызова)",
        "E_SEMA_INVALID_INLINE",
    ),
    (
        "inline_not_thread_spawn",
        "inline fn нельзя передать в thread.spawn",
        "E_SEMA_INVALID_INLINE",
    ),
    (
        "reserved_prefixes",
        "имена с префиксами __inl_ и __vec_ зарезервированы",
        "E_SEMA_INVALID_DECLARATION",
    ),
    (
        "parameter_type",
        "параметр не может иметь тип void или !",
        "E_SEMA_INVALID_DECLARATION",
    ),
    (
        "abi_parameter_limits",
        "не более 6 целочисленных и не более 8 векторных/плавающих параметров (System V AMD64)",
        "E_SEMA_INVALID_DECLARATION",
    ),
    (
        "unknown_operation",
        "операция должна входить в operations",
        "E_SEMA_UNKNOWN_OPERATION",
    ),
    (
        "unsupported_instruction",
        "операции запрещённых для {target} наборов отвергаются",
        "E_SEMA_UNSUPPORTED_INSTRUCTION",
    ),
];

const TYPE_RULES: &[&str] = &[
    "неявных приведений нет: типы аргументов должны совпадать точно",
    "литерал Int >= 0 допустим там, где ожидается i64, u64 или ptr",
    "вещественный литерал без суффикса — f64, с суффиксом f32 — f32",
    "строковый литерал имеет тип ptr (UTF-8 в .rodata, длина — str.len)",
    "f32 без суффикса: f32 получается явной конверсией",
    "явные конверсии — только операции из conversions",
];

fn type_class(ty: Ty) -> &'static str {
    match ty {
        Ty::Void => "void",
        Ty::Never => "never",
        Ty::I64 | Ty::U64 | Ty::F32 | Ty::F64 => "scalar",
        Ty::Ptr => "pointer",
        Ty::Vec4i | Ty::Vec4f | Ty::Vec8f | Ty::Vec4d => "vector",
    }
}

/// Категория встроенной операции (по стабильному имени).
pub fn op_category(name: &str) -> &'static str {
    match name {
        "alloc_aligned" | "ptr.add" => "memory",
        "sse4.crc32_u64" => "crc",
        "cpu.pause" => "sync",
        "str.len" | "str.ptr" => "string",
        "time.now_ns" | "sys.clock_gettime" => "time",
        "thread.spawn" => "thread",
        "sys.exit" | "sys.argc" | "sys.argv" => "runtime",
        "sys.futex_wait" | "sys.futex_wake" => "sync",
        "i64.to_f32" | "i64.to_f64" | "f32.to_f64" | "f32.to_i64" | "f64.to_f32" | "f64.to_i64" => {
            "conversion"
        }
        _ if name.starts_with("aes.") => "aes",
        _ if name.starts_with("atomic.") => "atomic",
        _ if name.starts_with("avx.") || name.starts_with("sse.") => "vector",
        _ if name.starts_with("vec.") => "vector",
        _ if name.starts_with("load.") || name.starts_with("store.") => "memory",
        _ if name.starts_with("print.")
            || name.starts_with("sys.open")
            || name.starts_with("sys.close")
            || name.starts_with("sys.read")
            || name.starts_with("sys.write")
            || name.starts_with("sys.fstat")
            || name.starts_with("sys.getdents64") =>
        {
            "io"
        }
        _ if name.starts_with("sys.") => "syscall",
        _ if name.starts_with("i64.") => "int",
        _ if name.starts_with("f32.") || name.starts_with("f64.") => "float",
        _ => "unclassified",
    }
}

fn jstr(text: &str) -> String {
    format!("\"{}\"", escape_json(text))
}

fn json_str_array(items: &[&str]) -> String {
    let mut out = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(&jstr(item));
    }
    out.push(']');
    out
}

fn json_object_array(rows: &[(&str, &str, &str)]) -> String {
    let mut out = String::from("[");
    for (index, (name, syntax, description)) in rows.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"name\":{},\"syntax\":{},\"description\":{}}}",
            jstr(name),
            jstr(syntax),
            jstr(description)
        );
    }
    out.push(']');
    out
}

/// `target` из `--dump-spec` (поля — из профиля `src/target/sandybridge.rs`);
/// переиспользуется отчётом об оптимизациях (этап 57).
pub fn target_json() -> String {
    let target = crate::target::active();
    format!(
        "{{\"os\":{},\"arch\":{},\"microarchitecture\":{},\"features\":{},\"forbidden\":{}}}",
        jstr(target.os),
        jstr(target.arch),
        jstr(target.microarch),
        json_str_array(target.features),
        json_str_array(target.forbidden)
    )
}

/// `registers` из `--dump-spec` (этап 61, E61-02): пулы и ABI-классы профиля
/// цели (`target::active().registers`); `caller_saved`/`callee_saved`/
/// `scratch` — 64-битные имена GPR, `vec_scratch` — имена XMM/YMM.
pub fn registers_json() -> String {
    let registers = crate::target::active().registers;
    let gpr_names = |regs: &[crate::target::PhysReg]| -> Vec<&'static str> {
        regs.iter().map(|reg| reg.name64).collect()
    };
    let caller_saved = gpr_names(registers.caller_saved);
    let callee_saved = gpr_names(registers.callee_saved);
    let scratch = gpr_names(registers.scratch);
    format!(
        "{{\"gpr_pool\":{},\"vec_pool\":{},\"allocatable_gpr\":{},\"allocatable_vec\":{},\"caller_saved\":{},\"callee_saved\":{},\"scratch\":{},\"vec_scratch\":{}}}",
        registers.gpr_pool,
        registers.vec_pool,
        registers.allocatable_gpr(),
        registers.allocatable_vec(),
        json_str_array(&caller_saved),
        json_str_array(&callee_saved),
        json_str_array(&scratch),
        json_str_array(registers.vec_scratch)
    )
}

/// `types` из `--dump-spec` (11 типов в фиксированном порядке).
pub(crate) fn types_json() -> String {
    let mut out = String::from("[");
    for (index, ty) in TYPES.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"name\":\"{}\",\"class\":\"{}\",\"size\":{},\"internal\":{}}}",
            ty.name(),
            type_class(*ty),
            ty.size_bytes(),
            matches!(ty, Ty::Void | Ty::Never)
        );
    }
    out.push(']');
    out
}

/// Одна операция из `operations` (`name`, `params`, `result`, `category`).
///
/// Для переносимых `vec.*` (схема 4, E59-02) вместо конкретных типов
/// печатается параметрический вид: `T` — тип вектора (`type_arguments`),
/// `elem(T)` — его скалярный элемент.
pub(crate) fn operation_json(builtin: &BuiltinOp) -> String {
    if let Some(kind) = crate::vec::vec_op(builtin.name) {
        let mut out = String::new();
        let _ = write!(out, "{{\"name\":\"{}\",\"params\":[", builtin.name);
        for (index, param) in crate::vec::params_schema(kind).iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            let _ = write!(out, "\"{param}\"");
        }
        let type_arguments: Vec<&str> = crate::vec::ELEM_TYPES.iter().map(|t| t.name()).collect();
        let _ = write!(
            out,
            "],\"result\":\"{}\",\"category\":\"{}\",\"type_parameter\":\"T\",\"type_arguments\":{}}}",
            crate::vec::result_schema(kind),
            op_category(builtin.name),
            json_str_array(&type_arguments)
        );
        return out;
    }
    let mut out = String::new();
    let _ = write!(out, "{{\"name\":\"{}\",\"params\":[", builtin.name);
    for (param_index, param) in builtin.sig.params.iter().enumerate() {
        if param_index != 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", param.name());
    }
    let _ = write!(
        out,
        "],\"result\":\"{}\",\"category\":\"{}\"}}",
        builtin.sig.ret.name(),
        op_category(builtin.name)
    );
    out
}

/// Первые `n` операций `BUILTIN_OPS` (порядок — по имени, как в манифесте).
pub(crate) fn operations_json_prefix(n: usize) -> String {
    let mut out = String::from("[");
    for (index, builtin) in BUILTIN_OPS.iter().take(n).enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(&operation_json(builtin));
    }
    out.push(']');
    out
}

/// Полный массив `operations` (176 операций).
pub(crate) fn operations_json() -> String {
    operations_json_prefix(BUILTIN_OPS.len())
}

/// `diagnostic_codes` из `--dump-spec`.
pub(crate) fn diagnostic_codes_json() -> String {
    let mut out = String::from("[");
    for (index, code) in DiagnosticCode::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", code.as_str());
    }
    out.push(']');
    out
}

fn diagnostic_catalog_entry_json(code: DiagnosticCode) -> String {
    let empty = BTreeMap::new();
    let stages = diagnostic_stages(code);
    format!(
        "{{\"code\":\"{}\",\"kind\":\"{}\",\"severity\":\"{}\",\"stage\":\"{}\",\"recommendation\":\"{}\",\"stages\":{}}}",
        code.as_str(),
        code.kind().as_str(),
        code.severity().as_str(),
        code.stage().as_str(),
        escape_json(&recommendation_for(code, &empty)),
        json_str_array(&stages)
    )
}

/// Первые `n` записей `diagnostic_catalog` (порядок `DiagnosticCode::ALL`).
pub(crate) fn diagnostic_catalog_json_prefix(n: usize) -> String {
    let mut out = String::from("[");
    for (index, code) in DiagnosticCode::ALL.iter().take(n).enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(&diagnostic_catalog_entry_json(*code));
    }
    out.push(']');
    out
}

/// Полный массив `diagnostic_catalog` (23 записи).
pub(crate) fn diagnostic_catalog_json() -> String {
    diagnostic_catalog_json_prefix(DiagnosticCode::ALL.len())
}

fn grammar_json() -> String {
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"comment\":{},\"delimiters\":{},",
        jstr("; до конца строки"),
        json_str_array(&["любые пробельные символы", "(", ")", ";"])
    );
    let _ = write!(
        out,
        "\"identifier\":{},\"integer_literals\":{},\"float_literals\":{},\"string_literals\":{},\"escapes\":{},",
        jstr("символы A-Z a-z 0-9 _ . - ? ! * / % & | < > = +; первый символ — не цифра"),
        jstr("десятичные, 0x…/0X… (hex), 0b…/0B… (bin), необязательный знак +/-; значение i64"),
        jstr("токен с `.`/`e`/`E`; по умолчанию f64, суффикс `f32` даёт литерал f32"),
        jstr("в кавычках; допускаются переводы строк; escape — см. escapes"),
        json_str_array(GRAMMAR_ESCAPES)
    );
    let _ = write!(
        out,
        "\"program\":{},\"entry_point\":{},\"reserved\":{},\"reserved_prefixes\":{},",
        jstr(
            "(fn | const | import)* (определения функций, целочисленные константы и директивы импорта)"
        ),
        jstr("_start"),
        json_str_array(GRAMMAR_RESERVED),
        json_str_array(GRAMMAR_RESERVED_PREFIXES)
    );
    let _ = write!(
        out,
        "\"forms\":{},\"expressions\":{}",
        json_object_array(GRAMMAR_FORMS),
        json_str_array(GRAMMAR_EXPRESSIONS)
    );
    out.push('}');
    out
}

/// Компактный срез `grammar` для контекста: `entry_point`, `reserved`,
/// `reserved_prefixes`, `forms` (имя + `syntax`), `expressions`, `escapes`,
/// `comment`.
pub(crate) fn grammar_compact_json() -> String {
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"entry_point\":{},\"reserved\":{},\"reserved_prefixes\":{},\"forms\":{},\"expressions\":{},\"escapes\":{},\"comment\":{}",
        jstr("_start"),
        json_str_array(GRAMMAR_RESERVED),
        json_str_array(GRAMMAR_RESERVED_PREFIXES),
        compact_forms_json(),
        json_str_array(GRAMMAR_EXPRESSIONS),
        json_str_array(GRAMMAR_ESCAPES),
        jstr("; до конца строки")
    );
    out.push('}');
    out
}

fn compact_forms_json() -> String {
    let mut out = String::from("[");
    for (index, (name, syntax, _)) in GRAMMAR_FORMS.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"name\":{},\"syntax\":{}}}",
            jstr(name),
            jstr(syntax)
        );
    }
    out.push(']');
    out
}

fn semantic_rules_json() -> String {
    let rows: Vec<String> = SEMANTIC_RULES
        .iter()
        .map(|(id, requirement, codes)| {
            let code_list: Vec<&str> = codes.split(',').collect();
            let requirement =
                requirement.replace("{target}", crate::target::active().microarch_display);
            format!(
                "{{\"id\":{},\"requirement\":{},\"diagnostics\":{}}}",
                jstr(id),
                jstr(&requirement),
                json_str_array(&code_list)
            )
        })
        .collect();
    format!("[{}]", rows.join(","))
}

fn conversions_json() -> String {
    let conversions: Vec<&str> = BUILTIN_OPS
        .iter()
        .filter(|op| op_category(op.name) == "conversion")
        .map(|op| op.name)
        .collect();
    json_str_array(&conversions)
}

/// Срез `semantics` для контекста: `rules`, `type_rules`, `conversions`.
pub(crate) fn rules_slice_json() -> String {
    format!(
        "{{\"rules\":{},\"type_rules\":{},\"conversions\":{}}}",
        semantic_rules_json(),
        json_str_array(TYPE_RULES),
        conversions_json()
    )
}

fn semantics_json() -> String {
    format!(
        "{{\"rules\":{},\"implicit_conversions\":false,\"type_rules\":{},\"conversions\":{}}}",
        semantic_rules_json(),
        json_str_array(TYPE_RULES),
        conversions_json()
    )
}

pub(crate) fn memory_json() -> String {
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"model\":{},\"objects\":{},",
        jstr(
            "плоская адресная память без GC: статические буферы alloc_aligned, стек-кадры, mmap-отображения, argv"
        ),
        json_str_array(&[
            "alloc_aligned",
            "стек-кадры функций и потоков",
            "sys.mmap / sys.munmap",
            "sys.argv",
            "строковые литералы (.rodata)"
        ])
    );
    let _ = write!(
        out,
        "\"alloc_aligned\":{{\"alignment\":{},\"size_rule\":{},\"storage\":{}}},",
        jstr("степень двойки"),
        jstr("размер >= выравнивания"),
        jstr("статический .bss с выравниванием по границе")
    );
    let _ = write!(
        out,
        "\"atomic\":{{\"alignment_bytes\":8,\"checked_always\":true}},\"futex\":{{\"alignment_bytes\":4}},"
    );
    let _ = write!(
        out,
        "\"bounds_check\":{{\"flag\":{},\"violation\":{},\"panic_exit_code\":101,",
        jstr("--bounds-check"),
        jstr("PANIC в stderr и код 101")
    );
    let _ = write!(
        out,
        "\"checks\":{},\"not_checked\":{},\"mmap_table_entries\":{},\"mmap_partial_munmap\":{},\"argv\":{},\"disables\":{}}},",
        json_str_array(&[
            "попадание адреса в ЛЮБОЙ зарегистрированный диапазон",
            "буферы alloc_aligned",
            "строковые литералы",
            "argv: таблица указателей и диапазон строк",
            "живые mmap-отображения",
            "указатели в syscall-парах (write/read/fstat/getdents64/bind/connect/setsockopt/accept/futex/munmap)",
            "заголовок стека thread.spawn"
        ]),
        json_str_array(&[
            "объектная идентичность отсутствует: выход из буфера A в соседний B формально легален",
            "кадры стека",
            "C-строки без длины (sys.open)",
            "envp/auxv",
            "гонки данных, утечки и логические ошибки индексации"
        ]),
        MMAP_CAP,
        jstr("консервативно снимает запись целиком"),
        jstr(
            "точные диапазоны: таблица указателей [rsp0, rsp0+8*(argc+1)) и объединённый диапазон строк"
        ),
        json_str_array(&["автовекторизация", "cmov"])
    );
    let _ = write!(
        out,
        "\"full_memory_safety\":false,\"load_store_alignment\":{}",
        jstr(
            "компилятор не проверяет выравнивание обычных load/store; atomic.* требует кратности 8 всегда"
        )
    );
    out.push('}');
    out
}

pub(crate) fn limits_json() -> String {
    format!(
        "{{\"compiler\":{{\"source_bytes\":{MAX_SOURCE_BYTES},\"source_bytes_note\":{},\"nesting_depth\":{}}},\"abi\":{{\"max_integer_params\":{},\"max_vector_float_params\":{}}},\"runtime\":{{\"mmap_table_entries\":{},\"atomic_alignment_bytes\":8,\"futex_alignment_bytes\":4}},\"model\":{{\"slref_default_max_steps\":{},\"slref_max_call_depth\":{},\"sldiff_default_max_steps\":{},\"sldiff_default_timeout_ms\":{}}},\"verification\":{}}}",
        jstr("жёсткий лимит размера входного `.sl` (всегда, этап 50)"),
        MAX_NESTING,
        MAX_INT_PARAMS,
        MAX_VEC_PARAMS,
        MMAP_CAP,
        DEFAULT_MAX_STEPS,
        MAX_CALL_DEPTH,
        DEFAULT_SLDIFF_MAX_STEPS,
        DEFAULT_SLDIFF_TIMEOUT_MS,
        verification_limits_json()
    )
}

/// Объект `limits.verification` (дефолты верификатора этапа 50).
pub(crate) fn verification_limits_json() -> String {
    format!(
        "{{\"compile_timeout_ms\":{},\"compile_memory_bytes\":{},\"run_timeout_ms\":{},\"run_memory_bytes\":{},\"model_max_steps\":{},\"model_max_output_bytes\":{},\"model_memory_bytes\":{},\"source_bytes\":{}}}",
        VERIFY_COMPILE_TIMEOUT_MS_DEFAULT,
        VERIFY_COMPILE_MEMORY_BYTES_DEFAULT,
        VERIFY_TIMEOUT_MS_DEFAULT,
        VERIFY_MEMORY_BYTES_DEFAULT,
        VERIFY_MAX_STEPS_DEFAULT,
        VERIFY_MAX_OUTPUT_BYTES_DEFAULT,
        MAX_MEMORY,
        MAX_SOURCE_BYTES
    )
}

fn reason_meaning(reason: OptimizationReason) -> &'static str {
    match reason {
        OptimizationReason::AppliedElementwise => "цикл векторизован поэлементно",
        OptimizationReason::AppliedMasked => "цикл векторизован с ветвлениями через AVX-маски",
        OptimizationReason::AppliedReduction => "редукция сумм векторизована",
        OptimizationReason::UnsupportedLoopForm => "форма цикла не распознана",
        OptimizationReason::UnsupportedExpression => {
            "выражение/операция вне поддерживаемого подмножества"
        }
        OptimizationReason::PossibleAlias => "не доказана независимость load/store (алиасинг)",
        OptimizationReason::ConditionalStore => "запись в условной ветви (маска спекулятивна)",
        OptimizationReason::ConditionalLoad => "загрузка в условной ветви (спекулятивное чтение)",
        OptimizationReason::ExternalAccumulator => "внешний аккумулятор без --vec-reduce",
        OptimizationReason::FloatReassociationDisabled => {
            "редукция требует --vec-reduce (меняет округление IEEE)"
        }
        OptimizationReason::NotImplementedIntegerElementwise => {
            "целочисленный поэлементный цикл не векторизуется"
        }
        OptimizationReason::NotImplementedFloatToInt => "float→int в float-цикле не векторизуется",
    }
}

pub(crate) fn vectorization_json() -> String {
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"target_types\":{},\"loop_forms\":{},\"requirements\":{},\"disabled_by\":{},",
        json_str_array(&["f32", "f64"]),
        json_str_array(&["elementwise", "masked", "reduction"]),
        json_str_array(&[
            "только верхнеуровневый while в функции",
            "условие и инкремент — распознаваемый каркас индукции",
            "память только f32/f64, независимость load/store доказана",
            "ветвления допустимы только через AVX-маски без спекулятивных загрузок/записей",
            "редукции сумм требуют --vec-reduce (меняет порядок округления)"
        ]),
        json_str_array(&[
            "--no-vec",
            "--bounds-check",
            "--check (оптимизации не запускаются)"
        ])
    );
    let reasons: Vec<String> = OptimizationReason::ALL
        .iter()
        .map(|reason| {
            format!(
                "{{\"reason\":{},\"category\":{},\"meaning\":{}}}",
                jstr(reason.as_str()),
                jstr(reason.category().as_str()),
                jstr(reason_meaning(*reason))
            )
        })
        .collect();
    let _ = write!(out, "\"reasons\":[{}],", reasons.join(","));
    let _ = write!(
        out,
        "\"not_implemented\":{},\"float_reassociation\":{}",
        json_str_array(&[
            "not_implemented_integer_elementwise",
            "not_implemented_float_to_int"
        ]),
        jstr("--vec-reduce разрешает реассоциацию сумм f64/f32 и меняет порядок округления")
    );
    out.push('}');
    out
}

pub(crate) fn unsupported_json() -> String {
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"instruction_sets\":{},\"language\":{},\"vector_types\":{},\"function_rules\":{},\"ai_commands\":{}",
        json_str_array(crate::target::active().forbidden),
        json_str_array(&[
            "замыкания",
            "структуры",
            "generics",
            "массивы",
            "сборщик мусора",
            "неявные приведения типов",
            "warnings (диагностика только уровня error)"
        ]),
        json_str_array(&["256-битные целочисленные векторы (только float/double на ymm)"]),
        json_str_array(&[
            "рекурсия inline fn (обычные функции рекурсивны допустимы)",
            "inline fn в thread.spawn",
            "alloc_aligned в inline fn",
            "вызов inline fn в условии while"
        ]),
        json_str_array(&[])
    );
    out.push('}');
    out
}

/// `capabilities` из `--dump-spec` (с этапа 48 `context` и `dump_capabilities`
/// равны `true`; с этапа 53 `docs_ai` — `true`).
pub(crate) fn capabilities_json() -> String {
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"compile\":true,\"check\":true,\"asm_only\":true,\"dump_spec\":true,\"llm_json\":true,\"llm_dump_spec\":true,\"report_schema_version\":{},",
        REPORT_SCHEMA_VERSION
    );
    let _ = write!(
        out,
        "\"context\":true,\"verify\":true,\"opt_report\":true,\"explain\":true,\"dump_capabilities\":true,\"mcp\":true,\"docs_ai\":true,"
    );
    let _ = write!(
        out,
        "\"bounds_check\":true,\"auto_vectorization\":true,\"inline\":true"
    );
    let _ = write!(
        out,
        ",\"model_levels\":{},\"generator_levels\":{}",
        json_str_array(MODEL_LEVELS),
        json_str_array(GENERATOR_LEVELS)
    );
    out.push('}');
    out
}

fn optimization_categories_json() -> String {
    let mut out = String::from("[");
    for (index, category) in OptimizationCategory::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", category.as_str());
    }
    out.push(']');
    out
}

fn optimization_reasons_json() -> String {
    let mut out = String::from("[");
    for (index, reason) in OptimizationReason::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", escape_json(reason.as_str()));
    }
    out.push(']');
    out
}

fn optimization_catalog_json() -> String {
    let mut out = String::from("[");
    for (index, reason) in OptimizationReason::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"reason\":\"{}\",\"category\":\"{}\"}}",
            escape_json(reason.as_str()),
            reason.category().as_str()
        );
    }
    out.push(']');
    out
}

fn diagnostic_stages(code: DiagnosticCode) -> Vec<&'static str> {
    let mut stages = vec![code.stage().as_str()];
    if matches!(
        code,
        DiagnosticCode::ToolNotFound | DiagnosticCode::ToolFailed
    ) {
        stages.push("link");
    }
    stages
}

pub fn dump() -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "{{\"spec_version\":{SPEC_VERSION},\"report_schema_version\":{REPORT_SCHEMA_VERSION},\"language\":\"SandyLang\",\"compiler_version\":\"{}\",",
        env!("CARGO_PKG_VERSION")
    );
    let _ = write!(
        out,
        "\"target\":{},\"types\":{},\"operations\":{},\"diagnostic_codes\":{},\"diagnostic_catalog\":{},",
        target_json(),
        types_json(),
        operations_json(),
        diagnostic_codes_json(),
        diagnostic_catalog_json()
    );
    let _ = write!(
        out,
        "\"optimization_categories\":{},\"optimization_reasons\":{},\"optimization_catalog\":{},",
        optimization_categories_json(),
        optimization_reasons_json(),
        optimization_catalog_json()
    );
    let _ = write!(
        out,
        "\"grammar\":{},\"semantics\":{},\"memory\":{},\"limits\":{},\"vectorization\":{},\"unsupported\":{},\"capabilities\":{},\"registers\":{}",
        grammar_json(),
        semantics_json(),
        memory_json(),
        limits_json(),
        vectorization_json(),
        unsupported_json(),
        capabilities_json(),
        registers_json()
    );
    out.push('}');
    out
}
