//! Контекстная помощь для LLM (этап 48): ответ `sandyc --context` (схема 1)
//! и `sandyc --dump-capabilities` (схема 1).
//!
//! Контекст строится только из данных компилятора (`spec`/`sema`/`lexer`/
//! `parser`/`ast`/`diagnostic`) и не влияет на обычную компиляцию: артефакты
//! не создаются, `nasm`/`ld` не запускаются. Вывод детерминирован; размер
//! ограничивается бюджетом токенов по формуле `ceil(len_utf8(JSON) / 4)` с
//! фиксированным порядком усечения разделов.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use crate::ast::{Expr, Program, Span, Stmt};
use crate::diagnostic::{Diagnostic, DiagnosticCode, escape_json, render_diagnostics};
use crate::frontend;
use crate::sema::{BUILTIN_OPS, check};
use crate::spec;

/// Версия схемы ответов `--context` и `--dump-capabilities`.
pub const SCHEMA_VERSION: u32 = 1;
/// Бюджет токенов по умолчанию для `--context`.
pub const DEFAULT_TOKEN_BUDGET: u64 = 4000;
/// Минимальный допустимый бюджет токенов.
pub const MIN_TOKEN_BUDGET: u64 = 256;
/// Максимальный допустимый бюджет токенов.
pub const MAX_TOKEN_BUDGET: u64 = 200_000;

/// Компактный проверяемый пример для секции `context.examples`.
pub struct Example {
    pub name: &'static str,
    pub description: &'static str,
    pub source: &'static str,
    pub expected_exit: i64,
}

/// Встроенные примеры: каждый компилируется (`--llm --check`, код 0) и
/// исполняется с указанным кодом возврата (`tests/e2e_stage48.rs`).
pub static EXAMPLES: &[Example] = &[
    Example {
        name: "exit_42",
        description: "минимальная программа: _start и sys.exit, код возврата 42",
        source: "(fn _start () void\n  (sys.exit 42))\n",
        expected_exit: 42,
    },
    Example {
        name: "while_sum",
        description: "цикл while и целочисленная арифметика: сумма 0..9 = 45",
        source: "(fn _start () void\n  (let (i i64) 0)\n  (let (sum i64) 0)\n  (while (i64.lt i 10)\n    (set sum (i64.add sum i))\n    (set i (i64.add i 1)))\n  (sys.exit sum))\n",
        expected_exit: 45,
    },
    Example {
        name: "function_call",
        description: "функция с параметрами и вызов (call ...): 40 + 2 = 42",
        source: "(fn add ((a i64) (b i64)) i64\n  (ret (i64.add a b)))\n(fn _start () void\n  (sys.exit (call add 40 2)))\n",
        expected_exit: 42,
    },
    Example {
        name: "memory_roundtrip",
        description: "память: alloc_aligned 64x64, store.i64 и load.i64, код возврата 42",
        source: "(fn _start () void\n  (let (p ptr) (alloc_aligned 64 64))\n  (store.i64 p 0 42)\n  (let (v i64) (load.i64 p 0))\n  (sys.exit v))\n",
        expected_exit: 42,
    },
    Example {
        name: "vec8f_loop",
        description: "переносимые vec.* (vec.splat/vec.store/vec.load/vec.add) на vec8f; выход 2",
        source: "(fn _start () void\n  (let (p ptr) (alloc_aligned 256 64))\n  (let (one vec8f) (vec.splat (i64.to_f32 1)))\n  (let (i i64) 0)\n  (while (i64.lt i 8)\n    (vec.store p (i64.mul i 32) one)\n    (set i (i64.add i 1)))\n  (let (two vec8f) (vec.add one (vec.load p 0)))\n  (vec.store p 0 two)\n  (sys.exit (f32.to_i64 (load.f32 p 0))))\n",
        expected_exit: 2,
    },
];

/// Результат `--context`: готовый JSON и признак успеха (`status: "ok"`).
pub struct ContextReport {
    pub json: String,
    pub ok: bool,
}

fn jstr(text: &str) -> String {
    format!("\"{}\"", escape_json(text))
}

fn example_json(example: &Example) -> String {
    format!(
        "{{\"name\":{},\"description\":{},\"source\":{},\"expected_exit\":{}}}",
        jstr(example.name),
        jstr(example.description),
        jstr(example.source),
        example.expected_exit
    )
}

