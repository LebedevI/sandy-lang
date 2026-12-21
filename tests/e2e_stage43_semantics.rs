//! Этап 43, пункт 2: границы, хвосты, alignment, редукции и семантика.
//!
//! Систематические регрессии:
//! * знак нуля редукций (`INIT_ACC = ±0.0`, все `-0.0` слагаемые, маска и
//!   `avx.reduce_add_*`): аддитивная единица вектора — `-0.0`, неактивные
//!   ланки маскированной редукции получают `-0.0` через `blendv`;
//! * NaN/±inf/±0.0 в масках и поэлементной арифметике — бит-точно к `--no-vec`;
//! * trap-конверсия (`i64.div`/`i64.rem` в `i64.to_f64/f32`) и инвариантная
//!   загрузка не вычисляются до цикла при нуле итераций/ложной ветви;
//! * невыровненные базы `ptr.add p 1..7` (умножение/маска/редукция);
//! * N вокруг `lanes` и `step = lanes*REDUCE_ACCS`, хвосты и частичные блоки;
//! * N/INIT у `i64::MIN/MAX` и отрицательный INIT;
//! * целочисленные конверсии (округление, экстремумы) и аффинные смещения
//!   (сдвиги/умножения/переполнение коэффициента, перенос константы);
//! * оставшиеся условия §8.1 SPEC — отказы с машинной причиной.

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const MIN_EXPR: &str = "(i64.sub -9223372036854775807 1)";
const MAX_EXPR: &str = "9223372036854775807";

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("s43p2_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile_capture(name: &str, src: &str, extra: &[&str]) -> (PathBuf, String) {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&file)
        .args(extra)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "компиляция не удалась ({name}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (dir, String::from_utf8_lossy(&out.stdout).to_string())
}

