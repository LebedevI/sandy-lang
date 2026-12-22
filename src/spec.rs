//! Машинная спецификация языка (`sandyc --dump-spec`, схема 3).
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
use crate::parser::MAX_NESTING;
use crate::sema::{BUILTIN_OPS, MAX_INT_PARAMS, MAX_VEC_PARAMS};
use crate::vectorize::{OptimizationCategory, OptimizationReason};

pub const SPEC_VERSION: u32 = 3;
pub const REPORT_SCHEMA_VERSION: u32 = 2;

/// Дефолты CLI-инструментов модели (используются `slref`/`sldiff` и экспортом).
pub const DEFAULT_SLDIFF_MAX_STEPS: u64 = 5_000_000;
pub const DEFAULT_SLDIFF_TIMEOUT_MS: u64 = 5000;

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

fn grammar_json() -> String {
    const FORMS: &[(&str, &str, &str)] = &[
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
    const EXPRESSIONS: &[&str] = &["int", "float", "str", "ident", "call", "op_call"];
    const RESERVED: &[&str] = &[
        "fn", "inline", "let", "set", "ret", "if", "else", "while", "call",
    ];
    const ESCAPES: &[&str] = &["\\n", "\\t", "\\r", "\\\\", "\\\""];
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
        jstr("токен с `.` или `e`/`E`; всегда f64"),
        jstr("в кавычках; допускаются переводы строк; escape — см. escapes"),
        json_str_array(ESCAPES)
    );
    let _ = write!(
        out,
        "\"program\":{},\"entry_point\":{},\"reserved\":{},\"reserved_prefixes\":{},",
        jstr("fn+ (тело программы — последовательность определений функций)"),
        jstr("_start"),
        json_str_array(RESERVED),
        json_str_array(&["__inl_", "__vec_"])
    );
    let _ = write!(
        out,
        "\"forms\":{},\"expressions\":{}",
        json_object_array(FORMS),
        json_str_array(EXPRESSIONS)
    );
    out.push('}');
    out
}

