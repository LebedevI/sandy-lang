;; synth.sl — многоголосный векторный аудиосинтезатор: 16 секунд стерео
;; (120 BPM, ля-минор Am–F–C–G) в WAV 48 кГц / 16 бит / 2 канала.
;;
;;   ./synth [путь]     -> по умолчанию projects/synth/track.wav
;;
;; Звук считается по 8 стерео-сэмплов за итерацию (vec8f). Фазы голосов
;; хранятся скаляром, а на блок из 8 сэмплов раскладываются в вектор:
;;   pk = p + [0..7]*d;  r = round(pk) через магическое 2^23;
;;   frac = pk - r  ∈ [-0.5, 0.5]  — фаза в долях периода.
;; Дальше: пила = 2*frac, синус = полином Тейлора до x^13 на [-π, π]
;; (макс. ошибка 2.1e-5 ≈ -93 дБ, сверено с math.sin).
;;
;; Партии:
;;   1) бас: пила + суб-синус, затухание на каждой доле;
;;   2) пэд: 3 ноты аккорда x 2 расстроенные пилы (f и f*1.006): левый канал
;;      берёт одну расстройку, правый другую (стерео-хорус); общий
;;      однополюсный ФНЧ, частота среза качается LFO 0.25 Гц (600..2000 Гц);
;;   3) бочка: синус со свипом 150 -> 45 Гц, экспоненциальное затухание;
;;   4) хай-хэт: белый шум Xorshift64 с огибающей ~40 мс на слабых долях.
;; Мастеринг: стерео-дилей 18 000 сэмплов (3/8 доли) с перекрёстной обратной
;; связью, лимитер avx.max_ps/avx.min_ps в [-0.95, 0.95], квантование в i16.
;;
;; Раскладка base (alloc 3 221 504):
;;   0        заголовок WAV (44 байта; дальше нули до 64)
;;   64       PCM 3 072 000 байт = 768 000 стерео-фреймов × 4 байта
;;   3072064  скретч 512 байт: lane[8] (0) | A 32 | B 64 | PL 96 | PR 128 |
;;            K 160 | N 192 | LB 224 | RB 256 | NOISE8 288 | padLP 320 |
;;            padRP 352 | L 384 | R 416 | таблица нот пэда 448 (12 × f32)
;;   3076160  состояние 144 132 байта, с +132 — кольцо дилея (18 000 × 8)

;; смещения состояния
;;   +0 бас | +4 суб | +8 бочка | +12 фазы пэда[6] | +36 инкременты пэда[6]
;;   +60 env_bass | +64 env_kick | +68 env_hat | +72 lpfL | +76 lpfR
;;   +80 lfo_s | +84 lfo_c | +88 kick_f | +92 inc_bass | +96 inc_sub
;;   +100 frame(i64) | +108 pos(i64) | +116 rng(i64) | +124 peak(i64)
;;   +132 кольцо дилея

(fn _start () void
  (let (base ptr) (alloc_aligned 3221504 64))
  (let (t0 i64) (time.now_ns))
  (call init base)
  (let (b i64) 0)
  (while (i64.lt b 32)
    (call setup_beat base b)
    (let (k i64) 0)
    (while (i64.lt k 3000)
      (if (i64.eq k 1500) (call hat_hit base) (else (set k k)))
      (call block base (ptr.add base 3072064))
      (set k (i64.add k 1)))
    (set b (i64.add b 1)))
  (let (t1 i64) (time.now_ns))
  (call stats base)
  (call save base (i64.sub t1 t0))
  (sys.exit 0))

;; ---------- вывод ----------
(fn strlen0 ((p ptr)) i64
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (ret n))

;; строка с переводом строки (print.str требует литерал, а путь — нет)
(fn prints ((p ptr)) void
  (sys.write 1 p (call strlen0 p))
  (sys.write 1 "\n" 1)
  (ret))

