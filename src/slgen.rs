//! Генератор типизированных случайных программ SandyLang (этап 39).
//!
//! По seed детерминированно строит корректную программу уровней L1–L6:
//! скалярная арифметика `i64`/`f32`/`f64` и конверсии, `let`/`set`,
//! `if`/`else`, ограниченные `while`-циклы, функции и `inline fn`,
//! ограниченная рекурсия, `print.*`, `sys.exit`.
//!
//! Что генератор ГАРАНТИРУЕТ (чтобы программа была определённой по SPEC §13):
//! * нет trap-исходов: делитель `i64.div`/`i64.rem` — положительный литерал
//!   (не 0 и не -1), деление float на ноль даёт inf/NaN по IEEE-754 и
//!   модель его повторяет;
//! * нет бесконечных циклов: `while` — счётчик с литеральным пределом;
//! * рекурсия — только шаблонная, с убывающим аргументом и малым входом;
//! * имена переменных уникальны; нет конструкций вне L1–L2;
//! * нет выражений, упирающихся в пул скретч-регистров кодогена: `_start`
//!   держит не более одного int-локала, циклы и глубокие цепочки живут в
//!   отдельных функциях, `inline fn` — без локальных `let`-ов, «тяжёлые»
//!   узлы выражений не вкладываются друг в друга. Глубокие цепочки
//!   `and/or/xor` (глубина 9–12) разрешены и ловят исторический дефект
//!   A36-01 на старом компиляторе.

use std::fmt::Write as _;

/// Максимальный реализованный уровень генератора (L1–L6).
pub const MAX_LEVEL: u8 = 6;

/// Параметры генерации.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub seed: u64,
    /// Уровень: 1 — скаляры/конверсии/печать; 2 — + управление, функции,
    /// циклы, `inline fn`, ограниченная рекурсия; 3 — + память
    /// (`alloc_aligned`, load/store, `ptr.add`, строки); 4 — + SIMD
    /// (`vec*`, `sse.*`/`avx.*`/`aes.*`/`sse4.crc32c`); 5 — + однопоточные
    /// `atomic.*`; 6 — + векторизуемые циклы (маски, редукции, хвосты,
    /// алиасы, границы N) для differential-тестирования вариантов
    /// `default`/`--no-vec`/`--vec-reduce`/`--no-vec --vec-reduce`/`--bounds-check`.
    pub level: u8,
    /// Разрешать `inline fn` (вызов семантически обычный).
    pub inline_fns: bool,
}

impl Options {
    pub fn new(seed: u64, level: u8) -> Self {
        Self {
            seed,
            level,
            inline_fns: true,
        }
    }
}

/// Детерминированный xorshift64*: один и тот же seed всегда даёт один и тот
/// же текст программы.
struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
        if state == 0 {
            state = 0x1234_5678_9ABC_DEF1;
        }
        Self { state }
    }

    fn next(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[(self.next() as usize) % items.len()]
    }

    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % ((hi - lo + 1) as u64)) as i64
    }
}

/// Типизированное окружение функции: имена переменных по типам.
#[derive(Default, Clone)]
struct Ctx {
    ints: Vec<String>,
    floats: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FnKind {
    /// Обычная или inline функция с 1–2 параметрами `i64`, возвращает `i64`.
    Plain { arity: usize, recursive: bool },
    /// `() -> i64` с ограниченным `while`-циклом (2 локальные переменные).
    Loop,
    /// `() -> i64` с операциями памяти (L3).
    Mem,
    /// `() -> i64` с SIMD/AES/CRC32C (L4).
    Simd,
    /// `() -> i64` с атомиками (L5, один поток).
    Atomic,
    /// `() -> i64` с векторизуемым циклом-маской (L6).
    VecMask,
    /// `() -> i64` с векторизуемой редукцией суммы (L6).
    VecReduce,
    /// `() -> i64` с маскированной редукцией и знаком нуля (L6).
    VecMaskReduce,
    /// `() -> i64` с алиасами: same-base и перекрытие сдвигом (L6).
    VecAlias,
    /// `() -> i64` с непересекающимися диапазонами одной аллокации (L6).
    VecRange,
}

struct FnInfo {
    name: String,
    kind: FnKind,
}

struct Gen {
    rng: Rng,
    opts: Options,
    id: usize,
    helpers: Vec<FnInfo>,
}

const INT_LITS: &[&str] = &[
    "0", "1", "2", "3", "5", "7", "-1", "-2", "-3", "10", "42", "100", "-100", "12345", "-777",
    "1000000",
];

const INT_MASKS: &[&str] = &["0", "1", "3", "7", "-1", "255", "65535", "-256"];

const F64_LITS: &[&str] = &[
    "0.0", "-0.0", "1.0", "-1.0", "0.5", "-0.5", "1.5", "2.5", "-3.25", "0.1", "1e3", "1e15",
    "-7.75", "123.456", "1e-3", "3.14159", "-2.0",
];

const F64_DIVISORS: &[&str] = &["1.0", "2.0", "-3.0", "0.5", "4.0", "0.0"];

const SHIFT_COUNTS: &[&str] = &["0", "1", "7", "31", "63", "64", "65", "3"];

const STRINGS: &[&str] = &["ok\n", "gen:x\n", "a b c\n", "hello\tworld\n"];

/// Скалярная константа float нужного типа для генерации L6.
fn vec_const(ty: &str, lit: &str) -> String {
    if ty == "f64" {
        lit.to_string()
    } else {
        format!("(f64.to_f32 {lit})")
    }
}

/// Нулевой литерал нужного типа (f32 — через конверсию i64.to_f32).
fn vec_zero(ty: &str) -> String {
    if ty == "f64" {
        "0.0".to_string()
    } else {
        "(i64.to_f32 0)".to_string()
    }
}

/// Отрицательный ноль `-0.0` нужного типа (для проверки знака нуля).
fn vec_neg_zero(ty: &str) -> String {
    if ty == "f64" {
        "(f64.div 0.0 -1.0)".to_string()
    } else {
        "(f64.to_f32 (f64.div 0.0 -1.0))".to_string()
    }
}

/// Конверсия i64-выражения в скалярный тип цикла.
fn vec_i64_conv(ty: &str, expr: &str) -> String {
    if ty == "f64" {
        format!("(i64.to_f64 {expr})")
    } else {
        format!("(i64.to_f32 {expr})")
    }
}

/// Загрузка сырых битов float-элемента как i64 (f32 — нуль-расширение u32).
fn vec_bits_load(ty: &str, base: &str, off: &str) -> String {
    if ty == "f64" {
        format!("(load.i64 {base} {off})")
    } else {
        format!("(load.u32 {base} {off})")
    }
}

impl Gen {
    fn new(opts: Options) -> Self {
        Self {
            rng: Rng::new(opts.seed),
            opts,
            id: 0,
            helpers: Vec::new(),
        }
    }

    fn fresh(&mut self, prefix: &str) -> String {
        let n = self.id;
        self.id += 1;
        format!("{prefix}{n}")
    }

    fn int_atom(&mut self, ctx: &Ctx) -> String {
        if !ctx.ints.is_empty() && self.rng.chance(2, 5) {
            self.rng.pick(&ctx.ints).clone()
        } else {
            self.rng.pick(INT_LITS).to_string()
        }
    }

    /// Простое `i64`-выражение: одна операция над атомами.
    fn int_simple(&mut self, ctx: &Ctx) -> String {
        match self.rng.below(8) {
            0..=4 => {
                let op = *self.rng.pick(&[
                    "i64.add", "i64.sub", "i64.mul", "i64.and", "i64.or", "i64.xor",
                ]);
                let a = self.int_atom(ctx);
                let b = if op == "i64.and" {
                    self.rng.pick(INT_MASKS).to_string()
                } else {
                    self.int_atom(ctx)
                };
                format!("({op} {a} {b})")
            }
            5..=6 => {
                let op = *self
                    .rng
                    .pick(&["i64.eq", "i64.ne", "i64.lt", "i64.le", "i64.gt", "i64.ge"]);
                let a = self.int_atom(ctx);
                let b = self.int_atom(ctx);
                format!("({op} {a} {b})")
            }
            _ => self.int_atom(ctx),
        }
    }

