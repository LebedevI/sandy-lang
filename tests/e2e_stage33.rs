//! Этап 33: автоматический инлайнинг малых целочисленных функций
//! (по умолчанию, отключается `--no-inline`) и `cmov`-выбор вместо
//! ветвления для простого ромба `(if c (set x a) (else (set x b))` с чистыми
//! целочисленными ветвями (`test` + `cmovnz`, с `--bounds-check` — переходы).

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

// ---------- автоинлайнинг ----------

const ADD_SRC: &str = r#"
(fn add3 ((a i64) (b i64) (c i64)) i64
  (ret (i64.add (i64.add a b) c)))
(fn _start () void
  (print.i64 (call add3 1 2 3))
  (sys.exit 0))
"#;

#[test]
fn auto_inlines_small_int_fn() {
    let d = compile("s33_inline", ADD_SRC, &[]);
    let asm = asm_text(&d);
    assert!(
        !asm.contains("call add3") && !asm.contains("add3:"),
        "add3 должна быть встроена:\n{}",
        asm.lines().take(40).collect::<Vec<_>>().join("\n")
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "6\n");
}

#[test]
fn no_inline_flag_keeps_call() {
    let d = compile("s33_no_inline", ADD_SRC, &["--no-inline"]);
    let asm = asm_text(&d);
    assert!(
        asm.contains("call add3") && asm.contains("add3:"),
        "--no-inline должен оставить вызов:\n{}",
        asm.lines().take(40).collect::<Vec<_>>().join("\n")
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "6\n");
}

#[test]
fn explicit_inline_fn_still_inlined_with_no_inline() {
    let src = r#"
(inline fn twice ((x i64)) i64
  (ret (i64.mul x 2)))
(fn _start () void
  (print.i64 (call twice 21))
  (sys.exit 0))
"#;
    let d = compile("s33_explicit", src, &["--no-inline"]);
    let asm = asm_text(&d);
    assert!(
        !asm.contains("call twice"),
        "явный inline fn встраивается даже с --no-inline"
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "42\n");
}

#[test]
fn recursive_fn_is_not_inlined() {
    let src = r#"
(fn fact ((n i64)) i64
  (if (i64.le n 1)
      (ret 1)
      (else (ret (i64.mul n (call fact (i64.sub n 1)))))))
(fn _start () void
  (print.i64 (call fact 5))
  (sys.exit 0))
"#;
    let d = compile("s33_rec", src, &[]);
    let asm = asm_text(&d);
    // Рекурсивная функция не кандидат, но семантика прежняя.
    assert!(asm.contains("call fact"), "рекурсивный вызов остаётся");
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "120\n");
}

#[test]
fn large_fn_is_not_inlined() {
    let mut body = String::from("(fn big ((x i64)) i64\n  (let (a i64) x)\n");
    for i in 0..25 {
        body.push_str(&format!("  (set a (i64.add a {i}))\n"));
    }
    body.push_str("  (ret a))\n");
    body.push_str("(fn _start () void\n  (print.i64 (call big 7))\n  (sys.exit 0))\n");
    let d = compile("s33_large", &body, &[]);
    let asm = asm_text(&d);
    assert!(asm.contains("call big"), "большая функция не встраивается");
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    let want: i64 = 7 + (0..25).sum::<i64>();
    assert_eq!(out, format!("{want}\n"));
}

// ---------- cmov ----------

const ROMB_SRC: &str = r#"
(fn iabs ((x i64)) i64
  (let (r i64) x)
  (if (i64.lt r 0)
      (set r (i64.sub 0 r))
      (else (set r r)))
  (ret r))
(fn _start () void
  (print.i64 (call iabs (i64.sub 0 5)))
  (print.i64 (call iabs 9))
  (sys.exit 0))
"#;

#[test]
fn simple_romb_uses_cmov() {
    let d = compile("s33_cmov", ROMB_SRC, &[]);
    let asm = asm_text(&d);
    assert!(asm.contains("cmovnz"), "ромб должен дать cmovnz");
    assert!(
        !asm.contains("lbl_else"),
        "у ромба не должно быть меток ветвлений"
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "5\n9\n");
}

#[test]
fn bounds_check_keeps_branches() {
    let d = compile("s33_cmov_bc", ROMB_SRC, &["--bounds-check"]);
    let asm = asm_text(&d);
    assert!(
        !asm.contains("cmovnz"),
        "с --bounds-check cmov не применяется"
    );
    assert!(
        asm.contains("jl __ir_bb_") && asm.contains("jmp __ir_bb_"),
        "с --bounds-check — обычные ветки"
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "5\n9\n");
}