fn semantics_json() -> String {
    const RULES: &[(&str, &str, &str)] = &[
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
            "имена переменных внутри функции уникальны; затенение запрещено",
            "E_SEMA_DUPLICATE_NAME",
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
            "операции запрещённых для Sandy Bridge наборов отвергаются",
            "E_SEMA_UNSUPPORTED_INSTRUCTION",
        ),
    ];
    let conversions: Vec<&str> = BUILTIN_OPS
        .iter()
        .filter(|op| op_category(op.name) == "conversion")
        .map(|op| op.name)
        .collect();
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"rules\":[{}]",
        RULES
            .iter()
            .map(|(id, requirement, codes)| {
                let code_list: Vec<&str> = codes.split(',').collect();
                format!(
                    "{{\"id\":{},\"requirement\":{},\"diagnostics\":{}}}",
                    jstr(id),
                    jstr(requirement),
                    json_str_array(&code_list)
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    );
    let _ = write!(
        out,
        ",\"implicit_conversions\":false,\"type_rules\":{},\"conversions\":{}",
        json_str_array(&[
            "неявных приведений нет: типы аргументов должны совпадать точно",
            "литерал Int >= 0 допустим там, где ожидается i64, u64 или ptr",
            "вещественный литерал всегда f64",
            "строковый литерал имеет тип ptr (UTF-8 в .rodata, длина — str.len)",
            "f32-литерала нет: f32 получается явной конверсией",
            "явные конверсии — только операции из conversions",
        ]),
        json_str_array(&conversions)
    );
    out.push('}');
    out
}

fn memory_json() -> String {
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

fn limits_json() -> String {
    format!(
        "{{\"compiler\":{{\"source_bytes\":null,\"source_bytes_note\":{},\"nesting_depth\":{}}},\"abi\":{{\"max_integer_params\":{},\"max_vector_float_params\":{}}},\"runtime\":{{\"mmap_table_entries\":{},\"atomic_alignment_bytes\":8,\"futex_alignment_bytes\":4}},\"model\":{{\"slref_default_max_steps\":{},\"slref_max_call_depth\":{},\"sldiff_default_max_steps\":{},\"sldiff_default_timeout_ms\":{}}}}}",
        jstr("не ограничен компилятором (пробел A46-04, этап 50)"),
        MAX_NESTING,
        MAX_INT_PARAMS,
        MAX_VEC_PARAMS,
        MMAP_CAP,
        DEFAULT_MAX_STEPS,
        MAX_CALL_DEPTH,
        DEFAULT_SLDIFF_MAX_STEPS,
        DEFAULT_SLDIFF_TIMEOUT_MS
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

fn vectorization_json() -> String {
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

fn unsupported_json() -> String {
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"instruction_sets\":{},\"language\":{},\"vector_types\":{},\"function_rules\":{},\"ai_commands\":{}",
        json_str_array(&["AVX2", "FMA", "BMI1", "BMI2", "AVX-512", "VAES"]),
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
        json_str_array(&[
            "--context (этап 48)",
            "--dump-capabilities (этап 48)",
            "--verify (этап 50)",
            "--explain (этап 51)",
            "MCP-сервер (этап 52)",
            "docs/ai/* (этап 53)"
        ])
    );
    out.push('}');
    out
}

fn capabilities_json() -> String {
    let mut out = String::new();
    out.push('{');
    let _ = write!(
        out,
        "\"compile\":true,\"check\":true,\"asm_only\":true,\"dump_spec\":true,\"llm_json\":true,\"llm_dump_spec\":true,\"report_schema_version\":{},",
        REPORT_SCHEMA_VERSION
    );
    let _ = write!(
        out,
        "\"context\":false,\"verify\":false,\"explain\":false,\"dump_capabilities\":false,\"mcp\":false,\"docs_ai\":false,"
    );
    let _ = write!(
        out,
        "\"bounds_check\":true,\"auto_vectorization\":true,\"inline\":true,"
    );
    let _ = write!(
        out,
        "\"model_levels\":{},\"generator_levels\":{}",
        json_str_array(&["L1", "L2", "L3", "L4", "L5"]),
        json_str_array(&["L1", "L2", "L3", "L4", "L5", "L6"])
    );
    out.push('}');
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
    out.push_str("\"target\":{\"os\":\"linux\",\"arch\":\"x86_64\",\"microarchitecture\":\"sandybridge\",\"features\":[\"x86-64-v2\",\"AVX\",\"SSE4.2\",\"AES-NI\",\"PCLMULQDQ\",\"POPCNT\"],\"forbidden\":[\"AVX2\",\"FMA\",\"BMI1\",\"BMI2\",\"AVX-512\",\"VAES\"]},");
    out.push_str("\"types\":[");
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
    out.push_str("],\"operations\":[");
    for (index, builtin) in BUILTIN_OPS.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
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
    }
    out.push_str("],\"diagnostic_codes\":[");
    for (index, code) in DiagnosticCode::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", code.as_str());
    }
    out.push_str("],\"diagnostic_catalog\":[");
    let empty = BTreeMap::new();
    for (index, code) in DiagnosticCode::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let stages = diagnostic_stages(*code);
        let _ = write!(
            out,
            "{{\"code\":\"{}\",\"kind\":\"{}\",\"severity\":\"{}\",\"stage\":\"{}\",\"recommendation\":\"{}\",\"stages\":{}}}",
            code.as_str(),
            code.kind().as_str(),
            code.severity().as_str(),
            code.stage().as_str(),
            escape_json(&recommendation_for(*code, &empty)),
            json_str_array(&stages)
        );
    }
    out.push_str("],\"optimization_categories\":[");
    for (index, category) in OptimizationCategory::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", category.as_str());
    }
    out.push_str("],\"optimization_reasons\":[");
    for (index, reason) in OptimizationReason::ALL.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", escape_json(reason.as_str()));
    }
    out.push_str("],\"optimization_catalog\":[");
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
    out.push_str("],");
    let _ = write!(
        out,
        "\"grammar\":{},\"semantics\":{},\"memory\":{},\"limits\":{},\"vectorization\":{},\"unsupported\":{},\"capabilities\":{}",
        grammar_json(),
        semantics_json(),
        memory_json(),
        limits_json(),
        vectorization_json(),
        unsupported_json(),
        capabilities_json()
    );
    out.push('}');
    out
}
