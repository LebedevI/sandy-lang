//! Этап 32: автовекторизация редукций сумм (`--vec-reduce`) и ветвлений
//! через AVX-маски (`vblendvps/pd`, `vcmppd/ps`), плюс скалярные сравнения
//! f64/f32 по IEEE-754 (`vcomisd/ss` + `setcc` + `movzx`).

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn compile(name: &str, src: &str, extra: &[&str]) -> PathBuf {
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
    dir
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

fn asm_text(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm")
}

fn ins_lines(dir: &Path) -> Vec<String> {
    asm_text(dir)
        .lines()
        .filter(|l| !l.trim_start().starts_with(';'))
        .map(|l| l.to_string())
        .collect()
}

fn assert_no_avx2(ins: &[String]) {
    for l in ins {
        let t = l.trim_start();
        for bad in ["vpmulld", "vpbroadcast", "vfmadd", "vfmsub", "padd", "pmul"] {
            assert!(!t.contains(bad), "запрещённая инструкция `{bad}`: {l}");
        }
    }
}

fn assert_has_ymm(ins: &[String], mnem_prefix: &str) {
    assert!(
        ins.iter()
            .any(|l| l.trim_start().starts_with(mnem_prefix) && l.contains("ymm")),
        "не найдена `{mnem_prefix} … ymm`:\n{}",
        ins.join("\n")
    );
}

fn assert_no_ymm(ins: &[String]) {
    assert!(
        !ins.iter().any(|l| l.contains("ymm")),
        "цикл не должен векторизоваться, но ymm появился:\n{}",
        ins.join("\n")
    );
}

fn run_ok(dir: &Path) -> String {
    let (code, out, err) = run(dir);
    assert_eq!(code, 0, "stderr: {err}");
    out
}

fn floats(out: &str) -> Vec<f64> {
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.parse::<f64>().expect("не число в stdout"))
        .collect()
}

/// Бит-точное совпадение с `--no-vec` (для масок без перестановки сумм).
fn assert_bitexact(name: &str, src: &str, extra: &[&str]) -> Vec<String> {
    let mut args = vec!["--vec-reduce"];
    args.extend_from_slice(extra);
    let dv = compile(&format!("{name}_vec"), src, &args);
    let dn = compile(&format!("{name}_novec"), src, &["--no-vec"]);
    let ov = run_ok(&dv);
    let on = run_ok(&dn);
    assert_eq!(ov, on, "побитовое расхождение vec/no-vec ({name})");
    let ins = ins_lines(&dv);
    assert_no_avx2(&ins);
    ins
}

/// Численная сверка редукции с `--no-vec` (допуск 1e-9) + повторный запуск
/// обязан дать побитово тот же stdout.
fn assert_reduce_close(name: &str, src: &str, extra: &[&str]) -> Vec<String> {
    let mut args = vec!["--vec-reduce"];
    args.extend_from_slice(extra);
    let dv = compile(&format!("{name}_vec"), src, &args);
    let dn = compile(&format!("{name}_novec"), src, &["--no-vec"]);
    let ov = run_ok(&dv);
    let ov2 = run_ok(&dv);
    assert_eq!(ov, ov2, "недетерминированный вывод редукции ({name})");
    let on = run_ok(&dn);
    let (fv, fn_) = (floats(&ov), floats(&on));
    assert_eq!(fv.len(), fn_.len(), "разное число строк ({name})");
    for (i, (a, b)) in fv.iter().zip(&fn_).enumerate() {
        let scale = 1.0_f64.max(b.abs());
        assert!(
            (a - b).abs() <= 1e-9 * scale,
            "строка {i}: vec={a} vs no-vec={b} ({name})"
        );
    }
    let ins = ins_lines(&dv);
    assert_no_avx2(&ins);
    ins
}

