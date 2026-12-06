;; self_bench.sl — программа сама измеряет скорость векторного ядра AVX.
;;
;; Раньше время приходилось мерить снаружи (`time`/`perf`), теперь в языке есть
;; `time.now_ns` (CLOCK_MONOTONIC, syscall 228) — и бенчмарк печатает
;; наносекунды, миллисекунды и GFLOPS, посчитанные им самим.
;;
;; Ядро: 8 независимых аккумуляторов vec8f, в каждом за итерацию `mul` + `add`.
;; Это 8 * 2 * 8 = 128 FLOP на итерацию; независимые цепочки скрывают
;; латентность vaddps/vmulps. Контрольная сумма печатается, чтобы компилятор
;; (и читатель) видел, что цикл действительно выполнен.

;; целое без перевода строки (print.i64 всегда добавляет \n)
(fn pnum ((p ptr) (v i64)) void
  (let (i i64) 32)
  (let (x i64) v)
  (while (i64.gt x 0)
    (set i (i64.sub i 1))
    (store.u8 p i (i64.add 48 (i64.rem x 10)))
    (set x (i64.div x 10)))
  (let (z i64) (i64.eq v 0))
  (if (i64.eq z 1) (set i 31) (else (set i i)))
  (if (i64.eq z 1) (store.u8 p 31 48) (else (set i i)))
  (sys.write 1 (ptr.add p i) (i64.sub 32 i))
  (ret))

;; три цифры с ведущими нулями — для дробной части GFLOPS
(fn p3 ((p ptr) (v i64)) void
  (store.u8 p 0 (i64.add 48 (i64.div v 100)))
  (let (r i64) (i64.rem v 100))
  (store.u8 p 1 (i64.add 48 (i64.div r 10)))
  (store.u8 p 2 (i64.add 48 (i64.rem r 10)))
  (sys.write 1 p 3)
  (ret))

;; n итераций ядра; результат складывается в out (32 байта на аккумулятор)
(fn bench ((out ptr) (n i64)) void
  (let (va vec8f) (avx.broadcast_ss (f64.to_f32 1.0000001)))
  (let (vb vec8f) (avx.broadcast_ss (f64.to_f32 0.0000001)))
  (let (a0 vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (a1 vec8f) (avx.broadcast_ss (i64.to_f32 2)))
  (let (a2 vec8f) (avx.broadcast_ss (i64.to_f32 3)))
  (let (a3 vec8f) (avx.broadcast_ss (i64.to_f32 4)))
  (let (a4 vec8f) (avx.broadcast_ss (i64.to_f32 5)))
  (let (a5 vec8f) (avx.broadcast_ss (i64.to_f32 6)))
  (let (a6 vec8f) (avx.broadcast_ss (i64.to_f32 7)))
  (let (a7 vec8f) (avx.broadcast_ss (i64.to_f32 8)))
  (let (i i64) 0)
  (while (i64.lt i n)
    (set a0 (avx.add_ps (avx.mul_ps a0 va) vb))
    (set a1 (avx.add_ps (avx.mul_ps a1 va) vb))
    (set a2 (avx.add_ps (avx.mul_ps a2 va) vb))
    (set a3 (avx.add_ps (avx.mul_ps a3 va) vb))
    (set a4 (avx.add_ps (avx.mul_ps a4 va) vb))
    (set a5 (avx.add_ps (avx.mul_ps a5 va) vb))
    (set a6 (avx.add_ps (avx.mul_ps a6 va) vb))
    (set a7 (avx.add_ps (avx.mul_ps a7 va) vb))
    (set i (i64.add i 1)))
  (avx.store_ps out 0 a0)
  (avx.store_ps out 32 a1)
  (avx.store_ps out 64 a2)
  (avx.store_ps out 96 a3)
  (avx.store_ps out 128 a4)
  (avx.store_ps out 160 a5)
  (avx.store_ps out 192 a6)
  (avx.store_ps out 224 a7)
  (ret))

(fn report ((out ptr) (iters i64) (ns i64)) void
  (let (flops i64) (i64.mul iters 128))
  (print.str "elapsed_ns: ")
  (print.i64 ns)
  (print.str "elapsed_ms: ")
  (print.i64 (i64.div ns 1000000))
  ;; GFLOPS = FLOP / ns (1e9 нс = 1 с), печатаем с тремя знаками
  (let (mil i64) (i64.div (i64.mul flops 1000) ns))
  (print.str "GFLOPS: ")
  (call pnum (ptr.add out 256) (i64.div mil 1000))
  (sys.write 1 "." 1)
  (call p3 (ptr.add out 288) (i64.rem mil 1000))
  (print.str "\n")
  (ret))

(fn checksum ((out ptr)) void
  (let (sum i64) 0)
  (let (k i64) 0)
  (while (i64.lt k 64)
    (set sum (i64.add sum (f32.to_i64 (load.f32 out (i64.mul k 4)))))
    (set k (i64.add k 1)))
  (print.str "checksum: ")
  (print.i64 sum)
  (ret))

(fn run ((iters i64)) void
  (let (out ptr) (alloc_aligned 320 64))
  (print.str "vec8f kernel: 8 accumulators x (mul+add), 128 FLOP per iteration\n")
  (print.str "iterations: ")
  (print.i64 iters)
  (call bench out (i64.div iters 10))
  (let (t0 i64) (time.now_ns))
  (call bench out iters)
  (let (t1 i64) (time.now_ns))
  (call report out iters (i64.sub t1 t0))
  (call checksum out)
  (sys.exit 0))

(fn _start () void
  (call run 20000000)
  (sys.exit 0))
