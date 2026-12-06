;; mlp_engine.sl — автономный движок инференса MLP 64 -> 64 -> 8 на SandyLang.
;;
;; Сеть — детектор восьми геометрических признаков на сетке 8x8:
;;   0 горизонтальная линия (строка 0)   4 центральный квадрат 2x2
;;   1 вертикальная линия (столбец 0)    5 верхняя рамка
;;   2 главная диагональ '\'             6 нижняя рамка
;;   3 побочная диагональ '/'            7 шахматный паттерн
;;
;; W1 (64x64): скрытый нейрон h детектирует признак (h mod 8): веса
;; +1/|P| на пикселях признака и -1/|P| на остальных, затем ReLU. W2 (8x64)
;; усредняет восемь копий детектора каждого класса. 4608 весов f32.
;;
;; Слой считается блоком из 8 нейронов: восемь независимых аккумуляторов
;; vec8f скрывают латентность vaddps, входной вектор грузится один раз на
;; блок, в конце каждый аккумулятор сворачивается avx.reduce_add_ps.
;;
;; Раскладка model (единый статический буфер, веса общие read-only):
;;   0      W1 16384   16384  W2 2048   18432  B1 256
;;   18688  B2 32      18720  X  256    18976  счётчик слотов i64
;;   19008  meta[4] по 16 байт: +0 флаг готовности, +8 checksum
;;   19456  активации: 4 блока по 512 байт (+0 hidden, +256 logits)

;; Пиксель (r,c) принадлежит признаку k?
(fn pixel_on ((k i64) (r i64) (c i64)) i64
  (let (on i64) 0)
  (if (i64.eq k 0) (set on (i64.eq r 0)))
  (if (i64.eq k 1) (set on (i64.eq c 0)))
  (if (i64.eq k 2) (set on (i64.eq r c)))
  (if (i64.eq k 3) (set on (i64.eq (i64.add r c) 7)))
  (if (i64.eq k 4)
      (if (i64.gt r 2)
          (if (i64.lt r 5)
              (if (i64.gt c 2)
                  (if (i64.lt c 5) (set on 1))))))
  (if (i64.eq k 5)
      (if (i64.eq r 0)
          (set on 1)
          (else (if (i64.eq c 0) (set on 1) (else (if (i64.eq c 7) (set on 1)))))))
  (if (i64.eq k 6)
      (if (i64.eq r 7)
          (set on 1)
          (else (if (i64.eq c 0) (set on 1) (else (if (i64.eq c 7) (set on 1)))))))
  (if (i64.eq k 7) (set on (i64.eq (i64.rem (i64.add r c) 2) 0)))
  (ret on))

(fn pattern_size ((k i64)) i64
  (let (n i64) 0)
  (let (j i64) 0)
  (while (i64.lt j 64)
    (set n (i64.add n (call pixel_on k (i64.div j 8) (i64.rem j 8))))
    (set j (i64.add j 1)))
  (ret n))

;; Веса из одного базового указателя: W1@0, W2@16384, B1@18432, B2@18688.
(fn init_weights ((base ptr)) void
  (let (h i64) 0)
  (while (i64.lt h 64)
    (let (k i64) (i64.rem h 8))
    (let (inv f32) (f32.div (i64.to_f32 1) (i64.to_f32 (call pattern_size k))))
    (let (j i64) 0)
    (while (i64.lt j 64)
      (let (on i64) (call pixel_on k (i64.div j 8) (i64.rem j 8)))
      (let (sgn f32) (i64.to_f32 (i64.sub (i64.mul on 2) 1)))
      (store.f32 (ptr.add base (i64.add (i64.mul h 256) (i64.mul j 4))) 0
                 (f32.mul sgn inv))
      (set j (i64.add j 1)))
    (store.f32 (ptr.add base (i64.add 18432 (i64.mul h 4))) 0 (i64.to_f32 0))
    (set h (i64.add h 1)))

  (let (c2 i64) 0)
  (while (i64.lt c2 8)
    (let (h2 i64) 0)
    (while (i64.lt h2 64)
      (let (is_c i64) (i64.eq (i64.rem h2 8) c2))
      (store.f32 (ptr.add base (i64.add 16384 (i64.add (i64.mul c2 256) (i64.mul h2 4)))) 0
                 (f32.div (i64.to_f32 is_c) (i64.to_f32 8)))
      (set h2 (i64.add h2 1)))
    (store.f32 (ptr.add base (i64.add 18688 (i64.mul c2 4))) 0 (i64.to_f32 0))
    (set c2 (i64.add c2 1)))
  (ret))