/// Скалярные сравнения f64/f32: обычные числа, ±0.0, ±inf, NaN (IEEE-754).
#[test]
fn scalar_float_cmp_ieee754() {
    let mut src = String::from("(fn _start () void\n");
    for ty in ["f64", "f32"] {
        for (tag, expr) in [
            ("p1", "(f64.div 1.0 3.0)".to_string()),
            ("n2", "-1.0".to_string()),
            ("pz", "0.0".to_string()),
            ("pin", "(f64.div 1.0 0.0)".to_string()),
            ("nin", "(f64.div -1.0 0.0)".to_string()),
            ("nan", "(f64.div 0.0 0.0)".to_string()),
        ] {
            let v = if ty == "f64" {
                expr
            } else {
                format!("(f64.to_f32 {expr})")
            };
            src.push_str(&format!("  (let ({tag}_{ty} {ty}) {v})\n"));
        }
        let pairs = [
            ("p1", "n2"),
            ("n2", "p1"),
            ("pz", "pz"),
            ("pin", "p1"),
            ("p1", "pin"),
            ("nin", "p1"),
            ("nan", "p1"),
            ("p1", "nan"),
            ("nan", "nan"),
        ];
        for (a, b) in pairs {
            for pred in ["lt", "le", "gt", "ge", "eq", "ne"] {
                let va = format!("{a}_{ty}");
                let vb = format!("{b}_{ty}");
                src.push_str(&format!("  (print.i64 ({ty}.{pred} {va} {vb}))\n"));
            }
        }
    }
    src.push_str("  (sys.exit 0))\n");
    let dir = compile("s32_cmp", &src, &[]);
    let out = run_ok(&dir);
    let got: Vec<i64> = out.lines().map(|l| l.parse().unwrap()).collect();
    let mut want = Vec::new();
    let pairs = [
        ("p1", "n2"),
        ("n2", "p1"),
        ("pz", "pz"),
        ("pin", "p1"),
        ("p1", "pin"),
        ("nin", "p1"),
        ("nan", "p1"),
        ("p1", "nan"),
        ("nan", "nan"),
    ];
    for _ in 0..2 {
        for (a, b) in pairs {
            for pred in ["lt", "le", "gt", "ge", "eq", "ne"] {
                want.push(match pred {
                    "lt" => i64::from(matches!(
                        (a, b),
                        ("n2", "p1") | ("p1", "pin") | ("nin", "p1")
                    )),
                    "le" => i64::from(matches!(
                        (a, b),
                        ("n2", "p1") | ("pz", "pz") | ("p1", "pin") | ("nin", "p1")
                    )),
                    "gt" => i64::from(matches!((a, b), ("p1", "n2") | ("pin", "p1"))),
                    "ge" => i64::from(matches!(
                        (a, b),
                        ("p1", "n2") | ("pz", "pz") | ("pin", "p1")
                    )),
                    "eq" => i64::from(matches!((a, b), ("pz", "pz"))),
                    "ne" => i64::from(!matches!((a, b), ("pz", "pz"))),
                    _ => unreachable!(),
                });
            }
        }
    }
    assert_eq!(got, want);
    let ins = ins_lines(&dir);
    assert!(ins.iter().any(|l| l.trim_start().starts_with("vcomisd")));
    assert!(ins.iter().any(|l| l.trim_start().starts_with("vcomiss")));
}

/// Сумма f64 с INIT_ACC != 0 (N=19, хвост 3) и dot product f32 (N=35, хвост 3).
#[test]
fn sum_f64_and_dot_f32_reduce() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 1024 64))
  (let (y ptr) (alloc_aligned 1024 64))
  (let (k i64) 0)
  (while (i64.lt k 40)
    (store.f64 x (i64.mul k 8) (f64.div (i64.to_f64 (i64.sub k 13)) 7.0))
    (store.f32 y (i64.mul k 4) (f32.div (i64.to_f32 (i64.sub k 13)) (i64.to_f32 7)))
    (set k (i64.add k 1)))
  (let (acc f64) 123.456)
  (let (i i64) 0)
  (while (i64.lt i 19)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (print.f64 acc)
  (let (acc32 f32) (f64.to_f32 7.5))
  (let (j i64) 0)
  (while (i64.lt j 35)
    (set acc32 (f32.add acc32 (f32.mul (load.f32 x (i64.mul j 4))
                                      (load.f32 y (i64.mul j 4)))))
    (set j (i64.add j 1)))
  (print.f64 (f32.to_f64 acc32))
  (sys.exit 0))