fn run(dir: &Path) -> (i32, String, String) {
    let out = Command::new(dir.join("prog"))
        .current_dir(dir)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn run_ok(dir: &Path) -> String {
    let (code, out, err) = run(dir);
    assert_eq!(code, 0, "ELF упал ({:?}): stderr={err}", dir);
    out
}

fn asm(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prog.asm")).expect("нет prog.asm")
}

fn ins(dir: &Path) -> Vec<String> {
    asm(dir)
        .lines()
        .filter(|l| !l.trim_start().starts_with(';'))
        .map(str::to_string)
        .collect()
}

fn assert_no_avx2(lines: &[String]) {
    for l in lines {
        for bad in ["vpmulld", "vpbroadcast", "vfmadd", "vfmsub"] {
            assert!(!l.contains(bad), "запрещённая AVX2-инструкция `{bad}`: {l}");
        }
    }
}

fn assert_has_ymm(lines: &[String], mnem: &str) {
    assert!(
        lines
            .iter()
            .any(|l| l.trim_start().starts_with(mnem) && l.contains("ymm")),
        "нет `{mnem} … ymm`:\n{}",
        lines.join("\n")
    );
}

fn assert_no_ymm(lines: &[String]) {
    assert!(
        !lines.iter().any(|l| l.contains("ymm")),
        "неожиданная векторизация:\n{}",
        lines.join("\n")
    );
}

fn count(hay: &str, needle: &str) -> usize {
    hay.matches(needle).count()
}

/// Конфигурация скалярного типа для генераторов тестов.
struct TyCfg {
    ty: &'static str,
    sz: i64,
    lanes: i64,
    step: i64,
    one: &'static str,
    neg_one: &'static str,
    zero: &'static str,
    neg_zero: &'static str,
    hex_neg: &'static str,
    hex_pos: &'static str,
}

const TY_F64: TyCfg = TyCfg {
    ty: "f64",
    sz: 8,
    lanes: 4,
    step: 16,
    one: "1.0",
    neg_one: "-1.0",
    zero: "0.0",
    neg_zero: "(f64.div 0.0 -1.0)",
    hex_neg: "0x8000000000000000",
    hex_pos: "0x0000000000000000",
};

const TY_F32: TyCfg = TyCfg {
    ty: "f32",
    sz: 4,
    lanes: 8,
    step: 32,
    one: "(i64.to_f32 1)",
    neg_one: "(f64.to_f32 -1.0)",
    zero: "(i64.to_f32 0)",
    neg_zero: "(f64.to_f32 (f64.div 0.0 -1.0))",
    hex_neg: "0x0000000080000000",
    hex_pos: "0x0000000000000000",
};

/// `store.*` битов результата в tmp и `print.hex64` его представления.
fn print_bits_stmts(cfg: &TyCfg, buf: &str, value: &str) -> String {
    let load = if cfg.ty == "f64" {
        format!("(print.hex64 (load.i64 {buf} 0))")
    } else {
        format!("(print.hex64 (load.u32 {buf} 0))")
    };
    format!("  (store.{} {buf} 0 {value})\n  {load}\n", cfg.ty)
}

/// Редукция: `-0.0` как аддитивная единица; знак нуля сохраняется для
/// обычной, маскированной, хвостовой и пустой редукции; `reduce_add_*` точен.
#[test]
fn reduction_signed_zero_and_reduce_add_identity() {
    struct Case {
        name: &'static str,
        acc_neg: bool,
        x_neg: bool,
        n: i64,
        mask: Option<bool>, // Some(true): условие истинно (`>= 0`), Some(false): `> 0`
        expect_neg: bool,
    }
    for cfg in [&TY_F64, &TY_F32] {
        let cases = [
            Case {
                name: "nm_neg_step",
                acc_neg: true,
                x_neg: true,
                n: cfg.step,
                mask: None,
                expect_neg: true,
            },
            Case {
                name: "nm_neg_zero_iters",
                acc_neg: true,
                x_neg: true,
                n: 0,
                mask: None,
                expect_neg: true,
            },
            Case {
                name: "nm_neg_tail",
                acc_neg: true,
                x_neg: true,
                n: cfg.lanes,
                mask: None,
                expect_neg: true,
            },
            Case {
                name: "nm_pos_init",
                acc_neg: false,
                x_neg: true,
                n: cfg.step,
                mask: None,
                expect_neg: false,
            },
            Case {
                name: "nm_pos_terms",
                acc_neg: true,
                x_neg: false,
                n: cfg.step,
                mask: None,
                expect_neg: false,
            },
            Case {
                name: "mask_false_neg",
                acc_neg: true,
                x_neg: true,
                n: cfg.step,
                mask: Some(false),
                expect_neg: true,
            },
            Case {
                name: "mask_true_neg",
                acc_neg: true,
                x_neg: true,
                n: cfg.step,
                mask: Some(true),
                expect_neg: true,
            },
            Case {
                name: "mask_false_pos",
                acc_neg: false,
                x_neg: true,
                n: cfg.step,
                mask: Some(false),
                expect_neg: false,
            },
        ];
        let mut fns = String::new();
        let mut calls = String::new();
        let mut expected = String::new();
        for (idx, c) in cases.iter().enumerate() {
            let acc_init = if c.acc_neg { cfg.neg_zero } else { cfg.zero };
            let fill = if c.x_neg { cfg.neg_zero } else { cfg.zero };
            let body = match c.mask {
                None => format!(
                    "    (set acc ({}.add acc (load.{} x (i64.mul i {}))))\n",
                    cfg.ty, cfg.ty, cfg.sz
                ),
                Some(cond_true) => {
                    let cond = if cond_true {
                        format!("({}.ge v {})", cfg.ty, cfg.zero)
                    } else {
                        format!("({}.gt v {})", cfg.ty, cfg.zero)
                    };
                    format!(
                        "    (let (v {ty}) (load.{ty} x (i64.mul i {sz})))\n    (if {cond}\n        (set acc ({ty}.add acc v)))\n",
                        ty = cfg.ty,
                        sz = cfg.sz
                    )
                }
            };
            fns.push_str(&format!(
                r#"
(fn {fname} () void
  (let (x ptr) (alloc_aligned 2048 64))
  (let (tmp ptr) (alloc_aligned 64 64))
  (let (k i64) 0)
  (while (i64.lt k {fill_n})
    (store.{ty} x (i64.mul k {sz}) {fill})
    (set k (i64.add k 1)))
  (let (acc {ty}) {acc_init})
  (let (i i64) 0)
  (while (i64.lt i {n})
{body}    (set i (i64.add i 1)))
{bits})
"#,
                fname = format!("case_{idx}"),
                fill_n = cfg.step,
                ty = cfg.ty,
                sz = cfg.sz,
                fill = fill,
                acc_init = acc_init,
                n = c.n,
                body = body,
                bits = print_bits_stmts(cfg, "tmp", "acc"),
            ));
            calls.push_str(&format!("  (call case_{idx})\n"));
            expected.push_str(if c.expect_neg {
                cfg.hex_neg
            } else {
                cfg.hex_pos
            });
            expected.push('\n');
            let _ = c.name;
        }
        let src = format!("{fns}(fn _start () void\n{calls}  (sys.exit 0))\n");
        let name = format!("s43p2_redzero_{}", cfg.ty);
        let (dv, json) = compile_capture(&name, &src, &["--vec-reduce", "--diagnostics=json"]);
        assert_eq!(
            count(
                &json,
                "\"status\":\"applied\",\"reason\":\"applied_reduction\""
            ),
            cases.len(),
            "не все редукции применены ({name}):\n{json}"
        );
        let lines = ins(&dv);
        assert_no_avx2(&lines);
        assert_has_ymm(&lines, "vaddp");
        let ov = run_ok(&dv);
        assert_eq!(ov, expected, "знак нуля редукции ({name})");
        let dn = compile_capture(&format!("{name}_novec"), &src, &["--no-vec"]).0;
        assert_eq!(ov, run_ok(&dn), "vec/no-vec ({name})");
    }

    // Явные avx.reduce_add_pd/ps: все -0.0 -> -0.0, смесь с +0.0 -> +0.0.
    let direct = format!(
        r#"(fn _start () void
  (let (b ptr) (alloc_aligned 256 64))
  (store.f64 b 0 {neg64})
  (store.f64 b 8 {neg64})
  (store.f64 b 16 {neg64})
  (store.f64 b 24 {neg64})
  (let (v vec4d) (avx.load_pd b 0))
  (let (s f64) (avx.reduce_add_pd v))
  (store.f64 b 128 s)
  (print.hex64 (load.i64 b 128))
  (store.f64 b 8 0.0)
  (store.f64 b 16 0.0)
  (store.f64 b 24 0.0)
  (let (v2 vec4d) (avx.load_pd b 0))
  (let (s2 f64) (avx.reduce_add_pd v2))
  (store.f64 b 128 s2)
  (print.hex64 (load.i64 b 128))
  (store.f32 b 32 {neg32})
  (store.f32 b 36 {neg32})
  (store.f32 b 40 {neg32})
  (store.f32 b 44 {neg32})
  (store.f32 b 48 {neg32})
  (store.f32 b 52 {neg32})
  (store.f32 b 56 {neg32})
  (store.f32 b 60 {neg32})
  (let (v8 vec8f) (avx.load_ps b 32))
  (let (s8 f32) (avx.reduce_add_ps v8))
  (store.f32 b 132 s8)
  (print.hex64 (load.u32 b 132))
  (store.f32 b 36 (i64.to_f32 0))
  (store.f32 b 40 (i64.to_f32 0))
  (store.f32 b 44 (i64.to_f32 0))
  (store.f32 b 48 (i64.to_f32 0))
  (store.f32 b 52 (i64.to_f32 0))
  (store.f32 b 56 (i64.to_f32 0))
  (store.f32 b 60 (i64.to_f32 0))
  (let (v82 vec8f) (avx.load_ps b 32))
  (let (s82 f32) (avx.reduce_add_ps v82))
  (store.f32 b 132 s82)
  (print.hex64 (load.u32 b 132))
  (sys.exit 0))
"#,
        neg64 = TY_F64.neg_zero,
        neg32 = TY_F32.neg_zero,
    );
    let dd = compile_capture("s43p2_redadd", &direct, &[]).0;
    assert_eq!(
        run_ok(&dd),
        format!(
            "{}\n{}\n{}\n{}\n",
            TY_F64.hex_neg, TY_F64.hex_pos, TY_F32.hex_neg, TY_F32.hex_pos
        )
    );
}

