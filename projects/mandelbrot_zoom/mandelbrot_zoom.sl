;; mandelbrot_zoom.sl — многопоточная анимация глубокого погружения в Мандельброта
;; на vec4d (f64). 1920x1080, 180 кадров, PPM P6 в stdout (для ffmpeg), прогресс
;; в stderr.
;;
;; Точка погружения — спираль Долины Морских Коньков:
;;   cx = -0.7436438870371587, cy = 0.1318259042053119
;; half_h стартует с 1.2 и каждый кадр умножается на 0.90: за 180 кадров
;; увеличение (1/0.9)^180 ≈ 1.7e8 — на f32 картинка рассыпалась бы уже к 60-му
;; кадру, f64 держит до последнего. max_iter = 256 + frame*3 (256..793).
;;
;; Ядро: 4 пикселя на vec4d, z = z^2 + c, маска выживших avx.cmp_lt_pd(|z|^2, 4),
;; счётчик — avx.add_pd(iters, mask & one), выход по avx.movemask_pd без break:
;; условие цикла (it < max_iter) * (movemask > 0).
;; Координаты считаются как x_min + col*dx (без накопления шага).
;;
;; Палитра — циклическая LUT на 768 байтовых триплетов (треугольные волны
;; RGB со сдвигом 0/256/512), индекс = (iters*3) mod 768.
;;
;; 4 постоянных потока-воркера стартуют один раз; барьеры кадров — счётчик
;; frame_seq + futex (воркеры) и счётчик done + futex (главный поток).
;;
;; Раскладка общего буфера (6 221 312 байт, выравнивание 64):
;;   0    счётчик слотов i64        8    frame_seq i64
;;   16   done i64                 24    exit i64
;;   32   cx f64                   40    cy f64
;;   48   half_h f64               56    max_iter i64
;;   64   frame_idx i64
;;   80   x_min f64                88    y_min f64
;;   96   dx f64                  104    dy f64
;;   120  ramp [0,1,2,3]*dx (4 x f64)
;;   192  изображение: 1080 строк по 5760 байт (90 кэш-линий)
;;   6220992  рабочие буферы потоков: 4 x 64 байта
;;   6221248  палитра- LUT: 768 триплетов RGB (2304 байта)

;; Треугольная волна 0..255 с периодом 768 (для циклической палитры).
(fn tri255 ((i i64) (shift i64)) i64
  (let (x i64) (i64.rem (i64.add i shift) 768))
  (let (v i64) (i64.mul x 2))
  (if (i64.gt v 767) (set v (i64.sub 1536 v)))
  (ret (i64.div (i64.mul v 255) 767)))

(fn build_lut ((lut ptr)) void
  (let (i i64) 0)
  (while (i64.lt i 768)
    (store.u8 lut (i64.mul i 3) (call tri255 i 0))
    (store.u8 lut (i64.add (i64.mul i 3) 1) (call tri255 i 256))
    (store.u8 lut (i64.add (i64.mul i 3) 2) (call tri255 i 512))
    (set i (i64.add i 1)))
  (store.u8 lut 0 0)
  (store.u8 lut 1 0)
  (store.u8 lut 2 0)
  (ret))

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

;; Цвет 4 пикселей блока: итерации лежат в tp[0..31] (4 x f64).
(fn color4 ((pp ptr) (tp ptr) (lut ptr) (maxit i64)) void
  (let (ln i64) 0)
  (while (i64.lt ln 4)
    (let (itv i64) (f64.to_i64 (load.f64 tp (i64.mul ln 8))))
    ;; индекс 0 — чёрный (внутренность множества), остальные — палитра
    (let (idx i64) 0)
    (if (i64.lt itv maxit) (set idx (i64.add 1 (i64.rem (i64.mul itv 16) 767))))
    (store.u8 pp (i64.mul ln 3) (load.u8 lut (i64.mul idx 3)))
    (store.u8 pp (i64.add (i64.mul ln 3) 1) (load.u8 lut (i64.add (i64.mul idx 3) 1)))
    (store.u8 pp (i64.add (i64.mul ln 3) 2) (load.u8 lut (i64.add (i64.mul idx 3) 2)))
    (set ln (i64.add ln 1)))
  (ret))

