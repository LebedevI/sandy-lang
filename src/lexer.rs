//! Лексер S-выражений SandyLang.
//!
//! Токены: скобки, идентификаторы (в т.ч. имена операций вида `i64.add`),
//! целые и вещественные литералы, комментарии `;` до конца строки.

use crate::ast::Span;
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};

pub type LexError = Diagnostic;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    LParen,
    RParen,
    Ident(String),
    Int(i64),
    Float(f64),
    /// Вещественный литерал с суффиксом `f32` (значение уже округлено до f32).
    Float32(f32),
    /// Строковый литерал: уже раскодированные байты (UTF-8 источника).
    Str(String),
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::LParen => "`(`".into(),
            Tok::RParen => "`)`".into(),
            Tok::Ident(s) => format!("идентификатор `{s}`"),
            Tok::Int(v) => format!("число `{v}`"),
            Tok::Float(v) => format!("число `{v}`"),
            Tok::Float32(v) => format!("число `{v}f32`"),
            Tok::Str(_) => "строка".into(),
            Tok::Eof => "конец файла".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Tok,
    pub span: Span,
}

fn is_delim(c: char) -> bool {
    c.is_whitespace() || c == '(' || c == ')' || c == ';'
}

fn is_ident_char(c: char) -> bool {
    // Имена операций содержат `.` (`avx.add_ps`), `_`, `-`, а также
    // символы, полезные для будущих расширений словаря.
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '_' | '.' | '-' | '?' | '!' | '*' | '/' | '%' | '&' | '|' | '<' | '>' | '=' | '+'
        )
}

pub fn tokenize(src: &str) -> Result<Vec<Token>, Vec<LexError>> {
    tokenize_file(src, 0)
}

/// Лексический анализ файла с идентификатором `file_id` (E54-05): все
/// позиции токенов и ошибок получают `Span.file_id`.
pub fn tokenize_file(src: &str, file_id: u32) -> Result<Vec<Token>, Vec<LexError>> {
    let chars: Vec<char> = src.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let mut errs: Vec<LexError> = Vec::new();

    let mut i = 0usize;
    let mut line = 1u32;
    let mut col = 1u32;

    while i < chars.len() {
        let c = chars[i];
        let start = Span::new(line, col).with_file_id(file_id);

        match c {
            '\n' => {
                i += 1;
                line += 1;
                col = 1;
            }
            c if c.is_whitespace() => {
                i += 1;
                col += 1;
            }
            ';' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                    col += 1;
                }
            }
            '(' => {
                out.push(Token {
                    kind: Tok::LParen,
                    span: start,
                });
                i += 1;
                col += 1;
            }
            ')' => {
                out.push(Token {
                    kind: Tok::RParen,
                    span: start,
                });
                i += 1;
                col += 1;
            }
            '"' => {
                // Строковый литерал с escape-последовательностями.
                i += 1;
                col += 1;
                let mut value = String::new();
                let mut closed = false;
                while i < chars.len() {
                    match chars[i] {
                        '"' => {
                            i += 1;
                            col += 1;
                            closed = true;
                            break;
                        }
                        '\\' => {
                            i += 1;
                            col += 1;
                            if i >= chars.len() {
                                break;
                            }
                            let esc = chars[i];
                            match esc {
                                'n' => value.push('\n'),
                                't' => value.push('\t'),
                                'r' => value.push('\r'),
                                '\\' => value.push('\\'),
                                '"' => value.push('"'),
                                other => errs.push(
                                    Diagnostic::source(
                                        DiagnosticCode::LexInvalidEscape,
                                        Stage::Lex,
                                        Span::new(line, col).with_file_id(file_id),
                                        format!(
                                            "неизвестная escape-последовательность `\\{other}`; допустимы \\n \\t \\r \\\\ \\\""
                                        ),
                                    )
                                    .with_detail("escape", format!("\\{other}")),
                                ),
                            }
                            i += 1;
                            col += 1;
                        }
                        '\n' => {
                            value.push('\n');
                            i += 1;
                            line += 1;
                            col = 1;
                        }
                        c => {
                            value.push(c);
                            i += 1;
                            col += 1;
                        }
                    }
                }
                if closed {
                    out.push(Token {
                        kind: Tok::Str(value),
                        span: start,
                    });
                } else {
                    let prefix: String = value.chars().take(24).collect();
                    errs.push(
                        Diagnostic::source(
                            DiagnosticCode::LexUnterminatedString,
                            Stage::Lex,
                            start,
                            "незакрытая строка: нет закрывающей `\"`",
                        )
                        .with_detail("prefix", prefix),
                    );
                }
            }
            _ => {
                let is_num_start = c.is_ascii_digit()
                    || ((c == '-' || c == '+')
                        && i + 1 < chars.len()
                        && chars[i + 1].is_ascii_digit())
                    || (c == '0'
                        && i + 1 < chars.len()
                        && matches!(chars[i + 1], 'x' | 'X' | 'b' | 'B'));

                if is_num_start {
                    let mut end = i;
                    while end < chars.len() && !is_delim(chars[end]) {
                        end += 1;
                    }
                    let text: String = chars[i..end].iter().collect();
                    match parse_number(&text) {
                        NumberResult::Int(v) => out.push(Token {
                            kind: Tok::Int(v),
                            span: start,
                        }),
                        NumberResult::Float(v) => out.push(Token {
                            kind: Tok::Float(v),
                            span: start,
                        }),
                        NumberResult::Float32(v) => out.push(Token {
                            kind: Tok::Float32(v),
                            span: start,
                        }),
                        NumberResult::BadChar(c, offset) => {
                            let mut bad_span = start;
                            bad_span.col = start.col + offset as u32;
                            errs.push(
                                Diagnostic::source(
                                    DiagnosticCode::LexInvalidChar,
                                    Stage::Lex,
                                    bad_span,
                                    format!("недопустимый символ `{c}`"),
                                )
                                .with_detail("character", c.to_string()),
                            );
                        }
                        NumberResult::Invalid => errs.push(
                            Diagnostic::source(
                                DiagnosticCode::LexInvalidNumber,
                                Stage::Lex,
                                start,
                                format!("некорректный числовой литерал `{text}`"),
                            )
                            .with_detail("literal", text.clone()),
                        ),
                    }
                    col += (end - i) as u32;
                    i = end;
                } else if is_ident_char(c) {
                    let mut end = i;
                    while end < chars.len() && !is_delim(chars[end]) {
                        end += 1;
                    }
                    let text: String = chars[i..end].iter().collect();
                    out.push(Token {
                        kind: Tok::Ident(text),
                        span: start,
                    });
                    col += (end - i) as u32;
                    i = end;
                } else {
                    errs.push(
                        Diagnostic::source(
                            DiagnosticCode::LexInvalidChar,
                            Stage::Lex,
                            start,
                            format!("недопустимый символ `{c}`"),
                        )
                        .with_detail("character", c.to_string()),
                    );
                    i += 1;
                    col += 1;
                }
            }
        }
    }

    out.push(Token {
        kind: Tok::Eof,
        span: Span::new(line, col).with_file_id(file_id),
    });

    if errs.is_empty() { Ok(out) } else { Err(errs) }
}