    /// Выражение типа `i64` глубины `depth` (0 — атом, 1 — операция над
    /// атомами, включая «тяжёлые» ctz/конверсии/деление/сдвиги/сравнения,
    /// 2 — арифметика над простыми выражениями). Тяжёлые узлы не
    /// вкладываются друг в друга — защита от исчерпания пула кодогена.
    fn int_expr(&mut self, ctx: &Ctx, depth: u32) -> String {
        if depth == 0 {
            return self.int_atom(ctx);
        }
        if depth == 1 {
            match self.rng.below(14) {
                0..=7 => self.int_simple(ctx),
                8 => {
                    let op = if self.rng.chance(1, 2) {
                        "i64.div"
                    } else {
                        "i64.rem"
                    };
                    let a = self.int_atom(ctx);
                    let b = self.rng.range(2, 13);
                    format!("({op} {a} {b})")
                }
                9 => {
                    let op = *self.rng.pick(&["i64.shl", "i64.shr", "i64.sar"]);
                    let a = self.int_atom(ctx);
                    let k = self.rng.pick(SHIFT_COUNTS);
                    format!("({op} {a} {k})")
                }
                10 => {
                    let a = self.int_atom(ctx);
                    format!("(i64.ctz (i64.or {a} 1))")
                }
                11 => {
                    let f = self.f64_expr(ctx, 0);
                    format!("(f64.to_i64 {f})")
                }
                12 => {
                    let f = self.f32_expr(0);
                    format!("(f32.to_i64 {f})")
                }
                _ => self.int_atom(ctx),
            }
        } else {
            match self.rng.below(8) {
                0..=5 => {
                    let op = *self.rng.pick(&[
                        "i64.add", "i64.sub", "i64.mul", "i64.and", "i64.or", "i64.xor",
                    ]);
                    let a = self.int_simple(ctx);
                    let b = self.int_simple(ctx);
                    format!("({op} {a} {b})")
                }
                6 => {
                    let op = *self
                        .rng
                        .pick(&["i64.eq", "i64.ne", "i64.lt", "i64.le", "i64.gt", "i64.ge"]);
                    let a = self.int_simple(ctx);
                    let b = self.int_atom(ctx);
                    format!("({op} {a} {b})")
                }
                _ => self.int_simple(ctx),
            }
        }
    }

    fn f64_atom(&mut self, ctx: &Ctx) -> String {
        if !ctx.floats.is_empty() && self.rng.chance(1, 3) {
            self.rng.pick(&ctx.floats).clone()
        } else {
            self.rng.pick(F64_LITS).to_string()
        }
    }

    fn f64_expr(&mut self, ctx: &Ctx, depth: u32) -> String {
        if depth == 0 {
            return self.f64_atom(ctx);
        }
        match self.rng.below(10) {
            0..=4 => {
                let op = *self.rng.pick(&["f64.add", "f64.sub", "f64.mul"]);
                let a = self.f64_expr(ctx, depth - 1);
                let b = self.f64_expr(ctx, depth - 1);
                format!("({op} {a} {b})")
            }
            5..=6 => {
                let a = self.f64_expr(ctx, depth - 1);
                let b = *self.rng.pick(F64_DIVISORS);
                format!("(f64.div {a} {b})")
            }
            7 => {
                let b = *self.rng.pick(F64_DIVISORS);
                format!("(f64.div {} {b})", self.f64_atom(ctx))
            }
            8 => {
                let i = self.int_atom(ctx);
                format!("(i64.to_f64 {i})")
            }
            _ => self.f64_atom(ctx),
        }
    }

    fn f32_atom(&mut self) -> String {
        format!("(f64.to_f32 {})", self.rng.pick(F64_LITS))
    }

    fn f32_expr(&mut self, depth: u32) -> String {
        if depth == 0 || self.rng.chance(1, 2) {
            return self.f32_atom();
        }
        let op = *self.rng.pick(&["f32.add", "f32.sub", "f32.mul", "f32.div"]);
        let a = self.f32_expr(depth - 1);
        let b = if op == "f32.div" {
            format!(
                "(f64.to_f32 {})",
                self.rng.pick(&["2.0", "0.5", "-3.0", "4.0"])
            )
        } else {
            self.f32_expr(depth - 1)
        };
        format!("({op} {a} {b})")
    }

    /// Право-вложенная цепочка `and/or/xor` с нейтральным левым операндом:
    /// истинная семантика сохраняет базу, а исторический дефект A36-01
    /// (исчерпание 9 GPR на старом компиляторе) даёт неверный результат.
    fn deep_int_expr(&mut self) -> String {
        let ops = [("i64.and", "-1"), ("i64.or", "0"), ("i64.xor", "0")];
        let (op, left) = *self.rng.pick(&ops);
        let depth = 9 + self.rng.below(4) as u32; // 9..=12
        let base = match self.rng.below(3) {
            0 => "(i64.add 6 3)".to_string(),
            1 => "(i64.sub 9 4)".to_string(),
            _ => format!(
                "(i64.mul {} {})",
                self.rng.range(-9, 9),
                self.rng.range(2, 9)
            ),
        };
        let mut e = base;
        for _ in 0..depth {
            e = format!("({op} {left} {e})");
        }
        e
    }

    fn set_stmt(&mut self, ctx: &Ctx) -> String {
        let v = self.rng.pick(&ctx.ints).clone();
        let e = self.int_expr(ctx, 1);
        format!("  (set {v} {e})")
    }

    fn if_stmt(&mut self, ctx: &Ctx) -> String {
        let v = self.rng.pick(&ctx.ints).clone();
        let cond = self.int_simple(ctx);
        let then_e = self.int_expr(ctx, 1);
        let else_e = self.int_expr(ctx, 1);
        format!("  (if {cond}\n    (set {v} {then_e})\n    (else (set {v} {else_e})))")
    }