;; целое без перевода строки; nl = 1 — дописать \n
(fn pnum ((p ptr) (v i64) (nl i64)) void
  (let (neg i64) (i64.lt v 0))
  (let (x i64) v)
  (if (i64.eq neg 1) (set x (i64.sub 0 x)) (else (set x x)))
  (let (i i64) 32)
  (while (i64.gt x 0)
    (set i (i64.sub i 1))
    (store.u8 p i (i64.add 48 (i64.rem x 10)))
    (set x (i64.div x 10)))
  (let (z i64) (i64.eq v 0))
  (if (i64.eq z 1) (set i 31) (else (set i i)))
  (if (i64.eq z 1) (store.u8 p 31 48) (else (set i i)))
  (if (i64.eq neg 1) (set i (i64.sub i 1)) (else (set i i)))
  (if (i64.eq neg 1) (store.u8 p i 45) (else (set i i)))
  (if (i64.eq nl 1) (store.u8 p 32 10) (else (store.u8 p 32 32)))
  (sys.write 1 (ptr.add p i) (i64.add (i64.sub 32 i) 1))
  (ret))

;; ---------- полиномиальный синус (Тейлор до x^13, |x| <= π) ----------
(fn poly_sin ((x vec8f)) vec8f
  (let (x2 vec8f) (avx.mul_ps x x))
  (let (c vec8f) (avx.broadcast_ss (f64.to_f32 0.000000000160590439)))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 -0.000000025052108))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 0.000002755731922))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 -0.000198412698413))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 0.008333333333333))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (f64.to_f32 -0.166666666666667))))
  (set c (avx.add_ps (avx.mul_ps c x2) (avx.broadcast_ss (i64.to_f32 1))))
  (ret (avx.mul_ps x c)))

;; ---------- фазы 8 подряд идущих сэмплов -> out (в долях периода) ----------
(fn phases ((scr ptr) (base ptr) (phoff i64) (d f32) (out ptr)) void
  (let (p f32) (load.f32 base phoff))
  (let (pk vec8f)
       (avx.add_ps (avx.broadcast_ss p)
                   (avx.mul_ps (avx.load_ps scr 0) (avx.broadcast_ss d))))
  ;; round(pk) = (pk + 2^23) - 2^23 — округление до целого без ветвлений
  (let (big vec8f) (avx.broadcast_ss (f64.to_f32 8388608.0)))
  (let (rnd vec8f) (avx.sub_ps (avx.add_ps pk big) big))
  (avx.store_ps out 0 (avx.sub_ps pk rnd))
  ;; Сдвиг фазы на блок. Обёртка строго в [0, 1): у f32 всего 24 бита мантиссы,
  ;; и при фазе ~300 периодов приращение 0.0009 теряет проценты точности —
  ;; к 5-му такту бас уезжает по высоте. d < 0.005, поэтому 8d < 0.04 и
  ;; одного вычитания всегда достаточно.
  (let (pn f32) (f32.add p (f32.mul d (f64.to_f32 8.0))))
  (if (i64.ge (f32.to_i64 pn) 1)
      (set pn (f32.sub pn (i64.to_f32 1)))
      (else (set pn pn)))
  (store.f32 base phoff pn)
  (ret))

(fn gen_saw ((scr ptr) (base ptr) (phoff i64) (d f32) (out ptr)) void
  (call phases scr base phoff d out)
  (avx.store_ps out 0
                (avx.mul_ps (avx.load_ps out 0) (avx.broadcast_ss (f64.to_f32 2.0))))
  (ret))

(fn gen_sin ((scr ptr) (base ptr) (phoff i64) (d f32) (out ptr)) void
  (call phases scr base phoff d out)
  (let (x vec8f)
       (avx.mul_ps (avx.load_ps out 0) (avx.broadcast_ss (f64.to_f32 6.283185307179586))))
  (avx.store_ps out 0 (call poly_sin x))
  (ret))

;; ---------- инициализация ----------
(fn init ((base ptr)) void
  (let (k i64) 0)
  (while (i64.lt k 8)
    (store.f32 base (i64.add 3072064 (i64.mul k 4)) (i64.to_f32 k))
    (set k (i64.add k 1)))
  (call fill_notes base)
  ;; всё состояние в ноль
  (let (j i64) 0)
  (while (i64.lt j 100)
    (store.f32 base (i64.add 3076160 (i64.mul j 4)) (i64.to_f32 0))
    (set j (i64.add j 1)))
  (store.f32 base 3076244 (i64.to_f32 1))     ; lfo_c = 1
  (store.f32 base 3076248 (f64.to_f32 150.0)) ; kick_f
  (store.i64 base 3076276 88172645463325252)  ; seed Xorshift64
  (call write_header base)
  (ret))

