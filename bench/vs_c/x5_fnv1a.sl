;; x5_fnv1a.sl — FNV-1a 64-bit по байтовому потоку с wrapping-семантикой.
;; Вход x5_in.bin: 65536 байт. 500 проходов по всем байтам подряд,
;; h ^= байт; h *= 1099511628211 (обёртывающее умножение i64).
;; Начальное смещение FNV-1a 0xcbf29ce484222325 записано как знаковое i64
;; -3750763034362895579; биты совпадают с uint64_t в C.
(fn _start () void
  (let (buf ptr) (alloc_aligned 65536 64))
  (let (fd i64) (sys.open "x5_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 65536))
  (let (h i64) -3750763034362895579)
  (let (pass i64) 0)
  (while (i64.lt pass 500)
    (let (i i64) 0)
    (while (i64.lt i 65536)
      (let (b i64) (load.u8 buf i))
      (set h (i64.xor h b))
      (set h (i64.mul h 1099511628211))
      (set i (i64.add i 1)))
    (set pass (i64.add pass 1)))
  (print.hex64 h)
  (sys.exit 0))
