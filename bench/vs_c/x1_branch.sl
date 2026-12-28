;; x1_branch.sl — целочисленные предикаты: смесь ветвлений и выбора.
;; Вход x1_in.bin: n (число итераций) и начальное состояние.
;; Каждая итерация: ветвление по младшим 10 битам (примерно 50/50) и
;; безусловный выбор (select/cmov) по младшему биту. Арифметика обёртывающая;
;; C использует uint64_t, поэтому биты и вывод совпадают побайтово.
(fn _start () void
  (let (buf ptr) (alloc_aligned 64 64))
  (let (fd i64) (sys.open "x1_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 16))
  (let (n i64) (load.i64 buf 0))
  (let (state i64) (load.i64 buf 8))
  (let (acc i64) 0)
  (let (i i64) 0)
  (while (i64.lt i n)
    (let (b i64) (i64.and state 1023))
    (if (i64.lt b 512)
      (set state (i64.xor (i64.mul state 6364136223846793005) 1442695040888963407))
      (else
        (set state (i64.add (i64.shr state 3) 2862933555777941757))))
    (let (t i64) 0)
    (if (i64.ne (i64.and state 1) 0)
      (set t (i64.add state 3202034522624059733))
      (else
        (set t (i64.xor state 3935559000370003845))))
    (set acc (i64.xor acc t))
    (set i (i64.add i 1)))
  (print.hex64 acc)
  (sys.exit 0))
