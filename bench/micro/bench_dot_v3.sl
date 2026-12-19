;; bench_dot_v3.sl — Этап 7: тот же dot64_fast, что в v2, но объявленный
;; `(inline fn ...)`: тело встраивается в цикл `_start`, поэтому исчезают
;; call/ret, пролог/эпилог и сохранение регистров на каждом вызове.
;; Ожидаемый код возврата: 64 * (2.0 * 1.5) = 192.

(inline fn dot64_fast ((a ptr) (b ptr)) f32
  (let (acc0 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (acc1 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (off i64) 0)
  (while (i64.lt off 256)
    (set acc0 (avx.add_ps acc0 (avx.mul_ps (avx.load_ps a off) (avx.load_ps b off))))
    (set acc1
         (avx.add_ps acc1
                 (avx.mul_ps (avx.load_ps a (i64.add off 32))
                         (avx.load_ps b (i64.add off 32)))))
    (set off (i64.add off 64)))

  ;; Редукция без единого обращения к памяти.
  (let (sum8 vec8f) (avx.add_ps acc0 acc1))
  (let (sum4 vec4f) (sse.add_ps (avx.cast_f128_lo sum8) (avx.extract_f128_hi sum8)))
  (let (h1 vec4f) (sse.hadd_ps sum4 sum4))
  (let (h2 vec4f) (sse.hadd_ps h1 h1))
  (ret (sse.extract_f32_0 h2)))

(fn _start () void
  (let (buf_1 ptr) (alloc_aligned 256 64))
  (let (buf_2 ptr) (alloc_aligned 256 64))

  ;; buf_1[*] = 2.0, buf_2[*] = 1.5
  (let (two f32) (i64.to_f32 2))
  (let (one_half f32) (f32.div (i64.to_f32 3) (i64.to_f32 2)))
  (let (k i64) 0)
  (while (i64.lt k 256)
    (store.f32 buf_1 k two)
    (store.f32 buf_2 k one_half)
    (set k (i64.add k 4)))

  (let (res f32) (i64.to_f32 0))
  (let (n i64) 0)
  (while (i64.lt n 50000000)
    (set res (call dot64_fast buf_1 buf_2))
    (set n (i64.add n 1)))

  (sys.exit (f32.to_i64 res)))
