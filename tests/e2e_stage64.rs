//! Этап 64 (E64-01/E64-02): расширенный набор бенчмарков `bench/vs_c --suite extended`.
//!
//! Проверяется:
//! * контракт `spec.py`: `BENCHES` — ровно b1–b7, `EXTENDED_BENCHES` — x1–x9,
//!   `EXTENDED_VARIANTS` — 5 вариантов; baseline.json не расширен;
//! * отсутствие абсолютных путей в скриптах и исходниках, `--help` всех
//!   скриптов показывает `--suite`; AES/CRC используют настоящие AES-NI и
//!   CRC32C-операции, ABI-функция объявляет 6 целых и 8 векторных аргументов;
//! * сквозной прогон на копии стенда: генерация обоих наборов входов
//!   (extended не меняет байты b*), ядро по умолчанию пишет results.json /
//!   REPORT.md, extended собирает все 9 × 5 вариантов, пишет отдельные
//!   extended_results.json / extended_REPORT.md, вывод всех вариантов точно
//!   совпадает с c_O2, baseline.json и core-артефакты не тронуты; все
//!   собранные sandy ELF проходят `scripts/check-elf.py`;
//! * E64-02: необязательные события perf (fake perf: ok, <not supported>,
//!   нечисловой вывод), расширенный baseline явной схемы по явному PATH,
//!   устойчивый гейт с retry по spread cycles, подтверждённая регрессия
//!   instructions -> код 1, отсутствие baseline -> код 2, изоляция core;
//!   x9 wall-гейт детерминированно проверяется моком измерения (без реальной
//!   нагрузки и без аппаратного perf).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const SANDYC: &str = env!("CARGO_BIN_EXE_sandyc");

const X_BENCHES: &[&str] = &[
    "x1_branch",
    "x2_mem_stream",
    "x3_ptr_chase",
    "x4_sort",
    "x5_fnv1a",
    "x6_aes",
    "x7_crc32",
    "x8_abi",
    "x9_syscall",
];

const X_VARIANTS: &[&str] = &["sandy", "sandy_novec", "c_O2", "c_O2_sb", "c_O3"];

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
    "x1_branch.sl",
    "x1_branch.c",
    "x2_mem_stream.sl",
    "x2_mem_stream.c",
    "x3_ptr_chase.sl",
    "x3_ptr_chase.c",
    "x4_sort.sl",
    "x4_sort.c",
    "x5_fnv1a.sl",
    "x5_fnv1a.c",
    "x6_aes.sl",
    "x6_aes.c",
    "x7_crc32.sl",
    "x7_crc32.c",
    "x8_abi.sl",
    "x8_abi.c",
    "x9_syscall.sl",
    "x9_syscall.c",
];

fn root() -> PathBuf {
    PathBuf::from(ROOT)
}

fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("e2e_stage64_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("не удалось создать временный каталог");
    d
}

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

fn run_py(dir: &Path, args: &[&str]) -> Output {
    run_py_env(dir, args, &[])
}

