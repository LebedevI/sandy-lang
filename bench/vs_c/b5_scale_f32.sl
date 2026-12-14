;; b5_scale_f32.sl — y[i] = a * x[i] + b, 131072 x f32 (по 512 КБ на массив),
;; 3000 проходов. Скалярный f32-цикл автовекторизуется в vec8f (Этап 31).
;; Входные данные читаются из b5_in.bin (генерация gen_inputs.py).
(fn _start () void
  (let (buf ptr) (alloc_aligned 1048576 64))
  (let (fd i64) (sys.open "b5_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 1048576))
  (let (x ptr) buf)
  (let (y ptr) (ptr.add buf 524288))
  (let (a f32) (f64.to_f32 0.5))
  (let (pass i64) 0)
  (while (i64.lt pass 3000)
    ;; b зависит от pass: иначе gcc -O3 выносит неизменный цикл из pass
    (let (b f32) (f64.to_f32 (f64.sub -0.25 (i64.to_f64 (i64.and pass 3)))))
    (let (i i64) 0)
    (while (i64.lt i 131072)
      (store.f32 y (i64.mul i 4)
        (f32.add (f32.mul a (load.f32 x (i64.mul i 4))) b))
      (set i (i64.add i 1)))
    (set pass (i64.add pass 1)))
  (let (sum f64) 0.0)
  (let (k i64) 0)
  (while (i64.lt k 131072)
    (set sum (f64.add sum (f32.to_f64 (load.f32 y (i64.mul k 4)))))
    (set k (i64.add k 1)))
  (print.f64 sum)
  (sys.exit 0))