    /// Обычная / inline / рекурсивная функция с 1–2 параметрами `i64`.
    fn emit_plain_helper(
        &mut self,
        name: &str,
        arity: usize,
        recursive: bool,
        inline: bool,
    ) -> String {
        let params: Vec<String> = (0..arity).map(|p| format!("p{p}")).collect();
        let params_text = params
            .iter()
            .map(|p| format!("({p} i64)"))
            .collect::<Vec<_>>()
            .join(" ");

        if recursive {
            // f(p0) = 0 при p0 <= 0, иначе p0 + f(p0 - 1): завершается на
            // любом входе (глубина = max(0, p0) вызовов).
            return format!(
                "(fn {name} (({p} i64)) i64\n  (if (i64.le {p} 0)\n    (ret 0)\n    (else (ret (i64.add {p} (call {name} (i64.sub {p} 1))))))\n)",
                p = params[0]
            );
        }

        let mut ctx = Ctx {
            ints: params.clone(),
            floats: Vec::new(),
        };

        // `inline fn` встраивается в место вызова, поэтому тело крошечное:
        // без локальных `let`-ов, только параметры и один `ret` — иначе
        // встраивание + прижатые переменные `_start` исчерпывают пул.
        if inline {
            let op = *self
                .rng
                .pick(&["i64.add", "i64.sub", "i64.xor", "i64.mul", "i64.or"]);
            let lit = self.rng.pick(INT_LITS).to_string();
            let e = if params.len() >= 2 && self.rng.chance(1, 2) {
                format!("({op} {} {})", params[0], params[1])
            } else {
                format!("({op} {} {lit})", params[0])
            };
            return format!("(inline fn {name} ({params_text}) i64\n  (ret {e}))");
        }

        let mut body = String::new();
        let n_locals = 1 + self.rng.below(2);
        for _ in 0..n_locals {
            let v = self.fresh("v");
            let init = self.rng.pick(INT_LITS).to_string();
            let _ = writeln!(body, "  (let ({v} i64) {init})");
            ctx.ints.push(v);
        }
        if self.rng.chance(1, 2) {
            let f = self.fresh("d");
            let init = self.rng.pick(F64_LITS).to_string();
            let _ = writeln!(body, "  (let ({f} f64) {init})");
            ctx.floats.push(f);
        }
        let n_stmts = 1 + self.rng.below(2);
        for _ in 0..n_stmts {
            if self.rng.chance(1, 3) {
                let stmt = self.if_stmt(&ctx);
                let _ = writeln!(body, "{stmt}");
            } else {
                let stmt = self.set_stmt(&ctx);
                let _ = writeln!(body, "{stmt}");
            }
        }
        if self.rng.chance(1, 4) {
            let cond = self.int_simple(&ctx);
            let e = self.int_expr(&ctx, 1);
            let _ = writeln!(
                body,
                "  (if {cond}\n    (print.i64 {e})\n    (else (print.i64 0)))"
            );
        }
        let ret_expr = if !ctx.floats.is_empty() && self.rng.chance(1, 3) {
            let f = self.rng.pick(&ctx.floats).clone();
            format!("(f64.to_i64 {f})")
        } else {
            let p = self.rng.pick(&params).clone();
            let a = self.int_expr(&ctx, 1);
            let op = *self.rng.pick(&["i64.add", "i64.sub", "i64.xor"]);
            format!("({op} {p} {a})")
        };
        let _ = writeln!(body, "  (ret {ret_expr})");
        format!("(fn {name} ({params_text}) i64\n{body})")
    }

    /// `() -> i64` с ограниченным `while`: 2 локальные переменные.
    fn emit_loop_helper(&mut self, name: &str) -> String {
        let i = self.fresh("w");
        let s = self.fresh("a");
        let limit = self.rng.range(1, 6);
        let mul = self.rng.range(1, 5);
        let add = self.rng.range(0, 9);
        let init = self.rng.range(0, 5);
        format!(
            "(fn {name} () i64\n  (let ({i} i64) 0)\n  (let ({s} i64) {init})\n  (while (i64.lt {i} {limit})\n    (set {s} (i64.add {s} (i64.add (i64.mul {i} {mul}) {add})))\n    (set {i} (i64.add {i} 1)))\n  (ret {s}))"
        )
    }

    /// Выбор литерала `i64` из безопасного набора (в т.ч. отрицательные).
    fn lit_i64(&mut self) -> String {
        self.rng.pick(INT_LITS).to_string()
    }

    /// `() -> i64` с операциями памяти L3: все доступы в границах буфера и
    /// выровнены по размеру элемента.
    fn emit_mem_helper(&mut self, name: &str) -> String {
        let p = self.fresh("p");
        let a = self.fresh("a");
        let size: i64 = if self.rng.chance(1, 3) { 128 } else { 64 };
        let mut body = String::new();
        let _ = writeln!(body, "  (let ({p} ptr) (alloc_aligned {size} 64))");
        let _ = writeln!(body, "  (let ({a} i64) {})", self.rng.range(0, 100));
        let mut extra: Option<String> = None;
        let ops = 4 + self.rng.below(3);
        for _ in 0..ops {
            match self.rng.below(8) {
                0 => {
                    let off = self.rng.range(0, size / 8 - 1) * 8;
                    let v = self.lit_i64();
                    let _ = writeln!(body, "  (store.i64 {p} {off} {v})");
                    let _ = writeln!(body, "  (set {a} (i64.add {a} (load.i64 {p} {off})))");
                }
                1 => {
                    let (op, w) = *self.rng.pick(&[("u8", 1i64), ("u16", 2), ("u32", 4)]);
                    let off = self.rng.range(0, size / w - 1) * w;
                    let v = self.lit_i64();
                    let _ = writeln!(body, "  (store.{op} {p} {off} {v})");
                    let _ = writeln!(body, "  (set {a} (i64.add {a} (load.{op} {p} {off})))");
                }
                2 => {
                    let off = self.rng.range(0, size / 8 - 1) * 8;
                    let v = self.rng.pick(F64_LITS).to_string();
                    let _ = writeln!(body, "  (store.f64 {p} {off} {v})");
                    let _ = writeln!(body, "  (print.f64 (load.f64 {p} {off}))");
                }
                3 => {
                    let off = self.rng.range(0, size / 4 - 1) * 4;
                    let v = self.rng.pick(F64_LITS).to_string();
                    let _ = writeln!(body, "  (store.f32 {p} {off} (f64.to_f32 {v}))");
                    let _ = writeln!(body, "  (print.hex64 (load.u32 {p} {off}))");
                }
                4 => {
                    // Строковый литерал читаем без локальной переменной
                    // (локальные p/a/q не должны переиспользоваться под
                    // указатель на литерал: литерал — короче 8 байт).
                    let _ = writeln!(body, "  (print.i64 (str.len \"abcdef\"))");
                    let _ = writeln!(body, "  (print.i64 (load.u8 (str.ptr \"abcdef\") 0))");
                    let _ = writeln!(body, "  (print.i64 (load.u8 (str.ptr \"abcdef\") 5))");
                }
                5 => {
                    if extra.is_none() {
                        let q = self.fresh("q");
                        let off = self.rng.range(1, size / 8 - 3) * 8;
                        let v = self.lit_i64();
                        let _ = writeln!(body, "  (let ({q} ptr) (ptr.add {p} {off}))");
                        let _ = writeln!(body, "  (store.i64 {q} 0 {v})");
                        let _ = writeln!(body, "  (set {a} (i64.add {a} (load.i64 {p} {off})))");
                        extra = Some(q);
                    } else {
                        let off = self.rng.range(0, size / 8 - 1) * 8;
                        let v = self.lit_i64();
                        let _ = writeln!(body, "  (store.i64 {p} {off} {v})");
                        let _ = writeln!(body, "  (set {a} (i64.add {a} (load.i64 {p} {off})))");
                    }
                }
                6 => {
                    if let Some(ref q) = extra {
                        let q = q.clone();
                        let _ = writeln!(body, "  (store.ptr {p} 0 {q})");
                        let _ = writeln!(body, "  (set {q} (load.ptr {p} 0))");
                        let _ = writeln!(body, "  (set {a} (i64.add {a} (load.i64 {q} 0)))");
                    } else {
                        let off = self.rng.range(0, size / 8 - 1) * 8;
                        let v = self.lit_i64();
                        let _ = writeln!(body, "  (store.i64 {p} {off} {v})");
                        let _ = writeln!(body, "  (set {a} (i64.add {a} (load.i64 {p} {off})))");
                    }
                }
                _ => {
                    let off = self.rng.range(1, size / 8 - 2) * 8;
                    let v = self.lit_i64();
                    let _ = writeln!(body, "  (store.i64 {p} {off} {v})");
                    let _ = writeln!(body, "  (print.hex64 (load.i64 {p} {off}))");
                }
            }
        }
        let _ = writeln!(body, "  (ret {a})");
        format!("(fn {name} () i64\n{body})")
    }

    fn dump_vec32(&self, p: &str) -> String {
        format!(
            "  (print.hex64 (load.i64 {p} 0))\n  (print.hex64 (load.i64 {p} 8))\n  (print.hex64 (load.i64 {p} 16))\n  (print.hex64 (load.i64 {p} 24))\n"
        )
    }