"#;
    let ins = assert_reduce_close("s32_sum_dot", src, &[]);
    assert_has_ymm(&ins, "vaddpd");
    assert_has_ymm(&ins, "vaddps");
    assert!(ins.iter().any(|l| l.trim_start().starts_with("vhaddpd")));
    assert!(ins.iter().any(|l| l.trim_start().starts_with("vhaddps")));
}

/// Без `--vec-reduce` редукция остаётся скалярной; с `--bounds-check` флаг игнорируется.
#[test]
fn reduce_requires_flag_and_disabled_by_bounds_check() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (k i64) 0)
  (while (i64.lt k 16)
    (store.f64 x (i64.mul k 8) (i64.to_f64 k))
    (set k (i64.add k 1)))
  (let (acc f64) 1.0)
  (let (i i64) 0)
  (while (i64.lt i 16)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (print.f64 acc)
  (sys.exit 0))
"#;
    let d0 = compile("s32_noflag", src, &[]);
    assert_no_ymm(&ins_lines(&d0));
    let d1 = compile("s32_bc", src, &["--vec-reduce", "--bounds-check"]);
    assert_no_ymm(&ins_lines(&d1));
    let d2 = compile("s32_yesflag", src, &["--vec-reduce"]);
    assert_has_ymm(&ins_lines(&d2), "vaddpd");
}

/// ReLU (f64), clamp по двум условиям (`and`), `if` без `else`, вложенный `if`,
/// инверсия условия (`i64.eq … 0`) — всё бит-точно против `--no-vec`.
#[test]
fn masks_relu_clamp_nested_and_not() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 1024 64))
  (let (y ptr) (alloc_aligned 1024 64))
  (let (k i64) 0)
  (while (i64.lt k 21)
    (store.f64 x (i64.mul k 8) (i64.to_f64 (i64.sub (i64.mul k 3) 20)))
    (set k (i64.add k 1)))
  (let (a f64) 2.5)
  (let (lo f64) 4.0)
  (let (hi f64) 30.0)
  (let (i i64) 0)
  (while (i64.lt i 21)
    (let (v f64) (load.f64 x (i64.mul i 8)))
    (let (r f64) 0.0)
    (if (f64.gt v 0.0)
        (set r v)
        (else (set r (f64.mul v a))))
    (let (c f64) 0.0)
    (if (i64.and (f64.gt v lo) (f64.lt v hi))
        (set c (f64.mul v 10.0))
        (else (set c v)))
    (store.f64 y (i64.mul i 8) (f64.add r c))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 21)
    (let (v2 f64) (load.f64 x (i64.mul j 8)))
    (let (n f64) 0.0)
    (if (i64.eq (f64.lt v2 0.0) 0)
        (set n 1.0))
    (let (d f64) 0.0)
    (if (f64.gt v2 0.0)
        (if (f64.gt v2 hi)
            (set d 10.0)
            (else (set d v2)))
        (else (set d a)))
    (store.f64 y (i64.mul j 8)
      (f64.add (load.f64 y (i64.mul j 8)) (f64.add (f64.mul n 10.0) (f64.mul d a))))
    (set j (i64.add j 1)))
  (let (p i64) 0)
  (while (i64.lt p 21)
    (print.f64 (load.f64 y (i64.mul p 8)))
    (set p (i64.add p 1)))
  (sys.exit 0))
"#;
    let ins = assert_bitexact("s32_masks_f64", src, &[]);
    assert_has_ymm(&ins, "vblendvpd");
    assert_has_ymm(&ins, "vcmppd");
    assert_has_ymm(&ins, "vandpd");
    assert_has_ymm(&ins, "vxorpd");
}

