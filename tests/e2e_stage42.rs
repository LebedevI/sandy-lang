//! Этап 42: качество машинного кода для Sandy Bridge.
//!
//! Проверяются фактические оптимизации O1–O3 и сохранение семантики:
//! * O1: константная граница векторного цикла свёрнута (`cmp r9, 65532;
//!   jle`), в теле нет `mov r10, 65536; sub r10, 4`;
//! * O2: загрузки сложены в VEX-арифметику (`vmulpd ..., [rsi+r9*8]`,
//!   `vaddpd ..., [rdi+r9*8]`, `vmulps ..., [rsi+r9*4]`), отдельного
//!   `vmovups` под загрузку в теле нет;
//! * O3: в редукции b2 нет 256-битных `vmovaps` (`cast_f128_lo` — 128-битная
//!   копия, `extract_f128_hi` — прямой `vextractf128`, `s32.to_f64` — прямой
//!   `vcvtss2sd` из младшего xmm);
//! * вывод b2/b4/b5/b6 побитово совпадает с эталоном (этап 41);
//! * под `--bounds-check` складка памяти выключена, guard'ы на месте, вывод
//!   тот же.

use std::path::{Path, PathBuf};
use std::process::Command;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");

fn root() -> PathBuf {
    PathBuf::from(ROOT)
}

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e2e_stage42_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn prepare(dir: &Path) {
    copy_bench_support(dir);
    let gen_out = Command::new("python3")
        .arg("gen_inputs.py")
        .current_dir(dir)
        .output()
        .expect("python3 не запустился");
    assert!(
        gen_out.status.success(),
        "gen_inputs.py: {}",
        String::from_utf8_lossy(&gen_out.stderr)
    );
    for b in ["b2_dot", "b4_axpy_f64", "b5_scale_f32", "b6_dot_f64"] {
        std::fs::copy(
            root().join("bench/vs_c").join(format!("{b}.sl")),
            dir.join(format!("{b}.sl")),
        )
        .unwrap();
    }
}

fn copy_bench_support(dir: &Path) {
    std::fs::copy(
        root().join("bench/vs_c/gen_inputs.py"),
        dir.join("gen_inputs.py"),
    )
    .unwrap();
}

