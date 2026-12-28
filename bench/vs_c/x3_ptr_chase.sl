;; x3_ptr_chase.sl — latency зависимых загрузок.
;; Вход x3_in.bin: 262144 i64 (2 МиБ) — одна циклическая перестановка
;; индексов (фиксированный seed в gen_inputs.py). 8 млн шагов:
;; idx = next[idx] (зависимая цепочка загрузок), acc ^= idx.
(fn _start () void
  (let (buf ptr) (alloc_aligned 2097152 64))
  (let (fd i64) (sys.open "x3_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 2097152))
  (let (idx i64) (load.i64 buf 0))
  (let (acc i64) 0)
  (let (step i64) 0)
  (while (i64.lt step 8000000)
    (set idx (load.i64 buf (i64.shl idx 3)))
    (set acc (i64.xor acc idx))
    (set step (i64.add step 1)))
  (print.hex64 acc)
  (sys.exit 0))