;; Один блок из 4 пикселей: итерации z = z^2 + c на vec4d.
(fn render_block ((pp ptr) (tp ptr) (lut ptr) (crv vec4d) (civ vec4d)
                  (one vec4d) (four vec4d) (maxit i64)) void
  (let (zr vec4d) (avx.broadcast_sd 0.0))
  (let (zi vec4d) (avx.broadcast_sd 0.0))
  (let (iters vec4d) (avx.broadcast_sd 0.0))
  (let (it i64) 0)
  (let (mm i64) 1)
  (while (i64.eq (i64.mul (i64.lt it maxit) (i64.gt mm 0)) 1)
    (let (zr2 vec4d) (avx.mul_pd zr zr))
    (let (zi2 vec4d) (avx.mul_pd zi zi))
    (let (mask vec4d) (avx.cmp_lt_pd (avx.add_pd zr2 zi2) four))
    (set mm (avx.movemask_pd mask))
    (set iters (avx.add_pd iters (avx.and_pd mask one)))
    (let (pr vec4d) (avx.mul_pd zr zi))
    (set zi (avx.add_pd (avx.add_pd pr pr) civ))
    (set zr (avx.add_pd (avx.sub_pd zr2 zi2) crv))
    (set it (i64.add it 1)))
  (avx.store_pd tp 0 iters)
  (call color4 pp tp lut maxit)
  (ret))

;; Одна строка: 480 блоков по 4 пикселя.
(fn render_row ((rp ptr) (tp ptr) (lut ptr) (civ vec4d) (dx f64) (xmin f64)
                (rampv vec4d) (one vec4d) (four vec4d) (maxit i64)) void
  (let (col i64) 0)
  (while (i64.lt col 1920)
    (call render_block (ptr.add rp (i64.mul col 3)) tp lut
          (avx.add_pd (avx.broadcast_sd (f64.add xmin (f64.mul (i64.to_f64 col) dx))) rampv)
          civ one four maxit)
    (set col (i64.add col 4)))
  (ret))

;; Кадр: строки tid, tid+4, tid+8, ... (чересстрочно по 4 потокам).
(fn render_frame ((base ptr) (tid i64) (lut ptr)) void
  (let (ymin f64) (load.f64 base 88))
  (let (dy f64) (load.f64 base 104))
  (let (dx f64) (load.f64 base 96))
  (let (xmin f64) (load.f64 base 80))
  (let (maxit i64) (load.i64 base 56))
  (let (rampv vec4d) (avx.load_pd base 120))
  (let (one vec4d) (avx.broadcast_sd 1.0))
  (let (four vec4d) (avx.broadcast_sd 4.0))
  (let (tp ptr) (ptr.add base (i64.add 6220992 (i64.mul tid 64))))
  (let (row i64) tid)
  (while (i64.lt row 1080)
    (let (civ vec4d) (avx.broadcast_sd (f64.add ymin (f64.mul (i64.to_f64 row) dy))))
    (call render_row (ptr.add base (i64.add 192 (i64.mul row 5760))) tp lut
          civ dx xmin rampv one four maxit)
    (set row (i64.add row 4)))
  (ret))

;; Воркер: один раз занимает слот, дальше ждёт кадры и рендерит их.
(fn zoom_worker ((base ptr)) void
  (let (tid i64) (atomic.add_i64 base 0 1))
  (let (seen i64) 0)
  (let (run i64) 1)
  (let (lut ptr) (ptr.add base 6221248))
  (while (i64.eq run 1)
    (let (fs i64) (atomic.load_i64 base 8))
    (while (i64.eq fs seen)
      (let (w i64) (sys.futex_wait (ptr.add base 8) fs))
      (set fs (atomic.load_i64 base 8)))
    (set seen fs)
    (if (i64.eq (atomic.load_i64 base 24) 1)
        (set run 0)
        (else
          (call render_frame base tid lut)
          (let (d i64) (atomic.add_i64 base 16 1))
          (let (w2 i64) (sys.futex_wake (ptr.add base 16) 1)))))
  (ret))