/// NaN/±inf/±0.0 в масках (`gt/le/eq/ne`, `i64.and/or`, инверсия `i64.eq … 0`,
/// вложенный `if`, загрузка в условии верхнего уровня) и поэлементной
/// арифметике — бит-точно к `--no-vec`; неактивный NaN в маскированной
/// редукции не отравляет сумму.
#[test]
fn special_values_masks_and_elementwise_bit_exact() {
    let vals64: [&str; 17] = [
        "0.0",
        "-0.0",
        "1.5",
        "-2.25",
        "(f64.div 1.0 0.0)",
        "(f64.div -1.0 0.0)",
        "(f64.div 0.0 0.0)",
        "(f64.div 1.0 3.0)",
        "-1.0",
        "100.0",
        "(f64.mul 0.0 -1.0)",
        "(f64.div -1.0 0.0)",
        "(f64.div 0.0 0.0)",
        "0.0",
        "-0.0",
        "42.0",
        "-42.0",
    ];
    for cfg in [&TY_F64, &TY_F32] {
        let n = vals64.len();
        let conv = |e: &str| {
            if cfg.ty == "f64" {
                e.to_string()
            } else {
                format!("(f64.to_f32 {e})")
            }
        };
        let mut init = String::new();
        for (i, v) in vals64.iter().enumerate() {
            init.push_str(&format!(
                "  (store.{ty} a {off} {v})\n  (store.{ty} b {off} {b})\n",
                ty = cfg.ty,
                off = i as i64 * cfg.sz,
                v = conv(v),
                b = conv(vals64[(i * 5 + 1) % n]),
            ));
        }
        let ninf = conv("(f64.div -1.0 0.0)");
        let nan = conv("(f64.div 0.0 0.0)");
        let inf = conv("(f64.div 1.0 0.0)");
        let half = conv("(f64.div 1.0 2.0)");
        let print_bits = if cfg.ty == "f64" {
            "(print.hex64 (load.i64 b (i64.mul s 8)))"
        } else {
            "(print.hex64 (load.u32 b (i64.mul s 4)))"
        };
        let src = format!(
            r#"(fn _start () void
  (let (a ptr) (alloc_aligned 1024 64))
  (let (b ptr) (alloc_aligned 1024 64))
{init}  (let (i i64) 0)
  (while (i64.lt i {n})
    (let (v {ty}) (load.{ty} a (i64.mul i {sz})))
    (let (r {ty}) (load.{ty} b (i64.mul i {sz})))
    (if ({ty}.gt (load.{ty} a (i64.mul i {sz})) {zero})
        (set r ({ty}.add r v))
        (else (set r ({ty}.sub r v))))
    (if (i64.or ({ty}.lt v {inf}) (i64.eq ({ty}.eq v v) 0))
        (set r ({ty}.mul r ({ty}.sub v {half}))))
    (if (i64.and (i64.eq ({ty}.le v {ninf}) 0) ({ty}.ne v v))
        (set r ({ty}.div r v)))
    (if ({ty}.eq v {nan})
        (if ({ty}.gt v {zero}) (set r {one})))
    (store.{ty} b (i64.mul i {sz}) r)
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s {n})
    {print_bits}
    (set s (i64.add s 1)))
  (sys.exit 0))
"#,
            ty = cfg.ty,
            sz = cfg.sz,
            zero = cfg.zero,
            one = cfg.one,
            inf = inf,
            ninf = ninf,
            nan = nan,
            half = half,
            init = init,
            n = n,
            print_bits = print_bits,
        );
        let name = format!("s43p2_special_{}", cfg.ty);
        let (dv, json) = compile_capture(&name, &src, &["--diagnostics=json"]);
        assert!(
            json.contains("\"status\":\"applied\",\"reason\":\"applied_masked\""),
            "{name}:\n{json}"
        );
        let lines = ins(&dv);
        assert_no_avx2(&lines);
        for mnem in ["vcmpp", "vblendvp", "vandp", "vorp", "vxorp"] {
            assert_has_ymm(&lines, mnem);
        }
        let ov = run_ok(&dv);
        assert_eq!(ov.lines().count(), n);
        let dn = compile_capture(&format!("{name}_novec"), &src, &["--no-vec"]).0;
        assert_eq!(ov, run_ok(&dn), "vec/no-vec ({name})");

        // Маскированная редукция: неактивный NaN не должен попасть в сумму.
        let mut cinit = String::new();
        for i in 0..32 {
            let v = if i == 5 {
                conv("(f64.div 0.0 0.0)")
            } else {
                cfg.one.to_string()
            };
            cinit.push_str(&format!(
                "  (store.{ty} a {off} {v})\n",
                ty = cfg.ty,
                off = i as i64 * cfg.sz,
            ));
        }
        let red = format!(
            r#"(fn _start () void
  (let (a ptr) (alloc_aligned 1024 64))
{cinit}  (let (acc {ty}) {zero})
  (let (i i64) 0)
  (while (i64.lt i 32)
    (let (v {ty}) (load.{ty} a (i64.mul i {sz})))
    (if ({ty}.gt v {zero})
        (set acc ({ty}.add acc v)))
    (set i (i64.add i 1)))
  (print.f64 {acc_f64})
  (sys.exit 0))
