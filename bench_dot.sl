;; bench_dot.sl — аппаратный бенчмарк: 50 000 000 вызовов dot64.
;; Сам dot64 идентичен dot_product.sl: скалярное произведение 64 f32 через AVX (vec8f).
;; Ожидаемый код возврата: 192 (последнее значение res = 64 * 2.0 * 1.5).

(fn dot64 ((a ptr) (b ptr) (scratch ptr)) f32
  (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (off i64) 0)
  (while (i64.lt off 256)
    (set acc (avx.add_ps acc (avx.mul_ps (avx.load_ps a off) (avx.load_ps b off))))
    (set off (i64.add off 32)))
  (avx.store_ps scratch 0 acc)
  (let (j i64) 0)
  (let (sum f32) (i64.to_f32 0))
  (while (i64.lt j 32)
    (set sum (f32.add sum (load.f32 scratch j)))
    (set j (i64.add j 4)))
  (ret sum))

(fn _start () void
  (let (buf_1 ptr) (alloc_aligned 256 64))
  (let (buf_2 ptr) (alloc_aligned 256 64))
  (let (buf_3 ptr) (alloc_aligned 64 64))

  ;; buf_1[*] = 2.0, buf_2[*] = 1.5
  (let (two f32) (i64.to_f32 2))
  (let (one_half f32) (f32.div (i64.to_f32 3) (i64.to_f32 2)))
  (let (k i64) 0)
  (while (i64.lt k 256)
    (store.f32 buf_1 k two)
    (store.f32 buf_2 k one_half)
    (set k (i64.add k 4)))

  ;; 50 000 000 итераций бенчмарка
  (let (res f32) (i64.to_f32 0))
  (let (n i64) 0)
  (while (i64.lt n 50000000)
    (set res (call dot64 buf_1 buf_2 buf_3))
    (set n (i64.add n 1)))

  (sys.exit (f32.to_i64 res)))