;; частоты пэда: Am (110, 130.81, 164.81) | F (87.31, 110, 130.81)
;;                C (130.81, 164.81, 196.0) | G (98.0, 123.47, 146.83)
(fn fill_notes ((base ptr)) void
  (store.f32 base 3072512 (f64.to_f32 110.0))
  (store.f32 base 3072516 (f64.to_f32 130.81))
  (store.f32 base 3072520 (f64.to_f32 164.81))
  (store.f32 base 3072524 (f64.to_f32 87.31))
  (store.f32 base 3072528 (f64.to_f32 110.0))
  (store.f32 base 3072532 (f64.to_f32 130.81))
  (store.f32 base 3072536 (f64.to_f32 130.81))
  (store.f32 base 3072540 (f64.to_f32 164.81))
  (store.f32 base 3072544 (f64.to_f32 196.0))
  (store.f32 base 3072548 (f64.to_f32 98.0))
  (store.f32 base 3072552 (f64.to_f32 123.47))
  (store.f32 base 3072556 (f64.to_f32 146.83))
  (ret))

(fn write_header ((base ptr)) void
  (store.u32 base 0 1179011410)      ; "RIFF"
  (store.u32 base 4 3072036)         ; 36 + DataSize
  (store.u32 base 8 1163280727)      ; "WAVE"
  (store.u32 base 12 544501094)      ; "fmt "
  (store.u32 base 16 16)             ; размер fmt-блока
  (store.u16 base 20 1)              ; AudioFormat = PCM
  (store.u16 base 22 2)              ; NumChannels = 2
  (store.u32 base 24 48000)          ; SampleRate
  (store.u32 base 28 192000)         ; ByteRate
  (store.u16 base 32 4)              ; BlockAlign
  (store.u16 base 34 16)             ; BitsPerSample
  (store.u32 base 36 1635017060)     ; "data"
  (store.u32 base 40 3072000)        ; DataSize
  (ret))

;; ---------- доля: аккорд, частоты, огибающие ----------
(fn setup_beat ((base ptr) (b i64)) void
  (let (ch i64) (i64.rem (i64.div b 4) 4))
  (call set_bass base ch)
  (call set_pad base ch)
  (store.f32 base 3076220 (i64.to_f32 1))
  (store.f32 base 3076224 (i64.to_f32 1))
  (store.f32 base 3076248 (f64.to_f32 150.0))
  (ret))

;; бас: A1 55 | F1 43.65 | C2 65.41 | G1 49.0
(fn set_bass ((base ptr) (ch i64)) void
  (let (f f32) (f64.to_f32 55.0))
  (if (i64.eq ch 1) (set f (f64.to_f32 43.65)) (else (set f f)))
  (if (i64.eq ch 2) (set f (f64.to_f32 65.41)) (else (set f f)))
  (if (i64.eq ch 3) (set f (f64.to_f32 49.0)) (else (set f f)))
  (let (d f32) (f32.div f (f64.to_f32 48000.0)))
  (store.f32 base 3076252 d)
  (store.f32 base 3076256 d)
  (ret))

(fn set_pad ((base ptr) (ch i64)) void
  (let (n i64) 0)
  (while (i64.lt n 3)
    (let (idx i64) (i64.add (i64.mul ch 3) n))
    (let (d f32) (f32.div (load.f32 base (i64.add 3072512 (i64.mul idx 4)))
                          (f64.to_f32 48000.0)))
    (store.f32 base (i64.add 3076196 (i64.mul n 8)) d)
    (store.f32 base (i64.add 3076200 (i64.mul n 8)) (f32.mul d (f64.to_f32 1.006)))
    (set n (i64.add n 1)))
  (ret))

(fn hat_hit ((base ptr)) void
  (store.f32 base 3076228 (i64.to_f32 1))
  (ret))

;; ---------- шум: 8 значений Xorshift64 -> scr+288 ----------
(fn noise8 ((base ptr) (scr ptr)) void
  (let (k i64) 0)
  (while (i64.lt k 8)
    (let (x i64) (load.i64 base 3076276))
    (set x (i64.xor x (i64.shl x 13)))
    (set x (i64.xor x (i64.shr x 7)))
    (set x (i64.xor x (i64.shl x 17)))
    (store.i64 base 3076276 x)
    (let (u i64) (i64.rem (i64.shr x 38) 2001))
    (store.f32 scr (i64.add 288 (i64.mul k 4))
                 (f32.sub (f32.mul (i64.to_f32 u) (f64.to_f32 0.001))
                          (f64.to_f32 1.0)))
    (set k (i64.add k 1)))
  (ret))

