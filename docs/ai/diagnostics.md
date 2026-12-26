# Диагностика компилятора для агента

Машинный отчёт выдаётся `sandyc <файл.sl> --llm` (или `--diagnostics=json`) и
`--llm --check`: ровно один JSON-объект схемы 3, stderr пуст; ошибки CLI тоже
приходят JSON-объектом (`file: ""`, код возврата 2). Контракт целиком —
`SPEC.md` §9.1–§9.3 и [`language-spec.json`](language-spec.json)
(`diagnostic_catalog`, `diagnostic_codes`, `semantics`).

## Поля отчёта схемы 3

Верхний уровень (порядок фиксирован): `schema_version` (`3`), `status`
(`"ok"`/`"error"`), `file`, `artifact` (путь к `.asm`/ELF или `null`),
`diagnostics` (массив), `optimizations` (массив заметок автовекторизации,
пустой при `--check`/`--no-vec`/`--bounds-check`).

Диагностика:

| Поле | Смысл |
|---|---|
| `code` | стабильный `E_*`, 23 кода (таблица ниже) |
| `kind` | 19 семантических типов (см. колонку `kind`) |
| `severity` | всегда `error` (warnings нет) |
| `stage` | `cli`, `io`, `lex`, `parse`, `sema`, `codegen`, `assemble`, `link` |
| `message` | человекочитаемый текст — **не парсить** |
| `span` | `{line, column}` 1-based или `null` |
| `details` | строковые значения, ключи отсортированы; непустые у всех 23 кодов |
| `recommendation` | детерминированная подсказка из `code` + `details` |
| `suggestions` | 0–3 структурированных предложения: `kind`, `description`, `safe`, `certainty`, `example` (21 вид) |

`suggestions[].safe = true` означает только «правка не меняет семантику»
(в v3 — лишь снятие `inline`), а не автоприменение; `--fix` не существует.
Полезные `details`: `did_you_mean`, `reason`, `after_line`/`after_column`,
`first_line`/`first_column`, `expected`/`found_kind`/`found`, `flag`/
`conflicts_with`, `option`/`argument`/`value`, `operation`/`path`/`limit`,
`env`, `depth`/`max_depth`.

Тексты `message` не являются контрактом: ориентируйтесь на `code`, `kind`,
`stage`, `details`, `recommendation`, `suggestions`.

## Все 23 кода (`--dump-spec.diagnostic_codes`)

| Код | `kind` | `stage` | Типовая рекомендация |
|---|---|---|---|
| `E_CLI_USAGE` | `cli_usage` | `cli` | проверьте аргументы CLI (`sandyc --help`): один входной `.sl` и известные опции |
| `E_CLI_CONFLICT` | `cli_conflict` | `cli` | уберите несовместимые флаги (`--check`/`-S`/`-o`, `--dump-spec`/файл, `--llm`/`--diagnostics=text`) |
| `E_IO` | `io` | `io` | проверьте путь и права; `details.reason` ∈ `too_large`/`invalid_utf8`/`not_found`/`permission_denied`/`io_error` (лимит входа 2 МиБ) |
| `E_LEX_INVALID_CHAR` | `lexical` | `lex` | недопустимый символ вне строки/комментария |
| `E_LEX_INVALID_NUMBER` | `lexical` | `lex` | исправьте числовой литерал (десятичный, `0x`/`0b`, в диапазоне i64) |
| `E_LEX_UNTERMINATED_STRING` | `lexical` | `lex` | закройте строку `"` |
| `E_LEX_INVALID_ESCAPE` | `lexical` | `lex` | только `\n`, `\t`, `\r`, `\\`, `\"` |
| `E_PARSE_UNEXPECTED_TOKEN` | `syntax` | `parse` | каждая форма — вызов в скобках; альтернатива `if` — только `(else ...)`; литерал/имя должны быть аргументом операции |
| `E_PARSE_UNKNOWN_TYPE` | `unknown_type` | `parse` | типы: `void`, `i64`, `u64`, `f32`, `f64`, `ptr`, `vec8f`, `vec4d`, `vec4i`, `vec4f` |
| `E_PARSE_INVALID_FORM` | `syntax` | `parse` | верхний уровень — `(fn ...)`; при превышении вложенности 256 — `details.depth`/`max_depth` |
| `E_SEMA_UNKNOWN_NAME` | `unknown_name` | `sema` | объявите переменную `let`/параметром до использования, функцию — на верхнем уровне |
| `E_SEMA_DUPLICATE_NAME` | `duplicate_name` | `sema` | функции уникальны; переменная уникальна в видимой области (повтор в блоке и затенение запрещены; в непересекающихся ветках `if` одинаковые имена допустимы) |
| `E_SEMA_TYPE_MISMATCH` | `type_mismatch` | `sema` | неявных приведений нет — явная конверсия; смотрите `expected`/`actual`/`operation` |
| `E_SEMA_ARITY_MISMATCH` | `arity_mismatch` | `sema` | число аргументов должно совпадать с сигнатурой (`operations`) |
| `E_SEMA_UNKNOWN_OPERATION` | `unknown_operation` | `sema` | сверьте имя операции с `operations` (`details.did_you_mean`) |
| `E_SEMA_UNSUPPORTED_INSTRUCTION` | `unsupported_instruction` | `sema` | операция требует запрещённой ISA (AVX2/FMA/BMI/AVX-512/VAES) — выберите другую |
| `E_SEMA_INVALID_CONTROL_FLOW` | `invalid_control_flow` | `sema` | уберите код после `ret`/`sys.exit`/расходящейся ветви |
| `E_SEMA_INVALID_INLINE` | `invalid_inline` | `sema` | правила `inline fn`: один `ret` последним, без рекурсии/`alloc_aligned`, не `_start`, не условие `while` |
| `E_SEMA_INVALID_DECLARATION` | `invalid_declaration` | `sema` | `_start () void` без параметров; не-void функция заканчивается `ret`; ≤ 6 целых / 8 векторных параметров |
| `E_SEMA_INVALID_ARGUMENT` | `invalid_argument` | `sema` | `alloc_aligned` — целые константы > 0 (`size >= align`, align — степень двойки); `str.*`/`print.str` — только литерал |
| `E_CODEGEN` | `codegen` | `codegen` | исчерпан пул скретч-регистров — упростите выражение или разбейте функцию |
| `E_TOOL_NOT_FOUND` | `tool_not_found` | `assemble`/`link` | установите `nasm`/`ld` или задайте `SANDY_NASM`/`SANDY_LD` |
| `E_TOOL_FAILED` | `tool_failed` | `assemble`/`link` | смотрите stderr инструмента в `message` и исправьте ошибку |

## Каскады и порядок исправления

* Парсер сообщает до 5 ошибок за прогон; синтаксическая ошибка часто даёт
  каскад — исправляйте первую и повторяйте `--llm --check`.
* После `E_SEMA_UNKNOWN_NAME`/`E_SEMA_TYPE_MISMATCH` в той же функции могут
  не появляться вторичные диагностики — сначала исправьте первопричину.
* Семантика «упавшей» операции не считается расхождением потока: ложной
  `E_SEMA_INVALID_CONTROL_FLOW` за ней быть не должно (этап 49).
* Полезный цикл: `--llm --check` → поправить по `details`/`suggestions` →
  повторить до `status: "ok"`; затем `--llm` (сборка) и `--llm --verify`.

Примеры некорректных программ с ожидаемыми кодами —
[`examples/`](examples/README.md) (`10_bad_syntax.sl`, `11_bad_type.sl`,
`12_bad_unknown_name.sl`, `13_bad_unknown_op.sl`).