fn run_py_env(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new("python3");
    cmd.args(args).current_dir(dir).env("SANDYC", SANDYC);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("python3 не запустился")
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

const FAKE_PERF_PY: &str = r#"#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
if args and args[0] == "--version":
    print("perf version 6.fake")
    sys.exit(0)
if not args or args[0] != "stat":
    sys.stderr.write("fake perf: expected stat\n")
    sys.exit(2)
event = None
rest = []
i = 1
while i < len(args):
    if args[i] == "-e" and i + 1 < len(args):
        event = args[i + 1]
        i += 2
        continue
    rest.append(args[i])
    i += 1
target = rest[-1] if rest else ""
cfg = json.load(open(os.environ["FAKE_PERF_CFG"], encoding="utf-8"))
ec = cfg.get("events", {}).get(event, cfg.get("default", {"mode": "ok", "value": 100}))
is_true = os.path.basename(target) == "true"
mode = ec.get("true_mode" if is_true else "target_mode", ec.get("mode", "ok"))
if mode == "unsupported":
    sys.stderr.write("Error: event %s is not supported\n<not supported> %s\n" % (event, event))
    sys.exit(1)
if mode == "rc_error":
    sys.stderr.write("Error: fake perf rc error for %s\n" % event)
    sys.exit(1)
if mode == "malformed":
    sys.stderr.write("   chunks  %s:u\n" % event)
    sys.exit(0)
if mode == "sequence":
    state_file = os.environ["FAKE_PERF_STATE"]
    try:
        st = json.load(open(state_file, encoding="utf-8"))
    except Exception:
        st = {}
    idx = st.get(event, 0)
    seq = ec.get("values", [])
    after = ec.get("after", seq[-1] if seq else 100)
    value = seq[idx] if idx < len(seq) else after
    st[event] = idx + 1
    json.dump(st, open(state_file, "w", encoding="utf-8"))
else:
    value = ec.get("value", 100)
sys.stderr.write("\n Performance counter stats for 'fake':\n\n%15d      %s:u\n" % (int(value), event))
sys.exit(0)
"#;

fn install_fake_perf(work: &Path) -> (PathBuf, PathBuf) {
    let bin = work.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let perf = bin.join("perf");
    write_executable(&perf, FAKE_PERF_PY);
    let cfg = work.join("fake_perf_cfg.json");
    let state = work.join("fake_perf_state.json");
    std::fs::write(&state, "{}\n").unwrap();
    (bin, cfg)
}

fn path_with_fake_first(fake_bin: &Path) -> String {
    let old = std::env::var("PATH").unwrap_or_default();
    format!("{}:{old}", fake_bin.display())
}

fn reset_state(path: &Path) {
    std::fs::write(path, "{}\n").unwrap();
}

fn out_text(out: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn suite_contracts_and_sources() {
    let bench = root().join("bench/vs_c");
    let out = run_py(
        &bench,
        &[
            "-c",
            "import spec, json; \
             print('CORE', len(spec.BENCHES), ','.join(spec.BENCHES)); \
             print('EXT', len(spec.EXTENDED_BENCHES), ','.join(spec.EXTENDED_BENCHES)); \
             print('VAR', ','.join(spec.VARIANTS)); \
             print('XVAR', ','.join(spec.EXTENDED_VARIANTS)); \
             print('X6', ' '.join(spec.compile_cmd('x6_aes', 'c_O2'))); \
             print('X7', ' '.join(spec.compile_cmd('x7_crc32', 'c_O2_sb'))); \
             print('B1', ' '.join(spec.compile_cmd('b1_int', 'c_O2_sb'))); \
             b = json.load(open('baseline.json')); \
             print('BASE', len(b), ','.join(sorted(b)))",
        ],
    );
    assert!(out.status.success(), "{}", out_text(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 8, "{text}");
    assert_eq!(
        lines[0],
        "CORE 7 b1_int,b2_dot,b3_collatz,b4_axpy_f64,b5_scale_f32,b6_dot_f64,b7_mask_f32"
    );
    assert_eq!(
        lines[1],
        "EXT 9 x1_branch,x2_mem_stream,x3_ptr_chase,x4_sort,x5_fnv1a,x6_aes,x7_crc32,x8_abi,x9_syscall"
    );
    assert_eq!(lines[2], "VAR sandy,sandy_novec,c_O2,c_O2_sb,c_O3,c_novec");
    assert_eq!(lines[3], "XVAR sandy,sandy_novec,c_O2,c_O2_sb,c_O3");
    assert!(
        lines[4].contains("gcc -O2 -maes") && lines[4].contains("x6_aes.c"),
        "x6 c_O2: {}",
        lines[4]
    );
    assert!(
        lines[5].contains("gcc -O2 -march=sandybridge")
            && lines[5].contains("-msse4.2")
            && lines[5].contains("x7_crc32.c"),
        "x7 c_O2_sb: {}",
        lines[5]
    );
    assert_eq!(
        lines[6], "B1 gcc -O2 -march=sandybridge -o b1_int_c_O2_sb b1_int.c",
        "ядро c_O2_sb не изменилось"
    );
    assert_eq!(
        lines[7],
        "BASE 7 b1_int,b2_dot,b3_collatz,b4_axpy_f64,b5_scale_f32,b6_dot_f64,b7_mask_f32"
    );

    for (script, needle) in [
        ("build.py", "{core,extended}"),
        ("run_bench.py", "{core,extended}"),
        ("run_all.py", "{core,extended}"),
        ("check.py", "{core,extended}"),
    ] {
        let help = run_py(&bench, &[script, "--help"]);
        assert!(
            help.status.success(),
            "{script} --help: {}",
            out_text(&help)
        );
        let help_text = String::from_utf8_lossy(&help.stdout);
        assert!(
            help_text.contains("--suite") && help_text.contains(needle),
            "{script} --help без --suite {needle}: {help_text}"
        );
    }

    for name in [
        "spec.py",
        "build.py",
        "build.sh",
        "gen_inputs.py",
        "run_bench.py",
        "check.py",
        "run_all.py",
        "x1_branch.sl",
        "x1_branch.c",
        "x2_mem_stream.sl",
        "x2_mem_stream.c",
        "x3_ptr_chase.sl",
        "x3_ptr_chase.c",
        "x4_sort.sl",
        "x4_sort.c",
        "x5_fnv1a.sl",
        "x5_fnv1a.c",
        "x6_aes.sl",
        "x6_aes.c",
        "x7_crc32.sl",
        "x7_crc32.c",
        "x8_abi.sl",
        "x8_abi.c",
        "x9_syscall.sl",
        "x9_syscall.c",
    ] {
        let text = std::fs::read_to_string(bench.join(name)).unwrap();
        assert!(
            !text.contains("/home/") && !text.contains("/Users/"),
            "{name} содержит абсолютный путь"
        );
    }

    let x6_sl = std::fs::read_to_string(bench.join("x6_aes.sl")).unwrap();
    let x6_c = std::fs::read_to_string(bench.join("x6_aes.c")).unwrap();
    assert!(x6_sl.contains("aes.enc ") && x6_sl.contains("aes.enc_last "));
    assert!(x6_c.contains("_mm_aesenc_si128") && x6_c.contains("_mm_aesenclast_si128"));
    assert!(x6_sl.contains("aes_kat=ok") && x6_c.contains("aes_kat=ok"));
    let x7_sl = std::fs::read_to_string(bench.join("x7_crc32.sl")).unwrap();
    let x7_c = std::fs::read_to_string(bench.join("x7_crc32.c")).unwrap();
    assert!(x7_sl.contains("sse4.crc32_u64") && x7_c.contains("_mm_crc32_u64"));
    assert!(x7_sl.contains("crc_kat=ok") && x7_c.contains("crc_kat=ok"));
    let x8_sl = std::fs::read_to_string(bench.join("x8_abi.sl")).unwrap();
    for sig in [
        "(a i64)",
        "(b i64)",
        "(c i64)",
        "(d i64)",
        "(e i64)",
        "(f i64)",
        "(v0 vec4i)",
        "(v1 vec4i)",
        "(v2 vec4i)",
        "(v3 vec4i)",
        "(v4 vec4i)",
        "(v5 vec4i)",
        "(v6 vec4i)",
        "(v7 vec4i)",
    ] {
        assert!(x8_sl.contains(sig), "x8_abi.sl без параметра {sig}");
    }
}

#[test]
fn extended_suite_builds_and_matches_exactly() {
    let work = workdir("extended");
    let bench = copy_bench(&work);

    // Генератор по умолчанию создаёт оба набора входов.
    let gen_all = run_py(&bench, &["gen_inputs.py"]);
    assert!(
        gen_all.status.success(),
        "gen_inputs: {}",
        out_text(&gen_all)
    );
    let mut core_inputs = Vec::new();
    for name in [
        "b1_in.bin",
        "b2_in.bin",
        "b4_in.bin",
        "b5_in.bin",
        "b6_in.bin",
        "b7_in.bin",
    ] {
        let p = bench.join(name);
        assert!(p.exists(), "нет {name}");
        core_inputs.push((name.to_string(), std::fs::read(&p).unwrap()));
    }
    let mut x_inputs = Vec::new();
    for idx in 1..=9 {
        let name = format!("x{idx}_in.bin");
        let p = bench.join(&name);
        assert!(p.exists(), "нет {name}");
        x_inputs.push((name, std::fs::read(&p).unwrap()));
    }

    // Повторная генерация extended не меняет байты b* и детерминирована для x*.
    let gen_ext = run_py(&bench, &["gen_inputs.py", "--suite", "extended"]);
    assert!(
        gen_ext.status.success(),
        "gen_inputs extended: {}",
        out_text(&gen_ext)
    );
    for (name, old) in &core_inputs {
        assert_eq!(
            &std::fs::read(bench.join(name)).unwrap(),
            old,
            "генерация extended изменила {name}"
        );
    }
    for (name, old) in &x_inputs {
        assert_eq!(
            &std::fs::read(bench.join(name)).unwrap(),
            old,
            "генерация extended недетерминирована: {name}"
        );
    }

    // Core по умолчанию: старые имена артефактов и независимость от baseline.
    let baseline_before = std::fs::read(bench.join("baseline.json")).unwrap();
    let build_core = run_py(&bench, &["build.py", "b1_int", "--variants", "sandy"]);
    assert!(
        build_core.status.success(),
        "build core: {}",
        out_text(&build_core)
    );
    let run_core = run_py(
        &bench,
        &[
            "run_bench.py",
            "--bench",
            "b1_int",
            "--variants",
            "sandy",
            "--repeat",
            "1",
            "--compile-repeat",
            "1",
            "--no-perf",
        ],
    );
    assert!(
        run_core.status.success(),
        "run_bench core: {}",
        out_text(&run_core)
    );
    assert!(bench.join("results.json").exists());
    assert!(bench.join("REPORT.md").exists());
    assert!(!bench.join("extended_results.json").exists());
    let core_results = std::fs::read(bench.join("results.json")).unwrap();
    let core_report = std::fs::read(bench.join("REPORT.md")).unwrap();

    // Сборка всех 9 × 5 вариантов extended.
    let build = Command::new(bench.join("build.sh"))
        .arg("--suite")
        .arg("extended")
        .current_dir(&bench)
        .env("SANDYC", SANDYC)
        .output()
        .expect("build.sh не запустился");
    assert!(
        build.status.success(),
        "build.sh extended: {}",
        out_text(&build)
    );
    let mut sandy_elfs: Vec<String> = Vec::new();
    for b in X_BENCHES {
        for v in X_VARIANTS {
            let exe = format!("{b}_{v}");
            assert!(bench.join(&exe).exists(), "не собран {exe}");
            if v.starts_with("sandy") {
                sandy_elfs.push(bench.join(&exe).to_string_lossy().into_owned());
            }
        }
    }
    let elf_check = Command::new("python3")
        .arg(root().join("scripts/check-elf.py"))
        .args(&sandy_elfs)
        .output()
        .expect("check-elf.py не запустился");
    assert!(
        elf_check.status.success(),
        "check-elf.py для extended sandy ELF: {}",
        out_text(&elf_check)
    );

    // --no-perf smoke с малой серией повторов, все 9 × 5 вариантов.
    let run = run_py(
        &bench,
        &[
            "run_bench.py",
            "--suite",
            "extended",
            "--no-perf",
            "--repeat",
            "1",
            "--compile-repeat",
            "1",
        ],
    );
    assert!(
        run.status.success(),
        "run_bench extended: {}",
        out_text(&run)
    );

    // Изоляция: core-артефакты и baseline не изменились, extended — отдельные.
    assert_eq!(
        std::fs::read(bench.join("baseline.json")).unwrap(),
        baseline_before,
        "baseline.json изменился"
    );
    assert_eq!(
        std::fs::read(bench.join("results.json")).unwrap(),
        core_results,
        "extended перезаписал results.json"
    );
    assert_eq!(
        std::fs::read(bench.join("REPORT.md")).unwrap(),
        core_report,
        "extended перезаписал REPORT.md"
    );
    assert!(bench.join("extended_results.json").exists());
    assert!(bench.join("extended_REPORT.md").exists());
    assert!(
        !bench.join("extended_baseline.json").exists(),
        "extended_baseline.json не должен создаваться автоматически"
    );

    let script = r#"
import json, os
d = json.load(open('extended_results.json'))
m = d['meta']
assert m['suite'] == 'extended'
assert m['perf_available'] is False
assert m['repeat'] == 1 and m['compile_repeat'] == 1
assert d['checks']['output_ok'] is True
assert d['checks']['reference_variant'] == 'c_O2'
expected = ['x1_branch', 'x2_mem_stream', 'x3_ptr_chase', 'x4_sort',
            'x5_fnv1a', 'x6_aes', 'x7_crc32', 'x8_abi', 'x9_syscall']
assert list(d['benchmarks']) == expected, list(d['benchmarks'])
for b in expected:
    variants = d['benchmarks'][b]
    assert list(variants) == ['sandy', 'sandy_novec', 'c_O2', 'c_O2_sb', 'c_O3'], (b, list(variants))
    ref = variants['c_O2']['output']
    for name, v in variants.items():
        assert v['rc'] == 0, (b, name, v['rc'])
        assert v['elf_bytes'] > 0, (b, name)
        assert v['output_ok'] is True and v['output_mode'] == 'exact', (b, name, v['output_mode'])
        assert v['output'] == ref, (b, name, v['output'], ref)
        assert v['instr'] is None and v['cycles'] is None and v['ipc'] is None, (b, name)
        assert v['wall_ms']['median'] > 0 and len(v['wall_ms']['samples']) == 1, (b, name)
        assert v['compile']['ms']['median'] >= 0, (b, name)
    assert ref.strip(), b
assert 'aes_kat=ok' in d['benchmarks']['x6_aes']['c_O2']['output']
assert 'crc_kat=ok' in d['benchmarks']['x7_crc32']['c_O2']['output']
aes_out = d['benchmarks']['x6_aes']['c_O2']['output']
assert '0x0000000000000000\n0x0000000000000000' not in aes_out
r = open('extended_REPORT.md').read()
assert 'расширенный отчёт' in r and 'этап 64' in r
assert 'побайтово, без float-допусков' in r
assert 'gcc -O2 -march=sandybridge' in r and '-maes' in r and '-msse4.2' in r
assert 'c_O2_sb' in r and 'c_O3' in r
for b in expected:
    assert b in r, b
assert '/home/' not in r
assert not os.path.exists('extended_baseline.json')
print('EXT OK')
"#;
    let check = run_py(&bench, &["-c", script]);
    assert!(
        check.status.success(),
        "проверка extended результатов: {}",
        out_text(&check)
    );
    assert!(
        String::from_utf8_lossy(&check.stdout).contains("EXT OK"),
        "{}",
        out_text(&check)
    );
}

#[test]
fn fake_perf_optional_events_in_run_bench() {
    let work = workdir("fake_extra");
    let bench = copy_bench(&work);
    let (fake_bin, cfg) = install_fake_perf(&work);
    let state = work.join("fake_perf_state.json");
    std::fs::write(
        &cfg,
        r#"{
  "default": {"mode": "ok", "value": 100},
  "events": {
    "instructions": {"mode": "ok", "value": 1000000},
    "cycles": {"mode": "ok", "value": 500000},
    "branch-misses": {"true_mode": "ok", "target_mode": "ok", "value": 7000},
    "cache-misses": {"mode": "unsupported"},
    "page-faults": {"true_mode": "ok", "target_mode": "malformed"}
  }
}
"#,
    )
    .unwrap();

    let gen_out = run_py(&bench, &["gen_inputs.py", "--suite", "extended"]);
    assert!(
        gen_out.status.success(),
        "gen_inputs extended: {}",
        out_text(&gen_out)
    );
    let build = run_py(
        &bench,
        &[
            "build.py",
            "--suite",
            "extended",
            "--variants",
            "c_O2",
            "x7_crc32",
        ],
    );
    assert!(
        build.status.success(),
        "build x7 c_O2: {}",
        out_text(&build)
    );

    let out_json = work.join("extra_results.json");
    let report = work.join("extra_report.md");
    let out_s = out_json.to_string_lossy().into_owned();
    let report_s = report.to_string_lossy().into_owned();
    let path_s = path_with_fake_first(&fake_bin);
    let cfg_s = cfg.to_string_lossy().into_owned();
    let state_s = state.to_string_lossy().into_owned();
    let run = run_py_env(
        &bench,
        &[
            "run_bench.py",
            "--suite",
            "extended",
            "--bench",
            "x7_crc32",
            "--variants",
            "c_O2",
            "--repeat",
            "1",
            "--compile-repeat",
            "1",
            "--extra-perf-events",
            "branch-misses,cache-misses,page-faults",
            "--out",
            &out_s,
            "--report",
            &report_s,
        ],
        &[
            ("PATH", &path_s),
            ("FAKE_PERF_CFG", &cfg_s),
            ("FAKE_PERF_STATE", &state_s),
        ],
    );
    assert!(
        run.status.success(),
        "run_bench fake perf: {}",
        out_text(&run)
    );

    let script = format!(
        r#"
import json
d = json.load(open(r"{out_s}"))
m = d['meta']
assert m['suite'] == 'extended'
assert m['perf_available'] is True
assert m['extra_perf_events'] == ['branch-misses', 'cache-misses', 'page-faults']
av = m['extra_perf_availability']
assert av['branch-misses']['available'] is True
assert av['cache-misses']['available'] is False and '<not supported>' in av['cache-misses']['reason']
assert av['page-faults']['available'] is True
v = d['benchmarks']['x7_crc32']['c_O2']
assert v['instr']['median'] == 1000000 and v['cycles']['median'] == 500000
ep = v['extra_perf']
st = v['extra_perf_status']
assert ep['branch-misses'] is not None and ep['branch-misses']['median'] == 7000
assert ep['cache-misses'] is None and '<not supported>' in st['cache-misses']['reason']
assert ep['page-faults'] is None and 'нечисловой' in st['page-faults']['reason']
r = open(r"{report_s}").read()
assert 'branch-misses' in r and 'cache-misses' in r and 'page-faults' in r
assert 'null' in r and '/home/' not in r
print('EXTRA OK')
"#
    );
    let check = run_py(&bench, &["-c", &script]);
    assert!(
        check.status.success(),
        "проверка optional events: {}",
        out_text(&check)
    );
    assert!(
        String::from_utf8_lossy(&check.stdout).contains("EXTRA OK"),
        "{}",
        out_text(&check)
    );
}

#[test]
fn fake_perf_extended_gate_and_baseline_contracts() {
    let work = workdir("fake_gate");
    let bench = copy_bench(&work);
    let (fake_bin, cfg) = install_fake_perf(&work);
    let state = work.join("fake_perf_state.json");
    let path_s = path_with_fake_first(&fake_bin);
    let cfg_s = cfg.to_string_lossy().into_owned();
    let state_s = state.to_string_lossy().into_owned();

    for b in X_BENCHES {
        write_executable(
            &bench.join(format!("{b}_sandy")),
            "#!/bin/sh\nprintf '0xfeed\\n'\nexit 0\n",
        );
    }
    for b in [
        "b1_int",
        "b2_dot",
        "b3_collatz",
        "b4_axpy_f64",
        "b5_scale_f32",
        "b6_dot_f64",
        "b7_mask_f32",
    ] {
        write_executable(
            &bench.join(format!("{b}_sandy")),
            "#!/bin/sh\nprintf '42\\n'\nexit 0\n",
        );
    }
    let core_baseline_before = std::fs::read(bench.join("baseline.json")).unwrap();

    let baseline_path = work.join("fake_extended_baseline.json");
    let baseline_s = baseline_path.to_string_lossy().into_owned();
    let make_base = r#"
import json, sys
base = {
    "schema_version": 1,
    "suite": "extended",
    "conditions": {
        "samples": 5,
        "retry_samples": 15,
        "cycles_spread_retry_pct": 10.0,
        "wall_spread_retry_pct": 10.0,
        "max_instr_growth": 1.03,
        "max_cycles_growth": 1.05,
        "x9_wall_max_growth": 1.15,
    },
    "benchmarks": {},
}
for b in ['x1_branch', 'x2_mem_stream', 'x3_ptr_chase', 'x4_sort', 'x5_fnv1a',
          'x6_aes', 'x7_crc32', 'x8_abi', 'x9_syscall']:
    st = lambda med: {"median": med, "min": med, "max": med, "spread_pct": 1.0,
                      "n_samples": 5, "samples": [med] * 5}
    entry = {"instr": st(1000), "cycles": st(5000)}
    if b == 'x9_syscall':
        entry["wall_ms"] = st(100000.0)
        entry["output"] = "0xfeed\n"
    base["benchmarks"][b] = entry
json.dump(base, open(sys.argv[1], "w", encoding="utf-8"), ensure_ascii=False, indent=1)
"#;
    let mk = run_py(&bench, &["-c", make_base, &baseline_s]);
    assert!(mk.status.success(), "make baseline: {}", out_text(&mk));

    // 1) Шумные cycles -> один retry 15 samples -> PASS.
    std::fs::write(
        &cfg,
        r#"{
  "default": {"mode": "ok", "value": 1000},
  "events": {
    "instructions": {"mode": "ok", "value": 1000},
    "cycles": {"mode": "sequence",
               "values": [5000, 6500, 5200, 7000, 4800],
               "after": 5000}
  }
}
"#,
    )
    .unwrap();
    reset_state(&state);
    let envs = [
        ("PATH", path_s.as_str()),
        ("FAKE_PERF_CFG", cfg_s.as_str()),
        ("FAKE_PERF_STATE", state_s.as_str()),
    ];
    let noisy = run_py_env(
        &bench,
        &[
            "check.py",
            "--suite",
            "extended",
            "--baseline",
            &baseline_s,
            "--core",
            "2",
        ],
        &envs,
    );
    assert!(noisy.status.success(), "noisy cycles: {}", out_text(&noisy));
    let noisy_out = String::from_utf8_lossy(&noisy.stdout);
    assert!(
        noisy_out.contains("retry=yes(15 samples")
            && noisy_out.contains("initial_spread=")
            && noisy_out.contains("final_spread="),
        "нет initial/retry в отчёте: {noisy_out}"
    );
    assert!(
        noisy_out.contains("VERDICT: PASS") && noisy_out.contains("x1_branch"),
        "нет PASS/итога: {noisy_out}"
    );

    // 1b) Шум после retry, но ratio в допуске <=1.05 -> ok_noisy/warning, PASS/0.
    std::fs::write(
        &cfg,
        r#"{
  "default": {"mode": "ok", "value": 1000},
  "events": {
    "instructions": {"mode": "ok", "value": 1000},
    "cycles": {"mode": "sequence",
               "values": [5000, 6500, 5200, 7000, 4800,
                          4800, 5000, 5200, 5400, 5000, 4800, 5000, 5200, 5400, 5000,
                          4800, 5000, 5200, 5400, 5000],
               "after": 5000}
  }
}
"#,
    )
    .unwrap();
    reset_state(&state);
    let noisy_within = run_py_env(
        &bench,
        &[
            "check.py",
            "--suite",
            "extended",
            "--baseline",
            &baseline_s,
            "--core",
            "2",
        ],
        &envs,
    );
    assert!(
        noisy_within.status.success(),
        "noisy_after_retry ratio<=1.05: {}",
        out_text(&noisy_within)
    );
    let within_out = String::from_utf8_lossy(&noisy_within.stdout);
    assert!(
        within_out.contains("retry=yes(15 samples")
            && within_out.contains("verdict=ok_noisy")
            && within_out.contains("noisy_within_limit")
            && within_out.contains("VERDICT: PASS")
            && within_out.contains("warnings="),
        "ожидался ok_noisy/warning/PASS: {within_out}"
    );

    // 1c) Шум после retry и ratio >1.05 -> inconclusive, общий INCONCLUSIVE/2.
    std::fs::write(
        &cfg,
        r#"{
  "default": {"mode": "ok", "value": 1000},
  "events": {
    "instructions": {"mode": "ok", "value": 1000},
    "cycles": {"mode": "sequence",
               "values": [5000, 6500, 5200, 7000, 4800,
                          6000, 6500, 7000, 7500, 8000, 6000, 6500, 7000, 7500, 8000,
                          6000, 6500, 7000, 7500, 8000],
               "after": 5000}
  }
}
"#,
    )
    .unwrap();
    reset_state(&state);
    let noisy_over = run_py_env(
        &bench,
        &[
            "check.py",
            "--suite",
            "extended",
            "--baseline",
            &baseline_s,
            "--core",
            "2",
        ],
        &envs,
    );
    assert_eq!(
        noisy_over.status.code(),
        Some(2),
        "noisy_after_retry ratio>1.05 должен дать 2: {}",
        out_text(&noisy_over)
    );
    let over_out = String::from_utf8_lossy(&noisy_over.stdout);
    assert!(
        over_out.contains("retry=yes(15 samples")
            && over_out.contains("verdict=inconclusive")
            && over_out.contains("noisy_over_threshold")
            && over_out.contains("VERDICT: INCONCLUSIVE")
            && over_out.contains("x1_branch.cycles"),
        "ожидался INCONCLUSIVE/2: {over_out}"
    );

    // 2) Устойчивая регрессия instructions -> код 1.
    std::fs::write(
        &cfg,
        r#"{
  "default": {"mode": "ok", "value": 1000},
  "events": {
    "instructions": {"mode": "ok", "value": 1100},
    "cycles": {"mode": "ok", "value": 5000}
  }
}
"#,
    )
    .unwrap();
    reset_state(&state);
    let regression = run_py_env(
        &bench,
        &[
            "check.py",
            "--suite",
            "extended",
            "--baseline",
            &baseline_s,
            "--core",
            "2",
        ],
        &envs,
    );
    assert_eq!(
        regression.status.code(),
        Some(1),
        "регрессия instructions должна дать 1: {}",
        out_text(&regression)
    );
    let reg_out = String::from_utf8_lossy(&regression.stdout);
    assert!(
        reg_out.contains("VERDICT: FAIL")
            && reg_out.contains("x1_branch.instr")
            && reg_out.contains("1.100x"),
        "нет причины регрессии: {reg_out}"
    );

    // 3) Нечисловой обязательный perf-вывод -> код 2; отсутствие baseline -> 2.
    std::fs::write(
        &cfg,
        r#"{
  "default": {"mode": "ok", "value": 1000},
  "events": {
    "instructions": {"true_mode": "malformed", "target_mode": "malformed"},
    "cycles": {"mode": "ok", "value": 5000}
  }
}
"#,
    )
    .unwrap();
    reset_state(&state);
    let malformed = run_py_env(
        &bench,
        &[
            "check.py",
            "--suite",
            "extended",
            "--baseline",
            &baseline_s,
            "--core",
            "2",
        ],
        &envs,
    );
    assert_eq!(
        malformed.status.code(),
        Some(2),
        "malformed обязательного события: {}",
        out_text(&malformed)
    );
    assert!(
        String::from_utf8_lossy(&malformed.stderr).contains("не вернул числовое instructions"),
        "{}",
        out_text(&malformed)
    );

    // --write-baseline без PATH запрещён.
    let missing_path = work.join("does_not_exist.json");
    let missing_s = missing_path.to_string_lossy().into_owned();
    let missing = run_py_env(
        &bench,
        &["check.py", "--suite", "extended", "--baseline", &missing_s],
        &envs,
    );
    assert_eq!(
        missing.status.code(),
        Some(2),
        "missing baseline: {}",
        out_text(&missing)
    );
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("не найден"),
        "{}",
        out_text(&missing)
    );
    let implicit_write = run_py_env(
        &bench,
        &["check.py", "--suite", "extended", "--write-baseline"],
        &envs,
    );
    assert_eq!(
        implicit_write.status.code(),
        Some(2),
        "write-baseline без --baseline: {}",
        out_text(&implicit_write)
    );
    assert!(
        String::from_utf8_lossy(&implicit_write.stderr).contains("требуется явный --baseline"),
        "{}",
        out_text(&implicit_write)
    );
    assert!(
        !bench.join("extended_baseline.json").exists(),
        "неявный extended_baseline.json не должен создаваться"
    );

    // 4) Запись baseline с шумным cycles (spread>10%) -> код 2, файла нет.
    let written_path = work.join("generated_extended_baseline.json");
    let written_s = written_path.to_string_lossy().into_owned();
    std::fs::write(
        &cfg,
        r#"{
  "default": {"mode": "ok", "value": 1000},
  "events": {
    "instructions": {"mode": "ok", "value": 1234},
    "cycles": {"mode": "sequence",
               "values": [5000, 6500, 5200, 7000, 4800,
                          4000, 8000, 5000, 9000, 4500, 4000, 8000, 5000, 9000, 4500,
                          4000, 8000, 5000, 9000, 4500],
               "after": 5678}
  }
}
"#,
    )
    .unwrap();
    reset_state(&state);
    let write = run_py_env(
        &bench,
        &[
            "check.py",
            "--suite",
            "extended",
            "--baseline",
            &written_s,
            "--write-baseline",
            "--core",
            "2",
        ],
        &envs,
    );
    assert_eq!(
        write.status.code(),
        Some(2),
        "шумный baseline не должен записываться: {}",
        out_text(&write)
    );
    let write_err = String::from_utf8_lossy(&write.stderr);
    assert!(
        write_err.contains("недостоверный extended baseline")
            && write_err.contains("x1_branch.cycles")
            && (write_err.contains("60.468") || write_err.contains("spread_pct"))
            && write_err.contains("baseline не записан"),
        "нет причины отказа записи: {}",
        out_text(&write)
    );
    assert!(
        !written_path.exists(),
        "файл недостоверного baseline не должен оставаться"
    );
    assert!(!bench.join("extended_baseline.json").exists());

    // 5) Изоляция core: формат core baseline прежний (плоский), baseline.json не тронут.
    let core_out_path = work.join("core_written_baseline.json");
    let core_out_s = core_out_path.to_string_lossy().into_owned();
    std::fs::write(
        &cfg,
        r#"{
  "default": {"mode": "ok", "value": 1000},
  "events": {
    "instructions": {"mode": "ok", "value": 4321},
    "cycles": {"mode": "ok", "value": 8765}
  }
}
"#,
    )
    .unwrap();
    reset_state(&state);
    let core_write = run_py_env(
        &bench,
        &[
            "check.py",
            "--suite",
            "core",
            "--baseline",
            &core_out_s,
            "--write-baseline",
        ],
        &envs,
    );
    assert!(
        core_write.status.success(),
        "core write-baseline: {}",
        out_text(&core_write)
    );
    let core_inspect = format!(
        r#"
import json
d = json.load(open(r"{core_out_s}"))
assert 'schema_version' not in d and 'suite' not in d
assert list(d) == ['b1_int', 'b2_dot', 'b3_collatz', 'b4_axpy_f64', 'b5_scale_f32', 'b6_dot_f64', 'b7_mask_f32']
for v in d.values():
    assert v == {{'instr': 4321, 'cycles': 8765}}, v
print('CORE FORMAT OK')
"#
    );
    let core_inspect_out = run_py(&bench, &["-c", &core_inspect]);
    assert!(
        core_inspect_out.status.success(),
        "core baseline формат: {}",
        out_text(&core_inspect_out)
    );
    assert!(
        String::from_utf8_lossy(&core_inspect_out.stdout).contains("CORE FORMAT OK"),
        "{}",
        out_text(&core_inspect_out)
    );
    assert_eq!(
        std::fs::read(bench.join("baseline.json")).unwrap(),
        core_baseline_before,
        "baseline.json изменился"
    );
    assert!(!bench.join("extended_baseline.json").exists());
}