"#,
            ty = cfg.ty,
            sz = cfg.sz,
            zero = cfg.zero,
            cinit = cinit,
            acc_f64 = if cfg.ty == "f64" {
                "acc".to_string()
            } else {
                "(f32.to_f64 acc)".to_string()
            },
        );
        let rname = format!("s43p2_nanred_{}", cfg.ty);
        let (rdv, rjson) = compile_capture(&rname, &red, &["--vec-reduce", "--diagnostics=json"]);
        assert!(
            rjson.contains("\"status\":\"applied\",\"reason\":\"applied_reduction\""),
            "{rname}:\n{rjson}"
        );
        let rlines = ins(&rdv);
        assert_no_avx2(&rlines);
        assert_has_ymm(&rlines, "vaddp");
        let rov = run_ok(&rdv);
        assert_eq!(rov, "31.000000000000000\n", "{rname}");
        let rdn = compile_capture(&format!("{rname}_novec"), &red, &["--no-vec"]).0;
        assert_eq!(rov, run_ok(&rdn));

        // ±inf и активный NaN в редукции: сумма +inf = +inf, сумма с NaN = NaN,
        // маскированная редукция выбирает только +inf (неактивный -inf не
        // отравляет результат).
        let inf = conv("(f64.div 1.0 0.0)");
        let ninf2 = conv("(f64.div -1.0 0.0)");
        let nan2 = conv("(f64.div 0.0 0.0)");
        let one = cfg.one;
        let mut pos_inf = String::new();
        let mut with_nan = String::new();
        let mut mixed = String::new();
        for i in 0..32 {
            pos_inf.push_str(&format!(
                "  (store.{ty} a {off} {inf})
",
                ty = cfg.ty,
                off = i * cfg.sz
            ));
            with_nan.push_str(&format!(
                "  (store.{ty} a {off} {v})
",
                ty = cfg.ty,
                off = i * cfg.sz,
                v = if i == 5 { nan2.as_str() } else { one }
            ));
            mixed.push_str(&format!(
                "  (store.{ty} a {off} {v})
",
                ty = cfg.ty,
                off = i * cfg.sz,
                v = if i % 2 == 0 {
                    inf.as_str()
                } else {
                    ninf2.as_str()
                }
            ));
        }
        let inf_eq = if cfg.ty == "f64" {
            format!("(f64.eq acc {inf})")
        } else {
            format!("(f32.eq acc {inf})")
        };
        let self_eq = if cfg.ty == "f64" {
            "(f64.eq acc acc)".to_string()
        } else {
            "(f32.eq acc acc)".to_string()
        };
        let inf_src = format!(
            r#"(fn sum_inf () void
  (let (a ptr) (alloc_aligned 1024 64))
{pos_inf}  (let (acc {ty}) {zero})
  (let (i i64) 0)
  (while (i64.lt i 32)
    (set acc ({ty}.add acc (load.{ty} a (i64.mul i {sz}))))
    (set i (i64.add i 1)))
  (print.i64 {inf_eq})
  (ret))

(fn sum_nan () void
  (let (a ptr) (alloc_aligned 1024 64))
{with_nan}  (let (acc {ty}) {zero})
  (let (i i64) 0)
  (while (i64.lt i 32)
    (set acc ({ty}.add acc (load.{ty} a (i64.mul i {sz}))))
    (set i (i64.add i 1)))
  (print.i64 {self_eq})
  (ret))

(fn sum_masked_inf () void
  (let (a ptr) (alloc_aligned 1024 64))
{mixed}  (let (acc {ty}) {zero})
  (let (i i64) 0)
  (while (i64.lt i 32)
    (let (v {ty}) (load.{ty} a (i64.mul i {sz})))
    (if ({ty}.gt v {zero})
        (set acc ({ty}.add acc v)))
    (set i (i64.add i 1)))
  (print.i64 {inf_eq})
  (ret))

(fn _start () void
  (call sum_inf)
  (call sum_nan)
  (call sum_masked_inf)
  (sys.exit 0))
"#,
            pos_inf = pos_inf,
            with_nan = with_nan,
            mixed = mixed,
            ty = cfg.ty,
            zero = cfg.zero,
            sz = cfg.sz,
            inf_eq = inf_eq,
            self_eq = self_eq,
        );
        let iname = format!("s43p2_infred_{}", cfg.ty);
        let (idv, ijson) =
            compile_capture(&iname, &inf_src, &["--vec-reduce", "--diagnostics=json"]);
        assert_eq!(
            count(
                &ijson,
                "\"status\":\"applied\",\"reason\":\"applied_reduction\""
            ),
            3,
            "{iname}:\n{ijson}"
        );
        let ilines = ins(&idv);
        assert_no_avx2(&ilines);
        assert_has_ymm(&ilines, "vaddp");
        assert_eq!(run_ok(&idv), "1\n0\n1\n", "{iname}");
        let idn = compile_capture(&format!("{iname}_novec"), &inf_src, &["--no-vec"]).0;
        assert_eq!(run_ok(&idn), "1\n0\n1\n", "{iname}: no-vec");
    }
}

/// Trap-конверсия `i64.to_f64 (i64.div 1 0)` в теле не должна hoist-иться:
/// ни при нуле итераций, ни в ложной ветви маски.
#[test]
fn trapping_conversion_is_not_hoisted() {
    let zero_iters = format!(
        r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 0)
    (set acc (f64.add acc (f64.add (load.f64 x (i64.mul i 8))
      (i64.to_f64 (i64.div 1 0)))))
    (set i (i64.add i 1)))
  (print.f64 acc)
  (sys.exit 0))
"#
    );
    let (dv, json) = compile_capture(
        "s43p2_conv_zero",
        &zero_iters,
        &["--vec-reduce", "--diagnostics=json"],
    );
    assert!(
        json.contains(
            "\"pass\":\"vectorize\",\"status\":\"rejected\",\"reason\":\"unsupported_expression\""
        ),
        "trap-конверсия должна отвергаться:\n{json}"
    );
    assert!(!json.contains("\"status\":\"applied\""), "{json}");
    assert_no_ymm(&ins(&dv));
    assert_eq!(run_ok(&dv), "0.000000000000000\n");
    let dn = compile_capture("s43p2_conv_zero_n", &zero_iters, &["--no-vec"]).0;
    assert_eq!(run_ok(&dn), "0.000000000000000\n");

    let masked = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (k i64) 0)
  (while (i64.lt k 8)
    (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.sub 1 k)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (let (v f64) (load.f64 x (i64.mul i 8)))
    (let (r f64) 0.0)
    (if (f64.gt v 2.0)
        (set r (i64.to_f64 (i64.div 1 0))))
    (store.f64 y (i64.mul i 8) r)
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 0))
  (sys.exit 0))
"#;
    let (dv, json) = compile_capture("s43p2_conv_mask", masked, &["--diagnostics=json"]);
    assert_eq!(
        count(
            &json,
            "\"pass\":\"vectorize\",\"status\":\"rejected\",\"reason\":\"unsupported_expression\""
        ),
        2,
        "{json}"
    );
    assert!(!json.contains("\"status\":\"applied\""), "{json}");
    assert_no_ymm(&ins(&dv));
    assert_eq!(run_ok(&dv), "0.000000000000000\n");
    let dn = compile_capture("s43p2_conv_mask_n", masked, &["--no-vec"]).0;
    assert_eq!(run_ok(&dn), "0.000000000000000\n");
}