#[test]
fn float_target_keeps_branches() {
    // Целевые переменные разных типов / float — cmov не применяется.
    let src = r#"
(fn _start () void
  (let (v f32) (f64.to_f32 1.5))
  (let (k i64) 0)
  (while (i64.lt k 3)
    (if (i64.eq k 1)
        (set v (i64.to_f32 1))
        (else (set v v)))
    (set k (i64.add k 1)))
  (print.f64 (f32.to_f64 v))
  (sys.exit 0))
"#;
    let d = compile("s33_cmov_f32", src, &[]);
    let asm = asm_text(&d);
    assert!(!asm.contains("cmovnz"), "float-ромб без cmov");
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "1.000000000000000\n");
}

#[test]
fn romb_with_call_branch_keeps_branches() {
    // Ветвь с вызовом — не «чистая», cmov не применяется.
    let src = r#"
(fn one () i64
  (ret 1))
(fn _start () void
  (let (x i64) 7)
  (let (k i64) 0)
  (while (i64.lt k 2)
    (if (i64.eq k 0)
        (set x (call one))
        (else (set x x)))
    (set k (i64.add k 1)))
  (print.i64 x)
  (sys.exit 0))
"#;
    let d = compile("s33_cmov_call", src, &[]);
    let asm = asm_text(&d);
    assert!(
        !asm.contains("cmovnz"),
        "ветвь с вызовом — обычные переходы"
    );
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "1\n");
}