/// Ответ `--dump-capabilities` (схема 1): `capabilities` совпадает с
/// `--dump-spec.capabilities`.
pub fn dump_capabilities() -> String {
    format!(
        "{{\"schema_version\":{},\"kind\":\"capabilities\",\"spec_version\":{},\"compiler_version\":\"{}\",\"capabilities\":{}}}",
        SCHEMA_VERSION,
        spec::SPEC_VERSION,
        env!("CARGO_PKG_VERSION"),
        spec::capabilities_json()
    )
}

struct FunctionInfo {
    name: String,
    inline: bool,
    params: Vec<(String, String)>,
    ret: String,
    span: Span,
}

struct VariableInfo {
    function: String,
    name: String,
    ty: String,
}

struct SourceInfo {
    functions: Vec<FunctionInfo>,
    variables: Vec<VariableInfo>,
    used_operations: Vec<String>,
    relevant_operations: Vec<String>,
    called_functions: Vec<String>,
    unknown_operations: Vec<String>,
}

fn collect_expr(
    expr: &Expr,
    used: &mut BTreeSet<String>,
    called: &mut BTreeSet<String>,
    unknown: &mut BTreeSet<String>,
) {
    let Expr::Call { op, args, .. } = expr else {
        return;
    };
    if op == "call" {
        if let Some(Expr::Ident { name, .. }) = args.first() {
            called.insert(name.clone());
        }
    } else if BUILTIN_OPS.iter().any(|builtin| builtin.name == op) {
        used.insert(op.clone());
    } else {
        unknown.insert(op.clone());
    }
    for arg in args {
        collect_expr(arg, used, called, unknown);
    }
}