/// Инвариантная загрузка не выносится до цикла: при нуле итераций она не
/// исполняется (иначе невалидный адрес давал SIGSEGV); при работе цикла
/// broadcast корректен и вывод совпадает с `--no-vec`.
#[test]
fn invariant_load_is_not_hoisted() {
    let zero_iters = format!(
        r#"(fn _start () void
  (let (x ptr) (alloc_aligned 64 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (px ptr) (ptr.add x 100000000000))
  (let (i i64) 0)
  (while (i64.lt i 0)
    (store.f64 y (i64.mul i 8)
      (f64.add (load.f64 y (i64.mul i 8)) (load.f64 px 0)))
    (set i (i64.add i 1)))
  (print.i64 0)
  (sys.exit 0))
"#
    );
    let (dv, json) = compile_capture("s43p2_inv_zero", &zero_iters, &["--diagnostics=json"]);
    assert!(
        json.contains("\"status\":\"applied\",\"reason\":\"applied_elementwise\""),
        "цикл должен остаться оптимизированным (загрузка перенесена внутрь):\n{json}"
    );
    assert_has_ymm(&ins(&dv), "vmovups");
    assert_eq!(run_ok(&dv), "0\n");
    let dn = compile_capture("s43p2_inv_zero_n", &zero_iters, &["--no-vec"]).0;
    assert_eq!(run_ok(&dn), "0\n");

    let positive = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (w ptr) (alloc_aligned 64 64))
  (let (y ptr) (alloc_aligned 256 64))
  (store.f64 w 0 3.0)
  (let (k i64) 0)
  (while (i64.lt k 8)
    (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.add k 1)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 y (i64.mul i 8)
      (f64.mul (load.f64 x (i64.mul i 8)) (load.f64 w 0)))
    (set i (i64.add i 1)))
  (let (s i64) 0)
  (while (i64.lt s 8)
    (print.f64 (load.f64 y (i64.mul s 8)))
    (set s (i64.add s 1)))
  (sys.exit 0))
"#;
    let (dv, json) = compile_capture("s43p2_inv_pos", positive, &["--diagnostics=json"]);
    assert!(json.contains("\"status\":\"applied\",\"reason\":\"applied_elementwise\""));
    let lines = ins(&dv);
    assert_has_ymm(&lines, "vmulpd");
    assert_has_ymm(&lines, "vbroadcastsd");
    let ov = run_ok(&dv);
    let want: String = (1..=8)
        .map(|k| format!("{}.000000000000000\n", k * 3))
        .collect();
    assert_eq!(ov, want);
    let dn = compile_capture("s43p2_inv_pos_n", positive, &["--no-vec"]).0;
    assert_eq!(ov, run_ok(&dn));
}

/// Невыровненные базы `ptr.add p 1..7` для f64/f32: поэлементный цикл,
/// маска и редукция векторизуются через `vmovups` и побитово/точно совпадают
/// с `--no-vec`.
#[test]
fn unaligned_bases_offsets_1_to_7() {
    for cfg in [&TY_F64, &TY_F32] {
        for off in 1..=7 {
            let eleven = if cfg.ty == "f64" {
                "11.0".to_string()
            } else {
                "(i64.to_f32 11)".to_string()
            };
            let print_elem = if cfg.ty == "f64" {
                "(print.hex64 (load.i64 pb (i64.mul p 8)))"
            } else {
                "(print.hex64 (load.u32 pb (i64.mul p 4)))"
            };
            let print_mask = if cfg.ty == "f64" {
                "(print.hex64 (load.i64 pb (i64.mul p 8)))"
            } else {
                "(print.hex64 (load.u32 pb (i64.mul p 4)))"
            };
            let acc_print = if cfg.ty == "f64" {
                "acc".to_string()
            } else {
                "(f32.to_f64 acc)".to_string()
            };
            let src = format!(
                r#"(fn do_elem () void
  (let (a ptr) (alloc_aligned 2048 64))
  (let (b ptr) (alloc_aligned 2048 64))
  (let (pa ptr) (ptr.add a {off}))
  (let (pb ptr) (ptr.add b {off}))
  (let (k i64) 0)
  (while (i64.lt k 24)
    (store.{ty} pa (i64.mul k {sz}) (i64.to_{ty} (i64.add k 1)))
    (store.{ty} pb (i64.mul k {sz}) (i64.to_{ty} (i64.add k 100)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 13)
    (store.{ty} pb (i64.mul i {sz})
      ({ty}.add (load.{ty} pa (i64.mul i {sz})) (load.{ty} pb (i64.mul i {sz}))))
    (set i (i64.add i 1)))
  (let (p i64) 0)
  (while (i64.lt p 13)
    {print_elem}
    (set p (i64.add p 1)))
  (ret))

(fn do_mask () void
  (let (a ptr) (alloc_aligned 2048 64))
  (let (b ptr) (alloc_aligned 2048 64))
  (let (pa ptr) (ptr.add a {off}))
  (let (pb ptr) (ptr.add b {off}))
  (let (k i64) 0)
  (while (i64.lt k 24)
    (store.{ty} pa (i64.mul k {sz}) (i64.to_{ty} (i64.add k 1)))
    (store.{ty} pb (i64.mul k {sz}) (i64.to_{ty} (i64.add k 100)))
    (set k (i64.add k 1)))
  (let (j i64) 0)
  (while (i64.lt j 17)
    (let (v {ty}) (load.{ty} pa (i64.mul j {sz})))
    (let (r {ty}) (load.{ty} pb (i64.mul j {sz})))
    (if ({ty}.gt v {eleven})
        (set r ({ty}.add r v))
        (else (set r ({ty}.sub r v))))
    (store.{ty} pb (i64.mul j {sz}) r)
    (set j (i64.add j 1)))
  (let (p i64) 0)
  (while (i64.lt p 17)
    {print_mask}
    (set p (i64.add p 1)))
  (ret))

(fn do_red () void
  (let (a ptr) (alloc_aligned 2048 64))
  (let (pa ptr) (ptr.add a {off}))
  (let (k i64) 0)
  (while (i64.lt k 48)
    (store.{ty} pa (i64.mul k {sz}) (i64.to_{ty} (i64.add k 1)))
    (set k (i64.add k 1)))
  (let (acc {ty}) {zero})
  (let (m i64) 0)
  (while (i64.lt m 37)
    (set acc ({ty}.add acc (load.{ty} pa (i64.mul m {sz}))))
    (set m (i64.add m 1)))
  (print.f64 {acc_print})
  (ret))

(fn _start () void
  (call do_elem)
  (call do_mask)
  (call do_red)
  (sys.exit 0))
"#,
                off = off,
                ty = cfg.ty,
                sz = cfg.sz,
                eleven = eleven,
                zero = cfg.zero,
                print_elem = print_elem,
                print_mask = print_mask,
                acc_print = acc_print,
            );
            let name = format!("s43p2_unaligned_{}_{off}", cfg.ty);
            let (dv, json) = compile_capture(&name, &src, &["--vec-reduce", "--diagnostics=json"]);
            for reason in ["applied_elementwise", "applied_masked", "applied_reduction"] {
                assert!(
                    json.contains(&format!("\"status\":\"applied\",\"reason\":\"{reason}\"")),
                    "{name}: нет {reason}:\n{json}"
                );
            }
            let lines = ins(&dv);
            assert_no_avx2(&lines);
            assert_has_ymm(&lines, "vmovups");
            let ov = run_ok(&dv);
            assert!(
                ov.ends_with("703.000000000000000\n"),
                "{name}: сумма 1..37 неверна: {}",
                ov.lines().last().unwrap_or("")
            );
            let dn = compile_capture(&format!("{name}_novec"), &src, &["--no-vec"]).0;
            assert_eq!(ov, run_ok(&dn), "{name}: vec/no-vec");
        }
    }
}

