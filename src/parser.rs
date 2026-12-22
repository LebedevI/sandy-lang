//! Рекурсивный парсер S-выражений SandyLang -> AST.
//!
//! Грамматика верхнего уровня:
//!   program := fn*
//!   fn      := '(' 'inline'? 'fn' IDENT '(' param* ')' TYPE stmt* ')'
//!   param   := '(' IDENT TYPE ')'
//!   stmt    := '(' 'let' '(' IDENT TYPE ')' expr ')'
//!            | '(' 'ret' expr? ')'
//!            | '(' IDENT expr* ')'

use crate::ast::{Expr, FnDef, Param, Program, Span, Stmt, Ty};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};
use crate::lexer::{Tok, Token};

pub type ParseError = Diagnostic;

/// Предел вложенности выражений/форм: защищает рекурсивный разбор, sema и
/// кодоген от переполнения стека на недоверенном входе (ARCH.md §12).
pub const MAX_NESTING: usize = 256;

pub struct Parser<'a> {
    toks: &'a [Token],
    pos: usize,
    depth: usize,
    depth_exceeded: bool,
}

impl<'a> Parser<'a> {
    pub fn new(toks: &'a [Token]) -> Self {
        Parser {
            toks,
            pos: 0,
            depth: 0,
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
        }
        t
    }

    fn err<T>(&self, msg: impl Into<String>, span: Span) -> Result<T, ParseError> {
        self.err_code(DiagnosticCode::ParseUnexpectedToken, msg, span)
    }

    fn err_code<T>(
        &self,
        code: DiagnosticCode,
        msg: impl Into<String>,
        span: Span,
    ) -> Result<T, ParseError> {
        Err(Diagnostic::source(code, Stage::Parse, span, msg))
    }

    fn expect_lparen(&mut self, what: &str) -> Result<Span, ParseError> {
        let t = self.bump();
        match t.kind {
            Tok::LParen => Ok(t.span),
            other => self.err(
                format!("ожидалась `(` в {what}, а встретилось {}", other.describe()),
                t.span,
            ),
        }
    }