/// Маскированная редукция f32: `if (x > 0 && x < lim) { acc += x * scale }`.
#[test]
fn masked_sum_f32_reduce() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 1024 64))
  (let (k i64) 0)
  (while (i64.lt k 27)
    (store.f32 x (i64.mul k 4) (i64.to_f32 (i64.sub (i64.mul k 5) 30)))
    (set k (i64.add k 1)))
  (let (acc f32) (f64.to_f32 50.0))
  (let (scale f32) (f64.to_f32 0.5))
  (let (lim f32) (f64.to_f32 80.0))
  (let (i i64) 0)
  (while (i64.lt i 27)
    (let (v f32) (load.f32 x (i64.mul i 4)))
    (if (i64.and (f32.gt v (i64.to_f32 0)) (f32.lt v lim))
        (set acc (f32.add acc (f32.mul v scale))))
    (set i (i64.add i 1)))
  (let (y ptr) (alloc_aligned 256 64))
  (let (j i64) 0)
  (while (i64.lt j 16)
    (let (v2 f32) (load.f32 x (i64.mul j 4)))
    (let (r f32) (i64.to_f32 0))
    (if (f32.gt v2 (i64.to_f32 0))
        (set r v2))
    (store.f32 y (i64.mul j 4) r)
    (set j (i64.add j 1)))
  (print.f64 (f32.to_f64 (load.f32 y 0)))
  (sys.exit 0))
"#;
    let ins = assert_reduce_close("s32_msum", src, &[]);
    assert_has_ymm(&ins, "vblendvps");
    assert_has_ymm(&ins, "vandps");
}

/// Хвосты 0..LANES-1 для f64 и f32 с INIT_ACC != 0.
#[test]
fn tails_zero_to_lanes_minus_one() {
    for ty in ["f64", "f32"] {
        let lanes = if ty == "f64" { 4 } else { 8 };
        for n in 0..lanes {
            let init = if ty == "f64" {
                "3.25".to_string()
            } else {
                "(f64.to_f32 3.25)".to_string()
            };
            let src = format!(
                r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 256 64))
  (let (k i64) 0)
  (while (i64.lt k 16)
    (store.{ty} x (i64.mul k {sz}) ({ty}.div ({ty}.mul (i64.to_{ty} (i64.add k 1)) (i64.to_{ty} 3)) (i64.to_{ty} 7)))
    (set k (i64.add k 1)))
  (let (acc {ty}) {init})
  (let (i i64) 0)
  (while (i64.lt i {n})
    (set acc ({ty}.add acc (load.{ty} x (i64.mul i {sz}))))
    (set i (i64.add i 1)))
  (print.f64 {print})
  (sys.exit 0))
"#,
                sz = if ty == "f64" { 8 } else { 4 },
                print = if ty == "f64" {
                    "acc"
                } else {
                    "(f32.to_f64 acc)"
                },
            );
            let ins = assert_reduce_close(&format!("s32_tail_{ty}_{n}"), &src, &[]);
            if n >= 4 || (ty == "f32" && n >= 8) {
                assert!(ins.iter().any(|l| l.contains("ymm")));
            }
        }
    }
}

/// Новые AVX 1.0 интринсики: blendv_pd, max/min_pd, or/xor ps/pd.
#[test]
fn new_avx_intrinsics() {
    let src = r#"
(fn _start () void
  (let (a vec4d) (avx.broadcast_sd 2.0))
  (let (b vec4d) (avx.broadcast_sd -1.0))
  (let (m vec4d) (avx.cmp_gt_pd a b))
  (let (c vec4d) (avx.blendv_pd b a m))
  (print.f64 (avx.reduce_add_pd c))
  (print.f64 (avx.reduce_add_pd (avx.max_pd a b)))
  (print.f64 (avx.reduce_add_pd (avx.min_pd a b)))
  (let (ones vec4d) (avx.all_ones_pd))
  (let (inv vec4d) (avx.xor_pd m ones))
  (print.i64 (avx.movemask_pd (avx.or_pd m inv)))
  (let (z8 vec8f) (avx.all_ones_ps))
  (let (fl vec8f) (avx.cmp_lt_ps (avx.broadcast_ss (f64.to_f32 2.0)) (avx.broadcast_ss (f64.to_f32 1.0))))
  (print.i64 (avx.movemask_ps (avx.or_ps fl (avx.xor_ps fl z8))))
  (sys.exit 0))
"#;
    let dir = compile("s32_avx_new", src, &[]);
    assert_eq!(
        run_ok(&dir),
        "8.000000000000000\n8.000000000000000\n-4.000000000000000\n15\n255\n"
    );
}