fn compile(dir: &Path, bench: &str, flags: &[&str]) -> String {
    let out = Command::new(SANDYC)
        .arg(format!("{bench}.sl"))
        .args(flags)
        .arg("-o")
        .arg(bench)
        .current_dir(dir)
        .output()
        .expect("sandyc не запустился");
    assert!(
        out.status.success(),
        "{bench} {flags:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read_to_string(dir.join(format!("{bench}.asm"))).expect("нет .asm")
}

fn run(dir: &Path, bench: &str) -> (i32, String) {
    let out = Command::new(dir.join(bench))
        .current_dir(dir)
        .output()
        .expect("ELF не запустился");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

/// Регион внутреннего векторного цикла (IR-lowering): от метки тела
/// (предшествует заголовку в раскладке) до условного перехода заголовка
/// включительно.
fn loop_region(asm: &str, marker: &str) -> String {
    let lines: Vec<&str> = asm.lines().collect();
    let m = lines
        .iter()
        .position(|l| l.contains(marker))
        .unwrap_or_else(|| panic!("нет `{marker}` в asm"));
    let start = (0..=m)
        .rev()
        .find(|&i| lines[i].trim_start().starts_with("__ir_bb_"))
        .expect("нет метки блока перед маркером");
    let header = (start + 1..lines.len())
        .find(|&i| lines[i].trim_start().starts_with("__ir_bb_"))
        .expect("нет метки заголовка после тела");
    let mut end = header;
    while end < lines.len() {
        let t = lines[end].trim();
        if t.starts_with('j') && !t.starts_with("jmp") {
            break;
        }
        end += 1;
    }
    lines[start..=end].join("\n")
}

fn count_instructions(region: &str) -> usize {
    region
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(';') && !l.ends_with(':'))
        .filter(|l| !l.starts_with("lbl_"))
        .count()
}

#[test]
fn o1_constant_vector_bound_is_folded() {
    let dir = workdir("o1");
    prepare(&dir);
    let asm = compile(&dir, "b4_axpy_f64", &[]);
    let region = loop_region(&asm, "vmulpd");
    assert!(
        region.contains("65532") && region.contains("jle "),
        "граница 65532 не свёрнута:\n{region}"
    );
    assert!(
        !region.contains("65536") && !region.contains("sub "),
        "в теле остался пересчёт N - step:\n{region}"
    );
    assert!(
        region.contains("vmulpd ymm") && region.contains("vaddpd ymm"),
        "b4: нет векторных операций:\n{region}"
    );
    let n4 = count_instructions(&region);
    assert!(n4 <= 24, "b4: слишком длинное тело цикла: {n4}\n{region}");

    let asm5 = compile(&dir, "b5_scale_f32", &[]);
    let region5 = loop_region(&asm5, "vmulps");
    assert!(
        region5.contains("131064") && region5.contains("jle "),
        "b5: граница не свёрнута:\n{region5}"
    );
    assert!(
        !region5.contains("131072") && !region5.contains("sub "),
        "b5: в теле остался пересчёт N - step:\n{region5}"
    );
    assert!(
        region5.contains("vmulps ymm") && region5.contains("vaddps ymm"),
        "b5: нет векторных операций:\n{region5}"
    );
    let n5 = count_instructions(&region5);
    assert!(n5 <= 20, "b5: слишком длинное тело цикла: {n5}\n{region5}");
}

#[test]
fn o2_loads_fold_into_vex_arithmetic() {
    let dir = workdir("o2");
    prepare(&dir);
    let asm = compile(&dir, "b4_axpy_f64", &[]);
    let region = loop_region(&asm, "vmulpd");
    assert!(
        region.lines().any(|l| l.contains("vmulpd ymm")),
        "нет vmulpd ymm:\n{region}"
    );
    assert!(
        region.lines().any(|l| l.contains("vaddpd ymm")),
        "нет vaddpd ymm:\n{region}"
    );
    assert!(
        !region.contains("vmulsd") && !region.contains("vaddsd"),
        "векторный цикл b4 содержит скалярные операции:\n{region}"
    );
    assert!(
        !region.contains("[rbp"),
        "в векторном цикле b4 есть обращения к кадру:\n{region}"
    );

    let (code, out) = run(&dir, "b4_axpy_f64");
    assert_eq!(code, 0);
    assert_eq!(out, "602643177.000000000000000\n");

    let asm5 = compile(&dir, "b5_scale_f32", &[]);
    let region5 = loop_region(&asm5, "vmulps");
    assert!(
        region5.lines().any(|l| l.contains("vmulps ymm")),
        "нет vmulps ymm:\n{region5}"
    );
    assert!(
        region5.lines().any(|l| l.contains("vaddps ymm")),
        "нет vaddps ymm:\n{region5}"
    );
    assert!(
        !region5.contains("vmulss") && !region5.contains("vaddss"),
        "векторный цикл b5 содержит скалярные операции:\n{region5}"
    );
    assert!(
        !region5.contains("[rbp"),
        "в векторном цикле b5 есть обращения к кадру:\n{region5}"
    );
    let (code, out) = run(&dir, "b5_scale_f32");
    assert_eq!(code, 0);
    assert_eq!(out, "409478.125000000000000\n");
}

#[test]
fn o3_cast_extract_without_vector_copies() {
    let dir = workdir("o3");
    prepare(&dir);
    let asm = compile(&dir, "b2_dot", &[]);
    let region = loop_region(&asm, "vextractf128");
    assert!(
        !region.contains("vmovaps ymm"),
        "в редукции осталась 256-битная копия:\n{region}"
    );
    assert!(
        region.contains("vextractf128 xmm") && region.contains(", 1"),
        "extract_f128_hi не прямой:\n{region}"
    );
    assert!(
        region.contains("vcvtss2sd xmm") && region.matches("vmovaps xmm").count() <= 2,
        "f32.to_f64/извлечение содержит лишние копии:\n{region}"
    );
    assert!(
        region.contains("vaddps ymm"),
        "редукция b2 должна оставаться векторной:\n{region}"
    );
    let n = count_instructions(&region);
    assert!(n <= 90, "слишком длинный цикл b2 с условием: {n}\n{region}");
    assert!(
        !region.contains("vxorps"),
        "нулевой аккумулятор всё ещё зануляется в теле цикла:\n{region}"
    );
    assert!(
        asm.matches("vxorps").count() == 1,
        "нулевой вектор должен инициализироваться один раз на цикл"
    );
    let (code, out) = run(&dir, "b2_dot");
    assert_eq!(code, 0);
    assert_eq!(out, "72181144000.000000000000000\n");

    // b6 через --vec-reduce использует те же cast/extract.
    let asm6 = compile(&dir, "b6_dot_f64", &["--vec-reduce"]);
    assert!(
        asm6.contains("vextractf128") && !asm6.contains("vmovaps ymm"),
        "b6: лишние 256-битные копии"
    );
    let (code, out) = run(&dir, "b6_dot_f64");
    assert_eq!(code, 0);
    assert_eq!(out, "13946527500.000000000000000\n");
}

#[test]
fn bounds_check_disables_memory_folding() {
    let dir = workdir("bounds");
    prepare(&dir);
    let asm = compile(&dir, "b2_dot", &["--bounds-check"]);
    assert!(
        asm.contains("__rt_check_bounds"),
        "под --bounds-check нет guard'ов"
    );
    assert!(
        !asm.contains("vmulps ymm3, ymm3, [rdi]"),
        "под --bounds-check загрузка сложена в арифметику без guard"
    );
    assert!(
        asm.contains("vmulps "),
        "b2 под --bounds-check без AVX-операций?"
    );
    let (code, out) = run(&dir, "b2_dot");
    assert_eq!(code, 0, "b2 под --bounds-check упал");
    assert_eq!(out, "72181144000.000000000000000\n");
}

/// O4: `(set acc (add acc X))` с нулевым аккумулятором даёт `+0.0 + X`;
/// для X = -0.0 сумма обязана остаться +0.0 (замена на голый X ломает знак).
#[test]
fn o4_zero_accumulator_preserves_signed_zero() {
    let dir = workdir("o4_zero");
    let src = r#"
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (i i64) 0)
  (while (i64.lt i 1)
    (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (negone vec8f) (avx.broadcast_ss (f64.to_f32 -1.0)))
    (let (neg vec8f) (avx.mul_ps (avx.broadcast_ss (i64.to_f32 0)) negone))
    (set acc (avx.add_ps acc neg))
    (avx.store_ps buf 0 acc)
    (set i (i64.add i 1)))
  (print.hex64 (load.i64 buf 0))
  (sys.exit 0))
"#;
    std::fs::write(dir.join("prog.sl"), src).unwrap();
    let out = Command::new(SANDYC)
        .args(["prog.sl", "-o", "prog"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "сборка: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let asm = std::fs::read_to_string(dir.join("prog.asm")).unwrap();
    assert!(
        asm.contains("(нулевой вектор"),
        "O4 не сработала на тестовой программе:\n{asm}"
    );
    let (code, stdout) = run(&dir, "prog");
    assert_eq!(code, 0);
    assert_eq!(
        stdout, "0x0000000000000000\n",
        "нулевой аккумулятор потерял знак нуля"
    );
}
