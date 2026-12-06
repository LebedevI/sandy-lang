;; mlp_train.sl — обучение 64->64->8 с нуля: forward, MSE, backprop, mini-batch SGD.
;;
;; 8 классов паттернов 8x8 (горизонталь, вертикаль, обе диагонали, центр 4x4,
;; верхняя/нижняя рамки, шахматка). Вход во время обучения зашумляется (LCG,
;; 12.5% пикселей), причём доля шума линейно затухает к 0 к 500-й эпохе: так
;; сеть учится обобщать (шум в начале), а к концу точно ложится на чистые
;; паттерны — иначе MSE на контрольном наборе застревает около 0.01.
;; Шаг обучения тоже затухает: 0.08/32 -> 0.0064/32. Датасет бесконечный.
;;
;; Схема (4680 параметров f32): W1[64][64] в раскладке i->j (вход x выход),
;; W2[8][64] (выход x скрытый), B1[64], B2[8]. Индексный цикл — по входам,
;; поэтому всё считается по 8 значений за одну инструкцию vec8f без редукций
;; (кроме 8 скалярных y[k]).
;;
;; Mini-batch 32 = 4 потока x 8 примеров, у каждого свой блок градиентов
;; (dW1 16 КБ, dW2 2 КБ, db1/db2) — 19 КБ, целиком в кэше ядра, без false
;; sharing. Барьер эпохи — futex. После барьера главный поток суммирует
;; 4 градиента векторами и делает W -= lr/32 * сумма.
;;
;; Раскладка общей памяти (base):
;;   W1     = 0
;;   B1     = 16384
;;   W2     = 16640
;;   B2     = 18688
;;   PAT    = 18720
;;   X      = 20768
;;   T      = 21024
;;   GW1    = 21056
;;   GB1    = 37440
;;   GW2    = 37696
;;   GB2    = 39744
;;   EZ1    = 39776
;;   EH1    = 40032
;;   EY     = 40288
;;   RMASK  = 40320
;;   RNGS   = 40832
;;   EPOCH  = 40960
;;   DONE   = 40968
;;   DESC   = 40992
;;   HEAD   = 41280
;; Поток tid: base + {HEAD} + tid*{TSTRIDE}:
;;   dW1_local 0 (16384), db1_local 16384, dW2_local 16640, db2_local 18688,
;;   x 18720, t 18976, z1 19008, h1 19264, y 19520, d2 19552, g 19584,
;;   d1 19840, скретч 20096, состояние ГПСЧ 20608, вершина стека 28928.

;; ---------- ГПСЧ: LCG по модулю 2^63 (в языке нет xor и сдвигов) ----------
(fn lcg ((sp ptr)) i64
  (let (s i64) (load.i64 sp 0))
  (let (m i64) (i64.mul s 6364136223846793005))
  (let (a i64) (i64.add m 1442695040888963407))
  (let (r i64) (i64.rem a 9223372036854775807))
  ;; rem сохраняет знак делимого, а состояние должно быть неотрицательным
  (if (i64.lt r 0) (set r (i64.sub 0 r)) (else (set r r)))
  (store.i64 sp 0 r)
  (ret r))

;; равномерное [0,1): состояние < 2^63, старшие 23 бита дают r < 2^23,
;; поэтому делим ровно на 2^23 (делить на 2^24 — значит получить [0,0.5))
(fn rand01 ((sp ptr)) f32
  (let (s i64) (call lcg sp))
  (let (r i64) (i64.div s 1099511627776))
  (ret (f32.div (i64.to_f32 r) (i64.to_f32 8388608))))

;; ---------- печать без перевода строки (print.i64 дописывает новую строку) ----------
;; pnum: десятичное i64 в буфер p[0..32], затем один sys.write
(fn pnum ((p ptr) (v i64)) void
  (let (i i64) 32)
  (let (x i64) v)
  (while (i64.gt x 0)
    (set i (i64.sub i 1))
    (store.u8 p i (i64.add 48 (i64.rem x 10)))
    (set x (i64.div x 10)))
  (let (z i64) (i64.eq v 0))
  (if (i64.eq z 1) (set i 31) (else (set i i)))
  (if (i64.eq z 1) (store.u8 p 31 48) (else (set i i)))
  (sys.write 1 (ptr.add p i) (i64.sub 32 i))
  (ret))

