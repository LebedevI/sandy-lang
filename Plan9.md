Переходим к **Этапу 11 (Финальный рывок): Нативная многопоточность в Linux x86-64 (`sys.clone` + `sys.futex` + атомики)** для утилизации всех **4 физических ядер** Intel Xeon E3-1270 без `libc` и `pthread`.

### 1. Новые примитивы в компиляторе (`sema.rs`, `codegen.rs`, `SPEC.md`)

#### А. Атомарные операции и барьеры памяти (x86-64 TSO)
* `(atomic.load_i64 addr offset)` — `(ptr, i64) -> i64` → `mov rax, [addr + offset]` (в x86-64 выровненное 64-битное чтение атомарно).
* `(atomic.store_i64 addr offset val)` — `(ptr, i64, i64) -> void` → `mov [addr + offset], val` (плюс барьер `mfence` при необходимости синхронизации или `xchg`).
* `(atomic.add_i64 addr offset val)` — `(ptr, i64, i64) -> i64` → `lock xadd [addr + offset], val` (возвращает старое значение до сложения).
* `(cpu.pause)` — `() -> void` → генерирует инструкцию `pause` (критически важна для spinlock/ожидания на Sandy Bridge с Hyper-Threading, чтобы не душить соседний логический поток на ядре!).

#### Б. Системные вызовы Linux для потоков и ожидания
* `(sys.futex_wait addr expected)` — `(ptr, i64) -> i64` → Linux `syscall 202` (`futex(uaddr=addr, op=FUTEX_WAIT_PRIVATE (128), val=expected, timeout=0, uaddr2=0, val3=0)`).
* `(sys.futex_wake addr count)` — `(ptr, i64) -> i64` → Linux `syscall 202` (`futex(uaddr=addr, op=FUTEX_WAKE_PRIVATE (129), val=count, ...)`).
* `(thread.spawn fn_name stack_top arg)` — высокоуровневая встроенная форма (или обертка над `syscall 56` `sys_clone` с флагами `CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM = 0x00050F00`):
  * Важно: реализуй `thread.spawn` безопасно на уровне кодогенерации (аналогично `print.i64`), чтобы в дочернем потоке (`rax == 0` после `syscall 56`) исключить гонку за стеком родителя:
    * Перед `syscall 56` положи указатель на функцию `fn_name` и аргумент `arg` (`ptr`) на вершину нового стека `stack_top - 16` и `stack_top - 8` (с соблюдением 16-байтного выравнивания!).
    * Выполни `mov rdi, 0x50F00` (флаги `CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD|CLONE_SYSVSEM`), `mov rsi, stack_top - 16`, `xor rdx, rdx`, `xor r10, r10`, `xor r8, r8`, `mov eax, 56`, `syscall`.
    * В родителе (`test rax, rax; jnz .parent`): верни `tid` дочернего потока (`rax`).
    * В дочернем потоке (`rax == 0`): сними `arg` в `rdi`, сними адрес функции в `rax`, выровняй `rsp` по 16 байт (`xor rbp, rbp`), вызови `call rax`, а после возврата из функции немедленно заверши поток через `mov edi, 0; mov eax, 60; syscall` (`sys_exit`, завершает только этот поток при `CLONE_THREAD`).
  * Сигнатура функции-воркера: `(fn worker ((arg ptr)) void ...)`.

### 2. Защита от False Sharing на Sandy Bridge
В `SPEC.md` добавь раздел по многопоточности и правило **64-байтного шага (stride)** для массивов результатов/флагов между потоками, чтобы ядра не конфликтовали за одну кэш-линию L1d.

### 3. Проверка и многоядерные бенчмарки на Xeon E3-1270
1. Напиши интеграционные тесты в `tests/e2e_stage11.rs`:
   * Запуск 4 потоков через `thread.spawn`, запись результатов в 64-байтно разделённые слоты памяти, сигнализация через `atomic.store_i64` + `sys.futex_wake` и ожидание в главном потоке через `sys.futex_wait`. Проверка суммы всех 4 потоков через `print.i64`.
   * Проверка `atomic.add_i64` (`lock xadd`) при конкурентном инкременте одного счётчика из 4 потоков (например, 4 потока × 100 000 инкрементов = ровно `400000`).
2. Создай многопоточный бенчмарк **`bench_mt.sl`** на **4 рабочих потока** (по 1 на каждое физическое ядро Xeon E3-1270):
   * Пусть каждый из 4 потоков параллельно шифрует свой независимый буфер на **2 ГБ** через 8-блочный конвейер **AES-NI** (итого **8 ГБ** данных суммарно по всем 4 ядрам) или считает векторное скалярное произведение **AVX** (итого **25.6 GFLOP** суммарно).
   * Замерь реальное wall-clock время и суммарную пропускную способность всего процессора Intel Xeon E3-1270 в **ГБ/с** и **GFLOPS**, распечатав итоговый отчёт в терминал!