(fn fill_input ((x ptr) (k i64)) void
  (let (j i64) 0)
  (while (i64.lt j 64)
    (let (on i64) (call pixel_on k (i64.div j 8) (i64.rem j 8)))
    (store.f32 x (i64.mul j 4) (i64.to_f32 on))
    (set j (i64.add j 1)))
  (ret))

;; Linear 64x64 + bias: восемь независимых аккумуляторов на блок из 8 нейронов.
(fn layer1 ((base ptr) (act ptr) (xp ptr) (bp ptr)) void
  (let (hb i64) 0)
  (while (i64.lt hb 64)
    (let (rb ptr) (ptr.add base (i64.mul hb 256)))
    (let (a0 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (a1 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (a2 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (a3 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (a4 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (a5 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (a6 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (a7 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (j i64) 0)
    (while (i64.lt j 256)
      (let (xv vec8f) (avx.load_ps xp j))
      (set a0 (avx.add_ps a0 (avx.mul_ps (avx.load_ps rb j) xv)))
      (set a1 (avx.add_ps a1 (avx.mul_ps (avx.load_ps rb (i64.add j 256)) xv)))
      (set a2 (avx.add_ps a2 (avx.mul_ps (avx.load_ps rb (i64.add j 512)) xv)))
      (set a3 (avx.add_ps a3 (avx.mul_ps (avx.load_ps rb (i64.add j 768)) xv)))
      (set a4 (avx.add_ps a4 (avx.mul_ps (avx.load_ps rb (i64.add j 1024)) xv)))
      (set a5 (avx.add_ps a5 (avx.mul_ps (avx.load_ps rb (i64.add j 1280)) xv)))
      (set a6 (avx.add_ps a6 (avx.mul_ps (avx.load_ps rb (i64.add j 1536)) xv)))
      (set a7 (avx.add_ps a7 (avx.mul_ps (avx.load_ps rb (i64.add j 1792)) xv)))
      (set j (i64.add j 32)))
    (store.f32 act (i64.mul hb 4)
               (f32.add (avx.reduce_add_ps a0) (load.f32 bp (i64.mul hb 4))))
    (store.f32 act (i64.add (i64.mul hb 4) 4)
               (f32.add (avx.reduce_add_ps a1) (load.f32 bp (i64.add (i64.mul hb 4) 4))))
    (store.f32 act (i64.add (i64.mul hb 4) 8)
               (f32.add (avx.reduce_add_ps a2) (load.f32 bp (i64.add (i64.mul hb 4) 8))))
    (store.f32 act (i64.add (i64.mul hb 4) 12)
               (f32.add (avx.reduce_add_ps a3) (load.f32 bp (i64.add (i64.mul hb 4) 12))))
    (store.f32 act (i64.add (i64.mul hb 4) 16)
               (f32.add (avx.reduce_add_ps a4) (load.f32 bp (i64.add (i64.mul hb 4) 16))))
    (store.f32 act (i64.add (i64.mul hb 4) 20)
               (f32.add (avx.reduce_add_ps a5) (load.f32 bp (i64.add (i64.mul hb 4) 20))))
    (store.f32 act (i64.add (i64.mul hb 4) 24)
               (f32.add (avx.reduce_add_ps a6) (load.f32 bp (i64.add (i64.mul hb 4) 24))))
    (store.f32 act (i64.add (i64.mul hb 4) 28)
               (f32.add (avx.reduce_add_ps a7) (load.f32 bp (i64.add (i64.mul hb 4) 28))))
    (set hb (i64.add hb 8)))
  (ret))

;; Linear 64x8: восемь выходных логитов, те же восемь аккумуляторов.
(fn layer2 ((base ptr) (act ptr) (wp ptr) (b2p ptr)) void
  (let (a0 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a1 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a2 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a3 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a4 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a5 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a6 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a7 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (j i64) 0)
  (while (i64.lt j 256)
    (let (xv vec8f) (avx.load_ps act j))
    (set a0 (avx.add_ps a0 (avx.mul_ps (avx.load_ps wp j) xv)))
    (set a1 (avx.add_ps a1 (avx.mul_ps (avx.load_ps wp (i64.add j 256)) xv)))
    (set a2 (avx.add_ps a2 (avx.mul_ps (avx.load_ps wp (i64.add j 512)) xv)))
    (set a3 (avx.add_ps a3 (avx.mul_ps (avx.load_ps wp (i64.add j 768)) xv)))
    (set a4 (avx.add_ps a4 (avx.mul_ps (avx.load_ps wp (i64.add j 1024)) xv)))
    (set a5 (avx.add_ps a5 (avx.mul_ps (avx.load_ps wp (i64.add j 1280)) xv)))
    (set a6 (avx.add_ps a6 (avx.mul_ps (avx.load_ps wp (i64.add j 1536)) xv)))
    (set a7 (avx.add_ps a7 (avx.mul_ps (avx.load_ps wp (i64.add j 1792)) xv)))
    (set j (i64.add j 32)))
  (store.f32 act 256 (f32.add (avx.reduce_add_ps a0) (load.f32 b2p 0)))
  (store.f32 act 260 (f32.add (avx.reduce_add_ps a1) (load.f32 b2p 4)))
  (store.f32 act 264 (f32.add (avx.reduce_add_ps a2) (load.f32 b2p 8)))
  (store.f32 act 268 (f32.add (avx.reduce_add_ps a3) (load.f32 b2p 12)))
  (store.f32 act 272 (f32.add (avx.reduce_add_ps a4) (load.f32 b2p 16)))
  (store.f32 act 276 (f32.add (avx.reduce_add_ps a5) (load.f32 b2p 20)))
  (store.f32 act 280 (f32.add (avx.reduce_add_ps a6) (load.f32 b2p 24)))
  (store.f32 act 284 (f32.add (avx.reduce_add_ps a7) (load.f32 b2p 28)))
  (ret))

;; Прямой проход: Linear(64) -> ReLU блоками по 8 -> Linear(8).
(fn forward ((base ptr) (act ptr)) void
  (let (xp ptr) (ptr.add base 18720))
  (let (bp ptr) (ptr.add base 18432))
  (let (wp ptr) (ptr.add base 16384))
  (let (b2p ptr) (ptr.add base 18688))
  (call layer1 base act xp bp)

  (let (z vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (o i64) 0)
  (while (i64.lt o 256)
    (avx.store_ps act o (avx.max_ps (avx.load_ps act o) z))
    (set o (i64.add o 32)))

  (call layer2 base act wp b2p)
  (ret))

;; Сравнение f32 через масштабирование: разность * 10000 -> i64.
(fn argmax8 ((logits ptr)) i64
  (let (best i64) 0)
  (let (c i64) 1)
  (while (i64.lt c 8)
    (let (diff f32)
         (f32.sub (load.f32 logits (i64.mul c 4))
                  (load.f32 logits (i64.mul best 4))))
    (let (scaled i64) (f32.to_i64 (f32.mul diff (i64.to_f32 10000))))
    (if (i64.gt scaled 0) (set best c))
    (set c (i64.add c 1)))
  (ret best))

(fn max_logit8 ((logits ptr)) f32
  (let (best f32) (load.f32 logits 0))
  (let (c i64) 1)
  (while (i64.lt c 8)
    (let (cur f32) (load.f32 logits (i64.mul c 4)))
    (let (scaled i64)
         (f32.to_i64 (f32.mul (f32.sub cur best) (i64.to_f32 10000))))
    (if (i64.gt scaled 0) (set best cur))
    (set c (i64.add c 1)))
  (ret best))

;; Поток: атомарно занимает слот 0..3, гоняет 250 000 инференсов на своём
;; блоке активаций, пишет checksum и поднимает флаг futex.
(fn mlp_worker ((base ptr)) void
  (let (slot i64) (atomic.add_i64 base 18976 1))
  (let (act ptr) (ptr.add base (i64.add 19456 (i64.mul slot 512))))
  (let (logits ptr) (ptr.add act 256))
  (let (meta ptr) (ptr.add base (i64.add 19008 (i64.mul slot 16))))
  (let (i i64) 0)
  (let (checksum i64) 0)
  (while (i64.lt i 250000)
    (call forward base act)
    (set checksum (i64.add checksum (call argmax8 logits)))
    (set i (i64.add i 1)))
  (store.i64 meta 8 checksum)
  (atomic.store_i64 meta 0 1)
  (let (w i64) (sys.futex_wake meta 1))
  (ret))

;; Демо: один инференс на главной диагонали.
(fn run_demo ((model ptr)) void
  (call init_weights model)
  (call fill_input (ptr.add model 18720) 2)
  (print.str "SandyLang MLP 64 -> 64 -> 8\n")
  (print.str "input: main diagonal (class 2)\n")
  (call forward model (ptr.add model 19456))
  (let (logits ptr) (ptr.add model 19712))
  (let (cls i64) (call argmax8 logits))
  (let (mx f32) (call max_logit8 logits))
  (print.str "predicted class: ")
  (print.i64 cls)
  (print.str "max logit: ")
  (print.f64 (f32.to_f64 mx))
  (ret))

;; Четыре потока-воркера, у каждого свой стек; base общий read-only.
(fn spawn_workers ((model ptr)) void
  (let (stacks ptr) (alloc_aligned 262144 64))
  (let (t i64) 0)
  (let (top ptr) (ptr.add stacks 65536))
  (while (i64.lt t 4)
    (thread.spawn mlp_worker top model)
    (set top (ptr.add top 65536))
    (set t (i64.add t 1)))
  (ret))

;; Стресс-бенчмарк: 4 потока × 250 000 инференсов = 1 000 000.
(fn run_bench ((model ptr)) void
  (store.i64 model 18976 0)
  (let (c i64) 0)
  (while (i64.lt c 4)
    (store.i64 model (i64.add 19008 (i64.mul c 16)) 0)
    (set c (i64.add c 1)))

  (call spawn_workers model)

  (let (j i64) 0)
  (while (i64.lt j 4)
    (let (flagp ptr) (ptr.add model (i64.add 19008 (i64.mul j 16))))
    (let (seen i64) 0)
    (while (i64.eq seen 0)
      (let (v i64) (atomic.load_i64 flagp 0))
      (if (i64.eq v 1) (set seen 1) (else (let (w i64) (sys.futex_wait flagp 0)))))
    (set j (i64.add j 1)))

  (let (sum i64) 0)
  (let (k i64) 0)
  (while (i64.lt k 4)
    (set sum (i64.add sum (load.i64 (ptr.add model (i64.add 19016 (i64.mul k 16))) 0)))
    (set k (i64.add k 1)))

  (print.str "benchmark: 1000000 inferences (4 threads x 250000)\n")
  (print.str "sum of predicted classes (expect 2000000): ")
  (print.i64 sum)
  (ret))

(fn _start () void
  (let (model ptr) (alloc_aligned 21568 64))
  (call run_demo model)
  (call run_bench model)
  (sys.exit 0))