fn collect_stmts(
    function: &str,
    body: &[Stmt],
    variables: &mut Vec<VariableInfo>,
    used: &mut BTreeSet<String>,
    called: &mut BTreeSet<String>,
    unknown: &mut BTreeSet<String>,
) {
    for stmt in body {
        match stmt {
            Stmt::Let {
                name, ty, value, ..
            } => {
                variables.push(VariableInfo {
                    function: function.to_string(),
                    name: name.clone(),
                    ty: ty.name().to_string(),
                });
                collect_expr(value, used, called, unknown);
            }
            Stmt::Set { value, .. } => collect_expr(value, used, called, unknown),
            Stmt::Ret { value, .. } => {
                if let Some(value) = value {
                    collect_expr(value, used, called, unknown);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                collect_expr(cond, used, called, unknown);
                collect_stmts(function, then_body, variables, used, called, unknown);
                if let Some(else_body) = else_body {
                    collect_stmts(function, else_body, variables, used, called, unknown);
                }
            }
            Stmt::While { cond, body, .. } => {
                collect_expr(cond, used, called, unknown);
                collect_stmts(function, body, variables, used, called, unknown);
            }
            Stmt::Expr(expr) => collect_expr(expr, used, called, unknown),
        }
    }
}

fn collect_source(prog: &Program, entry_only: bool) -> SourceInfo {
    let mut functions = Vec::new();
    let mut variables = Vec::new();
    let mut used = BTreeSet::new();
    let mut called = BTreeSet::new();
    let mut unknown = BTreeSet::new();

    for function in &prog.fns {
        if entry_only && function.span.file_id != 0 {
            continue;
        }
        functions.push(FunctionInfo {
            name: function.name.clone(),
            inline: function.inline,
            params: function
                .params
                .iter()
                .map(|param| (param.name.clone(), param.ty.name().to_string()))
                .collect(),
            ret: function.ret.name().to_string(),
            span: function.span,
        });
        collect_stmts(
            &function.name,
            &function.body,
            &mut variables,
            &mut used,
            &mut called,
            &mut unknown,
        );
    }

    let used_operations: Vec<String> = used.into_iter().collect();
    let relevant_operations = used_operations
        .iter()
        .filter_map(|name| {
            BUILTIN_OPS
                .iter()
                .find(|builtin| builtin.name == name)
                .map(spec::operation_json)
        })
        .collect();

    SourceInfo {
        functions,
        variables,
        used_operations,
        relevant_operations,
        called_functions: called.into_iter().collect(),
        unknown_operations: unknown.into_iter().collect(),
    }
}

fn render_function(function: &FunctionInfo) -> String {
    let params: Vec<String> = function
        .params
        .iter()
        .map(|(name, ty)| format!("{{\"name\":{},\"ty\":{}}}", jstr(name), jstr(ty)))
        .collect();
    format!(
        "{{\"name\":{},\"inline\":{},\"params\":[{}],\"ret\":{},\"span\":{{\"line\":{},\"column\":{}}}}}",
        jstr(&function.name),
        function.inline,
        params.join(","),
        jstr(&function.ret),
        function.span.line,
        function.span.col
    )
}

fn render_variable(variable: &VariableInfo) -> String {
    format!(
        "{{\"function\":{},\"name\":{},\"ty\":{}}}",
        jstr(&variable.function),
        jstr(&variable.name),
        jstr(&variable.ty)
    )
}

fn render_source(source: &SourceInfo, state: &TruncState) -> String {
    let functions: Vec<String> = source
        .functions
        .iter()
        .take(state.src_fns_len)
        .map(render_function)
        .collect();
    let variables: Vec<String> = source
        .variables
        .iter()
        .take(state.src_vars_len)
        .map(render_variable)
        .collect();
    let used: Vec<String> = source
        .used_operations
        .iter()
        .take(state.src_used_len)
        .map(|name| jstr(name))
        .collect();
    let relevant: Vec<String> = source
        .relevant_operations
        .iter()
        .take(state.src_rel_len)
        .cloned()
        .collect();
    let called: Vec<String> = source
        .called_functions
        .iter()
        .take(state.src_calls_len)
        .map(|name| jstr(name))
        .collect();
    let unknown: Vec<String> = source
        .unknown_operations
        .iter()
        .take(state.src_unknown_len)
        .map(|name| jstr(name))
        .collect();
    format!(
        "{{\"functions\":[{}],\"variables\":[{}],\"used_operations\":[{}],\"relevant_operations\":[{}],\"called_functions\":[{}],\"unknown_operations\":[{}]}}",
        functions.join(","),
        variables.join(","),
        used.join(","),
        relevant.join(","),
        called.join(","),
        unknown.join(",")
    )
}

#[derive(Default)]
struct SourceCounts {
    rel: usize,
    used: usize,
    vars: usize,
    calls: usize,
    unknown: usize,
    fns: usize,
}

/// Состояние усечения: длины массивов и пустые разделы. Уменьшается строго
/// монотонно, в фиксированном порядке приоритета (снизу вверх).
struct TruncState {
    ops_len: usize,
    cat_len: usize,
    ex_len: usize,
    unsupported_empty: bool,
    vectorization_empty: bool,
    memory_empty: bool,
    types_empty: bool,
    rules_empty: bool,
    grammar_empty: bool,
    limits_empty: bool,
    target_empty: bool,
    has_source: bool,
    src_null: bool,
    src_fns_len: usize,
    src_vars_len: usize,
    src_used_len: usize,
    src_rel_len: usize,
    src_calls_len: usize,
    src_unknown_len: usize,
    full: SourceCounts,
}

impl TruncState {
    fn new(source: Option<&SourceInfo>) -> Self {
        let full = source
            .map(|info| SourceCounts {
                rel: info.relevant_operations.len(),
                used: info.used_operations.len(),
                vars: info.variables.len(),
                calls: info.called_functions.len(),
                unknown: info.unknown_operations.len(),
                fns: info.functions.len(),
            })
            .unwrap_or_default();
        Self {
            ops_len: BUILTIN_OPS.len(),
            cat_len: DiagnosticCode::ALL.len(),
            ex_len: EXAMPLES.len(),
            unsupported_empty: false,
            vectorization_empty: false,
            memory_empty: false,
            types_empty: false,
            rules_empty: false,
            grammar_empty: false,
            limits_empty: false,
            target_empty: false,
            has_source: source.is_some(),
            src_null: source.is_none(),
            src_fns_len: full.fns,
            src_vars_len: full.vars,
            src_used_len: full.used,
            src_rel_len: full.rel,
            src_calls_len: full.calls,
            src_unknown_len: full.unknown,
            full,
        }
    }

    fn truncated_sections(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.target_empty {
            names.push("target");
        }
        if self.limits_empty {
            names.push("limits");
        }
        if self.grammar_empty {
            names.push("grammar");
        }
        if self.types_empty {
            names.push("types");
        }
        if self.rules_empty {
            names.push("rules");
        }
        if self.memory_empty {
            names.push("memory");
        }
        if self.vectorization_empty {
            names.push("vectorization");
        }
        if self.unsupported_empty {
            names.push("unsupported");
        }
        if self.cat_len < DiagnosticCode::ALL.len() {
            names.push("diagnostics_catalog");
        }
        if self.ops_len < BUILTIN_OPS.len() {
            names.push("operations");
        }
        if self.ex_len < EXAMPLES.len() {
            names.push("examples");
        }
        if self.has_source
            && (self.src_null
                || self.src_fns_len < self.full.fns
                || self.src_vars_len < self.full.vars
                || self.src_used_len < self.full.used
                || self.src_rel_len < self.full.rel
                || self.src_calls_len < self.full.calls
                || self.src_unknown_len < self.full.unknown)
        {
            names.push("source");
        }
        names
    }

    /// Один шаг усечения: от самого низкого приоритета (examples) к самому
    /// высокому (source). Локальный анализ файла (`source`) важнее
    /// метаданных (правила/грамматика/типы): при нехватке бюджета сначала
    /// усекаются справочные разделы, и только затем — `source`. Возвращает
    /// `false`, когда усекать больше нечего.
    fn step(&mut self) -> bool {
        if self.ex_len > 0 {
            self.ex_len -= 1;
            return true;
        }
        if self.cat_len > 0 {
            self.cat_len -= 1;
            return true;
        }
        if self.ops_len > 0 {
            self.ops_len -= 1;
            return true;
        }
        if !self.unsupported_empty {
            self.unsupported_empty = true;
            return true;
        }
        if !self.vectorization_empty {
            self.vectorization_empty = true;
            return true;
        }
        if !self.memory_empty {
            self.memory_empty = true;
            return true;
        }
        if !self.types_empty {
            self.types_empty = true;
            return true;
        }
        if !self.rules_empty {
            self.rules_empty = true;
            return true;
        }
        if !self.grammar_empty {
            self.grammar_empty = true;
            return true;
        }
        if !self.limits_empty {
            self.limits_empty = true;
            return true;
        }
        if !self.target_empty {
            self.target_empty = true;
            return true;
        }
        if self.src_rel_len > 0 {
            self.src_rel_len -= 1;
            return true;
        }
        if self.src_used_len > 0 {
            self.src_used_len -= 1;
            return true;
        }
        if self.src_vars_len > 0 {
            self.src_vars_len -= 1;
            return true;
        }
        if self.src_calls_len > 0 {
            self.src_calls_len -= 1;
            return true;
        }
        if self.src_unknown_len > 0 {
            self.src_unknown_len -= 1;
            return true;
        }
        if self.src_fns_len > 0 {
            self.src_fns_len -= 1;
            return true;
        }
        if self.has_source && !self.src_null {
            self.src_null = true;
            return true;
        }
        false
    }
}

struct Builder<'a> {
    status: &'a str,
    scope: &'a str,
    file: Option<&'a str>,
    diagnostics_json: &'a str,
    info: Option<&'a SourceInfo>,
    token_budget: u64,
}