;; pfx: f32 как «целая.6 знаков» — цифры пишутся в p[64..71]
(fn pfx ((p ptr) (v f32)) void
  (let (s i64) (f32.to_i64 (f32.mul v (i64.to_f32 1000000))))
  (call pnum p (i64.div s 1000000))
  (let (fr i64) (i64.rem s 1000000))
  (let (d i64) 100000)
  (let (k i64) 0)
  (store.u8 p 64 46)
  (while (i64.lt k 6)
    (store.u8 p (i64.add 65 k) (i64.add 48 (i64.div fr d)))
    (set fr (i64.rem fr d))
    (set d (i64.div d 10))
    (set k (i64.add k 1)))
  (sys.write 1 (ptr.add p 64) 7)
  (ret))

;; обнуление блока памяти векторами (bytes кратно 32)
(fn zero_f ((dst ptr) (bytes i64)) void
  (let (z vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (o i64) 0)
  (while (i64.lt o bytes)
    (avx.store_ps dst o z)
    (set o (i64.add o 32)))
  (ret))

;; равномерное [-0.15, 0.15)
(fn fill_uniform ((dst ptr) (n i64) (sp ptr)) void
  (let (lo f32) (f64.to_f32 -0.15))
  (let (w f32) (f64.to_f32 0.3))
  (let (i i64) 0)
  (while (i64.lt i n)
    (let (u f32) (call rand01 sp))
    (store.f32 dst (i64.mul i 4) (f32.add lo (f32.mul u w)))
    (set i (i64.add i 1)))
  (ret))

;; построчные маски -> матрица 8x8 из f32 (0.0 / 1.0)
(fn fill_pat ((dst ptr) (src ptr)) void
  (let (one f32) (i64.to_f32 1))
  (let (zero f32) (i64.to_f32 0))
  (let (r i64) 0)
  (while (i64.lt r 8)
    (let (rm i64) (load.i64 src (i64.mul r 8)))
    (let (pw i64) 1)
    (let (c i64) 0)
    (while (i64.lt c 8)
      (let (bit i64) (i64.rem (i64.div rm pw) 2))
      (let (o i64) (i64.mul (i64.add (i64.mul r 8) c) 4))
      (if (i64.eq bit 1) (store.f32 dst o one) (else (store.f32 dst o zero)))
      (set pw (i64.mul pw 2))
      (set c (i64.add c 1)))
    (set r (i64.add r 1)))
  (ret))

;; копия чистого паттерна класса c в x, one-hot в t
(fn copy_pat ((base ptr) (x ptr) (t ptr) (c i64)) void
  (let (src ptr) (ptr.add base (i64.add 18720 (i64.mul c 256))))
  (let (i i64) 0)
  (while (i64.lt i 64)
    (store.f32 x (i64.mul i 4) (load.f32 src (i64.mul i 4)))
    (set i (i64.add i 1)))
  (let (k i64) 0)
  (while (i64.lt k 8)
    (let (v f32) (i64.to_f32 0))
    (if (i64.eq k c) (set v (i64.to_f32 1)) (else (set v v)))
    (store.f32 t (i64.mul k 4) v)
    (set k (i64.add k 1)))
  (ret))

;; зашумлённый пример: класс = sidx % 8, шум 12.5% пикселей
(fn gen_sample ((base ptr) (tp ptr) (sp ptr) (sidx i64)) void
  (let (cls i64) (i64.rem sidx 8))
  (let (x ptr) (ptr.add tp 18720))
  (let (t ptr) (ptr.add tp 18976))
  (call copy_pat base x t cls)
  (let (src ptr) (ptr.add base (i64.add 18720 (i64.mul cls 256))))
  (let (i i64) 0)
  (while (i64.lt i 64)
    (let (b f32) (load.f32 src (i64.mul i 4)))
    (let (r f32) (call rand01 sp))
    ;; r < 0.125  <=>  trunc(r*8) == 0
    (if (i64.eq (f32.to_i64 (f32.mul r (load.f32 base 40952))) 0)
        (set b (f32.sub (i64.to_f32 1) b))
        (else (set b b)))
    (store.f32 x (i64.mul i 4) b)
    (set i (i64.add i 1)))
  (ret))

;; ---------- прямой проход ----------
;; z1[jb] = B1 + sum_i x[i]*W1[i][jb];  h1 = relu(z1);  y[k] = B2[k] + sum_j W2[k][j]*h1[j]
(fn forward ((base ptr) (x ptr) (z1 ptr) (h1 ptr) (y ptr)) void
  (let (jb i64) 0)
  (while (i64.lt jb 8)
    (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (i i64) 0)
    (while (i64.lt i 64)
      (let (off i64) (i64.add (i64.mul i 256) (i64.mul jb 32)))
      (let (xv vec8f) (avx.broadcast_ss (load.f32 x (i64.mul i 4))))
      (set acc (avx.add_ps acc (avx.mul_ps xv (avx.load_ps base off))))
      (set i (i64.add i 1)))
    (set acc (avx.add_ps acc (avx.load_ps base (i64.add 16384 (i64.mul jb 32)))))
    (avx.store_ps z1 (i64.mul jb 32) acc)
    (avx.store_ps h1 (i64.mul jb 32) (avx.max_ps acc (avx.broadcast_ss (i64.to_f32 0))))
    (set jb (i64.add jb 1)))
  (let (k i64) 0)
  (while (i64.lt k 8)
    (let (acc2 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (j i64) 0)
    (while (i64.lt j 64)
      (let (off2 i64) (i64.add (i64.mul k 256) (i64.mul j 4)))
      (set acc2 (avx.add_ps acc2 (avx.mul_ps (avx.load_ps base (i64.add 16640 off2)) (avx.load_ps h1 (i64.mul j 4)))))
      (set j (i64.add j 8)))
    (let (s f32) (avx.reduce_add_ps acc2))
    (store.f32 y (i64.mul k 4) (f32.add (load.f32 base (i64.add 18688 (i64.mul k 4))) s))
    (set k (i64.add k 1)))
  (ret))

;; ---------- обратное распространение ----------
;; Каждый шаг — своя функция, и в каждой ОДИН указатель (tp): остальные адреса
;; считаются как tp + литеральное смещение. Иначе 6-8 живых указателей + индексы
;; выедают целочисленный пул (9 регистров) и кодоген падает с «исчерпан пул».

;; шаг 1: d2 = y - t, db2 += d2, dW2[k] += d2[k]*h1
(fn back_out ((tp ptr)) void
  (let (k i64) 0)
  (while (i64.lt k 8)
    (let (dv f32) (f32.sub (load.f32 tp (i64.add 19520 (i64.mul k 4)))
                           (load.f32 tp (i64.add 18976 (i64.mul k 4)))))
    (store.f32 tp (i64.add 19552 (i64.mul k 4)) dv)
    (store.f32 tp (i64.add 18688 (i64.mul k 4))
                 (f32.add (load.f32 tp (i64.add 18688 (i64.mul k 4))) dv))
    (set k (i64.add k 1)))
  (let (kk i64) 0)
  (while (i64.lt kk 8)
    (let (db vec8f) (avx.broadcast_ss (load.f32 tp (i64.add 19552 (i64.mul kk 4)))))
    (let (row i64) (i64.mul kk 256))
    (let (jb i64) 0)
    (while (i64.lt jb 8)
      (let (o i64) (i64.add row (i64.mul jb 32)))
      (let (hv vec8f) (avx.load_ps tp (i64.add 19264 (i64.mul jb 32))))
      (let (acc vec8f) (avx.mul_ps db hv))
      (avx.store_ps tp (i64.add 16640 o) (avx.add_ps (avx.load_ps tp (i64.add 16640 o)) acc))
      (set jb (i64.add jb 1)))
    (set kk (i64.add kk 1)))
  (ret))

;; шаг 2: g = W2^T d2
(fn back_g ((base ptr) (tp ptr)) void
  (let (jb i64) 0)
  (while (i64.lt jb 8)
    (let (acc vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (k i64) 0)
    (while (i64.lt k 8)
      (let (off i64) (i64.add (i64.mul k 256) (i64.mul jb 32)))
      (let (dbv vec8f) (avx.broadcast_ss (load.f32 tp (i64.add 19552 (i64.mul k 4)))))
      (set acc (avx.add_ps acc (avx.mul_ps dbv (avx.load_ps base (i64.add 16640 off)))))
      (set k (i64.add k 1)))
    (avx.store_ps tp (i64.add 19584 (i64.mul jb 32)) acc)
    (set jb (i64.add jb 1)))
  (ret))

;; шаг 3: d1 = g * (z1 > 0), db1 += d1
(fn back_d1 ((tp ptr)) void
  (let (jb i64) 0)
  (while (i64.lt jb 8)
    (let (o i64) (i64.mul jb 32))
    (let (zv vec8f) (avx.load_ps tp (i64.add 19008 o)))
    (let (mask vec8f) (avx.cmp_gt_ps zv (avx.broadcast_ss (i64.to_f32 0))))
    (let (dvec vec8f) (avx.and_ps (avx.load_ps tp (i64.add 19584 o)) mask))
    (avx.store_ps tp (i64.add 19840 o) dvec)
    (avx.store_ps tp (i64.add 16384 o) (avx.add_ps (avx.load_ps tp (i64.add 16384 o)) dvec))
    (set jb (i64.add jb 1)))
  (ret))

;; шаг 4: dW1[i] += x[i] * d1
(fn back_in ((tp ptr)) void
  (let (i i64) 0)
  (while (i64.lt i 64)
    (let (xv vec8f) (avx.broadcast_ss (load.f32 tp (i64.add 18720 (i64.mul i 4)))))
    (let (row i64) (i64.mul i 256))
    (let (jb i64) 0)
    (while (i64.lt jb 8)
      (let (o i64) (i64.add row (i64.mul jb 32)))
      (let (dvec vec8f) (avx.load_ps tp (i64.add 19840 (i64.mul jb 32))))
      (let (p vec8f) (avx.mul_ps xv dvec))
      (avx.store_ps tp o (avx.add_ps (avx.load_ps tp o) p))
      (set jb (i64.add jb 1)))
    (set i (i64.add i 1)))
  (ret))

(fn backward ((base ptr) (tp ptr)) void
  (call back_out tp)
  (call back_g base tp)
  (call back_d1 tp)
  (call back_in tp)
  (ret))

;; ---------- суммирование градиентов 4 потоков и шаг SGD ----------
;; dst[o] -= lv * (g0[o]+g1[o]+g2[o]+g3[o])
(fn sgd_blk ((base ptr) (dst_off i64) (grad_off i64) (n i64) (lv vec8f)) void
  (let (p0 ptr) (ptr.add base (i64.add 41280 grad_off)))
  (let (p1 ptr) (ptr.add base (i64.add 74048 grad_off)))
  (let (p2 ptr) (ptr.add base (i64.add 106816 grad_off)))
  (let (p3 ptr) (ptr.add base (i64.add 139584 grad_off)))
  (let (dp ptr) (ptr.add base dst_off))
  (let (o i64) 0)
  (while (i64.lt o n)
    (let (s0 vec8f) (avx.add_ps (avx.load_ps p0 o) (avx.load_ps p1 o)))
    (let (s1 vec8f) (avx.add_ps (avx.load_ps p2 o) (avx.load_ps p3 o)))
    (let (sum vec8f) (avx.add_ps s0 s1))
    (avx.store_ps dp o (avx.sub_ps (avx.load_ps dp o) (avx.mul_ps sum lv)))
    (set o (i64.add o 32)))
  (ret))

(fn sgd_update ((base ptr) (lr f32)) void
  (let (lv vec8f) (avx.broadcast_ss lr))
  (call sgd_blk base 0 0 16384 lv)
  (call sgd_blk base 16384 16384 256 lv)
  (call sgd_blk base 16640 16640 2048 lv)
  (call sgd_blk base 18688 18688 32 lv)
  (ret))

;; ---------- поток: ждёт номер эпохи, считает 8 примеров, звонит в барьер ----------
(fn do_epoch ((base ptr) (tp ptr) (tid i64) (ep i64) (rsp ptr)) void
  (call zero_f tp 16384)
  (call zero_f (ptr.add tp 16384) 256)
  (call zero_f (ptr.add tp 16640) 2048)
  (call zero_f (ptr.add tp 18688) 32)
  (let (x ptr) (ptr.add tp 18720))
  (let (z1 ptr) (ptr.add tp 19008))
  (let (h1 ptr) (ptr.add tp 19264))
  (let (y ptr) (ptr.add tp 19520))
  (let (k i64) 0)
  (while (i64.lt k 8)
    (let (sidx i64) (i64.add (i64.mul tid 8) k))
    (let (mix i64) (i64.add (i64.mul (i64.add (i64.mul ep 32) sidx) 2654435761) 12345))
    (store.i64 rsp 0 mix)
    (let (w1 i64) (call lcg rsp))
    (let (w2 i64) (call lcg rsp))
    (call gen_sample base tp rsp sidx)
    (call forward base x z1 h1 y)
    (call backward base tp)
    (set k (i64.add k 1)))
  (let (old i64) (atomic.add_i64 base 40968 1))
  (sys.futex_wake (ptr.add base 40968) 1)
  (ret))

(fn worker ((dp ptr)) void
  (let (tid i64) (load.i64 dp 0))
  (let (back i64) (i64.sub 0 (i64.add 40992 (i64.mul tid 64))))
  (let (base ptr) (ptr.add dp back))
  (let (tp ptr) (ptr.add base (i64.add 41280 (i64.mul tid 32768))))
  (let (rsp ptr) (ptr.add tp 20608))
  (let (seen i64) -1)
  (let (run i64) 1)
  (while (i64.eq run 1)
    (let (ep i64) (atomic.load_i64 base 40960))
    (while (i64.eq ep seen)
      (sys.futex_wait (ptr.add base 40960) ep)
      (set ep (atomic.load_i64 base 40960)))
    (if (i64.lt ep 0)
        (set run 0)
        (else (call do_epoch base tp tid ep rsp)))
    (set seen ep))
  (ret))

(fn wait_done ((base ptr)) void
  (let (go i64) 1)
  (while (i64.eq go 1)
    (let (d i64) (atomic.load_i64 base 40968))
    (if (i64.ge d 4)
        (set go 0)
        (else (sys.futex_wait (ptr.add base 40968) d))))
  (atomic.store_i64 base 40968 0)
  (ret))

;; ---------- контроль на чистых паттернах всех 8 классов ----------
(fn eval_print ((base ptr) (ep i64)) void
  (let (x ptr) (ptr.add base 20768))
  (let (t ptr) (ptr.add base 21024))
  (let (z1 ptr) (ptr.add base 39776))
  (let (h1 ptr) (ptr.add base 40032))
  (let (y ptr) (ptr.add base 40288))
  (let (tl f32) (i64.to_f32 0))
  (let (ok i64) 0)
  (let (c i64) 0)
  (while (i64.lt c 8)
    (call copy_pat base x t c)
    (call forward base x z1 h1 y)
    (let (best i64) 0)
    (let (bv f32) (load.f32 y 0))
    (let (k i64) 0)
    (while (i64.lt k 8)
      (let (dv f32) (f32.sub (load.f32 y (i64.mul k 4)) (load.f32 t (i64.mul k 4))))
      (set tl (f32.add tl (f32.mul dv dv)))
      ;; y[k] > bv  <=>  trunc((y[k]-bv)*1e6) > 0; сравнивать с текущим максимумом
      (let (yk f32) (load.f32 y (i64.mul k 4)))
      (let (gt i64) (i64.gt (f32.to_i64 (f32.mul (f32.sub yk bv) (i64.to_f32 1000000))) 0))
      (if (i64.eq gt 1) (set best k) (else (set best best)))
      (if (i64.eq gt 1) (set bv yk) (else (set bv bv)))
      (set k (i64.add k 1)))
    (if (i64.eq best c) (set ok (i64.add ok 1)) (else (set ok ok)))
    (set c (i64.add c 1)))
  (let (ml f32) (f32.mul tl (f64.to_f32 0.0625)))
  (let (pm i64) (i64.mul ok 125))
  (let (nb ptr) (ptr.add base 40840))
  (print.str "Epoch ")
  (call pnum nb ep)
  (print.str "  loss = ")
  (call pfx nb ml)
  (print.str "  accuracy = ")
  (call pnum nb (i64.div pm 10))
  (sys.write 1 "." 1)
  (call pnum nb (i64.rem pm 10))
  (print.str "%  (")
  (call pnum nb ok)
  (print.str "/8)
")
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 172800 64))
  (let (rsp ptr) (ptr.add base 40832))
  (store.i64 rsp 0 88172645463325252)
  (call fill_uniform base 4096 rsp)
  (call fill_uniform (ptr.add base 16640) 512 rsp)
  (call zero_f (ptr.add base 16384) 256)
  (call zero_f (ptr.add base 18688) 32)
  ;; построчные маски 8 паттернов (8 строк по 8 бит)
  ;; горизонталь (строка 3)
  (store.i64 base 40320 0)
  (store.i64 base 40328 0)
  (store.i64 base 40336 0)
  (store.i64 base 40344 255)
  (store.i64 base 40352 0)
  (store.i64 base 40360 0)
  (store.i64 base 40368 0)
  (store.i64 base 40376 0)
  ;; вертикаль (столбец 3)
  (store.i64 base 40384 8)
  (store.i64 base 40392 8)
  (store.i64 base 40400 8)
  (store.i64 base 40408 8)
  (store.i64 base 40416 8)
  (store.i64 base 40424 8)
  (store.i64 base 40432 8)
  (store.i64 base 40440 8)
  ;; главная диагональ
  (store.i64 base 40448 1)
  (store.i64 base 40456 2)
  (store.i64 base 40464 4)
  (store.i64 base 40472 8)
  (store.i64 base 40480 16)
  (store.i64 base 40488 32)
  (store.i64 base 40496 64)
  (store.i64 base 40504 128)
  ;; побочная диагональ
  (store.i64 base 40512 128)
  (store.i64 base 40520 64)
  (store.i64 base 40528 32)
  (store.i64 base 40536 16)
  (store.i64 base 40544 8)
  (store.i64 base 40552 4)
  (store.i64 base 40560 2)
  (store.i64 base 40568 1)
  ;; центр 4x4
  (store.i64 base 40576 0)
  (store.i64 base 40584 0)
  (store.i64 base 40592 60)
  (store.i64 base 40600 60)
  (store.i64 base 40608 60)
  (store.i64 base 40616 60)
  (store.i64 base 40624 0)
  (store.i64 base 40632 0)
  ;; верхняя рамка (строка 0)
  (store.i64 base 40640 255)
  (store.i64 base 40648 0)
  (store.i64 base 40656 0)
  (store.i64 base 40664 0)
  (store.i64 base 40672 0)
  (store.i64 base 40680 0)
  (store.i64 base 40688 0)
  (store.i64 base 40696 0)
  ;; нижняя рамка (строка 7)
  (store.i64 base 40704 0)
  (store.i64 base 40712 0)
  (store.i64 base 40720 0)
  (store.i64 base 40728 0)
  (store.i64 base 40736 0)
  (store.i64 base 40744 0)
  (store.i64 base 40752 0)
  (store.i64 base 40760 255)
  ;; шахматка
  (store.i64 base 40768 85)
  (store.i64 base 40776 170)
  (store.i64 base 40784 85)
  (store.i64 base 40792 170)
  (store.i64 base 40800 85)
  (store.i64 base 40808 170)
  (store.i64 base 40816 85)
  (store.i64 base 40824 170)
  ;; PAT[c*64 + i] = bit i построчной маски
  (let (c i64) 0)
  (while (i64.lt c 8)
    (call fill_pat (ptr.add base (i64.add 18720 (i64.mul c 256))) (ptr.add base (i64.add 40320 (i64.mul c 64))))
    (set c (i64.add c 1)))
  (atomic.store_i64 base 40960 -1)
  (atomic.store_i64 base 40968 0)
  ;; 4 воркера
  (let (t i64) 0)
  (while (i64.lt t 4)
    (store.i64 base (i64.add 40992 (i64.mul t 64)) t)
    (let (tp ptr) (ptr.add base (i64.add 41280 (i64.mul t 32768))))
    (let (stop ptr) (ptr.add tp 28928))
    (let (dp ptr) (ptr.add base (i64.add 40992 (i64.mul t 64))))
    (thread.spawn worker stop dp)
    (set t (i64.add t 1)))
  (print.str "MLP 64->64->8, backprop + mini-batch SGD, 4 threads\n")
  (print.str "batch = 32 samples (8 per thread), lr = 0.08 / 32\n")
  (store.f32 base 40952 (i64.to_f32 8))
  (call eval_print base 0)
  (let (e i64) 1)
  (while (i64.le e 500)
    ;; порог шума K = 8*500/(500-e): p = 1/K падает с 12.5% до 0
    (let (den f32) (f32.sub (i64.to_f32 500) (i64.to_f32 e)))
    (let (kn f32) (f32.div (i64.to_f32 4000) den))
    (store.f32 base 40952 kn)
    (atomic.store_i64 base 40960 e)
    (sys.futex_wake (ptr.add base 40960) 4)
    (call wait_done base)
    ;; lr линейно падает 0.0025 -> 0.0002
    (let (frac f32) (f32.sub (i64.to_f32 1) (f32.mul (i64.to_f32 e) (f64.to_f32 0.002))))
    (let (lr f32) (f32.add (f32.mul (f64.to_f32 0.0025) frac) (f64.to_f32 0.0002)))
    (call sgd_update base lr)
    (if (i64.eq (i64.rem e 100) 0)
        (call eval_print base e)
        (else (set e e)))
    (set e (i64.add e 1)))
  (atomic.store_i64 base 40960 -1)
  (sys.futex_wake (ptr.add base 40960) 4)
  (print.str "training done: 16000 samples\n")
  (sys.exit 0))
