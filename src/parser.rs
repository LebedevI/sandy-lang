//! Рекурсивный парсер S-выражений SandyLang -> AST.
//!
//! Грамматика верхнего уровня:
//!   program := (fn | const | import)*
//!   fn      := '(' 'inline'? 'fn' IDENT '(' param* ')' TYPE stmt* ')'
//!   const   := '(' 'const' IDENT INT ')'
//!   import  := '(' 'import' STRING ')'
//!   param   := '(' IDENT TYPE ')'
//!   stmt    := '(' 'let' '(' IDENT TYPE ')' expr ')'
//!            | '(' 'ret' expr? ')'
//!            | '(' IDENT expr* ')'

use crate::ast::{ConstDef, Expr, FnDef, ImportDef, Param, Program, Span, Stmt, Ty};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};
use crate::lexer::{Tok, Token};
use crate::suggestions::{KNOWN_TYPES, nearest};

pub type ParseError = Diagnostic;

/// Предел вложенности выражений/форм: защищает рекурсивный разбор, sema и
/// кодоген от переполнения стека на недоверенном входе (ARCH.md §12).
pub const MAX_NESTING: usize = 256;

fn tok_kind_name(tok: &Tok) -> &'static str {
    match tok {
        Tok::LParen => "lparen",
        Tok::RParen => "rparen",
        Tok::Ident(_) => "ident",
        Tok::Int(_) => "int",
        Tok::Float(_) | Tok::Float32(_) => "float",
        Tok::Str(_) => "str",
        Tok::Eof => "eof",
    }
}

fn tok_lexeme(tok: &Tok) -> String {
    match tok {
        Tok::LParen => "(".into(),
        Tok::RParen => ")".into(),
        Tok::Ident(text) => text.clone(),
        Tok::Int(value) => value.to_string(),
        Tok::Float(value) => value.to_string(),
        Tok::Float32(value) => format!("{value}f32"),
        Tok::Str(value) => {
            let prefix: String = value.chars().take(24).collect();
            format!("\"{prefix}\"")
        }
        Tok::Eof => "eof".into(),
    }
}

pub struct Parser<'a> {
    toks: &'a [Token],
    pos: usize,
    depth: usize,
    paren: i32,
    depth_exceeded: bool,
}

impl<'a> Parser<'a> {
    pub fn new(toks: &'a [Token]) -> Self {
        Parser {
            toks,
            pos: 0,
            depth: 0,
            paren: 0,
            depth_exceeded: false,
        }
    }

    fn too_deep<T>(&mut self) -> Result<T, ParseError> {
        self.depth_exceeded = true;
        let span = self.peek().span;
        Err(Diagnostic::source(
            DiagnosticCode::ParseInvalidForm,
            Stage::Parse,
            span,
            format!(
                "превышена максимальная глубина вложенности ({MAX_NESTING}): упростите выражение или разбейте функцию"
            ),
        )
        .with_detail("depth", self.depth.to_string())
        .with_detail("max_depth", MAX_NESTING.to_string()))
    }

    fn peek(&self) -> &Token {
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }

    fn bump(&mut self) -> Token {
        let t = self.peek().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
            match t.kind {
                Tok::LParen => self.paren += 1,
                Tok::RParen => {
                    if self.paren > 0 {
                        self.paren -= 1;
                    }
                }
                _ => {}
            }
        }
        t
    }

    fn err<T>(
        &self,
        expected: &'static str,
        msg: impl Into<String>,
        tok: &Tok,
        span: Span,
    ) -> Result<T, ParseError> {
        Err(Diagnostic::source(
            DiagnosticCode::ParseUnexpectedToken,
            Stage::Parse,
            span,
            msg,
        )
        .with_detail("expected", expected)
        .with_detail("found_kind", tok_kind_name(tok))
        .with_detail("found", tok_lexeme(tok)))
    }

    fn expect_lparen(&mut self, expected: &'static str, what: &str) -> Result<Span, ParseError> {
        let t = self.bump();
        match t.kind {
            Tok::LParen => Ok(t.span),
            other => self.err(
                expected,
                format!("ожидалась `(` в {what}, а встретилось {}", other.describe()),
                &other,
                t.span,
            ),
        }
    }

    fn expect_rparen(&mut self, expected: &'static str, what: &str) -> Result<(), ParseError> {
        let t = self.bump();
        match t.kind {
            Tok::RParen => Ok(()),
            other => self.err(
                expected,
                format!("ожидалась `)` в {what}, а встретилось {}", other.describe()),
                &other,
                t.span,
            ),
        }
    }

    fn expect_ident(
        &mut self,
        expected: &'static str,
        what: &str,
    ) -> Result<(String, Span), ParseError> {
        let t = self.bump();
        match t.kind {
            Tok::Ident(s) => Ok((s, t.span)),
            other => self.err(
                expected,
                format!("ожидался {what}, а встретилось {}", other.describe()),
                &other,
                t.span,
            ),
        }
    }

    fn expect_type(
        &mut self,
        expected: &'static str,
        what: &str,
    ) -> Result<(Ty, Span), ParseError> {
        let (name, span) = self.expect_ident(expected, what)?;
        match Ty::from_name(&name) {
            Some(t) => Ok((t, span)),
            None => {
                let mut diagnostic = Diagnostic::source(
                    DiagnosticCode::ParseUnknownType,
                    Stage::Parse,
                    span,
                    format!("неизвестный тип `{name}`; допустимы: void, i64, u64, f32, f64, ptr, vec4i, vec4f, vec8f, vec4d"),
                )
                .with_detail("type", name.as_str());
                if let Some(candidate) = nearest(KNOWN_TYPES, &name) {
                    diagnostic = diagnostic.with_detail("did_you_mean", candidate);
                }
                Err(diagnostic)
            }
        }
    }

    pub fn parse_program(&mut self) -> Result<Program, Vec<ParseError>> {
        let mut fns = Vec::new();
        let mut consts = Vec::new();
        let mut imports = Vec::new();
        let mut errs = Vec::new();

        while !matches!(self.peek().kind, Tok::Eof) {
            let base = self.paren;
            let res = if self.at_const_form() {
                self.parse_const().map(|c| consts.push(c))
            } else if self.at_import_form() {
                self.parse_import().map(|i| imports.push(i))
            } else {
                self.parse_fn().map(|f| fns.push(f))
            };
            if let Err(e) = res {
                errs.push(e);
                if self.depth_exceeded {
                    break;
                }
                self.recover_to_level(base);
            }
        }

        if errs.is_empty() {
            Ok(Program {
                fns,
                consts,
                imports,
            })
        } else {
            Err(errs)
        }
    }

    /// Верхнеуровневая форма `(const ...)`: смотрим на `(` и следующий
    /// идентификатор, не потребляя токены.
    fn at_const_form(&self) -> bool {
        matches!(self.peek().kind, Tok::LParen)
            && matches!(self.toks.get(self.pos + 1).map(|t| &t.kind), Some(Tok::Ident(s)) if s == "const")
    }

    fn at_import_form(&self) -> bool {
        matches!(self.peek().kind, Tok::LParen)
            && matches!(self.toks.get(self.pos + 1).map(|t| &t.kind), Some(Tok::Ident(s)) if s == "import")
    }

    /// `(` `import` STRING `)` — путь относительно каталога файла.
    fn parse_import(&mut self) -> Result<ImportDef, ParseError> {
        let span = self.expect_lparen("import_form", "директиве импорта")?;
        let (head, hspan) = self.expect_ident("import_keyword", "`import`")?;
        if head != "import" {
            return self.err(
                "import_keyword",
                format!("ожидалось `import`, а встретилось `{head}`"),
                &Tok::Ident(head.clone()),
                hspan,
            );
        }
        let t = self.peek().clone();
        let path = match t.kind {
            Tok::Str(value) => {
                self.bump();
                value
            }
            other => {
                return self.err(
                    "str_literal",
                    format!(
                        "путь импорта должен быть строковым литералом, а встретилось {}",
                        other.describe()
                    ),
                    &other,
                    t.span,
                );
            }
        };
        self.expect_rparen("rparen", "директиве импорта")?;
        Ok(ImportDef { path, span })
    }

    /// `(` `const` IDENT INT `)` — значение только целочисленный литерал.
    fn parse_const(&mut self) -> Result<ConstDef, ParseError> {
        let span = self.expect_lparen("const_form", "определении константы")?;
        let (head, hspan) = self.expect_ident("const_keyword", "`const`")?;
        if head != "const" {
            return self.err(
                "const_keyword",
                format!("ожидалось `const`, а встретилось `{head}`"),
                &Tok::Ident(head.clone()),
                hspan,
            );
        }
        let (name, _) = self.expect_ident("const_name", "имя константы после `const`")?;
        let t = self.peek().clone();
        let value = match t.kind {
            Tok::Int(v) => {
                self.bump();
                v
            }
            other => {
                return self.err(
                    "int_literal",
                    format!(
                        "значение константы `{name}` должно быть целочисленным литералом, а встретилось {}",
                        other.describe()
                    ),
                    &other,
                    t.span,
                );
            }
        };
        self.expect_rparen("rparen", "определении `const`")?;
        Ok(ConstDef { name, value, span })
    }

    /// Аварийное восстановление после ошибки в форме верхнего уровня:
    /// пропускаем остаток ЭТОЙ формы до возврата баланса скобок к `target`
    /// (одна синтаксическая диагностика на форму). Ошибка до входа в форму —
    /// пропускаем мусор до следующей `(` или EOF.
    fn recover_to_level(&mut self, target: i32) {
        if self.paren <= target {
            while !matches!(self.peek().kind, Tok::Eof) && !matches!(self.peek().kind, Tok::LParen)
            {
                self.bump();
            }
            return;
        }
        while !matches!(self.peek().kind, Tok::Eof) {
            let t = self.bump();
            if self.paren <= target && matches!(t.kind, Tok::RParen) {
                return;
            }
        }
    }

    fn parse_fn(&mut self) -> Result<FnDef, ParseError> {
        let span = self.expect_lparen("fn_form", "определении функции")?;
        let (head, hspan) = self.expect_ident("fn_keyword", "`fn`")?;
        let inline = match head.as_str() {
            "fn" => false,
            "inline" => {
                let (kw, kwspan) = self.expect_ident("fn_keyword", "`fn` после `inline`")?;
                if kw != "fn" {
                    return self.err(
                        "fn_keyword",
                        format!("ожидалось `fn` после `inline`, а встретилось `{kw}`"),
                        &Tok::Ident(kw.clone()),
                        kwspan,
                    );
                }
                true
            }
            other => {
                return self.err(
                    "fn_keyword",
                    format!("ожидалось определение `(fn ...)` или `(inline fn ...)`, а встретилось `{other}`"),
                    &Tok::Ident(other.to_string()),
                    hspan,
                );
            }
        };
        let (name, _) = self.expect_ident("fn_name", "имя функции после `fn`")?;

        self.expect_lparen("lparen", "списке параметров")?;
        let mut params = Vec::new();
        loop {
            match self.peek().kind {
                Tok::RParen => {
                    self.bump();
                    break;
                }
                Tok::LParen => {
                    let pspan = self.expect_lparen("param", "параметре")?;
                    let (pname, _) = self.expect_ident("param_name", "имя параметра")?;
                    let (pty, _) = self.expect_type("type", "тип параметра")?;
                    self.expect_rparen("rparen", "параметре")?;
                    params.push(Param {
                        name: pname,
                        ty: pty,
                        span: pspan,
                    });
                }
                _ => {
                    let t = self.peek().clone();
                    return self.err(
                        "param",
                        format!(
                            "ожидался параметр вида `(имя тип)` или `)`, а встретилось {}",
                            t.kind.describe()
                        ),
                        &t.kind,
                        t.span,
                    );
                }
            }
        }

        let (ret, _) = self.expect_type("type", "типе возвращаемого значения")?;

        let mut body = Vec::new();
        while !matches!(self.peek().kind, Tok::RParen) {
            if matches!(self.peek().kind, Tok::Eof) {
                let t = self.peek().clone();
                return self.err(
                    "body_end",
                    format!("не закрыта функция `{name}`: не найдена `)`"),
                    &t.kind,
                    t.span,
                );
            }
            body.push(self.parse_stmt()?);
        }
        self.expect_rparen("rparen", "теле функции")?;

        Ok(FnDef {
            name,
            params,
            ret,
            body,
            span,
            inline,
        })
    }

    fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        self.depth += 1;
        let res = if self.depth > MAX_NESTING {
            self.too_deep()
        } else {
            self.parse_stmt_inner()
        };
        self.depth -= 1;
        res
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, ParseError> {
        let span = self.expect_lparen("statement", "форме")?;
        let (head, _) = self.expect_ident("form_head", "имя формы")?;

        match head.as_str() {
            "let" => {
                self.expect_lparen("lparen", "объявлении `let`")?;
                let (name, _) = self.expect_ident("name", "имя переменной в `let`")?;
                let (ty, _) = self.expect_type("type", "тип переменной в `let`")?;
                self.expect_rparen("rparen", "объявлении `let`")?;
                let value = self.parse_expr()?;
                self.expect_rparen("rparen", "форме `let`")?;
                Ok(Stmt::Let {
                    name,
                    ty,
                    value,
                    span,
                })
            }
            "set" => {
                let (name, _) = self.expect_ident("name", "имя переменной в `set`")?;
                let value = self.parse_expr()?;
                self.expect_rparen("rparen", "форме `set`")?;
                Ok(Stmt::Set { name, value, span })
            }
            "ret" => {
                let value = match self.peek().kind {
                    Tok::RParen => None,
                    _ => Some(self.parse_expr()?),
                };
                self.expect_rparen("rparen", "форме `ret`")?;
                Ok(Stmt::Ret { value, span })
            }
            "if" => self.parse_if(span),
            "while" => self.parse_while(span),
            "const" => self.err(
                "statement",
                "`const` допустим только на верхнем уровне: ожидалось определение `(fn ...)`",
                &Tok::Ident(head.clone()),
                span,
            ),
            "import" => self.err(
                "statement",
                "`import` допустим только на верхнем уровне: ожидалось определение `(fn ...)`",
                &Tok::Ident(head.clone()),
                span,
            ),
            _ => {
                let mut args = Vec::new();
                while !matches!(self.peek().kind, Tok::RParen) {
                    if matches!(self.peek().kind, Tok::Eof) {
                        let t = self.peek().clone();
                        return self.err(
                            "body_end",
                            format!("не закрыт вызов `{head}`: не найдена `)`"),
                            &t.kind,
                            t.span,
                        );
                    }
                    args.push(self.parse_expr()?);
                }
                self.expect_rparen("rparen", "вызове")?;
                Ok(Stmt::Expr(Expr::Call {
                    op: head,
                    args,
                    span,
                }))
            }
        }
    }

    /// `(` `if` expr stmt* [`(` `else` stmt* `)`] `)` — внешние скобки и `if` уже съедены.
    fn parse_if(&mut self, span: Span) -> Result<Stmt, ParseError> {
        let cond = self.parse_expr()?;
        let mut then_body = Vec::new();
        let mut else_body = None;

        loop {
            if matches!(self.peek().kind, Tok::RParen) {
                break;
            }
            if matches!(self.peek().kind, Tok::Eof) {
                let t = self.peek().clone();
                return self.err(
                    "body_end",
                    "не закрыта форма `if`: нет `)`",
                    &t.kind,
                    t.span,
                );
            }
            if self.at_else() {
                self.bump(); // (
                self.bump(); // else
                else_body = Some(self.parse_block("ветви `else`")?);
                self.expect_rparen("rparen", "ветви `else`")?;
                break;
            }
            then_body.push(self.parse_stmt()?);
        }

        self.expect_rparen("rparen", "форме `if`")?;
        Ok(Stmt::If {
            cond,
            then_body,
            else_body,
            span,
        })
    }

    /// `(` `while` expr stmt* `)`
    fn parse_while(&mut self, span: Span) -> Result<Stmt, ParseError> {
        let cond = self.parse_expr()?;
        let body = self.parse_block("теле `while`")?;
        self.expect_rparen("rparen", "форме `while`")?;
        Ok(Stmt::While { cond, body, span })
    }

    /// Читает операторы до `)`, не съедая саму скобку.
    fn parse_block(&mut self, what: &str) -> Result<Vec<Stmt>, ParseError> {
        let mut out = Vec::new();
        loop {
            match self.peek().kind {
                Tok::RParen => return Ok(out),
                Tok::Eof => {
                    let t = self.peek().clone();
                    return self.err(
                        "body_end",
                        format!("{what}: неожиданный конец файла, нет `)`"),
                        &t.kind,
                        t.span,
                    );
                }
                _ => out.push(self.parse_stmt()?),
            }
        }
    }

    fn at_else(&self) -> bool {
        matches!(self.peek().kind, Tok::LParen)
            && matches!(self.toks.get(self.pos + 1).map(|t| &t.kind), Some(Tok::Ident(s)) if s == "else")
    }

    fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.depth += 1;
        let res = if self.depth > MAX_NESTING {
            self.too_deep()
        } else {
            self.parse_expr_inner()
        };
        self.depth -= 1;
        res
    }

    fn parse_expr_inner(&mut self) -> Result<Expr, ParseError> {
        let t = self.peek().clone();
        match t.kind {
            Tok::Int(value) => {
                self.bump();
                Ok(Expr::Int {
                    value,
                    span: t.span,
                })
            }
            Tok::Float(value) => {
                self.bump();
                Ok(Expr::Float {
                    value,
                    span: t.span,
                })
            }
            Tok::Float32(value) => {
                self.bump();
                Ok(Expr::Float32 {
                    value,
                    span: t.span,
                })
            }
            Tok::Ident(name) => {
                self.bump();
                Ok(Expr::Ident { name, span: t.span })
            }
            Tok::Str(value) => {
                self.bump();
                Ok(Expr::Str {
                    value,
                    span: t.span,
                })
            }
            Tok::LParen => {
                let span = self.expect_lparen("lparen", "вызове операции")?;
                let (op, _) = self.expect_ident("form_head", "имя операции")?;
                let mut args = Vec::new();
                while !matches!(self.peek().kind, Tok::RParen) {
                    if matches!(self.peek().kind, Tok::Eof) {
                        let t = self.peek().clone();
                        return self.err(
                            "body_end",
                            format!("не закрыт вызов `{op}`: не найдена `)`"),
                            &t.kind,
                            t.span,
                        );
                    }
                    args.push(self.parse_expr()?);
                }
                self.expect_rparen("rparen", "вызове операции")?;
                Ok(Expr::Call { op, args, span })
            }
            Tok::RParen => self.err("expression", "неожиданная `)`", &t.kind, t.span),
            Tok::Eof => self.err(
                "expression",
                "неожиданный конец файла: ожидалось выражение",
                &t.kind,
                t.span,
            ),
        }
    }
}

pub fn parse(toks: &[Token]) -> Result<Program, Vec<ParseError>> {
    Parser::new(toks).parse_program()
}