impl Builder<'_> {
    fn render(&self, state: &TruncState, estimated_tokens: u64) -> String {
        let truncated_sections = state.truncated_sections();
        let truncated = !truncated_sections.is_empty();
        let mut out = String::new();
        out.push('{');
        let _ = write!(
            out,
            "\"schema_version\":{},\"kind\":\"context\",\"spec_version\":{},\"compiler_version\":\"{}\",\"status\":\"{}\",\"scope\":\"{}\",\"file\":{},",
            SCHEMA_VERSION,
            spec::SPEC_VERSION,
            env!("CARGO_PKG_VERSION"),
            self.status,
            self.scope,
            self.file.map_or_else(|| "null".to_string(), jstr)
        );
        let _ = write!(
            out,
            "\"token_budget\":{},\"estimated_tokens\":{},\"truncated\":{},\"truncated_sections\":[",
            self.token_budget, estimated_tokens, truncated
        );
        for (index, name) in truncated_sections.iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            out.push_str(&jstr(name));
        }
        out.push_str("],\"context\":{");
        let _ = write!(
            out,
            "\"target\":{},",
            if state.target_empty {
                "{}".to_string()
            } else {
                spec::target_json()
            }
        );
        let _ = write!(
            out,
            "\"limits\":{},",
            if state.limits_empty {
                "{}".to_string()
            } else {
                spec::limits_json()
            }
        );
        let _ = write!(
            out,
            "\"grammar\":{},",
            if state.grammar_empty {
                "{}".to_string()
            } else {
                spec::grammar_compact_json()
            }
        );
        let _ = write!(
            out,
            "\"types\":{},",
            if state.types_empty {
                "[]".to_string()
            } else {
                spec::types_json()
            }
        );
        let _ = write!(
            out,
            "\"rules\":{},",
            if state.rules_empty {
                "{}".to_string()
            } else {
                spec::rules_slice_json()
            }
        );
        let _ = write!(
            out,
            "\"memory\":{},",
            if state.memory_empty {
                "{}".to_string()
            } else {
                spec::memory_json()
            }
        );
        let _ = write!(
            out,
            "\"vectorization\":{},",
            if state.vectorization_empty {
                "{}".to_string()
            } else {
                spec::vectorization_json()
            }
        );
        let _ = write!(
            out,
            "\"unsupported\":{},",
            if state.unsupported_empty {
                "{}".to_string()
            } else {
                spec::unsupported_json()
            }
        );
        let _ = write!(
            out,
            "\"diagnostics_catalog\":{},\"operations\":{},",
            spec::diagnostic_catalog_json_prefix(state.cat_len),
            spec::operations_json_prefix(state.ops_len)
        );
        out.push_str("\"examples\":[");
        for (index, example) in EXAMPLES.iter().take(state.ex_len).enumerate() {
            if index != 0 {
                out.push(',');
            }
            out.push_str(&example_json(example));
        }
        out.push_str("],\"source\":");
        match self.info {
            Some(info) if !state.src_null => out.push_str(&render_source(info, state)),
            _ => out.push_str("null"),
        }
        out.push_str("},\"diagnostics\":[");
        out.push_str(self.diagnostics_json);
        out.push_str("]}");
        out
    }

    /// Рендер с самосогласованным `estimated_tokens = ceil(len/4)`: длина
    /// зависит от числа цифр оценки, поэтому значение доводится до неподвижной
    /// точки.
    fn stable_render(&self, state: &TruncState) -> String {
        let mut estimate = 0u64;
        for _ in 0..8 {
            let rendered = self.render(state, estimate);
            let next = (rendered.len() as u64).div_ceil(4);
            if next == estimate {
                return rendered;
            }
            estimate = next;
        }
        self.render(state, estimate)
    }
}