/// Отрицательные кейсы: ни один не векторизуется.
#[test]
fn negative_patterns_stay_scalar() {
    let header = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (y ptr) (alloc_aligned 512 64))
  (let (k i64) 0)
  (while (i64.lt k 16)
    (store.f64 x (i64.mul k 8) (i64.to_f64 k))
    (set k (i64.add k 1)))
"#;
    let cases = [
        (
            "running_sum",
            r#"
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 16)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (store.f64 y (i64.mul i 8) acc)
    (set i (i64.add i 1)))
"#,
        ),
        (
            "acc_in_other_expr",
            r#"
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 16)
    (set acc (f64.add acc (f64.mul acc (load.f64 x (i64.mul i 8)))))
    (set i (i64.add i 1)))
  (store.f64 y 0 acc)
"#,
        ),
        (
            "store_in_if",
            r#"
  (let (i i64) 0)
  (while (i64.lt i 16)
    (if (f64.gt (load.f64 x (i64.mul i 8)) 4.0)
        (store.f64 y (i64.mul i 8) 1.0))
    (set i (i64.add i 1)))
"#,
        ),
        (
            "to_i64_in_cond",
            r#"
  (let (t f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 16)
    (if (i64.gt (f64.to_i64 (load.f64 x (i64.mul i 8))) 4)
        (set t 1.0))
    (store.f64 y (i64.mul i 8) t)
    (set i (i64.add i 1)))
"#,
        ),
        (
            "reduce_in_else",
            r#"
  (let (acc f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 16)
    (if (f64.gt (load.f64 x (i64.mul i 8)) 4.0)
        (set acc (f64.add acc 1.0))
        (else (set acc (f64.add acc (load.f64 x (i64.mul i 8))))))
    (set i (i64.add i 1)))
  (store.f64 y 0 acc)
"#,
        ),
    ];
    for (name, body) in cases {
        let src = format!("{header}{body}  (sys.exit 0))\n");
        let ins = assert_bitexact(&format!("s32_neg_{name}"), &src, &[]);
        assert_no_ymm(&ins);
    }
}

/// Два прогона компилятора дают побайтово одинаковый `.asm`.
#[test]
fn asm_is_deterministic() {
    let src = r#"
(fn _start () void
  (let (x ptr) (alloc_aligned 512 64))
  (let (y ptr) (alloc_aligned 512 64))
  (let (acc f64) 0.5)
  (let (i i64) 0)
  (while (i64.lt i 16)
    (set acc (f64.add acc (load.f64 x (i64.mul i 8))))
    (set i (i64.add i 1)))
  (let (j i64) 0)
  (while (i64.lt j 16)
    (let (t f64) 0.0)
    (if (f64.gt (load.f64 x (i64.mul j 8)) acc)
        (set t (load.f64 x (i64.mul j 8))))
    (store.f64 y (i64.mul j 8) t)
    (set j (i64.add j 1)))
  (print.f64 acc)
  (sys.exit 0))
"#;
    let d1 = compile("s32_det1", src, &["--vec-reduce"]);
    let d2 = compile("s32_det2", src, &["--vec-reduce"]);
    assert_eq!(asm_text(&d1), asm_text(&d2));
    assert_has_ymm(&ins_lines(&d1), "vaddpd");
}
