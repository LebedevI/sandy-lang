;; b7_mask_f32.sl — y[i] = (0 < x[i] < lim) ? x[i] * scale : 0, 131072 x f32,
;; 3000 проходов. Ветвление автовекторизуется через AVX-маски (Этап 32),
;; результат бит-точен (без реассоциации float).
;; Входные данные читаются из b7_in.bin (генерация gen_inputs.py).
(fn _start () void
  (let (buf ptr) (alloc_aligned 1048576 64))
  (let (fd i64) (sys.open "b7_in.bin" 0 0))
  (let (got i64) (sys.read fd buf 1048576))
  (let (x ptr) buf)
  (let (y ptr) (ptr.add buf 524288))
  (let (scale f32) (f64.to_f32 0.5))
  (let (zero f32) (i64.to_f32 0))
  (let (pass i64) 0)
  (while (i64.lt pass 3000)
    ;; lim зависит от pass: иначе gcc -O3 выносит неизменный цикл из pass
    (let (lim f32) (f64.to_f32 (f64.sub 60.0 (i64.to_f64 (i64.and pass 3)))))
    (let (i i64) 0)
    (while (i64.lt i 131072)
      (let (v f32) (load.f32 x (i64.mul i 4)))
      (let (r f32) zero)
      (if (i64.and (f32.gt v zero) (f32.lt v lim))
          (set r (f32.mul v scale)))
      (store.f32 y (i64.mul i 4) r)
      (set i (i64.add i 1)))
    (set pass (i64.add pass 1)))
  (let (sum f64) 0.0)
  (let (k i64) 0)
  (while (i64.lt k 131072)
    (set sum (f64.add sum (f32.to_f64 (load.f32 y (i64.mul k 4)))))
    (set k (i64.add k 1)))
  (print.f64 sum)
  (sys.exit 0))
