//! Этап 41: единая benchmark-инфраструктура `bench/vs_c`.
//!
//! Проверяется переносимость и контракт стенда на копии в временном каталоге:
//! * `build.sh` собирает все 6 вариантов одного бенчмарка без абсолютных путей
//!   (SANDYC передаётся окружением);
//! * `run_bench.py` без perf считает время компиляции/исполнения, размер ELF,
//!   пиковую память (RSS) и медиану/разброс, пишет `results.json` и `REPORT.md`
//!   с условиями запуска и проверкой одинакового вывода вариантов;
//! * `spec.py` содержит `gcc -O2 -march=sandybridge` и `-O3 -march=sandybridge`;
//! * `baseline.json` покрывает все 7 бенчмарков; `check.py` без perf честно
//!   отказывается с кодом 2; `outputs_match` (точный/b6-допуск) работает;
//! * скрипты не содержат абсолютных путей, проходят `bash -n`/`--help`.

use std::path::{Path, PathBuf};
use std::process::Command;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");

const BENCH_FILES: &[&str] = &[
    "spec.py",
    "build.py",
    "build.sh",
    "gen_inputs.py",
    "run_bench.py",
    "check.py",
    "run_all.py",
    "baseline.json",
    "b1_int.sl",
    "b1_int.c",
];

fn root() -> PathBuf {
    PathBuf::from(ROOT)
}

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e2e_stage41_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

/// Копия `bench/vs_c` в каталог с той же глубиной (`<work>/bench/vs_c`), чтобы
/// относительный корень репозитория разрешался, как в настоящем дереве.
fn copy_bench(work: &Path) -> PathBuf {
    let dst = work.join("bench/vs_c");
    std::fs::create_dir_all(&dst).unwrap();
    for name in BENCH_FILES {
        let src = root().join("bench/vs_c").join(name);
        std::fs::copy(&src, dst.join(name))
            .unwrap_or_else(|e| panic!("не скопирован {}: {e}", src.display()));
    }
    dst
}

fn run_py(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("python3")
        .args(args)
        .current_dir(dir)
        .env("SANDYC", SANDYC)
        .output()
        .expect("python3 не запустился")
}

fn out_text(out: &std::process::Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn spec_has_required_gcc_variants_and_no_absolute_paths() {
    let bench = root().join("bench/vs_c");
    let out = run_py(
        &bench,
        &[
            "-c",
            "import spec, sys; \
             print(' '.join(spec.compile_cmd('b1_int', 'c_O2_sb'))); \
             print(' '.join(spec.compile_cmd('b1_int', 'c_O3'))); \
             print(' '.join(spec.compile_cmd('b6_dot_f64', 'sandy'))); \
             print(' '.join(spec.compile_cmd('b2_dot', 'c_O2'))); \
             print(len(spec.BENCHES), len(spec.VARIANTS))",
        ],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}", out_text(&out));
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].contains("gcc -O2 -march=sandybridge") && lines[0].contains("b1_int.c"),
        "c_O2_sb: {}",
        lines[0]
    );
    assert!(
        lines[1].contains("gcc -O3 -march=sandybridge"),
        "c_O3: {}",
        lines[1]
    );
    assert!(
        lines[2].contains("--vec-reduce") && lines[2].contains("b6_dot_f64.sl"),
        "b6 sandy: {}",
        lines[2]
    );
    assert!(
        lines[3].contains("-mavx"),
        "b2 c_O2 обязан включать -mavx: {}",
        lines[3]
    );
    assert_eq!(
        lines[4].trim(),
        "7 6",
        "ожидалось 7 бенчмарков × 6 вариантов"
    );

    for name in [
        "spec.py",
        "build.py",
        "build.sh",
        "gen_inputs.py",
        "run_bench.py",
        "check.py",
        "run_all.py",
    ] {
        let text = std::fs::read_to_string(bench.join(name)).unwrap();
        assert!(
            !text.contains("/home/"),
            "{name} содержит абсолютный домашний путь"
        );
    }
    let sh = Command::new("bash")
        .arg("-n")
        .arg(bench.join("build.sh"))
        .output()
        .unwrap();
    assert!(sh.status.success(), "bash -n build.sh: {}", out_text(&sh));
}