    fn dump_vec16(&self, p: &str, off: i64) -> String {
        format!(
            "  (print.hex64 (load.i64 {p} {off}))\n  (print.hex64 (load.i64 {p} {}))\n",
            off + 8
        )
    }

    /// `() -> i64` с SIMD-операциями L4 (без `rsqrt_ps` и без NaN-исходов:
    /// операнды положительные, делители ненулевые; включает переносимые
    /// `vec.*` — E59-02).
    fn emit_simd_helper(&mut self, name: &str) -> String {
        let p = self.fresh("p");
        let mut body = String::new();
        let _ = writeln!(body, "  (let ({p} ptr) (alloc_aligned 64 64))");
        let sections = 1 + self.rng.below(2); // 1..=2
        let pos = ["0.5", "1.25", "2.0", "2.5", "3.5", "4.0", "0.25", "1.5"];
        for _ in 0..sections {
            match self.rng.below(7) {
                0 => {
                    // vec8f
                    let a = self.fresh("v");
                    let b = self.fresh("v");
                    let l1 = *self.rng.pick(&pos);
                    let l2 = *self.rng.pick(&pos);
                    let _ = writeln!(
                        body,
                        "  (let ({a} vec8f) (avx.broadcast_ss (f64.to_f32 {l1})))"
                    );
                    let _ = writeln!(
                        body,
                        "  (let ({b} vec8f) (avx.broadcast_ss (f64.to_f32 {l2})))"
                    );
                    let expr = match self.rng.below(10) {
                        0 => format!("(avx.add_ps {a} {b})"),
                        1 => format!("(avx.sub_ps {a} {b})"),
                        2 => format!("(avx.mul_ps {a} {b})"),
                        3 => format!("(avx.div_ps {a} {b})"),
                        4 => format!("(avx.sqrt_ps {a})"),
                        5 => format!("(avx.min_ps {a} {b})"),
                        6 => format!("(avx.max_ps {a} {b})"),
                        7 => format!("(avx.hadd_ps {a} {b})"),
                        8 => format!("(avx.blendv_ps {a} {b} (avx.cmp_lt_ps {a} {b}))"),
                        _ => {
                            let c = *self.rng.pick(&["avx.and_ps", "avx.or_ps", "avx.xor_ps"]);
                            format!("({c} {a} {b})")
                        }
                    };
                    let _ = writeln!(body, "  (avx.store_ps {p} 0 {expr})");
                    body.push_str(&self.dump_vec32(&p));
                    let cmp = *self.rng.pick(&[
                        "avx.cmp_eq_ps",
                        "avx.cmp_ne_ps",
                        "avx.cmp_lt_ps",
                        "avx.cmp_le_ps",
                        "avx.cmp_gt_ps",
                        "avx.cmp_ge_ps",
                    ]);
                    let _ = writeln!(body, "  (print.hex64 (avx.movemask_ps ({cmp} {a} {b})))");
                    let _ = writeln!(
                        body,
                        "  (store.f32 {p} 0 (avx.reduce_add_ps (avx.load_ps {p} 0)))"
                    );
                    let _ = writeln!(body, "  (print.hex64 (load.u32 {p} 0))");
                }
                1 => {
                    // vec4d
                    let a = self.fresh("v");
                    let b = self.fresh("v");
                    let l1 = *self.rng.pick(&pos);
                    let l2 = *self.rng.pick(&pos);
                    let _ = writeln!(body, "  (let ({a} vec4d) (avx.broadcast_sd {l1}))");
                    let _ = writeln!(body, "  (let ({b} vec4d) (avx.broadcast_sd {l2}))");
                    let expr = match self.rng.below(9) {
                        0 => format!("(avx.add_pd {a} {b})"),
                        1 => format!("(avx.sub_pd {a} {b})"),
                        2 => format!("(avx.mul_pd {a} {b})"),
                        3 => format!("(avx.div_pd {a} {b})"),
                        4 => format!("(avx.sqrt_pd {a})"),
                        5 => format!("(avx.min_pd {a} {b})"),
                        6 => format!("(avx.max_pd {a} {b})"),
                        7 => format!("(avx.hadd_pd {a} {b})"),
                        _ => format!("(avx.blendv_pd {a} {b} (avx.cmp_lt_pd {a} {b}))"),
                    };
                    let _ = writeln!(body, "  (avx.store_pd {p} 0 {expr})");
                    body.push_str(&self.dump_vec32(&p));
                    let _ = writeln!(
                        body,
                        "  (print.hex64 (avx.movemask_pd (avx.cmp_lt_pd {a} {b})))"
                    );
                    let _ = writeln!(
                        body,
                        "  (print.f64 (avx.reduce_add_pd (avx.load_pd {p} 0)))"
                    );
                }
                2 => {
                    // vec4f / sse
                    let a = self.fresh("v");
                    let b = self.fresh("v");
                    let l1 = *self.rng.pick(&pos);
                    let l2 = *self.rng.pick(&pos);
                    let _ = writeln!(
                        body,
                        "  (let ({a} vec4f) (sse.broadcast_ss (f64.to_f32 {l1})))"
                    );
                    let _ = writeln!(
                        body,
                        "  (let ({b} vec4f) (sse.broadcast_ss (f64.to_f32 {l2})))"
                    );
                    let expr = match self.rng.below(5) {
                        0 => format!("(sse.add_ps {a} {b})"),
                        1 => format!("(sse.sub_ps {a} {b})"),
                        2 => format!("(sse.mul_ps {a} {b})"),
                        3 => format!("(sse.div_ps {a} {b})"),
                        _ => format!("(sse.hadd_ps {a} {b})"),
                    };
                    let _ = writeln!(body, "  (sse.store_ps {p} 0 {expr})");
                    body.push_str(&self.dump_vec16(&p, 0));
                    let _ = writeln!(
                        body,
                        "  (store.f32 {p} 0 (sse.extract_f32_0 (sse.load_ps {p} 0)))"
                    );
                    let _ = writeln!(body, "  (print.hex64 (load.u32 {p} 0))");
                }
                3 => {
                    // vec4i / epi32
                    let x = self.fresh("v");
                    let y = self.fresh("v");
                    let c1 = self.rng.range(-100, 100);
                    let c2 = self.rng.range(-100, 100);
                    let _ = writeln!(body, "  (let ({x} vec4i) (sse.broadcast_epi32 {c1}))");
                    let _ = writeln!(body, "  (let ({y} vec4i) (sse.broadcast_epi32 {c2}))");
                    let expr = match self.rng.below(6) {
                        0 => format!("(sse.add_epi32 {x} {y})"),
                        1 => format!("(sse.sub_epi32 {x} {y})"),
                        2 => format!("(sse.mul_epi32 {x} {y})"),
                        3 => format!("(sse.and_epi32 {x} {y})"),
                        4 => format!("(sse.xor_si128 {x} {y})"),
                        _ => {
                            let u1 = self.rng.range(0, 255);
                            let u2 = if self.rng.chance(1, 2) {
                                u1
                            } else {
                                self.rng.range(0, 255)
                            };
                            format!(
                                "(sse.cmpeq_epi8 (sse.broadcast_u8 {u1}) (sse.broadcast_u8 {u2}))"
                            )
                        }
                    };
                    let _ = writeln!(body, "  (sse.store_epi32 {p} 0 {expr})");
                    body.push_str(&self.dump_vec16(&p, 0));
                    let _ = writeln!(
                        body,
                        "  (print.hex64 (sse.movemask_epi8 (sse.load_epi32 {p} 0)))"
                    );
                }
                4 => {
                    // AES-раунд
                    let a1 = self.lit_i64();
                    let a2 = self.lit_i64();
                    let k1 = self.lit_i64();
                    let k2 = self.lit_i64();
                    let _ = writeln!(body, "  (store.i64 {p} 0 {a1})");
                    let _ = writeln!(body, "  (store.i64 {p} 8 {a2})");
                    let _ = writeln!(body, "  (store.i64 {p} 16 {k1})");
                    let _ = writeln!(body, "  (store.i64 {p} 24 {k2})");
                    let op = *self.rng.pick(&[
                        "aes.enc",
                        "aes.enc_last",
                        "aes.dec",
                        "aes.dec_last",
                        "aes.imc",
                    ]);
                    if op == "aes.imc" {
                        let _ = writeln!(
                            body,
                            "  (sse.store_epi32 {p} 32 ({op} (sse.load_epi32 {p} 0)))"
                        );
                    } else {
                        let _ = writeln!(
                            body,
                            "  (sse.store_epi32 {p} 32 ({op} (sse.load_epi32 {p} 0) (sse.load_epi32 {p} 16)))"
                        );
                    }
                    body.push_str(&self.dump_vec16(&p, 32));
                }
                5 => {
                    // CRC32C
                    let v = self.lit_i64();
                    let d = self.lit_i64();
                    let _ = writeln!(body, "  (print.hex64 (sse4.crc32_u64 {v} {d}))");
                    let _ = writeln!(
                        body,
                        "  (print.hex64 (sse4.crc32_u64 (sse4.crc32_u64 {d} {v}) {d}))"
                    );
                }
                _ => {
                    // Переносимые операции vec.* (E59-02): splat/add/mul/store/load
                    // на всех четырёх типах вектора (без деления и NaN-исходов).
                    match self.rng.below(4) {
                        0 => {
                            let a = self.fresh("v");
                            let b = self.fresh("v");
                            let c = self.fresh("v");
                            let l1 = *self.rng.pick(&pos);
                            let l2 = *self.rng.pick(&pos);
                            let _ =
                                writeln!(body, "  (let ({a} vec8f) (vec.splat (f64.to_f32 {l1})))");
                            let _ =
                                writeln!(body, "  (let ({b} vec8f) (vec.splat (f64.to_f32 {l2})))");
                            let _ = writeln!(
                                body,
                                "  (vec.store {p} 0 (vec.mul (vec.add {a} {b}) {b}))"
                            );
                            let _ = writeln!(body, "  (let ({c} vec8f) (vec.load {p} 0))");
                            let _ = writeln!(body, "  (vec.store {p} 0 (vec.add {c} {a}))");
                            body.push_str(&self.dump_vec32(&p));
                            let _ = writeln!(body, "  (print.hex64 (load.i64 {p} 0))");
                        }
                        1 => {
                            let a = self.fresh("v");
                            let b = self.fresh("v");
                            let c = self.fresh("v");
                            let l1 = *self.rng.pick(&pos);
                            let l2 = *self.rng.pick(&pos);
                            let _ = writeln!(body, "  (let ({a} vec4d) (vec.splat {l1}))");
                            let _ = writeln!(body, "  (let ({b} vec4d) (vec.splat {l2}))");
                            let _ = writeln!(
                                body,
                                "  (vec.store {p} 0 (vec.mul (vec.add {a} {b}) {b}))"
                            );
                            let _ = writeln!(body, "  (let ({c} vec4d) (vec.load {p} 0))");
                            let _ = writeln!(body, "  (vec.store {p} 0 (vec.add {c} {a}))");
                            body.push_str(&self.dump_vec32(&p));
                            let _ = writeln!(body, "  (print.hex64 (load.i64 {p} 24))");
                        }
                        2 => {
                            let a = self.fresh("v");
                            let b = self.fresh("v");
                            let l1 = *self.rng.pick(&pos);
                            let l2 = *self.rng.pick(&pos);
                            let _ =
                                writeln!(body, "  (let ({a} vec4f) (vec.splat (f64.to_f32 {l1})))");
                            let _ =
                                writeln!(body, "  (let ({b} vec4f) (vec.splat (f64.to_f32 {l2})))");
                            let _ = writeln!(
                                body,
                                "  (vec.store {p} 0 (vec.mul (vec.add {a} {b}) {b}))"
                            );
                            body.push_str(&self.dump_vec16(&p, 0));
                            let _ = writeln!(body, "  (store.f32 {p} 0 (load.f32 {p} 4))");
                            let _ = writeln!(body, "  (print.hex64 (load.u32 {p} 0))");
                        }
                        _ => {
                            let x = self.fresh("v");
                            let y = self.fresh("v");
                            let z = self.fresh("v");
                            let c1 = self.rng.range(-100, 100);
                            let c2 = self.rng.range(-100, 100);
                            let _ = writeln!(body, "  (let ({x} vec4i) (vec.splat {c1}))");
                            let _ = writeln!(body, "  (let ({y} vec4i) (vec.splat {c2}))");
                            let _ = writeln!(
                                body,
                                "  (vec.store {p} 0 (vec.mul (vec.add {x} {y}) {y}))"
                            );
                            let _ = writeln!(body, "  (let ({z} vec4i) (vec.load {p} 0))");
                            let _ = writeln!(body, "  (vec.store {p} 0 (vec.add {z} {x}))");
                            body.push_str(&self.dump_vec16(&p, 0));
                            let _ = writeln!(body, "  (print.hex64 (load.i64 {p} 0))");
                        }
                    }
                }
            }
        }
        let _ = writeln!(body, "  (ret 0)");
        format!("(fn {name} () i64\n{body})")
    }

