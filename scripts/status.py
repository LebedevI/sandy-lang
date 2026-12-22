#!/usr/bin/env python3
"""Генератор и проверка машинных блоков STATUS.md (этап 45).

STATUS.md содержит два блока между HTML-маркерами:
  * facts — версия, платформа, счётчики манифеста `--dump-spec`, число тестов
    (без запуска: `cargo test -- --list`), число файлов и строк исходников;
  * bench — медианы инструкций/тактов из `bench/vs_c/results.json`, если файл
    есть (в чистом checkout и CI его нет — тогда фиксированная строка).

Рукописный текст вне маркеров не изменяется. Блок facts детерминирован.
Использование:
  scripts/status.py --write [--status-file PATH]
  scripts/status.py --check [--status-file PATH]
  scripts/status.py --help
Коды возврата: 0 — успех, 1 — расхождение facts в --check, 2 — ошибка запуска.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

FACTS_BEGIN = "<!-- status:facts:begin -->"
FACTS_END = "<!-- status:facts:end -->"
BENCH_BEGIN = "<!-- status:bench:begin -->"
BENCH_END = "<!-- status:bench:end -->"

NO_BENCH_LINE = (
    "Замеры не собирались: `python3 bench/vs_c/run_all.py` "
    "(результаты появятся в `bench/vs_c/results.json` и в этом блоке)."
)


class StatusError(Exception):
    """Ошибка запуска/окружения (код 2)."""


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def tool_env() -> dict:
    env = os.environ.copy()
    cargo_bin = str(Path.home() / ".cargo" / "bin")
    path = env.get("PATH", "")
    if cargo_bin not in path.split(os.pathsep):
        env["PATH"] = cargo_bin + os.pathsep + path if path else cargo_bin
    return env


def run(cmd: list, cwd: Path, env: dict) -> str:
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(cwd),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
    except OSError as err:
        raise StatusError(f"не удалось запустить {cmd[0]}: {err}") from err
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip().splitlines()
        tail = detail[-1] if detail else "без вывода"
        raise StatusError(
            f"команда {' '.join(cmd)} завершилась с кодом {proc.returncode}: {tail}"
        )
    return proc.stdout


def sandyc_path(root: Path) -> Path:
    env_bin = os.environ.get("SANDYC")
    path = Path(env_bin) if env_bin else root / "target" / "release" / "sandyc"
    if not path.is_file() or not os.access(path, os.X_OK):
        raise StatusError(
            f"не найден бинарник компилятора {path}; соберите `cargo build --release` "
            "или задайте переменную SANDYC"
        )
    return path


def dump_spec(root: Path, env: dict) -> dict:
    binary = sandyc_path(root)
    text = run([str(binary), "--dump-spec"], root, env)
    try:
        data = json.loads(text)
    except json.JSONDecodeError as err:
        raise StatusError(f"--dump-spec вернул не JSON: {err}") from err
    required = [
        "spec_version",
        "report_schema_version",
        "compiler_version",
        "target",
        "types",
        "operations",
        "diagnostic_codes",
        "diagnostic_catalog",
        "optimization_categories",
        "optimization_reasons",
        "optimization_catalog",
        "grammar",
        "semantics",
        "memory",
        "limits",
        "vectorization",
        "unsupported",
        "capabilities",
    ]
    for key in required:
        if key not in data:
            raise StatusError(f"в манифесте --dump-spec нет поля {key}")
    return data


def count_tests(root: Path, env: dict, lib_only: bool) -> int:
    if shutil.which("cargo", path=env.get("PATH")) is None:
        raise StatusError("не найден cargo в PATH")
    if lib_only:
        cmd = ["cargo", "test", "--lib", "--", "--list"]
    else:
        cmd = ["cargo", "test", "--", "--list"]
    out = run(cmd, root, env)
    return sum(1 for line in out.splitlines() if line.strip().endswith(": test"))


def count_lines(files: list) -> int:
    total = 0
    for path in files:
        with open(path, "r", encoding="utf-8") as handle:
            total += sum(1 for _ in handle)
    return total


def collect_facts(root: Path) -> dict:
    env = tool_env()
    spec = dump_spec(root, env)
    total_tests = count_tests(root, env, lib_only=False)
    unit_tests = count_tests(root, env, lib_only=True)
    if unit_tests > total_tests:
        raise StatusError(
            f"unit-тестов ({unit_tests}) больше общего числа тестов ({total_tests})"
        )
    src_files = sorted(root.glob("src/**/*.rs"))
    if not src_files:
        raise StatusError(f"не найдены исходники src/**/*.rs в {root}")
    target = spec["target"]
    facts = {
        "version": spec["compiler_version"],
        "target": (
            f"linux/{target['arch']} ({target['microarchitecture']}; "
            f"features: {', '.join(target['features'])}; "
            f"forbidden: {', '.join(target['forbidden'])})"
        ),
        "spec_version": spec["spec_version"],
        "report_schema_version": spec["report_schema_version"],
        "types": len(spec["types"]),
        "operations": len(spec["operations"]),
        "diagnostic_codes": len(spec["diagnostic_codes"]),
        "diagnostic_catalog": len(spec["diagnostic_catalog"]),
        "optimization_categories": len(spec["optimization_categories"]),
        "optimization_reasons": len(spec["optimization_reasons"]),
        "optimization_catalog": len(spec["optimization_catalog"]),
        "tests": f"{total_tests} (integration: {total_tests - unit_tests}, unit: {unit_tests})",
        "test_files": len(list(root.glob("tests/*.rs"))),
        "examples": len(list(root.glob("examples/*.sl"))),
        "projects": len(list(root.glob("projects/*/*.sl"))),
        "benchmarks": len(list(root.glob("bench/vs_c/b*.sl"))),
        "src_files": len(src_files),
        "src_loc": count_lines(src_files),
    }
    return facts


def render_facts(facts: dict) -> str:
    return "\n".join(f"- {key}: {value}" for key, value in facts.items())


def render_bench(root: Path) -> str:
    path = root / "bench" / "vs_c" / "results.json"
    if not path.is_file():
        return NO_BENCH_LINE
    try:
        with open(path, "r", encoding="utf-8") as handle:
            data = json.load(handle)
    except (OSError, json.JSONDecodeError) as err:
        raise StatusError(f"не удалось прочитать {path}: {err}") from err
    meta = data.get("meta", {})
    git = meta.get("git", {})
    benchmarks = data.get("benchmarks", {})
    if not benchmarks:
        raise StatusError(f"в {path} нет раздела benchmarks")
    dirty = "да" if git.get("dirty") else "нет"
    lines = [
        f"Последний прогон стенда: {meta.get('date_utc', '?')}, "
        f"git `{git.get('rev', '?')}` (dirty: {dirty}), "
        "медианы из `bench/vs_c/results.json`:",
        "",
        "| Бенчмарк | sandy инструкции | c_O2_sb инструкции | sandy такты | c_O2_sb такты |",
        "|---|---|---|---|---|",
    ]
    for name in sorted(benchmarks):
        entry = benchmarks[name]
        sandy = entry.get("sandy", {})
        gcc = entry.get("c_O2_sb", {})
        instr_s = sandy.get("instr", {}).get("median", "?")
        instr_g = gcc.get("instr", {}).get("median", "?")
        cyc_s = sandy.get("cycles", {}).get("median", "?")
        cyc_g = gcc.get("cycles", {}).get("median", "?")
        lines.append(f"| {name} | {instr_s} | {instr_g} | {cyc_s} | {cyc_g} |")
    return "\n".join(lines)


def extract_block(text: str, begin: str, end: str) -> str | None:
    start = text.find(begin)
    stop = text.find(end)
    if start == -1 or stop == -1 or stop < start:
        return None
    return text[start + len(begin) : stop].strip("\n")


def replace_block(text: str, begin: str, end: str, body: str) -> str:
    start = text.find(begin)
    stop = text.find(end)
    if start == -1 or stop == -1 or stop < start:
        raise StatusError(f"в STATUS.md нет маркеров {begin} / {end}")
    return text[: start + len(begin)] + "\n" + body + "\n" + text[stop:]


def parse_fields(body: str) -> dict:
    fields = {}
    for line in body.splitlines():
        stripped = line.strip()
        if not stripped.startswith("- "):
            continue
        key, sep, value = stripped[2:].partition(": ")
        if sep:
            fields[key.strip()] = value.strip()
    return fields


def report_stale(current: str, expected: str) -> None:
    cur_fields = parse_fields(current)
    exp_fields = parse_fields(expected)
    reported = False
    for key, value in exp_fields.items():
        if cur_fields.get(key) != value:
            old = cur_fields.get(key)
            shown = "отсутствует" if old is None else f"«{old}»"
            print(
                f"status.py: устарело поле {key}: в STATUS.md {shown}, ожидается «{value}»",
                file=sys.stderr,
            )
            reported = True
    for key in cur_fields:
        if key not in exp_fields:
            print(f"status.py: лишнее поле {key} в STATUS.md", file=sys.stderr)
            reported = True
    if not reported:
        print(
            "status.py: блок facts отличается по форматированию; запустите --write",
            file=sys.stderr,
        )


def main(argv: list | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Генерация и проверка машинных блоков STATUS.md "
            "(facts: версия/манифест/тесты/LOC; bench: медианы стенда)."
        ),
        epilog=(
            "Примеры: scripts/status.py --check; "
            "scripts/status.py --write --status-file /tmp/STATUS.md"
        ),
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--write",
        action="store_true",
        help="перегенерировать блоки facts и bench в STATUS.md",
    )
    mode.add_argument(
        "--check",
        action="store_true",
        help="сверить блок facts с текущим состоянием и выйти 1 при расхождении",
    )
    parser.add_argument(
        "--status-file",
        default=None,
        help="путь к STATUS.md (по умолчанию — в корне репозитория)",
    )
    args = parser.parse_args(argv)

    root = repo_root()
    status_file = (
        Path(args.status_file).resolve()
        if args.status_file
        else root / "STATUS.md"
    )
    try:
        if not status_file.is_file():
            raise StatusError(f"не найден {status_file}")
        text = status_file.read_text(encoding="utf-8")

        if args.write:
            facts = render_facts(collect_facts(root))
            bench = render_bench(root)
            updated = replace_block(text, FACTS_BEGIN, FACTS_END, facts)
            updated = replace_block(updated, BENCH_BEGIN, BENCH_END, bench)
            if updated != text:
                status_file.write_text(updated, encoding="utf-8")
            print(f"status.py: {status_file} обновлён")
            return 0

        expected = render_facts(collect_facts(root))
        current = extract_block(text, FACTS_BEGIN, FACTS_END)
        if current is None:
            print(
                f"status.py: в {status_file} нет маркеров {FACTS_BEGIN} / {FACTS_END}",
                file=sys.stderr,
            )
            return 1
        if current != expected:
            report_stale(current, expected)
            return 1
        print(f"status.py: OK — блок facts в {status_file} совпадает с фактами сборки")
        return 0
    except StatusError as err:
        print(f"status.py: {err}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
