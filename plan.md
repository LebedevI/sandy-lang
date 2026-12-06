Переходим к **Этапу 25: Векторная in-place аккумуляция `(set v (op v ...))` в `src/codegen.rs`** для устранения лишних инструкций `vmovaps`/`vmovapd`/`vmovdqa` в горячих векторных циклах Sandy Bridge.

На Этапе 24 ты точно диагностировал причину, по которой `projects/self_bench/self_bench.sl` показал **26.5 GFLOPS** вместо ~54 GFLOPS: при `(set acc (avx.add_ps acc ...))` кодогенератор вычисляет правую часть во временный векторный регистр и затем делает копию `vmovaps acc, tmp`. В Sandy Bridge 256-битные `vmovaps` не устраняются при переименовании регистров и занимают исполнительные порты, удваивая время цикла с 8 до 16 тактов.

### 1. Задача в `src/codegen.rs`
Реализуй прямую in-place генерацию кода для векторных присваиваний вида `(set target_var expr)`, когда `target_var` находится в прижатом (`pinned`) или промотированном (`promoted`) векторном регистре `reg_target` (`xmm`/`ymm`):
1. **Бинарные векторные операции с целевым аккумулятором первым операндом:**
   * Если `expr` имеет вид `(op (Var target_var) rhs)` (где `op` — трехоперандная VEX-инструкция: `avx.add_ps`, `avx.sub_ps`, `avx.mul_ps`, `avx.div_ps`, `avx.min_ps`, `avx.max_ps`, `avx.and_ps`, `avx.add_pd`, `avx.sub_pd`, `avx.mul_pd`, `avx.div_pd`, `avx.and_pd`, `sse.add_ps`, `sse.sub_ps`, `sse.mul_ps`, `sse.div_ps`, `sse.add_epi32`, `sse.sub_epi32`, `sse.mul_epi32`, `sse.xor_si128`, `sse.and_epi32`, `sse.cmpeq_epi8`):
     * Сначала вычисли `rhs` в свободный временный регистр `reg_rhs` (или сверни в операнд памяти `[mem]`, если `rhs` — загрузка `avx.load_ps` / `avx.load_pd`!).
     * Затем сгенерируй **одну** инструкцию с приёмником прямо в `reg_target`:
       `vaddps reg_target, reg_target, reg_rhs` (или `vaddps reg_target, reg_target, [mem]`) — **без единого `vmovaps`!**
2. **Коммутативные операции, когда `target_var` — второй операнд:**
   * Если `op` коммутативна (`add`, `mul`, `min`, `max`, `and`, `xor`) и `expr` имеет вид `(op lhs (Var target_var))` (где `lhs` не содержит `target_var`):
     * Вычисли `lhs` в `reg_lhs` и сгенерируй `vaddps reg_target, reg_target, reg_lhs`.
   * *Критическая безопасность (регрессия Этапа 15):* Для некоммутативных операций (`sub`, `div`, `cmp_lt`, `cmp_gt`), если `target_var` стоит вторым операндом `(avx.sub_ps lhs target_var)`, сохраняй вычисление через временный регистр, чтобы не перезаписать `target_var` раньше времени!

### 2. Проверка, тесты (`tests/e2e_stage25.rs`) и замер в `self_bench`
1. Напиши интеграционные тесты в `tests/e2e_stage25.rs`:
   * Проверка сгенерированного ассемблера: в функции с циклом из 8 векторных аккумуляторов `(set acc0 (avx.add_ps acc0 ...))` внутри тела цикла **не должно быть ни одной инструкции `vmovaps` / `vmovapd`**.
   * Проверка корректности вычислений:
     * коммутативное `(set v (avx.add_ps other v))` и некоммутативное `(set v (avx.sub_ps other v))` (где `v` не должно затираться до вычитания!);
     * цепочка `(set acc (avx.add_ps acc (avx.mul_ps a b)))` с прямым операндом памяти.
2. Запусти `projects/self_bench/self_bench` на одном ядре (`taskset -c 1`, убедившись, что HT-сосед ядра свободен) без изменения исходного `.sl` файла и сравни новые **GFLOPS** и **elapsed_ms** с предыдущим результатом (**26.52 GFLOPS**, **96 мс**)!
3. Прогони весь набор тестов (`cargo test`, убедись, что все 126+ тестов зелёные), обнови `README.md` (таблицу рекордов `self_bench`) и закоммить изменения.