    /// `() -> i64` с однопоточными атомиками L5 (выравнивание по 8).
    fn emit_atomic_helper(&mut self, name: &str) -> String {
        let p = self.fresh("p");
        let a = self.fresh("a");
        let mut body = String::new();
        let _ = writeln!(body, "  (let ({p} ptr) (alloc_aligned 64 64))");
        let _ = writeln!(body, "  (let ({a} i64) {})", self.rng.range(0, 50));
        let off = self.rng.range(0, 7) * 8;
        let v1 = self.lit_i64();
        let v2 = self.lit_i64();
        let _ = writeln!(body, "  (atomic.store_i64 {p} {off} {v1})");
        let _ = writeln!(body, "  (print.hex64 (atomic.load_i64 {p} {off}))");
        let _ = writeln!(
            body,
            "  (set {a} (i64.add {a} (atomic.add_i64 {p} {off} {v2})))"
        );
        let _ = writeln!(body, "  (print.hex64 (atomic.load_i64 {p} {off}))");
        let off2 = (off + 8) % 56;
        let v3 = self.lit_i64();
        let _ = writeln!(body, "  (atomic.store_i64 {p} {off2} {v3})");
        let _ = writeln!(
            body,
            "  (set {a} (i64.add {a} (atomic.load_i64 {p} {off2})))"
        );
        let _ = writeln!(body, "  (ret {a})");
        format!("(fn {name} () i64\n{body})")
    }

    /// Маска по значению `v` (верхнеуровневое `if` без загрузок в ветвях).
    fn vec_mask_expr(&mut self, ty: &str, v: &str) -> String {
        let c = |lit: &str| vec_const(ty, lit);
        match self.rng.below(6) {
            0 => format!("({ty}.gt {v} {})", c("0.0")),
            1 => format!("({ty}.le {v} {})", c("1.5")),
            2 => format!(
                "(i64.and ({ty}.gt {v} {}) ({ty}.lt {v} {}))",
                c("-2.0"),
                c("3.0")
            ),
            3 => format!(
                "(i64.or ({ty}.lt {v} {}) ({ty}.gt {v} {}))",
                c("0.0"),
                c("2.0")
            ),
            4 => format!("(i64.eq ({ty}.lt {v} {}) 0)", c("0.0")),
            _ => format!("(i64.eq ({ty}.eq {v} {}) 0)", c("1.0")),
        }
    }

