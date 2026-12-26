//! AST, типы данных и позиции в исходнике.

use std::fmt;

/// Позиция токена/узла в исходном файле (1-based).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Span {
    pub line: u32,
    pub col: u32,
    /// Идентификатор файла в таблице `frontend::SourceFile` (E54-05):
    /// 0 — файл входа, >0 — импортированный модуль. Позиция остаётся
    /// строкой/колонкой этого файла; происхождение для диагностик —
    /// `details.origin_file`.
    pub file_id: u32,
}

impl Span {
    pub fn new(line: u32, col: u32) -> Self {
        Span {
            line,
            col,
            file_id: 0,
        }
    }

    pub fn with_file_id(mut self, file_id: u32) -> Self {
        self.file_id = file_id;
        self
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

/// Типы данных SandyLang.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Void,
    I64,
    U64,
    F32,
    F64,
    Ptr,
    /// 128-бит: 4x i32 (в языке — вектор из 4 целых по 32 бита; на 128-битной
    /// цели — один векторный регистр, слой 1 — `vec.*`).
    Vec4i,
    /// 128-бит: 4x f32 (один векторный регистр на 128-битной цели).
    Vec4f,
    /// 256-бит: 8x f32 (на 256-битной цели — один регистр, на 128-битной —
    /// легализуется двумя половинами; см. ADR-001).
    Vec8f,
    /// 256-бит: 4x f64 (легализация на 128-битной цели — ADR-001).
    Vec4d,
    /// "Никогда не возвращает управление" (sys.exit). Внутренний тип.
    Never,
}

impl Ty {
    pub fn from_name(name: &str) -> Option<Ty> {
        Some(match name {
            "void" => Ty::Void,
            "i64" => Ty::I64,
            "u64" => Ty::U64,
            "f32" => Ty::F32,
            "f64" => Ty::F64,
            "ptr" => Ty::Ptr,
            "vec4i" => Ty::Vec4i,
            "vec4f" => Ty::Vec4f,
            "vec8f" => Ty::Vec8f,
            "vec4d" => Ty::Vec4d,
            _ => return None,
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Ty::Void => "void",
            Ty::I64 => "i64",
            Ty::U64 => "u64",
            Ty::F32 => "f32",
            Ty::F64 => "f64",
            Ty::Ptr => "ptr",
            Ty::Vec4i => "vec4i",
            Ty::Vec4f => "vec4f",
            Ty::Vec8f => "vec8f",
            Ty::Vec4d => "vec4d",
            Ty::Never => "!",
        }
    }

    /// Размер значения в байтах (для раскладки стека).
    pub fn size_bytes(&self) -> usize {
        match self {
            Ty::Void | Ty::Never => 0,
            Ty::I64 | Ty::U64 | Ty::F64 | Ty::Ptr => 8,
            Ty::F32 => 4,
            Ty::Vec4i | Ty::Vec4f => 16,
            Ty::Vec8f | Ty::Vec4d => 32,
        }
    }

    /// 256-битный вектор (длинная форма вектора). Только для float/double —
    /// AVX 1.0; имя без привязки к регистру (`YMM` — деталь backend'а x86-64).
    pub fn is_256bit(&self) -> bool {
        matches!(self, Ty::Vec8f | Ty::Vec4d)
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Clone, Debug)]
pub struct Program {
    pub fns: Vec<FnDef>,
    /// Целочисленные константы верхнего уровня `(const <имя> <int-literal>)`
    /// (E54-04); подставляются в выражения до sema проходом `consts::resolve`.
    pub consts: Vec<ConstDef>,
    /// Директивы верхнего уровня `(import "<относительный путь>")` (E54-05);
    /// обрабатываются `frontend::load_module` (после сборки пуст).
    pub imports: Vec<ImportDef>,
}

#[derive(Clone, Debug)]
pub struct ConstDef {
    pub name: String,
    pub value: i64,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ImportDef {
    pub path: String,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct FnDef {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Ty,
    pub body: Vec<Stmt>,
    pub span: Span,
    /// `(inline fn ...)`: тело встраивается в каждое место вызова,
    /// отдельной функции в сгенерированном коде нет.
    pub inline: bool,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Let {
        name: String,
        ty: Ty,
        value: Expr,
        span: Span,
    },
    /// `(set <имя> <expr>)` — присваивание уже объявленной переменной.
    Set {
        name: String,
        value: Expr,
        span: Span,
    },
    Ret {
        value: Option<Expr>,
        span: Span,
    },
    /// `(if <cond> <stmt>* (else <stmt>*)?)`
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Option<Vec<Stmt>>,
        span: Span,
    },
    /// `(while <cond> <stmt>*)`
    While {
        cond: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    Expr(Expr),
}

impl Stmt {
    pub fn span(&self) -> Span {
        match self {
            Stmt::Let { span, .. } => *span,
            Stmt::Set { span, .. } => *span,
            Stmt::Ret { span, .. } => *span,
            Stmt::If { span, .. } => *span,
            Stmt::While { span, .. } => *span,
            Stmt::Expr(e) => e.span(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Expr {
    Int {
        value: i64,
        span: Span,
    },
    Float {
        value: f64,
        span: Span,
    },
    /// Вещественный литерал `...f32`; значение уже f32, биты точные.
    Float32 {
        value: f32,
        span: Span,
    },
    Ident {
        name: String,
        span: Span,
    },
    /// Строковый литерал; живёт в `.rodata`, имеет тип `ptr`.
    Str {
        value: String,
        span: Span,
    },
    Call {
        op: String,
        args: Vec<Expr>,
        span: Span,
    },
}

impl Expr {
    pub fn span(&self) -> Span {
        match self {
            Expr::Int { span, .. } => *span,
            Expr::Float { span, .. } => *span,
            Expr::Float32 { span, .. } => *span,
            Expr::Ident { span, .. } => *span,
            Expr::Str { span, .. } => *span,
            Expr::Call { span, .. } => *span,
        }
    }
}