;; ---------- блок: 8 стерео-сэмплов ----------
(fn block ((base ptr) (scr ptr)) void
  (call gen_saw scr base 3076160 (load.f32 base 3076252) (ptr.add scr 32))
  (call gen_sin scr base 3076164 (load.f32 base 3076256) (ptr.add scr 64))
  (let (env vec8f) (avx.broadcast_ss (load.f32 base 3076220)))
  (let (bass vec8f)
       (avx.mul_ps (avx.add_ps (avx.mul_ps (avx.load_ps scr 32)
                                             (avx.broadcast_ss (f64.to_f32 0.22)))
                                (avx.mul_ps (avx.load_ps scr 64)
                                            (avx.broadcast_ss (f64.to_f32 0.26))))
                   env))
  (avx.store_ps scr 224 bass)
  (avx.store_ps scr 256 bass)
  (call pad_block base scr)
  (call kick_block base scr)
  (call hat_block base scr)
  (call mix_block base scr)
  (let (k i64) 0)
  (while (i64.lt k 8)
    (call one_frame base scr k)
    (set k (i64.add k 1)))
  ;; затухание огибающих за блок (8 сэмплов)
  (store.f32 base 3076220 (f32.mul (load.f32 base 3076220) (f64.to_f32 0.99893)))
  (store.f32 base 3076224 (f32.mul (load.f32 base 3076224) (f64.to_f32 0.99933)))
  (store.f32 base 3076228 (f32.mul (load.f32 base 3076228) (f64.to_f32 0.99584)))
  ;; свип бочки 150 -> 45 Гц
  (let (kf f32) (load.f32 base 3076248))
  (store.f32 base 3076248
             (f32.add (f64.to_f32 45.0)
                      (f32.mul (f32.sub kf (f64.to_f32 45.0)) (f64.to_f32 0.99584))))
  (ret))

