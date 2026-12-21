use std::collections::BTreeMap;

use crate::ast::Span;
use crate::vectorize::OptimizationNote;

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

fn render_span(span: Option<Span>) -> String {
    match span {
        Some(span) => format!("{{\"line\":{},\"column\":{}}}", span.line, span.col),
        None => "null".into(),
    }
}

fn render_diagnostic(diagnostic: &Diagnostic) -> String {
    let details = diagnostic
        .details
        .iter()
        .map(|(key, value)| format!("\"{}\":\"{}\"", key, escape_json(value)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"code\":\"{}\",\"severity\":\"error\",\"stage\":\"{}\",\"message\":\"{}\",\"span\":{},\"details\":{{{}}}}}",
        diagnostic.code.as_str(),
        diagnostic.stage.as_str(),
        escape_json(&diagnostic.message),
        render_span(diagnostic.span),
        details
    )
}

pub fn render_report(
    file: &str,
    artifact: Option<&str>,
    diagnostics: &[Diagnostic],
    optimizations: &[OptimizationNote],
) -> String {
    let diagnostics = diagnostics
        .iter()
        .map(render_diagnostic)
        .collect::<Vec<_>>()
        .join(",");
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
        "{{\"schema_version\":1,\"status\":\"{}\",\"file\":\"{}\",\"artifact\":{},\"diagnostics\":[{}],\"optimizations\":[{}]}}",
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
    use super::escape_json;

    #[test]
    fn json_escapes_controls_and_unicode() {
        assert_eq!(
            escape_json("привет \"x\" \\\n\r\t\u{0}\u{1f}"),
            "привет \\\"x\\\" \\\\\\n\\r\\t\\u0000\\u001f"
        );
    }
}