/// N вокруг `lanes`/`step`, хвосты и частичные SIMD-блоки для f64 и f32:
/// поэлементный, маскированный и редукционный циклы; для редукции шаг
/// `lanes*REDUCE_ACCS`, поэтому хвост бывает 0..step-1.
#[test]
fn granularity_tails_and_partial_blocks() {
    for cfg in [&TY_F64, &TY_F32] {
        let l = cfg.lanes;
        let s = cfg.step;
        let mut ns = vec![
            0,
            1,
            l - 1,
            l,
            l + 1,
            2 * l - 1,
            2 * l,
            2 * l + 1,
            s - 1,
            s,
            s + 1,
            s + l - 1,
            2 * s - 1,
            2 * s,
            2 * s + l - 1,
        ];
        ns.sort_unstable();
        ns.dedup();
        let mut fns = String::new();
        let mut calls = String::new();
        let mut expected = String::new();
        for &n in &ns {
            let acc_print = if cfg.ty == "f64" {
                "acc".to_string()
            } else {
                "(f32.to_f64 acc)".to_string()
            };
            fns.push_str(&format!(
                r#"
(fn case_{n} () void
  (let (a ptr) (alloc_aligned 2048 64))
  (let (b ptr) (alloc_aligned 2048 64))
  (let (i i64) 0)
  (while (i64.lt i {n})
    (store.{ty} b (i64.mul i {sz})
      ({ty}.add (load.{ty} a (i64.mul i {sz})) {one}))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j {n})
    (let (v {ty}) (load.{ty} a (i64.mul j {sz})))
    (let (r {ty}) (load.{ty} b (i64.mul j {sz})))
    (if ({ty}.gt v {neg_one})
        (set r ({ty}.add r {one})))
    (store.{ty} b (i64.mul j {sz}) r)
    (set j (i64.add j 1)))
  (let (acc {ty}) {zero})
  (let (m i64) 0)
  (while (i64.lt m {n})
    (set acc ({ty}.add acc ({ty}.add (load.{ty} a (i64.mul m {sz})) {one})))
    (set m (i64.add m 1)))
  (print.i64 i)
  (print.i64 j)
  (print.i64 m)
  (print.f64 {acc_print})
  (ret))
"#,
                n = n,
                ty = cfg.ty,
                sz = cfg.sz,
                one = cfg.one,
                neg_one = cfg.neg_one,
                zero = cfg.zero,
                acc_print = acc_print,
            ));
            calls.push_str(&format!("  (call case_{n})\n"));
            expected.push_str(&format!("{n}\n{n}\n{n}\n{n}.000000000000000\n"));
        }
        let src = format!("{fns}(fn _start () void\n{calls}  (sys.exit 0))\n");
        let name = format!("s43p2_gran_{}", cfg.ty);
        let (dv, json) = compile_capture(&name, &src, &["--vec-reduce", "--diagnostics=json"]);
        for reason in ["applied_elementwise", "applied_masked", "applied_reduction"] {
            assert_eq!(
                count(
                    &json,
                    &format!("\"status\":\"applied\",\"reason\":\"{reason}\"")
                ),
                ns.len(),
                "{name}: {reason}\n{json}"
            );
        }
        let lines = ins(&dv);
        assert_no_avx2(&lines);
        assert_has_ymm(&lines, "vaddp");
        let ov = run_ok(&dv);
        assert_eq!(ov, expected, "{name}");
        let dn = compile_capture(&format!("{name}_novec"), &src, &["--no-vec"]).0;
        assert_eq!(ov, run_ok(&dn), "{name}: vec/no-vec");
    }
}

