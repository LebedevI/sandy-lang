//! Этап 24: побитовые операции (`and/or/xor/shl/shr/sar`, сдвиг через `cl`
//! без BMI2) и наносекундные часы (`sys.clock_gettime`, `time.now_ns`).

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");
const PROJ: &str = env!("CARGO_MANIFEST_DIR");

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
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    run_exe(&dir.join("prog"), dir, args)
}

fn run_exe(exe: &Path, dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(exe)
        .current_dir(dir)
        .args(args)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// and/or/xor: регистр-регистр, imm32 и большая константа (не влезает в imm32).
#[test]
fn bitwise_and_or_xor() {
    let src = r#"
(fn _start () void
  (let (a i64) 240)
  (let (b i64) 15)
  (print.i64 (i64.and a b))
  (print.i64 (i64.or a b))
  (print.i64 (i64.xor a b))
  (print.i64 (i64.and a 65280))
  (print.i64 (i64.or a 65280))
  (print.i64 (i64.xor a 65280))
  ;; константа больше imm32: должна грузиться в регистр, а не обрезаться
  (print.i64 (i64.and 72340172838076673 281474976710655))
  (print.i64 (i64.xor a a))
  (sys.exit 0))
"#;
    let d = compile("s24_bits", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    // 240&15=0, 240|15=255, 240^15=255, 240&0xFF00=0, 240|0xFF00=240^0xFF00=65520,
    // 0x0101010101010101 & 0xFFFFFFFFFFFF = 0x010101010101 = 1103823438081,
    // xor a a = 0
    assert_eq!(out, "0\n255\n255\n0\n65520\n65520\n1103823438081\n0\n");
}

/// Сдвиги с постоянным и переменным счётчиком, в том числе в цикле, где
/// переменный сдвиг использует скретч-регистр `rcx` (`cl`), не задевая
/// живые значения аллокатора.
#[test]
fn shifts_constant_and_variable() {
    let src = r#"
(fn _start () void
  (print.i64 (i64.shl 1 10))
  (print.i64 (i64.shr 4096 4))
  (print.i64 (i64.sar -16 2))
  (print.i64 (i64.shr -16 2))
  ;; счётчик в 64 маскируется шестью битами, как в x86
  (print.i64 (i64.shl 1 64))
  (let (acc i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 10)
    (let (v i64) (i64.shl 1 i))
    (let (w i64) (i64.sar -1024 i))
    (set acc (i64.add acc (i64.add v w)))
    (set i (i64.add i 1)))
  (print.i64 acc)
  (sys.exit 0))
"#;
    let d = compile("s24_shift", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    // 1<<10=1024, 4096>>4=256, -16 sar 2=-4, -16 shr 2=4611686018427387900,
    // 1<<64 == 1<<0 == 1
    // цикл: sum(1<<i) = 1023; sum(-1024 >> i) для i=0..9 = -1024-512-...-2 = -2046
    assert_eq!(out, "1024\n256\n-4\n4611686018427387900\n1\n-1023\n");
}

/// Xorshift64 на xor/shl/shr — ровно та последовательность, что даёт Rust.
#[test]
fn xorshift64_matches_reference() {
    let src = r#"
(fn next ((sp ptr)) i64
  (let (x i64) (load.i64 sp 0))
  (set x (i64.xor x (i64.shl x 13)))
  (set x (i64.xor x (i64.shr x 7)))
  (set x (i64.xor x (i64.shl x 17)))
  (store.i64 sp 0 x)
  (ret x))
(fn _start () void
  (let (b ptr) (alloc_aligned 64 64))
  (store.i64 b 0 88172645463325252)
  (let (k i64) 0)
  (while (i64.lt k 5)
    (print.i64 (call next b))
    (set k (i64.add k 1)))
  (sys.exit 0))
"#;
    let d = compile("s24_xorshift", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");

    // независимый эталон на Rust
    let mut x: u64 = 88172645463325252;
    let mut want = String::new();
    for _ in 0..5 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        want.push_str(&format!("{}\n", x as i64));
    }
    assert_eq!(out, want, "последовательность xorshift64 разошлась");
}

/// `sys.clock_gettime` заполняет timespec; под `--bounds-check` буфер 16 байт
/// проверяется, ложного PANIC быть не должно.
#[test]
fn clock_gettime_fills_timespec() {
    let src = r#"
(fn _start () void
  (let (ts ptr) (alloc_aligned 64 64))
  ;; CLOCK_MONOTONIC = 1: секунды от загрузки
  (print.i64 (sys.clock_gettime 1 ts))
  (print.i64 (i64.gt (load.i64 ts 0) 0))
  ;; CLOCK_REALTIME = 0: секунды эпохи
  (print.i64 (sys.clock_gettime 0 ts))
  (print.i64 (i64.gt (load.i64 ts 0) 1700000000))
  (print.i64 (i64.lt (load.i64 ts 8) 1000000000))
  (sys.exit 0))
"#;
    for (name, extra) in [
        ("s24_clock", Vec::new()),
        ("s24_clock_bc", vec!["--bounds-check"]),
    ] {
        let d = compile(name, src, &extra);
        let (code, out, err) = run(&d, &[]);
        assert_eq!(code, 0, "stderr: {err}");
        assert!(!err.contains("PANIC"), "ложный PANIC: {err}");
        assert_eq!(out, "0\n1\n0\n1\n1\n", "неверный timespec ({name})");
    }
}

/// `time.now_ns` монотонен и меряет реальную работу в наносекундах.
#[test]
fn now_ns_monotonic_and_measures_work() {
    let src = r#"
(fn _start () void
  (let (t1 i64) (time.now_ns))
  (let (s i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 2000000)
    (set s (i64.add s (i64.rem i 7)))
    (set i (i64.add i 1)))
  (let (t2 i64) (time.now_ns))
  (let (d i64) (i64.sub t2 t1))
  (print.i64 (i64.gt t2 t1))
  ;; 2 млн итераций на 3.4 ГГц — это единицы миллисекунд, точно не 0 и не 10 с
  (print.i64 (i64.gt d 0))
  (print.i64 (i64.lt d 10000000000))
  (print.i64 s)
  (sys.exit 0))
"#;
    let d = compile("s24_now", src, &[]);
    let (code, out, err) = run(&d, &[]);
    assert_eq!(code, 0, "stderr: {err}");
    let lines: Vec<&str> = out.trim().split('\n').collect();
    assert_eq!(lines[0], "1", "часы не идут вперёд");
    assert_eq!(lines[1], "1", "нулевая длительность");
    assert_eq!(lines[2], "1", "неправдоподобная длительность");
    assert_eq!(lines[3], "5999995", "неверная сумма цикла");
}

/// Самоизмеряемый бенчмарк: программа сама считает и печатает GFLOPS.
#[test]
fn self_bench_reports_gflops() {
    let dir = workdir("s24_selfbench");
    let src = Path::new(PROJ).join("projects/self_bench/self_bench.sl");
    let local = dir.join("self_bench.sl");
    std::fs::copy(&src, &local).expect("нет projects/self_bench/self_bench.sl");
    let exe = dir.join("self_bench");
    let out = Command::new(BIN)
        .current_dir(&dir)
        .arg(&local)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("компилятор не запустился");
    assert!(
        out.status.success(),
        "сборка self_bench не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let (code, stdout, err) = run_exe(&exe, &dir, &[]);
    assert_eq!(code, 0, "self_bench упал: {err}");
    let gflops_line = stdout
        .lines()
        .find(|l| l.starts_with("GFLOPS:"))
        .unwrap_or_else(|| panic!("нет строки GFLOPS:\n{stdout}"));
    let value: f64 = gflops_line
        .trim_start_matches("GFLOPS:")
        .trim()
        .parse()
        .expect("GFLOPS не число");
    assert!(
        value > 1.0 && value < 500.0,
        "неправдоподобные GFLOPS: {value}"
    );
    assert!(
        stdout.contains("elapsed_ns:") && stdout.contains("elapsed_ms:"),
        "нет измерений времени:\n{stdout}"
    );
    assert!(stdout.contains("checksum:"), "нет контрольной суммы");
}