    /// Смещение элемента по индексу `idx`: относительно `init` (для
    /// отрицательного INIT сохраняет доступ в границах буфера).
    fn vec_rel(idx: &str, init: i64, sz: i64) -> String {
        if init == 0 {
            format!("(i64.mul {idx} {sz})")
        } else {
            format!("(i64.mul (i64.sub {idx} {init}) {sz})")
        }
    }

    /// L6: векторизуемый цикл с маской, хвостами и граничными N.
    fn emit_vec_mask_helper(&mut self, name: &str) -> String {
        let ty = if self.rng.chance(1, 2) { "f64" } else { "f32" };
        let (sz, lanes) = if ty == "f64" { (8i64, 4i64) } else { (4, 8) };
        let counts = [
            0,
            1,
            lanes - 1,
            lanes,
            lanes + 1,
            2 * lanes - 1,
            2 * lanes,
            2 * lanes + 1,
            16,
            32,
            33,
        ];
        let count = *self.rng.pick(&counts);
        let init = *self.rng.pick(&[0i64, -1, -2]);
        let n = init + count;
        let a = self.fresh("a");
        let b = self.fresh("b");
        let k = self.fresh("k");
        let i = self.fresh("i");
        let s = self.fresh("s");
        let p = self.fresh("p");
        let v = self.fresh("v");
        let r = self.fresh("r");
        let ma = self.rng.range(1, 3);
        let aa = self.rng.range(-4, 4);
        let mb = self.rng.range(1, 3);
        let ab = self.rng.range(-4, 4);
        let cond = self.vec_mask_expr(ty, &v);
        let rel = Self::vec_rel(&i, init, sz);
        let va = vec_i64_conv(ty, &format!("(i64.add (i64.mul {k} {ma}) {aa})"));
        let vb = vec_i64_conv(ty, &format!("(i64.add (i64.mul {k} {mb}) {ab})"));
        let bits = vec_bits_load(ty, &b, &format!("(i64.mul {p} {sz})"));
        format!(
            "(fn {name} () i64\n  (let ({a} ptr) (alloc_aligned 1024 64))\n  (let ({b} ptr) (alloc_aligned 1024 64))\n  (let ({k} i64) 0)\n  (while (i64.lt {k} {count})\n    (store.{ty} {a} (i64.mul {k} {sz}) {va})\n    (store.{ty} {b} (i64.mul {k} {sz}) {vb})\n    (set {k} (i64.add {k} 1)))\n  (let ({i} i64) {init})\n  (while (i64.lt {i} {n})\n    (let ({v} {ty}) (load.{ty} {a} {rel}))\n    (let ({r} {ty}) (load.{ty} {b} {rel}))\n    (if {cond}\n        (set {r} ({ty}.add {r} {v}))\n        (else (set {r} ({ty}.sub {r} {v}))))\n    (store.{ty} {b} {rel} {r})\n    (set {i} (i64.add {i} 1)))\n  (let ({s} i64) 0)\n  (let ({p} i64) 0)\n  (while (i64.lt {p} {count})\n    (set {s} (i64.add {s} {bits}))\n    (set {p} (i64.add {p} 1)))\n  (set {s} (i64.add {s} (i64.mul {i} 1009)))\n  (ret {s}))"
        )
    }

    /// L6: обычная редукция суммы с точными (целочисленными/половинными)
    /// слагаемыми — все варианты обязаны совпасть побитово, включая хвосты.
    fn emit_vec_reduce_helper(&mut self, name: &str) -> String {
        let ty = if self.rng.chance(1, 2) { "f64" } else { "f32" };
        let (sz, lanes) = if ty == "f64" { (8i64, 4i64) } else { (4, 8) };
        let step = lanes * 4;
        let counts = [
            0,
            1,
            lanes - 1,
            lanes,
            lanes + 1,
            step - 1,
            step,
            step + 1,
            2 * step - 1,
            2 * step,
            2 * step + lanes - 1,
        ];
        let count = *self.rng.pick(&counts);
        let init = *self.rng.pick(&[0i64, -1, -2]);
        let n = init + count;
        let x = self.fresh("x");
        let tmp = self.fresh("tmp");
        let k = self.fresh("k");
        let acc = self.fresh("acc");
        let i = self.fresh("i");
        let m = self.rng.range(1, 3);
        let a = self.rng.range(-4, 4);
        let init_acc = match self.rng.below(5) {
            0 => vec_zero(ty),
            1 => vec_neg_zero(ty),
            2 => vec_const(ty, "1.0"),
            3 => vec_const(ty, "-1.5"),
            _ => vec_const(ty, "0.5"),
        };
        let val = vec_i64_conv(ty, &format!("(i64.add (i64.mul {k} {m}) {a})"));
        let rel = Self::vec_rel(&i, init, sz);
        let bits = vec_bits_load(ty, &tmp, "0");
        format!(
            "(fn {name} () i64\n  (let ({x} ptr) (alloc_aligned 1024 64))\n  (let ({tmp} ptr) (alloc_aligned 64 64))\n  (let ({k} i64) 0)\n  (while (i64.lt {k} {count})\n    (store.{ty} {x} (i64.mul {k} {sz}) {val})\n    (set {k} (i64.add {k} 1)))\n  (let ({acc} {ty}) {init_acc})\n  (let ({i} i64) {init})\n  (while (i64.lt {i} {n})\n    (set {acc} ({ty}.add {acc} (load.{ty} {x} {rel})))\n    (set {i} (i64.add {i} 1)))\n  (print.i64 (i64.sub {i} {init}))\n  (store.{ty} {tmp} 0 {acc})\n  (ret {bits}))"
        )
    }

    /// L6: маскированная редукция по `-0.0`/`+0.0` слагаемым и `INIT_ACC = ±0.0`
    /// (проверяет знак нуля, неактивные ланки и хвосты).
    fn emit_vec_mask_reduce_helper(&mut self, name: &str) -> String {
        let ty = if self.rng.chance(1, 2) { "f64" } else { "f32" };
        let (sz, lanes) = if ty == "f64" { (8i64, 4i64) } else { (4, 8) };
        let step = lanes * 4;
        let counts = [
            0,
            1,
            lanes - 1,
            lanes,
            lanes + 1,
            step - 1,
            step,
            step + 1,
            2 * step - 1,
            2 * step,
        ];
        let count = *self.rng.pick(&counts);
        let init = *self.rng.pick(&[0i64, -1, -2]);
        let n = init + count;
        let x = self.fresh("x");
        let tmp = self.fresh("tmp");
        let k = self.fresh("k");
        let acc = self.fresh("acc");
        let i = self.fresh("i");
        let v = self.fresh("v");
        let init_acc = if self.rng.chance(1, 2) {
            vec_zero(ty)
        } else {
            vec_neg_zero(ty)
        };
        let nz = vec_neg_zero(ty);
        let cond = self.vec_mask_expr(ty, &v);
        let rel = Self::vec_rel(&i, init, sz);
        let bits = vec_bits_load(ty, &tmp, "0");
        format!(
            "(fn {name} () i64\n  (let ({x} ptr) (alloc_aligned 1024 64))\n  (let ({tmp} ptr) (alloc_aligned 64 64))\n  (let ({k} i64) 0)\n  (while (i64.lt {k} {count})\n    (store.{ty} {x} (i64.mul {k} {sz}) {nz})\n    (set {k} (i64.add {k} 1)))\n  (let ({acc} {ty}) {init_acc})\n  (let ({i} i64) {init})\n  (while (i64.lt {i} {n})\n    (let ({v} {ty}) (load.{ty} {x} {rel}))\n    (if {cond}\n        (set {acc} ({ty}.add {acc} {v})))\n    (set {i} (i64.add {i} 1)))\n  (print.i64 (i64.sub {i} {init}))\n  (store.{ty} {tmp} 0 {acc})\n  (ret {bits}))"
        )
    }