/// N и INIT у `i64::MIN/MAX`, отрицательный INIT: guard `N >= MIN + step`,
/// отсутствие переполнения `N - step`, корректные счётчики и суммы для
/// поэлементного, маскированного и редукционного циклов.
#[test]
fn extreme_bounds_and_negative_init() {
    struct Case {
        name: &'static str,
        init: String,
        k: i64,
        mode: u8, // 0 — elementwise, 1 — masked, 2 — reduction
    }
    for cfg in [&TY_F64, &TY_F32] {
        let l = cfg.lanes;
        let s = cfg.step;
        let cases = [
            Case {
                name: "e_min_eq",
                init: MIN_EXPR.to_string(),
                k: l,
                mode: 0,
            },
            Case {
                name: "e_min_short",
                init: MIN_EXPR.to_string(),
                k: l - 1,
                mode: 0,
            },
            Case {
                name: "e_max_vec",
                init: format!("(i64.sub {MAX_EXPR} {l})"),
                k: l,
                mode: 0,
            },
            Case {
                name: "e_max_tail",
                init: format!("(i64.sub {MAX_EXPR} 2)"),
                k: 2,
                mode: 0,
            },
            Case {
                name: "e_neg",
                init: "-10".to_string(),
                k: l + 3,
                mode: 0,
            },
            Case {
                name: "m_min_eq",
                init: MIN_EXPR.to_string(),
                k: l,
                mode: 1,
            },
            Case {
                name: "m_max_tail",
                init: format!("(i64.sub {MAX_EXPR} 2)"),
                k: 2,
                mode: 1,
            },
            Case {
                name: "r_min_eq",
                init: MIN_EXPR.to_string(),
                k: s,
                mode: 2,
            },
            Case {
                name: "r_min_short",
                init: MIN_EXPR.to_string(),
                k: s - 1,
                mode: 2,
            },
            Case {
                name: "r_max_vec",
                init: format!("(i64.sub {MAX_EXPR} {s})"),
                k: s,
                mode: 2,
            },
            Case {
                name: "r_max_tail",
                init: format!("(i64.sub {MAX_EXPR} 2)"),
                k: 2,
                mode: 2,
            },
            Case {
                name: "r_neg",
                init: "-10".to_string(),
                k: s + 3,
                mode: 2,
            },
        ];
        let mut fns = String::new();
        let mut calls = String::new();
        let mut expected = String::new();
        let mut n_elem = 0usize;
        let mut n_mask = 0usize;
        let mut n_red = 0usize;
        for c in &cases {
            let rel = format!("(i64.mul (i64.sub i init) {})", cfg.sz);
            let body = match c.mode {
                0 => {
                    n_elem += 1;
                    format!(
                        "    (store.{ty} y {rel} ({ty}.add (load.{ty} x {rel}) {one}))\n",
                        ty = cfg.ty,
                        one = cfg.one
                    )
                }
                1 => {
                    n_mask += 1;
                    format!(
                        "    (let (v {ty}) (load.{ty} x {rel}))\n    (let (r {ty}) (load.{ty} y {rel}))\n    (if ({ty}.gt v {neg_one}) (set r {one}))\n    (store.{ty} y {rel} r)\n",
                        ty = cfg.ty,
                        one = cfg.one,
                        neg_one = cfg.neg_one
                    )
                }
                _ => {
                    n_red += 1;
                    format!(
                        "    (set acc ({ty}.add acc ({ty}.add (load.{ty} x {rel}) {one})))\n",
                        ty = cfg.ty,
                        one = cfg.one
                    )
                }
            };
            let tail_print = if c.mode == 2 {
                let acc_print = if cfg.ty == "f64" {
                    "acc".to_string()
                } else {
                    "(f32.to_f64 acc)".to_string()
                };
                expected.push_str(&format!("{}\n{}.000000000000000\n", c.k, c.k));
                format!("  (print.f64 {acc_print})\n")
            } else {
                expected.push_str(&format!("{}\n", c.k));
                String::new()
            };
            let alloc_extra = if c.mode == 2 {
                format!("  (let (acc {ty}) {zero})\n", ty = cfg.ty, zero = cfg.zero)
            } else {
                "  (let (y ptr) (alloc_aligned 1024 64))\n".to_string()
            };
            if c.mode == 0 || c.mode == 1 {
                fns.push_str(&format!(
                    r#"
(fn {name} () void
  (let (x ptr) (alloc_aligned 1024 64))
{alloc_extra}  (let (init i64) {init})
  (let (nn i64) (i64.add init {k}))
  (let (i i64) init)
  (while (i64.lt i nn)
{body}    (set i (i64.add i 1)))
  (print.i64 (i64.sub i init))
  (ret))
"#,
                    name = c.name,
                    alloc_extra = alloc_extra,
                    init = c.init,
                    k = c.k,
                    body = body,
                ));
            } else {
                fns.push_str(&format!(
                    r#"
(fn {name} () void
  (let (x ptr) (alloc_aligned 1024 64))
{alloc_extra}  (let (init i64) {init})
  (let (nn i64) (i64.add init {k}))
  (let (i i64) init)
  (while (i64.lt i nn)
{body}    (set i (i64.add i 1)))
  (print.i64 (i64.sub i init))
{tail_print}  (ret))
"#,
                    name = c.name,
                    alloc_extra = alloc_extra,
                    init = c.init,
                    k = c.k,
                    body = body,
                    tail_print = tail_print,
                ));
            }
            calls.push_str(&format!("  (call {})\n", c.name));
        }
        let src = format!("{fns}(fn _start () void\n{calls}  (sys.exit 0))\n");
        let name = format!("s43p2_extreme_{}", cfg.ty);
        let (dv, json) = compile_capture(&name, &src, &["--vec-reduce", "--diagnostics=json"]);
        for (reason, want) in [
            ("applied_elementwise", n_elem),
            ("applied_masked", n_mask),
            ("applied_reduction", n_red),
        ] {
            assert_eq!(
                count(
                    &json,
                    &format!("\"status\":\"applied\",\"reason\":\"{reason}\"")
                ),
                want,
                "{name}: {reason}\n{json}"
            );
        }
        let lines = ins(&dv);
        assert_no_avx2(&lines);
        assert_has_ymm(&lines, "vaddp");
        let ov = run_ok(&dv);
        assert_eq!(ov, expected, "{name}");
        let dn = compile_capture(&format!("{name}_novec"), &src, &["--no-vec"]).0;
        assert_eq!(ov, run_ok(&dn), "{name}: vec/no-vec");
    }
}

/// Целочисленные конверсии инвариантов (большие/отрицательные значения,
/// округление f64/f32) и аффинные адреса (`i64.shl`, инвариантное смещение,
/// перенос константы `2^32*2^32 = 0`) — побитово к `--no-vec`.
#[test]
fn integer_conversions_and_affine_offsets() {
    let src = r#"
(fn conv_f64 () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (y ptr) (alloc_aligned 512 64))
  (let (i i64) 0)
  (while (i64.lt i 13)
    (store.f64 y (i64.mul i 8)
      (f64.add
        (f64.add (load.f64 x (i64.mul i 8))
          (i64.to_f64 (i64.add (i64.mul 9007199254740993 3)
                               (i64.sub -9223372036854775807 1))))
        (i64.to_f64 4294967297)))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 13)
    (print.hex64 (load.i64 y (i64.mul j 8)))
    (set j (i64.add j 1)))
  (ret))

(fn conv_f32 () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (y ptr) (alloc_aligned 512 64))
  (let (i i64) 0)
  (while (i64.lt i 13)
    (store.f32 y (i64.mul i 4)
      (f32.add (load.f32 x (i64.mul i 4))
        (f32.add (i64.to_f32 (i64.mul 9007199254740993 3)) (f64.to_f32 0.25))))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 13)
    (print.hex64 (load.u32 y (i64.mul j 4)))
    (set j (i64.add j 1)))
  (let (w f32) (i64.to_f32 (i64.sub -9223372036854775807 1)))
  (store.f32 y 256 w)
  (print.hex64 (load.u32 y 256))
  (ret))