;; Публикация параметров кадра и будильник воркеров.
(fn publish_frame ((base ptr) (half f64) (frame i64)) void
  (let (hw f64) (f64.div (f64.mul half 16.0) 9.0))
  (let (dx f64) (f64.div (f64.mul hw 2.0) 1920.0))
  (store.f64 base 32 (f64.sub 0.0 0.7436438870371587))
  (store.f64 base 40 0.1318259042053119)
  (store.f64 base 48 half)
  (store.i64 base 56 (i64.add 256 (i64.mul frame 3)))
  (store.i64 base 64 frame)
  (store.f64 base 80 (f64.sub (f64.sub 0.0 0.7436438870371587) hw))
  (store.f64 base 88 (f64.sub 0.1318259042053119 half))
  (store.f64 base 96 dx)
  (store.f64 base 104 (f64.div (f64.mul half 2.0) 1080.0))
  (store.f64 base 120 0.0)
  (store.f64 base 128 dx)
  (store.f64 base 136 (f64.mul dx 2.0))
  (store.f64 base 144 (f64.mul dx 3.0))
  (atomic.add_i64 base 8 1)
  (let (w i64) (sys.futex_wake (ptr.add base 8) 4))
  (ret))

;; Ждём, пока все 4 воркера закончат кадр.
(fn wait_done ((base ptr)) void
  (let (seen i64) 0)
  (while (i64.lt seen 4)
    (set seen (atomic.load_i64 base 16))
    ;; ждём только пока счётчик не дорос до 4: futex_wait на актуальном
    ;; значении уснул бы навсегда
    (if (i64.lt seen 4)
        (let (w i64) (sys.futex_wait (ptr.add base 16) seen))))
  (store.i64 base 16 0)
  (ret))

;; Сброс кадра в stdout (write может записать меньше запрошенного).
(fn write_frame ((base ptr)) void
  (let (img ptr) (ptr.add base 192))
  (let (off i64) 0)
  (while (i64.lt off 6220800)
    (let (w i64) (sys.write 1 (ptr.add img off) (i64.sub 6220800 off)))
    (if (i64.le w 0) (sys.exit 4))
    (set off (i64.add off w)))
  (ret))

;; Главный цикл анимации: 180 кадров.
(fn run_animation ((base ptr)) void
  (let (frame i64) 0)
  (let (half f64) 1.2)
  (let (mb ptr) (alloc_aligned 64 64))
  (while (i64.lt frame 180)
    (call publish_frame base half frame)
    (call wait_done base)
    (print.str "P6\n1920 1080\n255\n")
    (call write_frame base)
    (let (off i64) (call put_dec mb frame))
    (sys.write 2 "Frame " 6)
    (sys.write 2 (ptr.add mb off) (i64.sub 20 off))
    (sys.write 2 "/180\n" 5)
    (set half (f64.mul half 0.9))
    (set frame (i64.add frame 1)))
  (store.i64 base 24 1)
  (atomic.add_i64 base 8 1)
  (let (w i64) (sys.futex_wake (ptr.add base 8) 4))
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 6223552 64))
  (let (lut ptr) (ptr.add base 6221248))
  (store.i64 base 0 0)
  (store.i64 base 8 0)
  (store.i64 base 16 0)
  (store.i64 base 24 0)
  (call build_lut lut)

  (let (stacks ptr) (alloc_aligned 262144 64))
  (let (t i64) 0)
  (let (top ptr) (ptr.add stacks 65536))
  (while (i64.lt t 4)
    (thread.spawn zoom_worker top base)
    (set top (ptr.add top 65536))
    (set t (i64.add t 1)))

  (call run_animation base)
  (sys.exit 0))
