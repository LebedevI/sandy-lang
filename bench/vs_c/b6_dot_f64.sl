;; b6_dot_f64.sl — скалярное произведение (x[i] + bias) * y[i], 65536 x f64,
;; 3000 проходов. Редукция суммы автовекторизуется под --vec-reduce (Этап 32).
;; Входные данные читаются из b6_in.bin (генерация gen_inputs.py).
(fn _start () void
  (let (buf ptr) (alloc_aligned 1048576 64))
  (let (fd i64) (sys.open "b6_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 1048576))
  (let (x ptr) buf)
  (let (y ptr) (ptr.add buf 524288))
  (let (total f64) 0.0)
  (let (pass i64) 0)
  (while (i64.lt pass 3000)
    ;; bias зависит от pass: иначе gcc -O3 выносит неизменный dot из цикла
    (let (bias f64) (f64.mul (i64.to_f64 (i64.and pass 3)) 0.125))
    (let (acc f64) 0.0)
    (let (i i64) 0)
    (while (i64.lt i 65536)
      (set acc (f64.add acc
        (f64.mul (f64.add (load.f64 x (i64.mul i 8)) bias) (load.f64 y (i64.mul i 8)))))
      (set i (i64.add i 1)))
    (set total (f64.add total acc))
    (set pass (i64.add pass 1)))
  (print.f64 total)
  (sys.exit 0))
