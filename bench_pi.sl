;; bench_pi.sl — Этап 12: число пи на vec4d, 4 потока × 25 млн интервалов.
;; pi = ∫0^1 4/(1+x²) dx, метод средних прямоугольников, 100 млн интервалов.
;;
;; Внутри потока — 8 интервалов за итерацию: два независимых аккумулятора
;; vec4d скрывают латентность vdivpd/vaddpd на Sandy Bridge.
;;
;; Позиция не накапливается сложением: xv хранит (n+0.5) — точное целое с
;; половиной, — и лишь на каждом шаге умножается на h. Иначе 3.1 млн
;; прибавлений 8h дают сдвиг позиции ~3e-10 и портят 11-й знак пи.
;;
;; Слот потока — 128 байт (две кэш-линии, false sharing исключён):
;;   [0]  стартовый индекс (i64)
;;   [8]  частичная сумма (f64)
;;   [16] флаг готовности (i64)
;;   [64..128] смещения 0.5, 1.5, ..., 7.5 (f64)

(fn pi_worker ((arg ptr)) void
  (let (n0 i64) (load.i64 arg 0))
  (let (h f64) (f64.div 1.0 (i64.to_f64 100000000)))

  ;; Смещения 0.5 .. 7.5 — в собственный слот (своя кэш-линия).
  (let (j i64) 0)
  (while (i64.lt j 8)
    (store.f64 arg (i64.add 64 (i64.mul j 8)) (f64.add (i64.to_f64 j) 0.5))
    (set j (i64.add j 1)))

  (let (n0v vec4d) (avx.broadcast_sd (i64.to_f64 n0)))
  (let (xv0 vec4d) (avx.add_pd n0v (avx.load_pd arg 64)))
  (let (xv1 vec4d) (avx.add_pd n0v (avx.load_pd arg 96)))
  (let (vstep vec4d) (avx.broadcast_sd 8.0))
  (let (hvec vec4d) (avx.broadcast_sd h))
  (let (b4 vec4d) (avx.broadcast_sd 4.0))
  (let (b1 vec4d) (avx.broadcast_sd 1.0))
  (let (acc0 vec4d) (avx.sub_pd b4 b4))
  (let (acc1 vec4d) (avx.sub_pd b4 b4))
  ;; Компенсация Кэхена: без неё длинные цепочки сложений теряют ~1e-12.
  (let (c0 vec4d) (avx.sub_pd b4 b4))
  (let (c1 vec4d) (avx.sub_pd b4 b4))

  (let (c i64) 0)
  (while (i64.lt c 3125000)
    (let (xv vec4d) (avx.mul_pd xv0 hvec))
    (let (y0 vec4d) (avx.sub_pd (avx.div_pd b4 (avx.add_pd b1 (avx.mul_pd xv xv))) c0))
    (let (t0 vec4d) (avx.add_pd acc0 y0))
    (set c0 (avx.sub_pd (avx.sub_pd t0 acc0) y0))
    (set acc0 t0)
    (let (xv2 vec4d) (avx.mul_pd xv1 hvec))
    (let (y1 vec4d) (avx.sub_pd (avx.div_pd b4 (avx.add_pd b1 (avx.mul_pd xv2 xv2))) c1))
    (let (t1 vec4d) (avx.add_pd acc1 y1))
    (set c1 (avx.sub_pd (avx.sub_pd t1 acc1) y1))
    (set acc1 t1)
    (set xv0 (avx.add_pd xv0 vstep))
    (set xv1 (avx.add_pd xv1 vstep))
    (set c (i64.add c 1)))

  (let (sum vec4d) (avx.add_pd (avx.add_pd acc0 acc1) (avx.add_pd c0 c1)))
  (let (tot f64) (avx.reduce_add_pd sum))
  (store.f64 arg 8 (f64.mul tot h))
  (atomic.store_i64 arg 16 1)
  (let (w i64) (sys.futex_wake (ptr.add arg 16) 1))
  (ret))

(fn _start () void
  (let (slots ptr) (alloc_aligned 512 64))
  (let (stacks ptr) (alloc_aligned 262144 64))

  (let (i i64) 0)
  (while (i64.lt i 4)
    (let (slot ptr) (ptr.add slots (i64.mul i 128)))
    (store.i64 slot 0 (i64.mul i 25000000))
    (thread.spawn pi_worker
                 (ptr.add stacks (i64.add (i64.mul i 65536) 65536))
                 slot)
    (set i (i64.add i 1)))

  ;; Ждём все четыре флага.
  (let (j i64) 0)
  (while (i64.lt j 4)
    (let (flag ptr) (ptr.add slots (i64.add (i64.mul j 128) 16)))
    (let (seen i64) 0)
    (while (i64.eq seen 0)
      (let (v i64) (atomic.load_i64 flag 0))
      (if (i64.eq v 1) (set seen 1) (else (let (w i64) (sys.futex_wait flag 0)))))
    (set j (i64.add j 1)))

  (let (total f64) 0.0)
  (let (k i64) 0)
  (while (i64.lt k 4)
    (let (rp ptr) (ptr.add slots (i64.add (i64.mul k 128) 8)))
    (set total (f64.add total (load.f64 rp 0)))
    (set k (i64.add k 1)))

  (print.str "pi = ")
  (print.f64 total)
  (sys.exit 0))