enum NumberResult {
    Int(i64),
    Float(f64),
    Float32(f32),
    /// Буква вне числа (например, `f16` в `0.5f16`): позиция от начала токена.
    BadChar(char, usize),
    Invalid,
}

fn parse_number(text: &str) -> NumberResult {
    let (neg, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };

    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        return match i64::from_str_radix(hex, 16) {
            Ok(v) => NumberResult::Int(if neg { -v } else { v }),
            Err(_) => NumberResult::Invalid,
        };
    }
    if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        return match i64::from_str_radix(bin, 2) {
            Ok(v) => NumberResult::Int(if neg { -v } else { v }),
            Err(_) => NumberResult::Invalid,
        };
    }
    if let Some(base) = body.strip_suffix("f32") {
        if !(base.contains('.') || base.contains('e') || base.contains('E')) {
            return NumberResult::Invalid;
        }
        let sign = if neg { "-" } else { "" };
        return match format!("{sign}{base}").parse::<f32>() {
            Ok(v) => NumberResult::Float32(v),
            Err(_) => NumberResult::Invalid,
        };
    }
    // Суффикс/буквы, отличные от f32, — недопустимый символ (0.5f16 и т.п.).
    let chars: Vec<char> = body.chars().collect();
    for (index, c) in chars.iter().enumerate() {
        let ok = c.is_ascii_digit()
            || *c == '.'
            || *c == 'e'
            || *c == 'E'
            || ((*c == '+' || *c == '-') && index > 0)
            || ((*c == '+' || *c == '-') && index == 0 && text.starts_with('+'));
        if !ok {
            let offset = index + if text.len() == body.len() { 0 } else { 1 };
            return NumberResult::BadChar(*c, offset);
        }
    }
    if body.contains('.') || body.contains('e') || body.contains('E') {
        return match text.parse::<f64>() {
            Ok(v) => NumberResult::Float(v),
            Err(_) => NumberResult::Invalid,
        };
    }
    match body.parse::<i64>() {
        Ok(v) => NumberResult::Int(if neg { -v } else { v }),
        Err(_) => NumberResult::Invalid,
    }
}