(fn addr_shl () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (y ptr) (alloc_aligned 512 64))
  (let (k i64) 0)
  (while (i64.lt k 24)
    (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.add k 1)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 13)
    (store.f64 y (i64.shl i 3)
      (f64.add (load.f64 x (i64.shl i 3)) 10.0))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 13)
    (print.hex64 (load.i64 y (i64.mul j 8)))
    (set j (i64.add j 1)))
  (ret))

(fn addr_ext () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (y ptr) (alloc_aligned 512 64))
  (let (off i64) 16)
  (let (k i64) 0)
  (while (i64.lt k 24)
    (store.f32 x (i64.mul k 4) (i64.to_f32 (i64.add k 1)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 13)
    (store.f32 y (i64.add (i64.mul i 4) off)
      (f32.add (load.f32 x (i64.add (i64.mul i 4) off)) (i64.to_f32 1)))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 13)
    (print.hex64 (load.u32 y (i64.add (i64.mul j 4) off)))
    (set j (i64.add j 1)))
  (ret))

(fn addr_wrap () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (y ptr) (alloc_aligned 512 64))
  (let (k i64) 0)
  (while (i64.lt k 24)
    (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.add k 1)))
    (set k (i64.add k 1)))
  (let (i i64) 0)
  (while (i64.lt i 13)
    (store.f64 y (i64.add (i64.mul i 8) (i64.mul 4294967296 4294967296))
      (f64.add (load.f64 x (i64.add (i64.mul i 8) (i64.mul 4294967296 4294967296))) 5.0))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 13)
    (print.hex64 (load.i64 y (i64.mul j 8)))
    (set j (i64.add j 1)))
  (ret))

(fn _start () void
  (call conv_f64)
  (call conv_f32)
  (call addr_shl)
  (call addr_ext)
  (call addr_wrap)
  (sys.exit 0))
"#;
    let (dv, json) = compile_capture("s43p2_conv_aff", src, &["--diagnostics=json"]);
    assert_eq!(
        count(
            &json,
            "\"status\":\"applied\",\"reason\":\"applied_elementwise\""
        ),
        5,
        "{json}"
    );
    let lines = ins(&dv);
    assert_no_avx2(&lines);
    assert_has_ymm(&lines, "vaddp");
    let ov = run_ok(&dv);
    assert!(!ov.is_empty());
    let dn = compile_capture("s43p2_conv_aff_n", src, &["--no-vec"]).0;
    assert_eq!(ov, run_ok(&dn), "vec/no-vec");
}

/// Оставшиеся условия §8.1 SPEC: не-float и смешанные типы, вложенный цикл,
/// `ret` в теле, база store не-ident, переполнение коэффициента аффинности и
/// сдвиг 63 отвергаются с машинной причиной, остаются скалярными и совпадают
/// с `--no-vec`.
#[test]
fn spec_8_1_remaining_conditions_are_rejected() {
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "nonfloat",
            r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.i64 x (i64.mul i 8) 1)
    (set i (i64.add i 1)))
  (print.i64 0)
  (sys.exit 0))
"#
            .to_string(),
            "not_implemented_integer_elementwise",
        ),
        (
            "mixed",
            r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f32 y (i64.mul i 4) (f64.to_f32 (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (print.i64 0)
  (sys.exit 0))
"#
            .to_string(),
            "unsupported_expression",
        ),
        (
            "nested_while",
            r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8) 1.0)
    (let (j i64) 0)
    (while (i64.lt j 2)
      (set j (i64.add j 1)))
    (set i (i64.add i 1)))
  (print.i64 0)
  (sys.exit 0))
"#
            .to_string(),
            "unsupported_expression",
        ),
        (
            "ret_in_loop",
            r#"(fn kernel ((x ptr)) void
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 x (i64.mul i 8) 1.0)
    (if (f64.gt 0.0 -1.0) (ret))
    (set i (i64.add i 1))))
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (call kernel x)
  (print.i64 0)
  (sys.exit 0))
"#
            .to_string(),
            "unsupported_expression",
        ),
        (
            "non_ident_base",
            r#"(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (store.f64 (ptr.add x 8) (i64.mul i 8) 1.0)
    (set i (i64.add i 1)))
  (print.i64 0)
  (sys.exit 0))
"#
            .to_string(),
            "unsupported_expression",
        ),
        (
            "affine_coef_overflow",
            r#"(fn _start () void
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 1)
    (store.f64 y (i64.mul (i64.mul i 8) 2305843009213693952) 1.0)
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 0))
  (sys.exit 0))
"#
            .to_string(),
            "unsupported_expression",
        ),
        (
            "affine_shift63",
            r#"(fn _start () void
  (let (y ptr) (alloc_aligned 256 64))
  (let (i i64) 0)
  (while (i64.lt i 1)
    (store.f64 y (i64.shl i 63) 1.0)
    (set i (i64.add i 1)))
  (print.f64 (load.f64 y 0))
  (sys.exit 0))
"#
            .to_string(),
            "unsupported_expression",
        ),
    ];
    for (name, src, reason) in cases {
        let full_name = format!("s43p2_rej_{name}");
        let (dv, json) = compile_capture(&full_name, &src, &["--diagnostics=json"]);
        if reason.is_empty() {
            assert!(
                json.contains("\"optimizations\":[]"),
                "{name}: ожидался пустой список оптимизаций:\n{json}"
            );
        } else {
            assert!(
                json.contains(&format!(
                    "\"pass\":\"vectorize\",\"status\":\"rejected\",\"reason\":\"{reason}\""
                )),
                "{name}: ожидался отказ {reason}:\n{json}"
            );
            assert!(
                !json.contains("\"status\":\"applied\""),
                "{name}: неожиданное применение:\n{json}"
            );
        }
        let lines = ins(&dv);
        assert_no_avx2(&lines);
        assert_no_ymm(&lines);
        let ov = run_ok(&dv);
        let dn = compile_capture(&format!("{full_name}_n"), &src, &["--no-vec"]).0;
        assert_eq!(ov, run_ok(&dn), "{name}: vec/no-vec");
    }
}
