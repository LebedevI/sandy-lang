;; mandelbrot.sl — 4K-рендерер фрактала Мандельброта на SandyLang (AVX vec8f).
;;
;; 3840 x 2160, max_iter = 256, окно x∈[-2.2, 1.0], y∈[-0.9, 0.9].
;; Шаг по обеим осям 1/1200 (3.2/3840 = 1.8/2160), поэтому dy == dx.
;;
;; Восемь пикселей считаются одним vec8f: z = z^2 + c, маска выживших —
;; avx.cmp_lt_ps(|z|^2, 4), счётчик итераций — avx.add_ps(iters, mask & one).
;; Цикл блока завершается, как только avx.movemask_ps обнулился (все восемь
;; точек вышли из множества) или набралось 256 итераций; условие выхода
;; считается без ветвления: (it < 256) * (movemask > 0).
;;
;; Палитра — полиномиальный градиент (синий -> голубой -> золотой -> чёрный):
;;   s = min(it/64, 1), u = 1-s, R = 2295*u*s^3, G = 3825*u^2*s^2, B = 2167.5*u^3*s
;; Внутренность множества (it = 256) автоматически даёт u = 0 -> чёрный.
;;
;; Раскладка единственного буфера (24 883 584 байта, выравнивание 64):
;;   0        счётчик слотов i64
;;   8..39    флаги готовности потоков (4 x i64)
;;   40..71   сумма итераций по потокам (4 x i64)
;;   128      изображение: 2160 строк по 11520 байт (11520 % 64 == 0)
;;   24883328 рабочие буферы потоков: 192 байта на поток
;;            (+0 iters, +32 рампа x, +64 R, +96 G, +128 B)

;; Десятичная запись v в хвост буфера; возвращает смещение начала.
(fn put_dec ((buf ptr) (v i64)) i64
  (let (pos i64) 20)
  (let (x i64) v)
  (let (run i64) 1)
  (while (i64.eq run 1)
    (set pos (i64.sub pos 1))
    (store.u8 buf pos (i64.add 48 (i64.rem x 10)))
    (set x (i64.div x 10))
    (if (i64.eq x 0)
        (set run 0)
        (else (set run 1))))
  (ret pos))

;; Восемь пикселей из буферов R/G/B в RGB-поток (по 3 байта).
(fn write8 ((pp ptr) (tp ptr)) void
  (let (ln i64) 0)
  (while (i64.lt ln 8)
    (let (o3 i64) (i64.mul ln 3))
    (store.u8 pp o3 (f32.to_i64 (load.f32 tp (i64.add 64 (i64.mul ln 4)))))
    (store.u8 pp (i64.add o3 1) (f32.to_i64 (load.f32 tp (i64.add 96 (i64.mul ln 4)))))
    (store.u8 pp (i64.add o3 2) (f32.to_i64 (load.f32 tp (i64.add 128 (i64.mul ln 4)))))
    (set ln (i64.add ln 1)))
  (ret))

