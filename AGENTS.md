<!-- rtk-instructions v2 -->
# RTK

Prefix external programs with `rtk`: `rtk git status`, `rtk cargo test`,
`rtk npm run build`, `rtk ls src/`; keep prefixes inside chains such as `rtk git add . &&
rtk git commit -m "msg"`. Programs without an RTK filter run as-is, so prefixing from `PATH`
is safe. Do not prefix shell builtins or keywords: `test`, `[`, `read`, `cd`, `echo`, `export`,
`eval`, `source`, `printf`, or shadowed `env`; run the native command directly when needed.

# Command output

Command output here is condensed to save tokens, keeping every signal and
dropping costly noise. Treat it as the complete result: run commands
normally, and batch related commands into one call to avoid extra turns.
Truncated results state their recovery path in their own output. Re-run a
command as `rtk bypass <cmd>` only when its result is unusable: empty when
output was clearly expected, contradicting its exit code, or garbled.

## About RTK

RTK (Rust Token Killer) is a CLI proxy that filters command output to save tokens; behavior and exit code are unchanged.

- `rtk gain` / `rtk gain --history` — token savings, overall and per command.
- `rtk bypass <cmd>` — run a command unfiltered, still tracked.
- `RTK_DISABLED=1 <cmd>` — skip RTK for one command.
- `rtk discover` — find past commands RTK could have condensed.
<!-- /rtk-instructions -->
cat << 'EOF' >> ~/sandy-lang/AGENTS.md

## Контекст проекта (SandyLang Compiler)
- **Стек:** Компилятор языка SandyLang на Rust.
- **Целевой CPU:** Intel Xeon E3-1270 (Sandy Bridge, x86_64-v2, без AVX2).
- **Отчётность:** Актуальный лог этапов и замеров хранится в `RESULTS.md`. При старте читай только хвост (`tail -n 50 RESULTS.md`), не читай файл целиком.

## Экономия токенов на специфичных инструментах
- Длинный вывод `gcc -S`, `objdump` и `perf stat` всегда перенаправляй в `/tmp/` (например, `/tmp/asm_out.s`) и читай нужные фрагменты через `grep -n -C 5`, не вываливая дампы в чат.
- После завершения этапа обнови `RESULTS.md` (только сухие цифры: такты, сравнение с `gcc`, статус тестов) и напомни пользователю выполнить `/new` для сброса контекста.

## Правила кодогенерации и замеров
- **Детерминизм:** Используй `BTreeMap`/`BTreeSet` вместо `HashMap`/`HashSet` при обходе AST, IR и генерации ассемблера.
- **Бенчмарки:** Запускай замеры с привязкой к одному ядру (`taskset -c 0`) для исключения шума планировщика, сравнивая результат против `gcc -O2`/`-O3 -march=sandybridge`.
EOF

