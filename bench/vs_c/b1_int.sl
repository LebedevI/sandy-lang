;; b1_int.sl — скалярный целочисленный цикл: 2000 x (сумма i*i, i < n),
;; где n читается из файла b1_in.bin. Чтение из файла нужно для того, чтобы
;; gcc не свернул цикл в константу (иначе сравнивать нечего).
;; Переполнения нет: 2000 * 3.33e14 = 6.7e17 < 2^63.
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 16))
  (let (fd i64) (sys.open "b1_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 8))
  (let (n i64) (load.i64 buf 0))
  (let (total i64) 0)
  (let (k i64) 0)
  (while (i64.lt k 2000)
    (let (acc i64) 0)
    (let (i i64) 0)
    (while (i64.lt i n)
      (set acc (i64.add acc (i64.mul i i)))
      (set i (i64.add i 1)))
    (set total (i64.add total acc))
    (set k (i64.add k 1)))
  (print.i64 total)
  (sys.exit 0))
