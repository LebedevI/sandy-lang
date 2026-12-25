//! Этап 7: встраивание `(inline fn ...)` на уровне AST.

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

fn asm_of(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("prog.asm")).expect("нет .asm")
}

/// Инструкции `call` в ассемблере (комментарии не считаются).
fn asm_call_lines(asm: &str) -> Vec<String> {
    asm.lines()
        .map(|l| l.split(';').next().unwrap_or("").trim().to_string())
        .filter(|l| l.starts_with("call ") || l.contains(" call "))
        .collect()
}

/// Две вставки одной inline-функции в одном теле: имена не конфликтуют,
/// `call` не генерируется, отдельной функции нет.
#[test]
fn inline_expands_without_call() {
    let src = r#"
(inline fn addmul ((a i64) (b i64)) i64
  (let (t i64) (i64.mul a b))
  (ret (i64.add t a)))

(fn _start () void
  (let (x i64) (call addmul 3 4))
  (let (y i64) (call addmul 5 6))
  (sys.exit (i64.add x y)))
"#;
    let d = compile_ok("inline_two", src);
    assert_eq!(exit_code(&d), 50, "3*4+3 + 5*6+5 = 15 + 35 = 50");

    let asm = asm_of(&d);
    assert!(
        asm_call_lines(&asm).is_empty(),
        "inline-вызов не должен давать `call`:\n{}",
        asm_call_lines(&asm).join("\n")
    );
    assert!(
        !asm.contains("addmul:"),
        "inline fn не должна иметь код:\n{asm}"
    );
    assert!(
        asm.matches("imul").count() >= 2,
        "тело addmul не развёрнуто в арифметику:\n{asm}"
    );
}

/// Вложенный вызов `(call f (call f x))` в одном выражении и в теле цикла.
#[test]
fn inline_nested_and_in_loop() {
    let src = r#"
(inline fn inc2 ((x i64)) i64
  (ret (i64.add x 2)))

(fn _start () void
  (let (sum i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 5)
    (set sum (i64.add sum (call inc2 (call inc2 i))))
    (set i (i64.add i 1)))
  (sys.exit sum))
"#;
    let d = compile_ok("inline_loop", src);
    // inc2(inc2(i)) = i + 4; сумма по i=0..4: 10 + 20 = 30
    assert_eq!(exit_code(&d), 30);
}

/// Inline-функция с локальной переменной и ветвлением: переименование
/// захватывает тела `if`, включая `set` без `else`.
#[test]
fn inline_renames_locals_inside_if() {
    let src = r#"
(inline fn clip ((x i64)) i64
  (let (y i64) x)
  (if (i64.lt y 0)
      (set y 0))
  (ret y))

(fn _start () void
  (let (a i64) (call clip -7))
  (let (b i64) (call clip 5))
  (sys.exit (i64.add a b)))
"#;
    let d = compile_ok("inline_if", src);
    assert_eq!(exit_code(&d), 5);
}

fn compile_err(name: &str, src: &str) -> String {
    let (_d, out) = run_compiler(name, src);
    assert!(!out.status.success(), "ожидалась ошибка компиляции");
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn recursion_in_inline_fn_rejected() {
    let direct = r#"
(inline fn f ((x i64)) i64
  (ret (call f x)))
(fn _start () void
  (sys.exit (call f 1)))
"#;
    assert!(compile_err("rec_direct", direct).contains("рекурсивна"));

    let indirect = r#"
(inline fn a ((x i64)) i64
  (ret (call b x)))
(fn b ((x i64)) i64
  (ret (call a x)))
(fn _start () void
  (sys.exit (call a 1)))
"#;
    assert!(compile_err("rec_indirect", indirect).contains("рекурсивна"));
}

#[test]
fn early_ret_in_inline_fn_rejected() {
    let src = r#"
(inline fn f ((x i64)) i64
  (if (i64.lt x 0) (ret 0))
  (ret x))
(fn _start () void
  (sys.exit (call f 1)))
"#;
    let err = compile_err("early_ret", src);
    assert!(err.contains("последним оператором"), "{err}");
}

#[test]
fn start_cannot_be_inline() {
    let src = r#"
(inline fn _start () void
  (sys.exit 1))
"#;
    assert!(compile_err("inline_start", src).contains("_start"));
}

#[test]
fn inline_call_in_while_condition_rejected() {
    let src = r#"
(inline fn f ((x i64)) i64
  (ret (i64.add x 1)))
(fn _start () void
  (let (i i64) 0)
  (while (call f i)
    (set i (i64.add i 1)))
  (sys.exit 0))
"#;
    assert!(compile_err("inline_cond", src).contains("while"));
}

/// bench_dot_v3: тот же результат 192, но в `_start` нет `call`, а тела
/// dot64_fast в виде отдельной функции не существует.
#[test]
fn bench_dot_v3_inlined() {
    let src = include_str!("../bench/micro/bench_dot_v3.sl");
    let d = compile_ok("bench_v3", src);
    assert_eq!(exit_code(&d), 192);

    let asm = asm_of(&d);
    assert!(
        asm_call_lines(&asm).is_empty(),
        "в bench_dot_v3 остались call:\n{}",
        asm_call_lines(&asm).join("\n")
    );
    assert!(
        !asm.contains("dot64_fast:"),
        "inline fn сгенерирована как функция"
    );
    assert!(asm.contains("vaddps ymm"), "AVX-ядро пропало");
}