    /// L6: алиасы — векторизуемый same-address in-place и скалярный
    /// overlapping-сдвиг по одной базе (доказательство независимости).
    fn emit_vec_alias_helper(&mut self, name: &str) -> String {
        let ty = if self.rng.chance(1, 2) { "f64" } else { "f32" };
        let sz = if ty == "f64" { 8i64 } else { 4 };
        let count = *self.rng.pick(&[5i64, 8, 9, 13, 17, 21]);
        let p = self.fresh("p");
        let k = self.fresh("k");
        let i = self.fresh("i");
        let j = self.fresh("j");
        let s = self.fresh("s");
        let t = self.fresh("t");
        let m = self.rng.range(1, 3);
        let a = self.rng.range(-4, 4);
        let one = vec_const(ty, "1.0");
        let two = vec_const(ty, "2.0");
        let val = vec_i64_conv(ty, &format!("(i64.add (i64.mul {k} {m}) {a})"));
        let off_i = format!("(i64.mul {i} {sz})");
        let off_j = format!("(i64.mul {j} {sz})");
        let off_jm1 = format!("(i64.mul (i64.sub {j} 1) {sz})");
        let off_t = format!("(i64.mul {t} {sz})");
        let bits = vec_bits_load(ty, &p, &off_t);
        format!(
            "(fn {name} () i64\n  (let ({p} ptr) (alloc_aligned 512 64))\n  (let ({k} i64) 0)\n  (while (i64.lt {k} {count})\n    (store.{ty} {p} (i64.mul {k} {sz}) {val})\n    (set {k} (i64.add {k} 1)))\n  (let ({i} i64) 0)\n  (while (i64.lt {i} {count})\n    (store.{ty} {p} {off_i} ({ty}.add (load.{ty} {p} {off_i}) {one}))\n    (set {i} (i64.add {i} 1)))\n  (let ({j} i64) 1)\n  (while (i64.lt {j} {count})\n    (store.{ty} {p} {off_j} ({ty}.add (load.{ty} {p} {off_jm1}) {two}))\n    (set {j} (i64.add {j} 1)))\n  (let ({s} i64) 0)\n  (let ({t} i64) 0)\n  (while (i64.lt {t} {count})\n    (set {s} (i64.add {s} {bits}))\n    (set {t} (i64.add {t} 1)))\n  (ret {s}))"
        )
    }

    /// L6: одна аллокация, `ptr.add` на 512 и непересекающиеся диапазоны
    /// (доказуемая независимость при константных INIT/N).
    fn emit_vec_range_helper(&mut self, name: &str) -> String {
        let ty = if self.rng.chance(1, 2) { "f64" } else { "f32" };
        let (sz, lanes) = if ty == "f64" { (8i64, 4i64) } else { (4, 8) };
        let counts = [
            0,
            1,
            lanes - 1,
            lanes,
            lanes + 1,
            2 * lanes - 1,
            2 * lanes,
            2 * lanes + 1,
            31,
            33,
        ];
        let count = *self.rng.pick(&counts);
        let p = self.fresh("p");
        let q = self.fresh("q");
        let k = self.fresh("k");
        let i = self.fresh("i");
        let s = self.fresh("s");
        let t = self.fresh("t");
        let m = self.rng.range(1, 3);
        let a = self.rng.range(-4, 4);
        let one = vec_const(ty, "1.0");
        let val = vec_i64_conv(ty, &format!("(i64.add (i64.mul {k} {m}) {a})"));
        let off_i = format!("(i64.mul {i} {sz})");
        let off_t = format!("(i64.mul {t} {sz})");
        let bits = vec_bits_load(ty, &q, &off_t);
        format!(
            "(fn {name} () i64\n  (let ({p} ptr) (alloc_aligned 1024 64))\n  (let ({q} ptr) (ptr.add {p} 512))\n  (let ({k} i64) 0)\n  (while (i64.lt {k} {count})\n    (store.{ty} {p} (i64.mul {k} {sz}) {val})\n    (set {k} (i64.add {k} 1)))\n  (let ({i} i64) 0)\n  (while (i64.lt {i} {count})\n    (store.{ty} {q} {off_i} ({ty}.add (load.{ty} {p} {off_i}) {one}))\n    (set {i} (i64.add {i} 1)))\n  (let ({s} i64) 0)\n  (let ({t} i64) 0)\n  (while (i64.lt {t} {count})\n    (set {s} (i64.add {s} {bits}))\n    (set {t} (i64.add {t} 1)))\n  (ret {s}))"
        )
    }