;; Одна строка: 480 блоков по 8 пикселей. Возвращает сумму итераций строки.
(fn render_row ((pp ptr) (tp ptr) (ci f32)) i64
  (let (dx f32) (f32.div (i64.to_f32 1) (i64.to_f32 1200)))
  (let (xmin f32) (f32.div (i64.to_f32 -22) (i64.to_f32 10)))
  (let (four vec8f) (avx.broadcast_ss (i64.to_f32 4)))
  (let (one vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (stepv vec8f) (avx.broadcast_ss (f32.mul dx (i64.to_f32 8))))
  (let (civ vec8f) (avx.broadcast_ss ci))
  (let (crv vec8f) (avx.add_ps (avx.broadcast_ss xmin) (avx.load_ps tp 32)))
  (let (col i64) 0)
  (let (sum i64) 0)
  (while (i64.lt col 3840)
    (let (zr vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (zi vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (iters vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (it i64) 0)
    (let (mm i64) 1)
    (while (i64.eq (i64.mul (i64.lt it 256) (i64.gt mm 0)) 1)
      (let (zr2 vec8f) (avx.mul_ps zr zr))
      (let (zi2 vec8f) (avx.mul_ps zi zi))
      (let (mask vec8f) (avx.cmp_lt_ps (avx.add_ps zr2 zi2) four))
      (set mm (avx.movemask_ps mask))
      (set iters (avx.add_ps iters (avx.and_ps mask one)))
      (let (pr vec8f) (avx.mul_ps zr zi))
      (set zi (avx.add_ps (avx.add_ps pr pr) civ))
      (set zr (avx.add_ps (avx.sub_ps zr2 zi2) crv))
      (set it (i64.add it 1)))

    (set sum (i64.add sum (f32.to_i64 (avx.reduce_add_ps iters))))
    (avx.store_ps tp 0 iters)

    ;; Палитра по 8 пикселям сразу: s = min(it/64, 1) — вся гамма укладывается
    ;; в первые 64 итерации, дальше цвет плавно уходит в чёрный.
    (let (sv vec8f)
         (avx.mul_ps iters (avx.broadcast_ss (f32.div (i64.to_f32 1) (i64.to_f32 64)))))
    (set sv (avx.sub_ps one (avx.max_ps (avx.sub_ps one sv) (avx.broadcast_ss (i64.to_f32 0)))))
    (let (uv vec8f) (avx.sub_ps one sv))
    (avx.store_ps tp 64
        (avx.mul_ps (avx.mul_ps uv (avx.mul_ps sv (avx.mul_ps sv sv)))
                    (avx.broadcast_ss (i64.to_f32 2295))))
    (avx.store_ps tp 96
        (avx.mul_ps (avx.mul_ps (avx.mul_ps uv uv) (avx.mul_ps sv sv))
                    (avx.broadcast_ss (i64.to_f32 3825))))
    (avx.store_ps tp 128
        (avx.mul_ps (avx.mul_ps (avx.mul_ps (avx.mul_ps uv uv) uv) sv)
                    (avx.broadcast_ss (f32.div (i64.to_f32 4335) (i64.to_f32 2)))))

    (call write8 pp tp)

    (set pp (ptr.add pp 24))
    (set col (i64.add col 8))
    (set crv (avx.add_ps crv stepv)))
  (ret sum))

;; Поток: занимает слот 0..3 и рендерит строки tid, tid+4, tid+8, ...
(fn mb_worker ((base ptr)) void
  (let (tid i64) (atomic.add_i64 base 0 1))
  (let (tp ptr) (ptr.add base (i64.add 24883328 (i64.mul tid 192))))
  (let (dx f32) (f32.div (i64.to_f32 1) (i64.to_f32 1200)))
  (let (k i64) 0)
  (while (i64.lt k 8)
    (store.f32 tp (i64.add 32 (i64.mul k 4)) (f32.mul (i64.to_f32 k) dx))
    (set k (i64.add k 1)))

  (let (ybase f32) (f32.div (i64.to_f32 -9) (i64.to_f32 10)))
  (let (pp ptr) (ptr.add base (i64.add 128 (i64.mul tid 11520))))
  (let (row i64) tid)
  (let (acc i64) 0)
  (while (i64.lt row 2160)
    (let (ci f32) (f32.add ybase (f32.mul (i64.to_f32 row) dx)))
    (set acc (i64.add acc (call render_row pp tp ci)))
    (set pp (ptr.add pp 46080))
    (set row (i64.add row 4)))

  (store.i64 base (i64.add 40 (i64.mul tid 8)) acc)
  (let (fp ptr) (ptr.add base (i64.add 8 (i64.mul tid 8))))
  (atomic.store_i64 fp 0 1)
  (let (w i64) (sys.futex_wake fp 1))
  (ret))

;; Ожидание флага потока tid.
(fn wait_worker ((base ptr) (tid i64)) void
  (let (fp ptr) (ptr.add base (i64.add 8 (i64.mul tid 8))))
  (let (seen i64) 0)
  (while (i64.eq seen 0)
    (let (v i64) (atomic.load_i64 fp 0))
    (if (i64.eq v 1) (set seen 1) (else (let (w i64) (sys.futex_wait fp 0)))))
  (ret))

;; Суммарное число посчитанных итераций по всем четырём потокам.
(fn total_iters ((base ptr)) i64
  (let (sum i64) 0)
  (let (q i64) 0)
  (while (i64.lt q 4)
    (set sum (i64.add sum (load.i64 (ptr.add base (i64.add 40 (i64.mul q 8))) 0)))
    (set q (i64.add q 1)))
  (ret sum))

;; Сброс изображения в stdout одним потоком (write может записать меньше).
(fn write_image ((img ptr)) void
  (let (off i64) 0)
  (while (i64.lt off 24883200)
    (let (w i64) (sys.write 1 (ptr.add img off) (i64.sub 24883200 off)))
    (if (i64.le w 0) (sys.exit 4))
    (set off (i64.add off w)))
  (ret))

;; Статистика в stderr (не портит PPM), заголовок и пиксели — в stdout.
(fn emit_stats ((base ptr)) void
  (let (sum i64) (call total_iters base))
  (let (mb ptr) (alloc_aligned 64 64))
  (let (off i64) (call put_dec mb sum))
  (sys.write 2 "mandelbrot: 3840x2160 max_iter=256 threads=4\n" 45)
  (sys.write 2 "sum_iter=" 9)
  (sys.write 2 (ptr.add mb off) (i64.sub 20 off))
  (sys.write 2 "\n" 1)
  (print.str "P6\n3840 2160\n255\n")
  (call write_image (ptr.add base 128))
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 24883584 64))
  (store.i64 base 0 0)
  (let (c i64) 0)
  (while (i64.lt c 4)
    (store.i64 base (i64.add 8 (i64.mul c 8)) 0)
    (set c (i64.add c 1)))

  ;; 4 потока, у каждого свой стек в отдельном буфере.
  (let (stacks ptr) (alloc_aligned 262144 64))
  (let (t i64) 0)
  (let (top ptr) (ptr.add stacks 65536))
  (while (i64.lt t 4)
    (thread.spawn mb_worker top base)
    (set top (ptr.add top 65536))
    (set t (i64.add t 1)))

  (call wait_worker base 0)
  (call wait_worker base 1)
  (call wait_worker base 2)
  (call wait_worker base 3)

  (call emit_stats base)
  (sys.exit 0))