#[test]
fn cmov_select_matches_branch_semantics() {
    // Эталон: псевдослучайная последовательность через LCG, выбор min/max
    // ромбом в цикле. Сравниваем с независимым вычислением на Rust.
    let src = r#"
(fn _start () void
  (let (s i64) 12345)
  (let (acc i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 1000)
    (set s (i64.add (i64.mul s 6364136223846793005) 1442695040888963407))
    (let (v i64) (i64.and (i64.shr s 33) 1023))
    (if (i64.gt v acc)
        (set acc v)
        (else (set acc acc)))
    (set i (i64.add i 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let d = compile("s33_cmov_oracle", src, &[]);
    assert!(asm_text(&d).contains("cmovnz"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    let mut s: i64 = 12345;
    let mut acc: i64 = 0;
    for _ in 0..1000 {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let v = (s >> 33) & 1023;
        if v > acc {
            acc = v;
        }
    }
    assert_eq!(out, format!("{acc}\n"));
}

#[test]
fn auto_inlines_fn_with_loop() {
    let src = r#"
(fn sum_to ((n i64)) i64
  (let (acc i64) 0)
  (while (i64.gt n 0)
    (set acc (i64.add acc n))
    (set n (i64.sub n 1)))
  (ret acc))
(fn _start () void
  (let (n i64) 10)
  (print.i64 (call sum_to n))
  (sys.exit 0))
"#;
    let d = compile("s33_inline_loop", src, &[]);
    let asm = asm_text(&d);
    assert!(!asm.contains("call sum_to") && !asm.contains("sum_to:"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "55\n");
}

#[test]
fn auto_inlines_multiple_calls_in_one_body() {
    let src = r#"
(fn square ((x i64)) i64
  (ret (i64.mul x x)))
(fn _start () void
  (print.i64 (call square 2))
  (print.i64 (call square 3))
  (print.i64 (call square 4))
  (sys.exit 0))
"#;
    let d = compile("s33_inline_multi", src, &[]);
    let asm = asm_text(&d);
    assert!(!asm.contains("call square") && !asm.contains("square:"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "4\n9\n16\n");
}

#[test]
fn auto_inlines_nested_calls() {
    let src = r#"
(fn inc ((x i64)) i64
  (ret (i64.add x 1)))
(fn add_inc ((x i64)) i64
  (ret (i64.add x (call inc 2))))
(fn _start () void
  (print.i64 (call add_inc 40))
  (sys.exit 0))
"#;
    let d = compile("s33_inline_nested", src, &[]);
    let asm = asm_text(&d);
    assert!(!asm.contains("call inc") && !asm.contains("call add_inc"));
    assert!(!asm.contains("inc:") && !asm.contains("add_inc:"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "43\n");
}

#[test]
fn indirect_recursion_is_not_inlined() {
    let src = r#"
(fn is_even ((n i64)) i64
  (let (m i64) (i64.sub n 1))
  (let (r i64) 0)
  (if (i64.eq n 0)
      (set r 1)
      (else (set r (call is_odd m))))
  (ret r))
(fn is_odd ((n i64)) i64
  (let (m i64) (i64.sub n 1))
  (let (r i64) 0)
  (if (i64.eq n 0)
      (set r 0)
      (else (set r (call is_even m))))
  (ret r))
(fn _start () void
  (print.i64 (call is_even 10))
  (sys.exit 0))
"#;
    let d = compile("s33_indirect_rec", src, &[]);
    let asm = asm_text(&d);
    assert!(asm.contains("call is_even") && asm.contains("call is_odd"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "1\n");
}

#[test]
fn collatz_inlines_steps_and_uses_cmov() {
    let d = compile(
        "s33_collatz_asm",
        include_str!("../bench/vs_c/b3_collatz.sl"),
        &[],
    );
    let asm = asm_text(&d);
    assert!(!asm.contains("call steps"), "steps должна быть встроена");
    assert!(asm.contains("cmovc"), "ромб Коллатца должен дать cmovc");
}

#[test]
fn cmov_preserves_negative_and_wrapping_arithmetic() {
    let src = r#"
(fn _start () void
  (let (x i64) 9223372036854775807)
  (if (i64.gt x 0)
      (set x (i64.add x 1))
      (else (set x 0)))
  (let (y i64) 3)
  (if (i64.lt y 0)
      (set y 0)
      (else (set y (i64.mul y 4611686018427387904))))
  (print.i64 x)
  (print.i64 y)
  (sys.exit 0))
"#;
    let d = compile("s33_cmov_wrap", src, &[]);
    assert!(asm_text(&d).contains("cmov"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "-9223372036854775808\n-4611686018427387904\n");
}

#[test]
fn nested_romb_uses_cmov() {
    let src = r#"
(fn _start () void
  (let (x i64) 0)
  (let (c i64) 1)
  (if (i64.eq c 0)
      (set x 9)
      (else
        (if (i64.gt c 0)
            (set x 4)
            (else (set x 5)))))
  (print.i64 x)
  (sys.exit 0))
"#;
    let d = compile("s33_cmov_nested", src, &[]);
    assert!(asm_text(&d).contains("cmovnz"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "4\n");
}

#[test]
fn romb_with_division_keeps_branches() {
    let src = r#"
(fn _start () void
  (let (x i64) 0)
  (if (i64.eq x 0)
      (set x 7)
      (else (set x (i64.div 10 x))))
  (print.i64 x)
  (sys.exit 0))
"#;
    let d = compile("s33_cmov_div", src, &[]);
    assert!(!asm_text(&d).contains("cmov"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "7\n");
}

#[test]
fn different_targets_and_store_keep_branches() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 8 8))
  (let (x i64) 1)
  (let (y i64) 2)
  (if (i64.eq x 0)
      (set x 3)
      (else (set y 4)))
  (if (i64.eq x 1)
      (set x 5)
      (else (store.i64 p 0 9)))
  (print.i64 (i64.add x y))
  (sys.exit 0))
"#;
    let d = compile("s33_cmov_side_effect", src, &[]);
    assert!(!asm_text(&d).contains("cmov"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out, "9\n");
}

#[test]
fn auto_inline_and_cmov_asm_is_deterministic() {
    let src = r#"
(fn step ((x i64)) i64
  (let (r i64) x)
  (if (i64.eq (i64.and r 1) 0)
      (set r (i64.shr r 1))
      (else (set r (i64.add (i64.mul r 3) 1))))
  (ret r))
(fn calc ((x i64)) i64
  (ret (call step x)))
(fn _start () void
  (print.i64 (call calc 27))
  (sys.exit 0))
"#;
    let d1 = compile("s33_det1", src, &[]);
    let d2 = compile("s33_det2", src, &[]);
    assert_eq!(asm_text(&d1), asm_text(&d2));
}

#[test]
fn parity_shift_cmov_matches_all_branch_arrangements() {
    let src = r#"
(fn _start () void
  (let (a i64) 27)
  (let (b i64) 27)
  (let (c i64) 27)
  (let (d i64) 27)
  (let (steps i64) 0)
  (while (i64.gt a 1)
    (if (i64.eq (i64.and a 1) 0)
        (set a (i64.shr a 1))
        (else (set a (i64.add (i64.mul a 3) 1))))
    (if (i64.eq (i64.and b 1) 0)
        (set b (i64.add (i64.mul b 3) 1))
        (else (set b (i64.shr b 1))))
    (if (i64.ne (i64.and c 1) 0)
        (set c (i64.shr c 1))
        (else (set c (i64.add (i64.mul c 3) 1))))
    (if (i64.ne (i64.and d 1) 0)
        (set d (i64.add (i64.mul d 3) 1))
        (else (set d (i64.shr d 1))))
    (set steps (i64.add steps 1)))
  (print.i64 a)
  (print.i64 b)
  (print.i64 c)
  (print.i64 d)
  (print.i64 steps)
  (sys.exit 0))
"#;
    let d = compile("s33_cmov_parity_all", src, &[]);
    let asm = asm_text(&d);
    assert!(asm.contains("cmovc") && asm.contains("cmovnc"));
    let (code, out, err) = run(&d);
    assert_eq!(code, 0, "stderr: {err}");
    let reference = compile("s33_cmov_parity_ref", src, &["--bounds-check"]);
    let (ref_code, ref_out, ref_err) = run(&reference);
    assert_eq!(ref_code, 0, "stderr: {ref_err}");
    assert_eq!(out, ref_out);
}