;; пэд: сумма 3 нот × 2 расстроек, затем однополюсный ФНЧ с LFO
(fn pad_block ((base ptr) (scr ptr)) void
  (let (z vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps scr 96 z)
  (avx.store_ps scr 128 z)
  (let (n i64) 0)
  (while (i64.lt n 3)
    (call gen_saw scr base (i64.add 3076172 (i64.mul n 8))
          (load.f32 base (i64.add 3076196 (i64.mul n 8))) (ptr.add scr 160))
    (avx.store_ps scr 96 (avx.add_ps (avx.load_ps scr 96) (avx.load_ps scr 160)))
    (call gen_saw scr base (i64.add 3076176 (i64.mul n 8))
          (load.f32 base (i64.add 3076200 (i64.mul n 8))) (ptr.add scr 160))
    (avx.store_ps scr 128 (avx.add_ps (avx.load_ps scr 128) (avx.load_ps scr 160)))
    (set n (i64.add n 1)))
  (call lfo_step base)
  (let (ls f32) (load.f32 base 3076240))
  (let (fc f32) (f32.add (f64.to_f32 600.0)
                         (f32.mul (f32.add (f32.mul ls (f64.to_f32 0.5))
                                           (f64.to_f32 0.5))
                                  (f64.to_f32 1400.0))))
  (let (a f32) (f32.div (f32.mul fc (f64.to_f32 6.2831853)) (f64.to_f32 48000.0)))
  (if (i64.gt (f32.to_i64 (f32.mul a (f64.to_f32 1000.0))) 600)
      (set a (f64.to_f32 0.6))
      (else (set a a)))
  (call lpf8 base scr 96 320 3076232 a)
  (call lpf8 base scr 128 352 3076236 a)
  (ret))

;; LFO 0.25 Гц: квадратурный осциллятор (sin/cos через поворот на dφ)
(fn lfo_step ((base ptr)) void
  (let (ls f32) (load.f32 base 3076240))
  (let (lc f32) (load.f32 base 3076244))
  (let (cd f32) (f64.to_f32 0.99999962))
  (let (sd f32) (f64.to_f32 0.000261799))
  (store.f32 base 3076240 (f32.add (f32.mul ls cd) (f32.mul lc sd)))
  (store.f32 base 3076244 (f32.sub (f32.mul lc cd) (f32.mul ls sd)))
  (ret))

;; однополюсный ФНЧ на 8 сэмплов: y += a*(g*x - y)
(fn lpf8 ((base ptr) (scr ptr) (in_off i64) (out_off i64) (st i64) (a f32)) void
  (let (y f32) (load.f32 base st))
  (let (k i64) 0)
  (while (i64.lt k 8)
    (let (x f32) (f32.mul (load.f32 scr (i64.add in_off (i64.mul k 4)))
                          (f64.to_f32 0.09)))
    (set y (f32.add y (f32.mul a (f32.sub x y))))
    (store.f32 scr (i64.add out_off (i64.mul k 4)) y)
    (set k (i64.add k 1)))
  (store.f32 base st y)
  (ret))

(fn kick_block ((base ptr) (scr ptr)) void
  (call gen_sin scr base 3076168
        (f32.div (load.f32 base 3076248) (f64.to_f32 48000.0)) (ptr.add scr 160))
  (avx.store_ps scr 160
                (avx.mul_ps (avx.load_ps scr 160)
                            (avx.broadcast_ss (load.f32 base 3076224))))
  (ret))

(fn hat_block ((base ptr) (scr ptr)) void
  (call noise8 base scr)
  (avx.store_ps scr 192
                (avx.mul_ps (avx.mul_ps (avx.load_ps scr 288)
                                        (avx.broadcast_ss (load.f32 base 3076228)))
                            (avx.broadcast_ss (f64.to_f32 0.16))))
  (ret))

(fn mix_block ((base ptr) (scr ptr)) void
  (let (hat vec8f) (avx.load_ps scr 192))
  (let (kick vec8f) (avx.load_ps scr 160))
  (let (bass vec8f) (avx.load_ps scr 224))
  (let (l vec8f)
       (avx.add_ps (avx.add_ps bass (avx.add_ps (avx.load_ps scr 320) kick))
                   (avx.mul_ps hat (avx.broadcast_ss (f64.to_f32 0.42)))))
  (let (r vec8f)
       (avx.add_ps (avx.add_ps bass (avx.add_ps (avx.load_ps scr 352) kick))
                   (avx.mul_ps hat (avx.broadcast_ss (f64.to_f32 0.34)))))
  (let (lo vec8f) (avx.broadcast_ss (f64.to_f32 -0.95)))
  (let (hi vec8f) (avx.broadcast_ss (f64.to_f32 0.95)))
  (let (mg vec8f) (avx.broadcast_ss (f64.to_f32 0.50)))
  (avx.store_ps scr 384 (avx.min_ps (avx.max_ps (avx.mul_ps l mg) lo) hi))
  (avx.store_ps scr 416 (avx.min_ps (avx.max_ps (avx.mul_ps r mg) lo) hi))
  (ret))

;; ---------- мастеринг одного фрейма: дилей -> i16 ----------
(fn one_frame ((base ptr) (scr ptr) (k i64)) void
  (let (l f32) (load.f32 scr (i64.add 384 (i64.mul k 4))))
  (let (r f32) (load.f32 scr (i64.add 416 (i64.mul k 4))))
  (let (pos i64) (load.i64 base 3076268))
  (let (og i64) (i64.add 3076292 (i64.mul pos 8)))
  (let (dl f32) (load.f32 base og))
  (let (dr f32) (load.f32 base (i64.add og 4)))
  (let (l2 f32) (f32.add l (f32.mul dr (f64.to_f32 0.35))))
  (let (r2 f32) (f32.add r (f32.mul dl (f64.to_f32 0.33))))
  (store.f32 base og l2)
  (store.f32 base (i64.add og 4) r2)
  (let (fr i64) (load.i64 base 3076260))
  (call put_sample base fr l2 r2)
  (store.i64 base 3076260 (i64.add fr 1))
  (store.i64 base 3076268 (i64.rem (i64.add pos 1) 18000))
  (ret))

(fn put_sample ((base ptr) (fr i64) (l f32) (r f32)) void
  (let (a i64) (f32.to_i64 (f32.mul l (f64.to_f32 32000.0))))
  (if (i64.gt a 30400) (set a 30400) (else (set a a)))
  (if (i64.lt a -30400) (set a -30400) (else (set a a)))
  (if (i64.lt a 0) (set a (i64.add a 65536)) (else (set a a)))
  (store.u16 base (i64.add 64 (i64.mul fr 4)) a)
  (let (b i64) (f32.to_i64 (f32.mul r (f64.to_f32 32000.0))))
  (if (i64.gt b 30400) (set b 30400) (else (set b b)))
  (if (i64.lt b -30400) (set b -30400) (else (set b b)))
  (if (i64.lt b 0) (set b (i64.add b 65536)) (else (set b b)))
  (store.u16 base (i64.add 66 (i64.mul fr 4)) b)
  (ret))

;; ---------- статистика по готовому PCM ----------
(fn stats ((base ptr)) void
  (let (peak i64) 0)
  (let (sq f32) (i64.to_f32 0))
  (let (n i64) 0)
  (while (i64.lt n 768000)
    (let (a i64) (load.u16 base (i64.add 64 (i64.mul n 4))))
    (if (i64.gt a 32767) (set a (i64.sub a 65536)) (else (set a a)))
    (if (i64.gt (i64.mul a a) (i64.mul peak peak))
        (set peak (call iabs a))
        (else (set peak peak)))
    (set sq (f32.add sq (i64.to_f32 (i64.mul a a))))
    (let (b i64) (load.u16 base (i64.add 66 (i64.mul n 4))))
    (if (i64.gt b 32767) (set b (i64.sub b 65536)) (else (set b b)))
    (if (i64.gt (i64.mul b b) (i64.mul peak peak))
        (set peak (call iabs b))
        (else (set peak peak)))
    (set sq (f32.add sq (i64.to_f32 (i64.mul b b))))
    (set n (i64.add n 1)))
  (store.i64 base 3076284 peak)
  (print.str "peak: ")
  (print.i64 peak)
  (print.str "rms: ")
  (print.i64 (f32.to_i64 (call fsqrt (f32.div sq (f64.to_f32 1536000.0)))))
  (ret))

(fn iabs ((v i64)) i64
  (if (i64.lt v 0) (ret (i64.sub 0 v)) (else (ret v))))

;; sqrt через итерации Ньютона (аппаратного sqrt для скаляров нет)
(fn fsqrt ((v f32)) f32
  (if (i64.le (f32.to_i64 (f32.mul v (f64.to_f32 1024.0))) 0)
      (ret (i64.to_f32 0))
      (else (set v v)))
  (let (x f32) (f32.mul v (f64.to_f32 0.5)))
  (let (i i64) 0)
  (while (i64.lt i 25)
    (set x (f32.mul (f32.add x (f32.div v x)) (f64.to_f32 0.5)))
    (set i (i64.add i 1)))
  (ret x))

;; ---------- запись файла ----------
(fn save ((base ptr) (ns i64)) void
  (let (path ptr) (sys.argv 1))
  (if (i64.lt (sys.argc) 2)
      (set path "projects/synth/track.wav")
      (else (set path path)))
  (let (fd i64) (sys.open path 577 420))
  (if (i64.lt fd 0) (call die) (else (set fd fd)))
  (let (w1 i64) (sys.write fd base 44))
  (let (w2 i64) (sys.write fd (ptr.add base 64) 3072000))
  (let (c i64) (sys.close fd))
  (call report base ns)
  (ret))

(fn report ((base ptr) (ns i64)) void
  (let (us i64) (i64.div ns 1000))
  (print.str "synth: 16.000 s stereo @ 48000 Hz / 16 bit, 120 BPM, 32 beats\n")
  (print.str "synthesis_ms: ")
  (print.i64 (i64.div ns 1000000))
  (print.str "synthesis_us: ")
  (print.i64 us)
  (print.str "synthesis_ns: ")
  (print.i64 ns)
  (print.str "realtime_factor: ")
  (print.i64 (i64.div 16000000 us))
  (print.str "written_bytes: ")
  (print.i64 3072044)
  (ret))

(fn die () void
  (print.str "synth: cannot create track.wav")
  (sys.exit 1))
