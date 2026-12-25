//! Этап 8: идиомы зануления (`vxorps`/`vxorpd`/`vpxor`) и сквозная промоция
//! переменных через границы вложенных циклов.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_sandyc");

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

fn run_compiler(name: &str, src: &str) -> (PathBuf, Output) {
    let dir = workdir(name);
    let file = dir.join("prog.sl");
    std::fs::write(&file, src).expect("не удалось записать исходник");
    let out = Command::new(BIN)
        .arg(&file)
        .output()
        .expect("компилятор не запустился");
    (dir, out)
}

fn compile_ok(name: &str, src: &str) -> PathBuf {
    let (dir, out) = run_compiler(name, src);
    assert!(
        out.status.success(),
        "компиляция не удалась:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn exit_code(dir: &Path) -> i32 {
    let exe = dir.join("prog");
    assert!(exe.is_file(), "нет исполняемого файла {}", exe.display());
    let run = Command::new(&exe).output().expect("ELF не запустился");
    run.status.code().expect("процесс убит сигналом")
}

/// Регион цикла в IR-asm: от блока-инициализации перед телом до условного
/// перехода заголовка (включительно). `cond_ordinal` — номер `; (условие)`
/// в порядке появления в asm.
fn ir_loop_region(asm: &str, cond_ordinal: usize) -> String {
    let lines: Vec<&str> = asm.lines().collect();
    let conds: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("; (условие)"))
        .map(|(i, _)| i)
        .collect();
    let ci = *conds
        .get(cond_ordinal)
        .unwrap_or_else(|| panic!("нет условия №{cond_ordinal}: {conds:?}"));
    let labels: Vec<usize> = (0..=ci)
        .filter(|&i| lines[i].trim_start().starts_with("__ir_bb_"))
        .collect();
    assert!(labels.len() >= 3, "мало меток блоков перед условием");
    let start = labels[labels.len() - 3];
    let mut end = ci;
    while end < lines.len() {
        let t = lines[end].trim();
        if t.starts_with('j') && !t.starts_with("jmp") {
            break;
        }
        end += 1;
    }
    lines[start..=end].join("\n")
}

fn asm_of(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm")
}

/// Нулевые broadcast дают xor-идиомы, ненулевой — по-прежнему
/// `vbroadcastss` из памяти. Значение после vxorps действительно ноль.
#[test]
fn zero_broadcast_uses_xor_idiom() {
    let src = r#"
(fn _start () void
  (let (p ptr) (alloc_aligned 128 64))
  (let (z vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps p 0 z)
  (let (nz vec8f) (avx.broadcast_ss (i64.to_f32 2)))
  (avx.store_ps p 32 nz)
  (let (zd vec4d) (avx.broadcast_sd (i64.to_f64 0)))
  (avx.store_pd p 0 zd)
  (let (z4 vec4f) (sse.broadcast_ss (i64.to_f32 0)))
  (sse.store_ps p 64 z4)
  (let (z4i vec4i) (sse.broadcast_epi32 0))
  (sse.store_epi32 p 80 z4i)
  (sys.exit (load.i64 p 0)))
"#;
    let d = compile_ok("zero_bcast", src);
    assert_eq!(exit_code(&d), 0, "нулевой vec8f должен записать нули");

    let asm = asm_of(&d);
    assert!(asm.contains("vxorps ymm"), "нет vxorps ymm:\n{asm}");
    assert!(asm.contains("vxorpd ymm"), "нет vxorpd ymm для vec4d");
    assert!(asm.contains("vxorps xmm"), "нет vxorps xmm для vec4f");
    assert!(asm.contains("vpxor xmm"), "нет vpxor xmm для vec4i");
    assert!(
        asm.contains("vbroadcastss ymm"),
        "ненулевой broadcast обязан остаться vbroadcastss"
    );
}

/// Вложенные циклы: внешние и внутренние переменные не теряются.
#[test]
fn nested_loops_keep_outer_and_inner_state() {
    let src = r#"
(fn _start () void
  (let (out i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 4)
    (let (inn i64) 0)
    (while (i64.lt inn 3)
      (set out (i64.add out 1))
      (set inn (i64.add inn 1)))
    (set i (i64.add i 1)))
  (sys.exit out))
"#;
    let d = compile_ok("nested", src);
    assert_eq!(exit_code(&d), 12, "4 * 3 = 12");
}

/// Вложенный цикл не должен сбрасывать/перезагружать указатели и счётчики:
/// после входа в цикл нет обращений к [rbp]/[rsp].
#[test]
fn nested_loop_has_no_frame_traffic() {
    let src = r#"
(inline fn addv ((a ptr) (b ptr)) i64
  (let (acc i64) 0)
  (let (off i64) 0)
  (while (i64.lt off 32)
    (set acc (i64.add acc (load.i64 a off)))
    (set acc (i64.add acc (load.i64 b off)))
    (set off (i64.add off 8)))
  (ret acc))

(fn _start () void
  (let (p ptr) (alloc_aligned 64 64))
  (store.i64 p 0 1)
  (store.i64 p 8 2)
  (store.i64 p 16 3)
  (store.i64 p 24 4)
  (let (sum i64) 0)
  (let (n i64) 0)
  (while (i64.lt n 3)
    (set sum (i64.add sum (call addv p p)))
    (set n (i64.add n 1)))
  (sys.exit sum))
"#;
    let d = compile_ok("nested_frame", src);
    assert_eq!(exit_code(&d), 60); // (1+2+3+4)*2*3 = 60

    let asm = asm_of(&d);
    // Внутренний цикл — первое условие в IR-asm (заголовок эмитится после
    // своего тела, поэтому внешний заголовок идёт позже).
    let hot = ir_loop_region(&asm, 0);
    assert!(
        !hot.contains("[rbp") && !hot.contains("[rsp"),
        "во вложенном цикле остались обращения к кадру:\n{hot}"
    );
}

/// bench_dot_v3: без vbroadcastss/vcvtsi2ss и без перезагрузок из кадра
/// в горячей части `_start`.
#[test]
fn bench_dot_v3_outer_loop_is_clean() {
    let src = include_str!("../bench/micro/bench_dot_v3.sl");
    let d = compile_ok("bench_v3_stage8", src);
    assert_eq!(exit_code(&d), 192);

    let asm = asm_of(&d);
    // Второе условие — основной векторный цикл (первое — цикл заполнения).
    let hot = ir_loop_region(&asm, 1);

    for bad in ["vbroadcastss", "vcvtsi2ss", "[rbp", "[rsp"] {
        assert!(
            !hot.contains(bad),
            "в горячем цикле остался `{bad}`:\n{hot}"
        );
    }
    assert!(
        hot.contains("vxorps ymm"),
        "нулевые аккумуляторы должны зануляться vxorps"
    );
}