#[test]
fn extended_x9_wall_gate_with_mock_measurement() {
    let work = workdir("wall_mock");
    let bench = copy_bench(&work);
    let script = r#"
import contextlib, io, json, pathlib
import check

bench = pathlib.Path.cwd()
base = {
    "schema_version": 1,
    "suite": "extended",
    "conditions": {
        "samples": 5,
        "retry_samples": 15,
        "cycles_spread_retry_pct": 10.0,
        "wall_spread_retry_pct": 10.0,
        "max_instr_growth": 1.03,
        "max_cycles_growth": 1.05,
        "x9_wall_max_growth": 1.15,
    },
    "benchmarks": {},
}
def st(med):
    return {"median": med, "min": med, "max": med, "spread_pct": 0.0,
            "n_samples": 5, "samples": [med] * 5}
for b in check.spec.EXTENDED_BENCHES:
    entry = {"instr": st(1000), "cycles": st(5000)}
    if b == check.X9_WALL_BENCH:
        entry["wall_ms"] = st(100.0)
        entry["output"] = "0xfeed\n"
    base["benchmarks"][b] = entry
bp = bench / "mock_baseline.json"
bp.write_text(json.dumps(base, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")

orig_measure = check.measure_extended_metrics
orig_perf = check.perf_works
check.perf_works = lambda core: True

def make_fake(scenario):
    def fake(bench_name, core, samples, want_wall):
        if want_wall and scenario == "wall_bad_rc" and samples == 5:
            raise check.GateError("check: x9_syscall_sandy: rc=1 (ожидался 0)")
        instr = check.summarize_samples(
            [1100 if scenario == "regression_plus_inconclusive" else 1000] * samples
        )
        cycles = check.summarize_samples([5000] * samples)
        wall = None
        out = None
        if want_wall:
            if scenario == "noisy_retry":
                vals = [100.0, 130.0, 95.0, 140.0, 105.0] if samples == 5 else [100.0] * 15
                out = "0xfeed\n"
            elif scenario == "noisy_within_limit":
                if samples == 5:
                    vals = [100.0, 150.0, 90.0, 160.0, 95.0]
                else:
                    vals = [80.0, 100.0, 120.0, 140.0, 60.0] * 3
                out = "0xfeed\n"
            elif scenario == "regression":
                vals = [130.0] * samples
                out = "0xfeed\n"
            elif scenario in ("noisy_after_retry", "regression_plus_inconclusive"):
                if samples == 5:
                    vals = [100.0, 150.0, 90.0, 160.0, 95.0]
                else:
                    vals = [130.0, 210.0, 90.0, 220.0, 80.0] * 3
                out = "0xfeed\n"
            elif scenario == "bad_output":
                vals = [100.0] * samples
                out = "bad\n"
            elif scenario == "wall_bad_rc":
                vals = [100.0] * samples
                out = "0xfeed\n"
            else:
                vals = [100.0] * samples
                out = "0xfeed\n"
            wall = check.summarize_samples(vals)
        return {"instr": instr, "cycles": cycles, "wall_ms": wall, "output": out}
    return fake

def run_scenario(scenario):
    check.measure_extended_metrics = make_fake(scenario)
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = check.main(["--suite", "extended", "--baseline", str(bp), "--core", "2"])
    return code, out.getvalue(), err.getvalue()

try:
    code, out, err = run_scenario("noisy_retry")
    assert code == 0, (code, out, err)
    assert "retry=yes(15 samples" in out, out
    assert "wall_ms:" in out and "initial_spread=" in out and "final_spread=" in out, out
    assert "VERDICT: PASS" in out and "rc=0 stdout=valid" in out, out
    assert "initial_median=105.0ms" in out, out

    code, out, err = run_scenario("regression")
    assert code == 1, (code, out, err)
    assert "wall_ms:" in out and "verdict=fail" in out, out
    assert "VERDICT: FAIL" in out and "x9_syscall.wall_ms" in out, out

    code, out, err = run_scenario("noisy_within_limit")
    assert code == 0, (code, out, err)
    assert "retry=yes(15 samples" in out, out
    assert "verdict=ok_noisy" in out and "noisy_within_limit" in out, out
    assert "VERDICT: PASS" in out and "warnings=" in out, out

    code, out, err = run_scenario("noisy_after_retry")
    assert code == 2, (code, out, err)
    assert "retry=yes(15 samples" in out, out
    assert "verdict=inconclusive" in out and "noisy_over_threshold" in out, out
    assert "VERDICT: INCONCLUSIVE" in out and "x9_syscall.wall_ms" in out, out
    assert "VERDICT: PASS" not in out, out

    code, out, err = run_scenario("regression_plus_inconclusive")
    assert code == 1, (code, out, err)
    assert "VERDICT: FAIL" in out and "x1_branch.instr" in out, out
    assert "VERDICT: INCONCLUSIVE" not in out, out

    code, out, err = run_scenario("bad_output")
    assert code == 2, (code, out, err)
    assert "stdout не совпал" in err, err

    code, out, err = run_scenario("wall_bad_rc")
    assert code == 2, (code, out, err)
    assert "rc=1" in err, err
finally:
    check.measure_extended_metrics = orig_measure
    check.perf_works = orig_perf
print("WALL MOCK OK")
"#;
    let out = run_py(&bench, &["-c", script]);
    assert!(out.status.success(), "x9 wall mock: {}", out_text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("WALL MOCK OK"),
        "{}",
        out_text(&out)
    );
}

#[test]
fn extended_baseline_quality_write_and_load_with_mock() {
    let work = workdir("baseline_quality");
    let bench = copy_bench(&work);
    let script = r#"
import contextlib, io, json, pathlib
import check

bench = pathlib.Path.cwd()
orig_measure = check.measure_extended_metrics
orig_perf = check.perf_works
check.perf_works = lambda core: True
calls = {"n": 0}

def mk(med, spread, n):
    return {"median": med, "min": med, "max": med, "spread_pct": spread,
            "n_samples": n, "samples": [med] * n}

def make_fake(noisy=None):
    def fake(bench_name, core, samples, want_wall):
        calls["n"] += 1
        instr = mk(1000, 0.0, samples)
        cycles = mk(5000, 0.0, samples)
        wall = mk(100.0, 0.0, samples) if want_wall else None
        out = "0xfeed\n" if want_wall else None
        if noisy and bench_name == noisy[0] and noisy[1] == "cycles":
            cycles = mk(5000, noisy[2], samples)
        if noisy and want_wall and noisy[1] == "wall":
            wall = mk(100.0, noisy[2], samples)
        return {"instr": instr, "cycles": cycles, "wall_ms": wall, "output": out}
    return fake

def run_main(args, noisy=None):
    check.measure_extended_metrics = make_fake(noisy)
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = check.main(args)
    return code, out.getvalue(), err.getvalue()

try:
    # 1) Валидный baseline (низкий spread) записывается по явному PATH -> 0.
    valid = bench / "valid_written_baseline.json"
    code, out, err = run_main(
        ["--suite", "extended", "--baseline", str(valid), "--write-baseline", "--core", "2"]
    )
    assert code == 0, (code, out, err)
    assert valid.exists()
    d = json.load(open(valid, encoding="utf-8"))
    assert d["schema_version"] == 1 and d["suite"] == "extended"
    c = d["conditions"]
    assert c["samples"] == 5 and c["retry_samples"] == 15
    assert c["max_instr_growth"] == 1.03 and c["max_cycles_growth"] == 1.05
    assert c["x9_wall_max_growth"] == 1.15 and c["baseline_quality_limit_pct"] == 10.0
    expected = ["x1_branch", "x2_mem_stream", "x3_ptr_chase", "x4_sort", "x5_fnv1a",
                "x6_aes", "x7_crc32", "x8_abi", "x9_syscall"]
    assert list(d["benchmarks"]) == expected
    for b in expected:
        e = d["benchmarks"][b]
        assert e["instr"]["median"] == 1000 and e["cycles"]["median"] == 5000
        assert e["instr"]["spread_pct"] == 0.0 and e["cycles"]["spread_pct"] == 0.0
        if b == "x9_syscall":
            assert e["wall_ms"]["median"] == 100.0 and e["wall_ms"]["spread_pct"] == 0.0
            assert e["output"] == "0xfeed\n"
        else:
            assert "wall_ms" not in e
    assert not (bench / "extended_baseline.json").exists()

    # 2) Валидный baseline с низким spread загружается и даёт PASS/0.
    calls["n"] = 0
    code, out, err = run_main(
        ["--suite", "extended", "--baseline", str(valid), "--core", "2"]
    )
    assert code == 0 and "VERDICT: PASS" in out, (code, out, err)
    assert calls["n"] > 0

    # 3) Запись baseline с x8_abi.cycles spread=60.468 -> 2, файл не остаётся.
    noisy_cycles = bench / "noisy_cycles_write.json"
    code, out, err = run_main(
        ["--suite", "extended", "--baseline", str(noisy_cycles),
         "--write-baseline", "--core", "2"],
        noisy=("x8_abi", "cycles", 60.468),
    )
    assert code == 2, (code, out, err)
    assert not noisy_cycles.exists()
    assert "недостоверный extended baseline" in err and "x8_abi.cycles" in err, err
    assert "60.468" in err and "baseline не записан" in err, err

    # 4) Запись baseline с x9 wall spread=60.468 -> 2, файл не остаётся.
    noisy_wall = bench / "noisy_wall_write.json"
    code, out, err = run_main(
        ["--suite", "extended", "--baseline", str(noisy_wall),
         "--write-baseline", "--core", "2"],
        noisy=("x9_syscall", "wall", 60.468),
    )
    assert code == 2, (code, out, err)
    assert not noisy_wall.exists()
    assert "недостоверный extended baseline" in err and "x9_syscall.wall_ms" in err, err
    assert "60.468" in err and "baseline не записан" in err, err

    # 5) Загрузка существующего JSON с x8_abi.cycles spread=60.468 -> 2
    #    до серии замеров (measure не вызывается).
    bad_cycles = json.loads(valid.read_text(encoding="utf-8"))
    bad_cycles["benchmarks"]["x8_abi"]["cycles"]["spread_pct"] = 60.468
    bad_cycles_path = bench / "existing_noisy_cycles.json"
    bad_cycles_path.write_text(
        json.dumps(bad_cycles, ensure_ascii=False, indent=1) + "\n", encoding="utf-8"
    )
    calls["n"] = 0
    code, out, err = run_main(
        ["--suite", "extended", "--baseline", str(bad_cycles_path), "--core", "2"]
    )
    assert code == 2, (code, out, err)
    assert calls["n"] == 0, calls
    assert "недостоверный extended baseline" in err and "x8_abi.cycles" in err, err
    assert "60.468" in err, err

    # 6) Загрузка существующего JSON с x9 wall spread=60.468 -> 2 до замеров.
    bad_wall = json.loads(valid.read_text(encoding="utf-8"))
    bad_wall["benchmarks"]["x9_syscall"]["wall_ms"]["spread_pct"] = 60.468
    bad_wall_path = bench / "existing_noisy_wall.json"
    bad_wall_path.write_text(
        json.dumps(bad_wall, ensure_ascii=False, indent=1) + "\n", encoding="utf-8"
    )
    calls["n"] = 0
    code, out, err = run_main(
        ["--suite", "extended", "--baseline", str(bad_wall_path), "--core", "2"]
    )
    assert code == 2, (code, out, err)
    assert calls["n"] == 0, calls
    assert "недостоверный extended baseline" in err and "x9_syscall.wall_ms" in err, err
    assert "60.468" in err, err

    assert not (bench / "extended_baseline.json").exists()
finally:
    check.measure_extended_metrics = orig_measure
    check.perf_works = orig_perf
print("BASELINE QUALITY OK")
"#;
    let out = run_py(&bench, &["-c", script]);
    assert!(
        out.status.success(),
        "baseline quality mock: {}",
        out_text(&out)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("BASELINE QUALITY OK"),
        "{}",
        out_text(&out)
    );
}