    fn expect_rparen(&mut self, what: &str) -> Result<(), ParseError> {
        let t = self.bump();
        match t.kind {
            Tok::RParen => Ok(()),
            other => self.err(
                format!("ожидалась `)` в {what}, а встретилось {}", other.describe()),
                t.span,
            ),
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<(String, Span), ParseError> {
        let t = self.bump();
        match t.kind {
            Tok::Ident(s) => Ok((s, t.span)),
            other => self.err(
                format!("ожидался {what}, а встретилось {}", other.describe()),
                t.span,
            ),
        }
    }

    fn expect_type(&mut self, what: &str) -> Result<(Ty, Span), ParseError> {
        let (name, span) = self.expect_ident(what)?;
        match Ty::from_name(&name) {
            Some(t) => Ok((t, span)),
            None => Err(Diagnostic::source(
                DiagnosticCode::ParseUnknownType,
                Stage::Parse,
                span,
                format!("неизвестный тип `{name}`; допустимы: void, i64, u64, f32, f64, ptr, vec4i, vec4f, vec8f, vec4d"),
            )
            .with_detail("type", name)),
        }
    }

    pub fn parse_program(&mut self) -> Result<Program, Vec<ParseError>> {
        let mut fns = Vec::new();
        let mut errs = Vec::new();

        while !matches!(self.peek().kind, Tok::Eof) {
            match self.parse_fn() {
                Ok(f) => fns.push(f),
                Err(e) => {
                    errs.push(e);
                    if self.depth_exceeded {
                        break;
                    }
                    self.recover_to_next_form();
                }
            }
        }

        if errs.is_empty() {
            Ok(Program { fns })
        } else {
            Err(errs)
        }
    }

    /// Аварийное восстановление: пропускаем токены до сбалансированного конца формы.
    fn recover_to_next_form(&mut self) {
        // Ищем `(` ... `)` с балансом, либо упираемся в EOF.
        let mut depth = 0i32;
        while !matches!(self.peek().kind, Tok::Eof) {
            let t = self.bump();
            match t.kind {
                Tok::LParen => depth += 1,
                Tok::RParen => {
                    depth -= 1;
                    if depth <= 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn parse_fn(&mut self) -> Result<FnDef, ParseError> {
        let span = self.expect_lparen("определении функции")?;
        let (head, hspan) = self.expect_ident("`fn`")?;
        let inline = match head.as_str() {
            "fn" => false,
            "inline" => {
                let (kw, kwspan) = self.expect_ident("`fn` после `inline`")?;
                if kw != "fn" {
                    return self.err(
                        format!("ожидалось `fn` после `inline`, а встретилось `{kw}`"),
                        kwspan,
                    );
                }
                true
            }
            other => {
                return self.err(
                    format!("ожидалось определение `(fn ...)` или `(inline fn ...)`, а встретилось `{other}`"),
                    hspan,
                );
            }
        };
        let (name, _) = self.expect_ident("имя функции после `fn`")?;

        self.expect_lparen("списке параметров")?;
        let mut params = Vec::new();
        loop {
            match self.peek().kind {
                Tok::RParen => {
                    self.bump();
                    break;
                }
                Tok::LParen => {
                    let pspan = self.expect_lparen("параметре")?;
                    let (pname, _) = self.expect_ident("имя параметра")?;
                    let (pty, _) = self.expect_type("тип параметра")?;
                    self.expect_rparen("параметре")?;
                    params.push(Param {
                        name: pname,
                        ty: pty,
                        span: pspan,
                    });
                }
                _ => {
                    let t = self.peek().clone();
                    return self.err(
                        format!(
                            "ожидался параметр вида `(имя тип)` или `)`, а встретилось {}",
                            t.kind.describe()
                        ),
                        t.span,
                    );
                }
            }
        }

        let (ret, _) = self.expect_type("типе возвращаемого значения")?;

        let mut body = Vec::new();
        while !matches!(self.peek().kind, Tok::RParen) {
            if matches!(self.peek().kind, Tok::Eof) {
                let s = self.peek().span;
                return self.err(format!("не закрыта функция `{name}`: не найдена `)`"), s);
            }
            body.push(self.parse_stmt()?);
        }
        self.expect_rparen("теле функции")?;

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
        let span = self.expect_lparen("форме")?;
        let (head, _) = self.expect_ident("имя формы")?;

        match head.as_str() {
            "let" => {
                self.expect_lparen("объявлении `let`")?;
                let (name, _) = self.expect_ident("имя переменной в `let`")?;
                let (ty, _) = self.expect_type("тип переменной в `let`")?;
                self.expect_rparen("объявлении `let`")?;
                let value = self.parse_expr()?;
                self.expect_rparen("форме `let`")?;
                Ok(Stmt::Let {
                    name,
                    ty,
                    value,
                    span,
                })
            }
            "set" => {
                let (name, _) = self.expect_ident("имя переменной в `set`")?;
                let value = self.parse_expr()?;
                self.expect_rparen("форме `set`")?;
                Ok(Stmt::Set { name, value, span })
            }
            "ret" => {
                let value = match self.peek().kind {
                    Tok::RParen => None,
                    _ => Some(self.parse_expr()?),
                };
                self.expect_rparen("форме `ret`")?;
                Ok(Stmt::Ret { value, span })
            }
            "if" => self.parse_if(span),
            "while" => self.parse_while(span),
            _ => {
                let mut args = Vec::new();
                while !matches!(self.peek().kind, Tok::RParen) {
                    if matches!(self.peek().kind, Tok::Eof) {
                        let s = self.peek().span;
                        return self.err(format!("не закрыт вызов `{head}`: не найдена `)`"), s);
                    }
                    args.push(self.parse_expr()?);
                }
                self.expect_rparen("вызове")?;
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
                let s = self.peek().span;
                return self.err("не закрыта форма `if`: нет `)`", s);
            }
            if self.at_else() {
                self.bump(); // (
                self.bump(); // else
                else_body = Some(self.parse_block("ветви `else`")?);
                self.expect_rparen("ветви `else`")?;
                break;
            }
            then_body.push(self.parse_stmt()?);
        }

        self.expect_rparen("форме `if`")?;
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
        self.expect_rparen("форме `while`")?;
        Ok(Stmt::While { cond, body, span })
    }

    /// Читает операторы до `)`, не съедая саму скобку.
    fn parse_block(&mut self, what: &str) -> Result<Vec<Stmt>, ParseError> {
        let mut out = Vec::new();
        loop {
            match self.peek().kind {
                Tok::RParen => return Ok(out),
                Tok::Eof => {
                    let s = self.peek().span;
                    return self.err(format!("{what}: неожиданный конец файла, нет `)`"), s);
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
                let span = self.expect_lparen("вызове операции")?;
                let (op, _) = self.expect_ident("имя операции")?;
                let mut args = Vec::new();
                while !matches!(self.peek().kind, Tok::RParen) {
                    if matches!(self.peek().kind, Tok::Eof) {
                        let s = self.peek().span;
                        return self.err(format!("не закрыт вызов `{op}`: не найдена `)`"), s);
                    }
                    args.push(self.parse_expr()?);
                }
                self.expect_rparen("вызове операции")?;
                Ok(Expr::Call { op, args, span })
            }
            Tok::RParen => self.err("неожиданная `)`", t.span),
            Tok::Eof => self.err("неожиданный конец файла: ожидалось выражение", t.span),
        }
    }
}

pub fn parse(toks: &[Token]) -> Result<Program, Vec<ParseError>> {
    Parser::new(toks).parse_program()
}