/// Локальный анализ файла входа по загруженному модулю: импорты допускаются
/// (sema видит общий модуль), но `source` описывает только объявления файла
/// входа (`Span.file_id == 0`), без рекурсивного включения импортов.
fn analyze_program(
    mut program: Program,
    files: &[frontend::SourceFile],
) -> (bool, Vec<Diagnostic>, Option<SourceInfo>) {
    if let Err(mut errors) = crate::consts::resolve(&mut program) {
        frontend::annotate_origin(&mut errors, files);
        let info = collect_source(&program, true);
        return (false, errors, Some(info));
    }
    let info = collect_source(&program, true);
    match check(&program) {
        Ok(()) => (true, Vec::new(), Some(info)),
        Err(mut errors) => {
            frontend::annotate_origin(&mut errors, files);
            (false, errors, Some(info))
        }
    }
}

/// Собрать ответ `--context` схемы 1. `input: None` — глобальный контекст,
/// `Some(path)` — глобальный + локальный по файлу. Ошибки чтения/лекс/парс/
/// sema не роняют команду: `status: "error"`, диагностики схемы 2, код 1
/// (возвращает `ContextReport { ok: false, .. }`).
pub fn build(input: Option<&Path>, token_budget: u64) -> ContextReport {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut file: Option<String> = None;
    let mut info: Option<SourceInfo> = None;
    let mut ok = true;

    if let Some(path) = input {
        file = Some(path.to_string_lossy().into_owned());
        match frontend::load_module(path) {
            Err(errors) => {
                ok = false;
                diagnostics = errors;
            }
            Ok((program, files)) => {
                let (source_ok, errors, source_info) = analyze_program(program, &files);
                ok = source_ok;
                diagnostics = errors;
                info = source_info;
            }
        }
    }

    let status = if ok { "ok" } else { "error" };
    let scope = if input.is_some() { "file" } else { "global" };
    let diagnostics_json = render_diagnostics(&diagnostics);
    let builder = Builder {
        status,
        scope,
        file: file.as_deref(),
        diagnostics_json: &diagnostics_json,
        info: info.as_ref(),
        token_budget,
    };
    let mut state = TruncState::new(info.as_ref());
    let budget_bytes = token_budget.saturating_mul(4);
    let json = loop {
        let rendered = builder.stable_render(&state);
        if rendered.len() as u64 <= budget_bytes {
            break rendered;
        }
        if !state.step() {
            break rendered;
        }
    };
    ContextReport { json, ok }
}