#[test]
fn baseline_and_cli_contracts() {
    let bench = root().join("bench/vs_c");
    let out = run_py(
        &bench,
        &[
            "-c",
            "import json; b=json.load(open('baseline.json')); print(len(b), ' '.join(sorted(b)))",
        ],
    );
    assert!(out.status.success(), "{}", out_text(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.trim();
    assert!(
        line.starts_with("7 "),
        "в baseline.json не 7 бенчмарков: {line}"
    );
    for needle in ["b1_int", "b6_dot_f64", "b7_mask_f32"] {
        assert!(
            line.contains(needle),
            "в baseline.json нет {needle}: {line}"
        );
    }

    // outputs_match: точное совпадение для всех, допуск 1e-12 только для b6.
    let out = run_py(
        &bench,
        &[
            "-c",
            "import run_bench as r; \
             assert r.outputs_match('b1_int', '42\\n', '42\\n')[0]; \
             assert not r.outputs_match('b1_int', '42\\n', '43\\n')[0]; \
             ok, mode = r.outputs_match('b6_dot_f64', '1.0000000000001\\n', '1.0\\n'); \
             assert ok and mode == 'tolerance_1e-12', (ok, mode); \
             ok2, _ = r.outputs_match('b6_dot_f64', '1.0001\\n', '1.0\\n'); \
             assert not ok2; print('OK')",
        ],
    );
    assert!(out.status.success(), "{}", out_text(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("OK"));

    // check.py без perf отказывается с кодом 2 (а не молча зелёный).
    let out = run_py(
        &bench,
        &[
            "-c",
            "import subprocess, sys; \
             p = subprocess.run([sys.executable, 'check.py', '--core', '999'], \
                                capture_output=True, text=True); \
             print(p.returncode); print(p.stderr)",
        ],
    );
    assert!(out.status.success(), "{}", out_text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).starts_with('2'),
        "check.py при недоступном perf/cpu должен вернуть 2: {}",
        out_text(&out)
    );

    for (script, arg) in [("run_all.py", "--help"), ("check.py", "--help")] {
        let help = run_py(&bench, &[script, arg]);
        assert!(help.status.success(), "{script} {arg}: {}", out_text(&help));
    }
}

#[test]
fn bench_runs_from_clean_copy_with_metrics_and_report() {
    let work = workdir("run");
    let bench = copy_bench(&work);

    let gen_out = run_py(&bench, &["gen_inputs.py"]);
    assert!(
        gen_out.status.success(),
        "gen_inputs: {}",
        out_text(&gen_out)
    );
    assert!(bench.join("b1_in.bin").exists(), "нет b1_in.bin");

    let build = Command::new(bench.join("build.sh"))
        .arg("b1_int")
        .current_dir(&bench)
        .env("SANDYC", SANDYC)
        .output()
        .expect("build.sh не запустился");
    assert!(build.status.success(), "build.sh: {}", out_text(&build));
    for variant in ["sandy", "sandy_novec", "c_O2", "c_O2_sb", "c_O3", "c_novec"] {
        let exe = bench.join(format!("b1_int_{variant}"));
        assert!(exe.exists(), "build.sh не собрал {}", exe.display());
    }

    let run = run_py(
        &bench,
        &[
            "run_bench.py",
            "--bench",
            "b1_int",
            "--variants",
            "sandy,c_O2,c_O2_sb",
            "--repeat",
            "1",
            "--compile-repeat",
            "1",
            "--no-perf",
            "--out",
            "results.json",
            "--report",
            "REPORT.md",
        ],
    );
    assert!(run.status.success(), "run_bench: {}", out_text(&run));

    let script = r#"
import json
d = json.load(open('results.json'))
m = d['meta']
b = d['benchmarks']['b1_int']
assert m['core'] == '2' and m['repeat'] == 1 and m['compile_repeat'] == 1
assert m['cpu']['model'] and m['tools']['gcc'] and m['tools']['sandyc']
assert m['perf_available'] is False
assert d['checks']['output_ok'] is True
assert set(b) >= {'sandy', 'c_O2', 'c_O2_sb'}
for name, v in b.items():
    assert v['elf_bytes'] > 0, name
    assert v['compile']['ms']['median'] >= 0 and len(v['compile']['ms']['samples']) == 1, name
    assert ' '.join(v['compile']['cmd']), name
    assert v['wall_ms']['median'] > 0 and len(v['wall_ms']['samples']) == 1, name
    assert v['rss_kb']['median'] > 0 and v['rss_kb']['max'] >= v['rss_kb']['min'], name
    assert v['instr'] is None and v['cycles'] is None and v['ipc'] is None, name
    assert v['output_ok'] is True and v['output'] == b['c_O2']['output'], name
r = open('REPORT.md').read()
assert 'Условия запуска' in r and 'b1_int' in r and 'медиана' in r and 'RSS' in r
assert 'gcc -O2 -march=sandybridge' in r and 'c_O2_sb' in r
assert '/home/' not in r
print('JSON+REPORT OK')
"#;
    let check = run_py(&bench, &["-c", script]);
    assert!(
        check.status.success(),
        "проверка результатов: {}",
        out_text(&check)
    );
    assert!(
        String::from_utf8_lossy(&check.stdout).contains("JSON+REPORT OK"),
        "{}",
        out_text(&check)
    );
}