    fn emit_start(&mut self) -> String {
        let mut ctx = Ctx::default();
        let mut body = String::new();

        // Один int-локаль и (иногда) один float: `_start` не должен
        // накапливать прижатые переменные (пул кодогена).
        let v = self.fresh("v");
        let init = self.rng.pick(INT_LITS).to_string();
        let _ = writeln!(body, "  (let ({v} i64) {init})");
        ctx.ints.push(v);
        if self.rng.chance(1, 2) {
            let f = self.fresh("d");
            let init = self.rng.pick(F64_LITS).to_string();
            let _ = writeln!(body, "  (let ({f} f64) {init})");
            ctx.floats.push(f);
        }

        let n_stmts = 4 + self.rng.below(4); // 4..=7
        let mut used_deep = false;
        for _ in 0..n_stmts {
            match self.rng.below(14) {
                0 | 1 => {
                    let depth = 1 + self.rng.below(2) as u32;
                    let e = self.int_expr(&ctx, depth);
                    let _ = writeln!(body, "  (print.i64 {e})");
                }
                2 => {
                    let e = self.int_expr(&ctx, 1);
                    let _ = writeln!(body, "  (print.hex64 {e})");
                }
                3 => {
                    let depth = 1 + self.rng.below(2) as u32;
                    let e = self.f64_expr(&ctx, depth);
                    let _ = writeln!(body, "  (print.f64 {e})");
                }
                4 => {
                    let stmt = self.set_stmt(&ctx);
                    let _ = writeln!(body, "{stmt}");
                }
                5 => {
                    if !ctx.floats.is_empty() && self.rng.chance(1, 2) {
                        let f = self.rng.pick(&ctx.floats).clone();
                        let e = self.f64_expr(&ctx, 1);
                        let _ = writeln!(body, "  (set {f} {e})");
                    } else {
                        let stmt = self.set_stmt(&ctx);
                        let _ = writeln!(body, "{stmt}");
                    }
                }
                6 => {
                    let stmt = self.if_stmt(&ctx);
                    let _ = writeln!(body, "{stmt}");
                }
                7 => {
                    // Вызов «плоской» функции (обычной или inline).
                    let plain: Option<(String, usize)> = self
                        .helpers
                        .iter()
                        .find(|h| {
                            matches!(
                                h.kind,
                                FnKind::Plain {
                                    recursive: false,
                                    ..
                                }
                            )
                        })
                        .map(|h| match h.kind {
                            FnKind::Plain { arity, .. } => (h.name.clone(), arity),
                            _ => (h.name.clone(), 0),
                        });
                    if self.opts.level >= 2 {
                        if let Some((name, arity)) = plain {
                            let args: Vec<String> =
                                (0..arity).map(|_| self.int_atom(&ctx)).collect();
                            let call = format!("(call {name} {})", args.join(" "));
                            if self.rng.chance(1, 2) {
                                let _ = writeln!(body, "  (print.i64 {call})");
                            } else {
                                let vv = ctx.ints[0].clone();
                                let _ = writeln!(body, "  (set {vv} {call})");
                            }
                            continue;
                        }
                    }
                    let e = self.int_expr(&ctx, 1);
                    let _ = writeln!(body, "  (print.i64 {e})");
                }
                8 => {
                    // Вызов рекурсивной функции с малым входом [0, 4].
                    let rec: Option<String> = self
                        .helpers
                        .iter()
                        .find(|h| {
                            matches!(
                                h.kind,
                                FnKind::Plain {
                                    recursive: true,
                                    ..
                                }
                            )
                        })
                        .map(|h| h.name.clone());
                    if let Some(name) = rec {
                        let arg = match self.rng.below(3) {
                            0 => self.rng.range(0, 4).to_string(),
                            1 => format!("(i64.rem {} 5)", self.int_atom(&ctx)),
                            _ => format!("(i64.rem {} 5)", self.int_simple(&ctx)),
                        };
                        let _ = writeln!(body, "  (print.i64 (call {name} {arg}))");
                    } else {
                        let e = self.int_expr(&ctx, 1);
                        let _ = writeln!(body, "  (print.i64 {e})");
                    }
                }
                9 => {
                    // Вызов функции с while-циклом.
                    let lp: Option<String> = self
                        .helpers
                        .iter()
                        .find(|h| matches!(h.kind, FnKind::Loop))
                        .map(|h| h.name.clone());
                    if let Some(name) = lp {
                        let _ = writeln!(body, "  (print.i64 (call {name}))");
                    } else {
                        let s = self.rng.pick(STRINGS);
                        let _ = writeln!(body, "  (print.str \"{s}\")");
                    }
                }
                10 => {
                    // Глубокая цепочка and/or/xor прямо в `_start` (при
                    // одном int-локале пул не исчерпывается): ловит
                    // исторический дефект A36-01 на старом компиляторе.
                    if !used_deep && self.rng.chance(1, 3) {
                        let e = self.deep_int_expr();
                        let _ = writeln!(body, "  (print.i64 {e})");
                        used_deep = true;
                    } else {
                        let s = self.rng.pick(STRINGS);
                        let _ = writeln!(body, "  (print.str \"{s}\")");
                    }
                }
                11 => {
                    let mh = self
                        .helpers
                        .iter()
                        .find(|h| matches!(h.kind, FnKind::Mem))
                        .map(|h| h.name.clone());
                    if let Some(name) = mh {
                        let _ = writeln!(body, "  (print.i64 (call {name}))");
                    } else {
                        let s = self.rng.pick(STRINGS);
                        let _ = writeln!(body, "  (print.str \"{s}\")");
                    }
                }
                12 => {
                    let sh = self
                        .helpers
                        .iter()
                        .find(|h| matches!(h.kind, FnKind::Simd))
                        .map(|h| h.name.clone());
                    if let Some(name) = sh {
                        let _ = writeln!(body, "  (print.i64 (call {name}))");
                    } else {
                        let s = self.rng.pick(STRINGS);
                        let _ = writeln!(body, "  (print.str \"{s}\")");
                    }
                }
                _ => {
                    let ah = self
                        .helpers
                        .iter()
                        .find(|h| matches!(h.kind, FnKind::Atomic))
                        .map(|h| h.name.clone());
                    if let Some(name) = ah {
                        let _ = writeln!(body, "  (print.i64 (call {name}))");
                    } else {
                        let s = self.rng.pick(STRINGS);
                        let _ = writeln!(body, "  (print.str \"{s}\")");
                    }
                }
            }
        }

        if self.opts.level >= 6 {
            let vec_calls: Vec<String> = self
                .helpers
                .iter()
                .filter(|h| {
                    matches!(
                        h.kind,
                        FnKind::VecMask
                            | FnKind::VecReduce
                            | FnKind::VecMaskReduce
                            | FnKind::VecAlias
                            | FnKind::VecRange
                    )
                })
                .map(|h| h.name.clone())
                .collect();
            for name in vec_calls {
                let _ = writeln!(body, "  (print.hex64 (call {name}))");
            }
        }
        let exit_code = if self.rng.chance(1, 8) {
            101
        } else {
            self.rng.range(0, 120)
        };
        let _ = writeln!(body, "  (sys.exit {exit_code}))");
        format!("(fn _start () void\n{body}")
    }

    fn build(&mut self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "; slgen seed={} level={}",
            self.opts.seed, self.opts.level
        );
        if self.opts.level >= 2 {
            let n_helpers = 1 + self.rng.below(2); // 1..=2
            for k in 0..n_helpers {
                let name = format!("f{k}");
                let recursive = self.rng.chance(1, 4);
                let inline = self.opts.inline_fns && !recursive && self.rng.chance(1, 2);
                let arity = if recursive {
                    1
                } else {
                    1 + self.rng.below(2) as usize
                };
                let text = self.emit_plain_helper(&name, arity, recursive, inline);
                self.helpers.push(FnInfo {
                    name,
                    kind: FnKind::Plain { arity, recursive },
                });
                out.push_str(&text);
                out.push_str("\n\n");
            }
            if self.rng.chance(3, 5) {
                let name = format!("g{}", self.helpers.len());
                let text = self.emit_loop_helper(&name);
                self.helpers.push(FnInfo {
                    name,
                    kind: FnKind::Loop,
                });
                out.push_str(&text);
                out.push_str("\n\n");
            }
        }
        if self.opts.level >= 3 {
            let name = format!("g{}", self.helpers.len());
            let text = self.emit_mem_helper(&name);
            self.helpers.push(FnInfo {
                name,
                kind: FnKind::Mem,
            });
            out.push_str(&text);
            out.push_str("\n\n");
        }
        if self.opts.level >= 4 {
            let name = format!("g{}", self.helpers.len());
            let text = self.emit_simd_helper(&name);
            self.helpers.push(FnInfo {
                name,
                kind: FnKind::Simd,
            });
            out.push_str(&text);
            out.push_str("\n\n");
        }
        if self.opts.level >= 5 {
            let name = format!("g{}", self.helpers.len());
            let text = self.emit_atomic_helper(&name);
            self.helpers.push(FnInfo {
                name,
                kind: FnKind::Atomic,
            });
            out.push_str(&text);
            out.push_str("\n\n");
        }
        if self.opts.level >= 6 {
            let name = format!("g{}", self.helpers.len());
            let text = self.emit_vec_mask_helper(&name);
            self.helpers.push(FnInfo {
                name,
                kind: FnKind::VecMask,
            });
            out.push_str(&text);
            out.push_str("\n\n");

            let name = format!("g{}", self.helpers.len());
            let text = self.emit_vec_reduce_helper(&name);
            self.helpers.push(FnInfo {
                name,
                kind: FnKind::VecReduce,
            });
            out.push_str(&text);
            out.push_str("\n\n");

            let name = format!("g{}", self.helpers.len());
            let text = self.emit_vec_mask_reduce_helper(&name);
            self.helpers.push(FnInfo {
                name,
                kind: FnKind::VecMaskReduce,
            });
            out.push_str(&text);
            out.push_str("\n\n");

            let name = format!("g{}", self.helpers.len());
            let text = self.emit_vec_alias_helper(&name);
            self.helpers.push(FnInfo {
                name,
                kind: FnKind::VecAlias,
            });
            out.push_str(&text);
            out.push_str("\n\n");

            let name = format!("g{}", self.helpers.len());
            let text = self.emit_vec_range_helper(&name);
            self.helpers.push(FnInfo {
                name,
                kind: FnKind::VecRange,
            });
            out.push_str(&text);
            out.push_str("\n\n");
        }
        out.push_str(&self.emit_start());
        out
    }
}

/// Сгенерировать программу по seed и уровню (L1–L6).
///
/// Один и тот же `Options` всегда даёт один и тот же текст (детерминизм);
/// результат проходит sema и кодоген SandyLang.
pub fn generate(opts: Options) -> Result<String, String> {
    if opts.level == 0 || opts.level > MAX_LEVEL {
        return Err(format!(
            "уровень L{} не поддержан генератором (поддержаны L1–L{});",
            opts.level, MAX_LEVEL
        ));
    }
    let mut g = Gen::new(opts);
    Ok(g.build())
}
