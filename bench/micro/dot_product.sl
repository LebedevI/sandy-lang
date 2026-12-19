;; dot_product.sl — скалярное произведение двух массивов из 64 чисел f32.
;; Массивы по 256 байт (4 кэш-линии), выровнены по 64 байта.
;; Ожидаемый результат: 64 * (2.0 * 1.5) = 192.0 -> код возврата 192.

;; Скалярное произведение: 64 элемента по 8 f32 за итерацию (шаг 32 байта).
;; Итоговый вектор сохраняется в scratch, затем горизонтальная редукция в цикле.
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
  (let (buf_a ptr) (alloc_aligned 256 64))
  (let (buf_b ptr) (alloc_aligned 256 64))
  (let (buf_res ptr) (alloc_aligned 64 64))

  ;; buf_a[*] = 2.0, buf_b[*] = 1.5 (1.5 = 3 / 2, точно представимо во f32)
  (let (two f32) (i64.to_f32 2))
  (let (one_half f32) (f32.div (i64.to_f32 3) (i64.to_f32 2)))
  (let (k i64) 0)
  (while (i64.lt k 256)
    (store.f32 buf_a k two)
    (store.f32 buf_b k one_half)
    (set k (i64.add k 4)))

  (let (d f32) (call dot64 buf_a buf_b buf_res))
  (sys.exit (f32.to_i64 d)))
