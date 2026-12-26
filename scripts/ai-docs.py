#!/usr/bin/env python3
"""Генератор и проверка машинных артефактов docs/ai/ (этап 53).

language-spec.json — побайтовая копия stdout `sandyc --dump-spec` (схема 4);
capabilities.json — побайтовая копия stdout `sandyc --dump-capabilities`
(схема 1). Скрипт также проверяет наличие всех файлов каталога ARCH.md §11 и
файлов, перечисленных в docs/ai/examples/manifest.json.

Использование:
  scripts/ai-docs.py --write [--sandyc PATH] [--docs-dir DIR]
  scripts/ai-docs.py --check [--sandyc PATH] [--docs-dir DIR]
  scripts/ai-docs.py --help
Коды возврата: 0 — успех, 1 — расхождение/отсутствующий файл, 2 — ошибка.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

CATALOG_FILES = (
    "README.md",
    "language-overview.md",
    "language-spec.json",
    "capabilities.json",
    "generation-guide.md",
    "diagnostics.md",
    "verification.md",
    "optimization.md",
    "agent-integration.md",
    "examples/README.md",
    "examples/manifest.json",
)

GENERATED = (
    ("language-spec.json", ["--dump-spec"]),
    ("capabilities.json", ["--dump-capabilities"]),
)


class AiDocsError(Exception):
    """Ошибка запуска/окружения (код 2)."""


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def sandyc_path(root: Path, explicit: str | None) -> Path:
    env_bin = explicit or os.environ.get("SANDYC")
    path = Path(env_bin) if env_bin else root / "target" / "release" / "sandyc"
    if not path.is_file():
        raise AiDocsError(f"компилятор не найден: {path}")
    return path


def run_sandyc(sandyc: Path, args: list) -> bytes:
    try:
        proc = subprocess.run(
            [str(sandyc)] + args,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
    except OSError as err:
        raise AiDocsError(f"не удалось запустить {sandyc}: {err}") from err
    if proc.returncode != 0:
        tail = proc.stderr.decode("utf-8", "replace").strip().splitlines()
        raise AiDocsError(
            f"sandyc {' '.join(args)} завершился с кодом {proc.returncode}: "
            f"{tail[-1] if tail else 'без вывода'}"
        )
    if not proc.stdout.endswith(b"\n"):
        raise AiDocsError(f"sandyc {' '.join(args)}: вывод без завершающего \\n")
    return proc.stdout


def check_manifest(docs_dir: Path) -> list[str]:
    errors: list[str] = []
    path = docs_dir / "examples" / "manifest.json"
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as err:
        return [f"examples/manifest.json: {err}"]
    if not isinstance(data, dict):
        return ["examples/manifest.json: ожидался объект"]
    for section, keys in (
        ("correct", ("file", "exit_code", "stdout")),
        ("invalid", ("file", "code")),
    ):
        items = data.get(section)
        if not isinstance(items, list) or not items:
            errors.append(f"examples/manifest.json: пустой раздел {section}")
            continue
        for i, item in enumerate(items):
            if not isinstance(item, dict):
                errors.append(f"examples/manifest.json: {section}[{i}] не объект")
                continue
            for key in keys:
                if key not in item:
                    errors.append(
                        f"examples/manifest.json: {section}[{i}] без ключа {key}"
                    )
            name = item.get("file")
            if isinstance(name, str) and not (docs_dir / "examples" / name).is_file():
                errors.append(f"examples/manifest.json: нет файла examples/{name}")
    return errors


def cmd_write(docs_dir: Path, sandyc: Path) -> int:
    for name, args in GENERATED:
        data = run_sandyc(sandyc, args)
        target = docs_dir / name
        target.write_bytes(data)
        print(f"ai-docs: записан {target} ({len(data)} Б)")
    return 0


def cmd_check(docs_dir: Path, sandyc: Path) -> int:
    errors: list[str] = []
    for name in CATALOG_FILES:
        if not (docs_dir / name).is_file():
            errors.append(f"нет файла {name}")
    for name, args in GENERATED:
        expected = run_sandyc(sandyc, args)
        target = docs_dir / name
        if not target.is_file():
            continue
        actual = target.read_bytes()
        if actual != expected:
            errors.append(
                f"{name} устарел: {len(actual)} Б != {len(expected)} Б "
                f"(обновите: scripts/ai-docs.py --write)"
            )
    if (docs_dir / "examples" / "manifest.json").is_file():
        errors.extend(check_manifest(docs_dir))
    if errors:
        for err in errors:
            print(f"ai-docs: {err}", file=sys.stderr)
        return 1
    manifest = json.loads(
        (docs_dir / "examples" / "manifest.json").read_text(encoding="utf-8")
    )
    print(
        "ai-docs: OK — файлов каталога: %d, language-spec.json/capabilities.json "
        "совпадают с компилятором, примеров: %d корректных + %d некорректных"
        % (len(CATALOG_FILES), len(manifest["correct"]), len(manifest["invalid"]))
    )
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="scripts/ai-docs.py",
        description="Генерация и проверка machine-артефактов docs/ai/ (этап 53).",
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true", help="перегенерировать JSON")
    mode.add_argument("--check", action="store_true", help="сверить каталог и JSON")
    parser.add_argument("--sandyc", default=None, help="путь к sandyc")
    parser.add_argument(
        "--docs-dir", default=None, help="каталог docs/ai (по умолчанию из репозитория)"
    )
    args = parser.parse_args(argv)

    root = repo_root()
    sandyc = sandyc_path(root, args.sandyc)
    docs_dir = Path(args.docs_dir) if args.docs_dir else root / "docs" / "ai"
    try:
        if args.write:
            return cmd_write(docs_dir, sandyc)
        return cmd_check(docs_dir, sandyc)
    except AiDocsError as err:
        print(f"ai-docs: {err}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
