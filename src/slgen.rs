//! Генератор типизированных случайных программ SandyLang (этап 39).
//!
//! По seed детерминированно строит корректную программу уровней L1–L2:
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

/// Максимальный реализованный уровень генератора (L1–L2).
pub const MAX_LEVEL: u8 = 2;

/// Параметры генерации.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub seed: u64,
    /// Уровень: 1 — скаляры/конверсии/печать; 2 — + управление, функции,
    /// циклы, `inline fn`, ограниченная рекурсия.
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
            match self.rng.below(11) {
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
                _ => {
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
        out.push_str(&self.emit_start());
        out
    }
}

/// Сгенерировать программу по seed и уровню (1 или 2).
///
/// Один и тот же `Options` всегда даёт один и тот же текст (детерминизм);
/// результат проходит sema и кодоген SandyLang.
pub fn generate(opts: Options) -> Result<String, String> {
    if opts.level == 0 || opts.level > MAX_LEVEL {
        return Err(format!(
            "уровень L{} не реализован генератором (поддержаны L1–L2; L3–L5 — план этапа 39)",
            opts.level
        ));
    }
    let mut g = Gen::new(opts);
    Ok(g.build())
}
