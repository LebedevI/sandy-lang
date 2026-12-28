;; x2_mem_stream.sl — последовательное чтение/запись памяти.
;; Вход x2_in.bin: 131072 i64 (1 МиБ). 200 проходов: каждый элемент
;; читается, преобразуется обёртывающей арифметикой и записывается обратно;
;; в конце — xor-контрольная сумма всего массива.
(fn _start () void
  (let (buf ptr) (alloc_aligned 1048576 64))
  (let (fd i64) (sys.open "x2_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 1048576))
  (let (pass i64) 0)
  (while (i64.lt pass 200)
    (let (i i64) 0)
    (while (i64.lt i 131072)
      (let (off i64) (i64.shl i 3))
      (let (v i64) (load.i64 buf off))
      (set v (i64.xor (i64.add v pass) (i64.mul i 2654435761)))
      (store.i64 buf off v)
      (set i (i64.add i 1)))
    (set pass (i64.add pass 1)))
  (let (sum i64) 0)
  (let (j i64) 0)
  (while (i64.lt j 131072)
    (let (v2 i64) (load.i64 buf (i64.shl j 3)))
    (set sum (i64.xor sum (i64.add v2 j)))
    (set j (i64.add j 1)))
  (print.hex64 sum)
  (sys.exit 0))
