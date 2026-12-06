;; raytracer.sl — пакетный трассировщик лучей (Whitted) на SandyLang / AVX vec8f.
;;
;; 1920x1080, 4 потока, пакет из 8 пикселей: origin/dir/color — векторы vec8f
;; (SoA, структура массивов), сферы и пол, теневые лучи, 3 отскока отражений,
;; блик Фонга, шахматный пол, градиентное небо, гамма через avx.sqrt_ps.
;;
;; Сцена: 3 сферы (хром reflect=0.85, рубин 0.35, изумруд 0.45), пол y=-1
;; с шахматкой (reflect=0.30), свет (4.0, 6.0, 3.0), камера (0, 1.7, 5.0)
;; с наклоном вниз (-0.30) и pinhole-проекцией dir = (u, v, -1.6).
;;
;; Раскладка общего буфера (6 226 432 байта, выравнивание 64):
;;   0    счётчик слотов i64    8..39 флаги готовности (4 x i64)
;;   64   константы сцены sp (256 байт)
;;   384  ramp [0..7]*lane_scale (8 x f32)
;;   448  изображение: 1080 строк по 5760 байт
;;   6221248  состояние потоков: 4 x 1280 байт
;;
;; Состояние потока st:
;;   0 ox,32 oy,64 oz   96 dx,128 dy,160 dz
;;   192 cr,224 cg,256 cb   288 att
;;   320 tbest   352 obj
;;   384 nx,416 ny,448 nz   480 px,512 py,544 pz
;;   576 t   608 baser,640 baseg,672 baseb,704 refl
;;   736 lit   768 spec   800 occ
;;   832 Lx,864 Ly,896 Lz
;;   928 t1,960 t2,992 t3,1024 t4 (временные)

;; ---------------- константы сцены ----------------
(fn setup_scene ((sp ptr)) void
  (store.f32 sp 0 (f64.to_f32 0.0))                        ; eye
  (store.f32 sp 4 (f64.to_f32 1.7))
  (store.f32 sp 8 (f64.to_f32 5.0))
  (store.f32 sp 12 (f64.to_f32 4.0))                       ; light
  (store.f32 sp 16 (f64.to_f32 6.0))
  (store.f32 sp 20 (f64.to_f32 3.0))
  ;; сфера 0 — хром
  (store.f32 sp 24 (f64.to_f32 0.0))
  (store.f32 sp 28 (f64.to_f32 0.35))
  (store.f32 sp 32 (f64.to_f32 0.0))
  (store.f32 sp 36 (f64.to_f32 0.9))
  (store.f32 sp 40 (f64.to_f32 0.85))
  (store.f32 sp 44 (f64.to_f32 0.9))
  (store.f32 sp 48 (f64.to_f32 1.0))
  (store.f32 sp 52 (f64.to_f32 0.85))
  ;; сфера 1 — рубин
  (store.f32 sp 56 (f64.to_f32 -1.6))
  (store.f32 sp 60 (f64.to_f32 -0.1))
  (store.f32 sp 64 (f64.to_f32 0.6))
  (store.f32 sp 68 (f64.to_f32 0.75))
  (store.f32 sp 72 (f64.to_f32 0.85))
  (store.f32 sp 76 (f64.to_f32 0.12))
  (store.f32 sp 80 (f64.to_f32 0.12))
  (store.f32 sp 84 (f64.to_f32 0.35))
  ;; сфера 2 — изумруд
  (store.f32 sp 88 (f64.to_f32 1.7))
  (store.f32 sp 92 (f64.to_f32 0.0))
  (store.f32 sp 96 (f64.to_f32 0.3))
  (store.f32 sp 100 (f64.to_f32 0.8))
  (store.f32 sp 104 (f64.to_f32 0.1))
  (store.f32 sp 108 (f64.to_f32 0.75))
  (store.f32 sp 112 (f64.to_f32 0.45))
  (store.f32 sp 116 (f64.to_f32 0.45))
  (store.f32 sp 120 (f64.to_f32 0.3))                      ; пол: отражение
  (store.f32 sp 124 (f64.to_f32 0.15))                     ; ambient
  (store.f32 sp 128 (f64.to_f32 0.75))                     ; небо: горизонт
  (store.f32 sp 132 (f64.to_f32 0.85))
  (store.f32 sp 136 (f64.to_f32 1.0))
  (store.f32 sp 140 (f64.to_f32 0.03))                     ; небо: зенит
  (store.f32 sp 144 (f64.to_f32 0.10))
  (store.f32 sp 148 (f64.to_f32 0.40))
  (store.f32 sp 152 (f64.to_f32 0.9))                      ; S: полукадр по x
  (store.f32 sp 156 (f64.to_f32 0.001))                    ; eps
  (store.f32 sp 160 (f64.to_f32 1000000.0))                ; big
  (store.f32 sp 164 (f64.to_f32 1.6))                      ; d: смещение экрана
  (store.f32 sp 168 (f64.to_f32 0.50625))                  ; V = S*1080/1920
  (store.f32 sp 172 (f64.to_f32 -0.30))                    ; наклон камеры вниз
  (ret))

;; ---------------- построение лучей на блок из 8 пикселей ----------------
(fn build_rays ((st ptr) (sp ptr) (u0 f32) (v0 f32) (lanes ptr)) void
  (let (ux vec8f) (avx.add_ps (avx.broadcast_ss u0) (avx.load_ps lanes 0)))
  (let (uy vec8f) (avx.broadcast_ss v0))
  (let (uz vec8f) (avx.broadcast_ss (f32.sub (i64.to_f32 0) (load.f32 sp 164))))
  (let (len2 vec8f) (avx.add_ps (avx.add_ps (avx.mul_ps ux ux) (avx.mul_ps uy uy))
                                (avx.mul_ps uz uz)))
  (let (inv vec8f) (avx.rsqrt_ps len2))
  (let (half vec8f) (avx.broadcast_ss (f64.to_f32 0.5)))
  (let (three2 vec8f) (avx.broadcast_ss (f64.to_f32 1.5)))
  (set inv (avx.mul_ps inv (avx.sub_ps three2
                                      (avx.mul_ps (avx.mul_ps half len2) (avx.mul_ps inv inv)))))
  (avx.store_ps st 0 (avx.broadcast_ss (load.f32 sp 0)))
  (avx.store_ps st 32 (avx.broadcast_ss (load.f32 sp 4)))
  (avx.store_ps st 64 (avx.broadcast_ss (load.f32 sp 8)))
  (avx.store_ps st 96 (avx.mul_ps ux inv))
  (avx.store_ps st 128 (avx.mul_ps uy inv))
  (avx.store_ps st 160 (avx.mul_ps uz inv))
  (avx.store_ps st 192 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 224 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 256 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 288 (avx.broadcast_ss (i64.to_f32 1)))
  (ret))

;; ---------------- пересечения ----------------
(fn reset_hit ((st ptr) (sp ptr)) void
  (avx.store_ps st 320 (avx.broadcast_ss (load.f32 sp 160)))
  (avx.store_ps st 352 (avx.broadcast_ss (f64.to_f32 -1.0)))
  (avx.store_ps st 384 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 416 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 448 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 480 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 512 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 544 (avx.broadcast_ss (i64.to_f32 0)))
  (ret))

;; Сфера sp+soff: обновляет tbest и obj там, где попадание ближе.
(fn hit_sphere ((st ptr) (sp ptr) (soff i64) (id f32)) void
  (let (ocx f32) (f32.sub (load.f32 st 0) (load.f32 sp soff)))
  (let (ocy f32) (f32.sub (load.f32 st 32) (load.f32 sp (i64.add soff 4))))
  (let (ocz f32) (f32.sub (load.f32 st 64) (load.f32 sp (i64.add soff 8))))
  (let (r f32) (load.f32 sp (i64.add soff 12)))
  (let (b vec8f) (avx.add_ps (avx.add_ps (avx.mul_ps (avx.broadcast_ss ocx) (avx.load_ps st 96))
                                         (avx.mul_ps (avx.broadcast_ss ocy) (avx.load_ps st 128)))
                              (avx.mul_ps (avx.broadcast_ss ocz) (avx.load_ps st 160))))
  (let (c2 vec8f) (avx.sub_ps (avx.add_ps (avx.add_ps (avx.mul_ps (avx.broadcast_ss ocx) (avx.broadcast_ss ocx))
                                                   (avx.mul_ps (avx.broadcast_ss ocy) (avx.broadcast_ss ocy)))
                                        (avx.mul_ps (avx.broadcast_ss ocz) (avx.broadcast_ss ocz)))
                               (avx.broadcast_ss (f32.mul r r))))
  (let (disc vec8f) (avx.sub_ps (avx.mul_ps b b) c2))
  (let (t vec8f) (avx.sub_ps (avx.sub_ps (avx.broadcast_ss (i64.to_f32 0)) b)
                             (avx.sqrt_ps (avx.max_ps disc (avx.broadcast_ss (i64.to_f32 0))))))
  (let (m vec8f) (avx.and_ps (avx.cmp_gt_ps disc (avx.broadcast_ss (i64.to_f32 0)))
                            (avx.and_ps (avx.cmp_gt_ps t (avx.broadcast_ss (load.f32 sp 156)))
                                        (avx.cmp_lt_ps t (avx.load_ps st 320)))))
  (avx.store_ps st 320 (avx.blendv_ps (avx.load_ps st 320) t m))
  (avx.store_ps st 352 (avx.blendv_ps (avx.load_ps st 352) (avx.broadcast_ss id) m))
  (ret))

;; Пол y = -1.
(fn hit_plane ((st ptr) (sp ptr)) void
  (let (num vec8f) (avx.sub_ps (avx.broadcast_ss (f64.to_f32 -1.0)) (avx.load_ps st 32)))
  (let (t vec8f) (avx.div_ps num (avx.load_ps st 128)))
  (let (m vec8f) (avx.and_ps (avx.cmp_gt_ps t (avx.broadcast_ss (load.f32 sp 156)))
                            (avx.cmp_lt_ps t (avx.load_ps st 320))))
  (avx.store_ps st 320 (avx.blendv_ps (avx.load_ps st 320) t m))
  (avx.store_ps st 352 (avx.blendv_ps (avx.load_ps st 352) (avx.broadcast_ss (i64.to_f32 3)) m))
  (ret))

;; Точка и нормаль по (tbest, obj): P = O + t*D, N = (P-C)/r или (0,1,0).
(fn compute_pn ((st ptr) (sp ptr)) void
  (let (hit vec8f) (avx.cmp_lt_ps (avx.load_ps st 320) (avx.broadcast_ss (load.f32 sp 160))))
  (let (t vec8f) (avx.blendv_ps (avx.broadcast_ss (i64.to_f32 0)) (avx.load_ps st 320) hit))
  (let (px vec8f) (avx.add_ps (avx.load_ps st 0) (avx.mul_ps t (avx.load_ps st 96))))
  (let (py vec8f) (avx.add_ps (avx.load_ps st 32) (avx.mul_ps t (avx.load_ps st 128))))
  (let (pz vec8f) (avx.add_ps (avx.load_ps st 64) (avx.mul_ps t (avx.load_ps st 160))))
  (avx.store_ps st 480 px)
  (avx.store_ps st 512 py)
  (avx.store_ps st 544 pz)
  (avx.store_ps st 384 (avx.broadcast_ss (i64.to_f32 0)))
  (avx.store_ps st 416 (avx.broadcast_ss (i64.to_f32 1)))
  (avx.store_ps st 448 (avx.broadcast_ss (i64.to_f32 0)))
  (let (obj vec8f) (avx.load_ps st 352))
  (let (s i64) 0)
  (while (i64.lt s 3)
    (let (off i64) (i64.add 24 (i64.mul s 32)))
    (let (m vec8f) (avx.and_ps (avx.cmp_gt_ps obj (avx.broadcast_ss (f32.sub (i64.to_f32 s) (f64.to_f32 0.5))))
                               (avx.cmp_lt_ps obj (avx.broadcast_ss (f32.add (i64.to_f32 s) (f64.to_f32 0.5))))))
    (let (invr f32) (f32.div (i64.to_f32 1) (load.f32 sp (i64.add off 12))))
    (avx.store_ps st 384 (avx.blendv_ps (avx.load_ps st 384)
        (avx.mul_ps (avx.sub_ps px (avx.broadcast_ss (load.f32 sp off))) (avx.broadcast_ss invr)) m))
    (avx.store_ps st 416 (avx.blendv_ps (avx.load_ps st 416)
        (avx.mul_ps (avx.sub_ps py (avx.broadcast_ss (load.f32 sp (i64.add off 4)))) (avx.broadcast_ss invr)) m))
    (avx.store_ps st 448 (avx.blendv_ps (avx.load_ps st 448)
        (avx.mul_ps (avx.sub_ps pz (avx.broadcast_ss (load.f32 sp (i64.add off 8)))) (avx.broadcast_ss invr)) m))
    (set s (i64.add s 1)))
  (ret))

;; ---------------- освещение ----------------
;; 1. Небо для промахов.
(fn sky_pass ((st ptr) (sp ptr)) void
  (let (hit vec8f) (avx.cmp_lt_ps (avx.load_ps st 320) (avx.broadcast_ss (load.f32 sp 160))))
  ;; miss = 1 для промахов, 0 для попаданий (blendv: mask ? b : a)
  (let (onev vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (miss vec8f) (avx.blendv_ps onev (avx.broadcast_ss (i64.to_f32 0)) hit))
  (let (k vec8f) (avx.min_ps (avx.max_ps (avx.mul_ps (avx.load_ps st 128) (avx.broadcast_ss (f64.to_f32 3.0)))
                                           (avx.broadcast_ss (i64.to_f32 0)))
                             (avx.broadcast_ss (i64.to_f32 1))))
  (let (skr vec8f) (avx.add_ps (avx.broadcast_ss (load.f32 sp 128))
                               (avx.mul_ps (avx.sub_ps (avx.broadcast_ss (load.f32 sp 140))
                                                       (avx.broadcast_ss (load.f32 sp 128))) k)))
  (let (skg vec8f) (avx.add_ps (avx.broadcast_ss (load.f32 sp 132))
                               (avx.mul_ps (avx.sub_ps (avx.broadcast_ss (load.f32 sp 144))
                                                       (avx.broadcast_ss (load.f32 sp 132))) k)))
  (let (skb vec8f) (avx.add_ps (avx.broadcast_ss (load.f32 sp 136))
                               (avx.mul_ps (avx.sub_ps (avx.broadcast_ss (load.f32 sp 148))
                                                       (avx.broadcast_ss (load.f32 sp 136))) k)))
  (avx.store_ps st 928 skr)
  (avx.store_ps st 960 skg)
  (avx.store_ps st 992 skb)
  (avx.store_ps st 192 (avx.add_ps (avx.load_ps st 192)
                                   (avx.mul_ps (avx.mul_ps (avx.load_ps st 288) skr) miss)))
  (avx.store_ps st 224 (avx.add_ps (avx.load_ps st 224)
                                   (avx.mul_ps (avx.mul_ps (avx.load_ps st 288) skg) miss)))
  (avx.store_ps st 256 (avx.add_ps (avx.load_ps st 256)
                                   (avx.mul_ps (avx.mul_ps (avx.load_ps st 288) skb) miss)))
  (avx.store_ps st 288 (avx.mul_ps (avx.load_ps st 288)
                                   (avx.sub_ps (avx.broadcast_ss (i64.to_f32 1)) miss)))
  (ret))

;; 2. Цвет материала и reflectivity из номера объекта.
(fn base_pass ((st ptr) (sp ptr)) void
  (let (obj vec8f) (avx.load_ps st 352))
  (let (cr vec8f) (avx.broadcast_ss (load.f32 sp 40)))
  (let (cg vec8f) (avx.broadcast_ss (load.f32 sp 44)))
  (let (cb vec8f) (avx.broadcast_ss (load.f32 sp 48)))
  (let (rf vec8f) (avx.broadcast_ss (load.f32 sp 52)))
  (let (m1 vec8f) (avx.and_ps (avx.cmp_gt_ps obj (avx.broadcast_ss (f64.to_f32 0.5)))
                              (avx.cmp_lt_ps obj (avx.broadcast_ss (f64.to_f32 1.5)))))
  (set cr (avx.blendv_ps cr (avx.broadcast_ss (load.f32 sp 72)) m1))
  (set cg (avx.blendv_ps cg (avx.broadcast_ss (load.f32 sp 76)) m1))
  (set cb (avx.blendv_ps cb (avx.broadcast_ss (load.f32 sp 80)) m1))
  (set rf (avx.blendv_ps rf (avx.broadcast_ss (load.f32 sp 84)) m1))
  (let (m2 vec8f) (avx.and_ps (avx.cmp_gt_ps obj (avx.broadcast_ss (f64.to_f32 1.5)))
                              (avx.cmp_lt_ps obj (avx.broadcast_ss (f64.to_f32 2.5)))))
  (set cr (avx.blendv_ps cr (avx.broadcast_ss (load.f32 sp 104)) m2))
  (set cg (avx.blendv_ps cg (avx.broadcast_ss (load.f32 sp 108)) m2))
  (set cb (avx.blendv_ps cb (avx.broadcast_ss (load.f32 sp 112)) m2))
  (set rf (avx.blendv_ps rf (avx.broadcast_ss (load.f32 sp 116)) m2))
  (avx.store_ps st 608 cr)
  (avx.store_ps st 640 cg)
  (avx.store_ps st 672 cb)
  (avx.store_ps st 704 rf)
  (ret))

;; 3. Шахматка пола (только где obj == 3).
(fn floor_pass ((st ptr) (sp ptr)) void
  (let (obj vec8f) (avx.load_ps st 352))
  (let (m3 vec8f) (avx.cmp_gt_ps obj (avx.broadcast_ss (f64.to_f32 2.5))))
  (let (i i64) 0)
  (while (i64.lt i 8)
    ;; сдвиг +1000: усечение к нулю совпадает с floor
    (let (fx i64) (f32.to_i64 (load.f32 st (i64.add 480 (i64.mul i 4)))))
    (let (fz i64) (f32.to_i64 (load.f32 st (i64.add 544 (i64.mul i 4)))))
    (if (i64.eq (i64.rem (i64.add (i64.add fx fz) 2000) 2) 0)
        (store.f32 st (i64.add 928 (i64.mul i 4)) (f64.to_f32 0.92))
        (else (store.f32 st (i64.add 928 (i64.mul i 4)) (f64.to_f32 0.12))))
    (set i (i64.add i 1)))
  (let (chk vec8f) (avx.load_ps st 928))
  (avx.store_ps st 608 (avx.blendv_ps (avx.load_ps st 608) chk m3))
  (avx.store_ps st 640 (avx.blendv_ps (avx.load_ps st 640) chk m3))
  (avx.store_ps st 672 (avx.blendv_ps (avx.load_ps st 672) chk m3))
  (avx.store_ps st 704 (avx.blendv_ps (avx.load_ps st 704) (avx.broadcast_ss (load.f32 sp 120)) m3))
  (ret))

;; 4. L = normalize(light - P) и ndl = max(N·L, 0).
(fn light_dir ((st ptr) (sp ptr)) void
  (let (lx vec8f) (avx.sub_ps (avx.broadcast_ss (load.f32 sp 12)) (avx.load_ps st 480)))
  (let (ly vec8f) (avx.sub_ps (avx.broadcast_ss (load.f32 sp 16)) (avx.load_ps st 512)))
  (let (lz vec8f) (avx.sub_ps (avx.broadcast_ss (load.f32 sp 20)) (avx.load_ps st 544)))
  (let (le vec8f) (avx.add_ps (avx.add_ps (avx.mul_ps lx lx) (avx.mul_ps ly ly)) (avx.mul_ps lz lz)))
  (let (li vec8f) (avx.rsqrt_ps le))
  (let (half vec8f) (avx.broadcast_ss (f64.to_f32 0.5)))
  (let (three2 vec8f) (avx.broadcast_ss (f64.to_f32 1.5)))
  (set li (avx.mul_ps li (avx.sub_ps three2 (avx.mul_ps (avx.mul_ps half le) (avx.mul_ps li li)))))
  (set lx (avx.mul_ps lx li))
  (set ly (avx.mul_ps ly li))
  (set lz (avx.mul_ps lz li))
  (avx.store_ps st 832 lx)
  (avx.store_ps st 864 ly)
  (avx.store_ps st 896 lz)
  (avx.store_ps st 736 (avx.max_ps (avx.add_ps (avx.add_ps (avx.mul_ps (avx.load_ps st 384) lx)
                                                         (avx.mul_ps (avx.load_ps st 416) ly))
                                              (avx.mul_ps (avx.load_ps st 448) lz))
                                    (avx.broadcast_ss (i64.to_f32 0))))
  (ret))

;; 5. Теневой луч против одной сферы: маска "свет закрыт".
(fn shadow_one ((st ptr) (sp ptr) (soff i64) (lx vec8f) (ly vec8f) (lz vec8f)
                (sx vec8f) (sy vec8f) (sz vec8f)) vec8f
  (let (ocx vec8f) (avx.sub_ps sx (avx.broadcast_ss (load.f32 sp soff))))
  (let (ocy vec8f) (avx.sub_ps sy (avx.broadcast_ss (load.f32 sp (i64.add soff 4)))))
  (let (ocz vec8f) (avx.sub_ps sz (avx.broadcast_ss (load.f32 sp (i64.add soff 8)))))
  (let (r f32) (load.f32 sp (i64.add soff 12)))
  (let (bb vec8f) (avx.add_ps (avx.add_ps (avx.mul_ps ocx lx) (avx.mul_ps ocy ly))
                             (avx.mul_ps ocz lz)))
  (let (cc vec8f) (avx.sub_ps (avx.add_ps (avx.add_ps (avx.mul_ps ocx ocx) (avx.mul_ps ocy ocy))
                                          (avx.mul_ps ocz ocz))
                             (avx.broadcast_ss (f32.mul r r))))
  (let (dd vec8f) (avx.sub_ps (avx.mul_ps bb bb) cc))
  (let (sq vec8f) (avx.sqrt_ps (avx.max_ps dd (avx.broadcast_ss (i64.to_f32 0)))))
  (let (tt vec8f) (avx.sub_ps (avx.sub_ps (avx.broadcast_ss (i64.to_f32 0)) bb) sq))
  (ret (avx.and_ps (avx.cmp_gt_ps dd (avx.broadcast_ss (i64.to_f32 0)))
                   (avx.cmp_gt_ps tt (avx.broadcast_ss (load.f32 sp 156))))))

;; Теневые лучи: occ = 1, если свет закрыт.
(fn shadow_pass ((st ptr) (sp ptr)) void
  (let (eps vec8f) (avx.broadcast_ss (load.f32 sp 156)))
  (let (lx vec8f) (avx.load_ps st 832))
  (let (ly vec8f) (avx.load_ps st 864))
  (let (lz vec8f) (avx.load_ps st 896))
  (avx.store_ps st 928 (avx.add_ps (avx.load_ps st 480) (avx.mul_ps eps (avx.load_ps st 384))))
  (avx.store_ps st 960 (avx.add_ps (avx.load_ps st 512) (avx.mul_ps eps (avx.load_ps st 416))))
  (avx.store_ps st 992 (avx.add_ps (avx.load_ps st 544) (avx.mul_ps eps (avx.load_ps st 448))))
  (let (occ vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (s i64) 0)
  (while (i64.lt s 3)
    (let (off i64) (i64.add 24 (i64.mul s 32)))
    (let (mm vec8f) (call shadow_one st sp off lx ly lz
                                     (avx.load_ps st 928) (avx.load_ps st 960) (avx.load_ps st 992)))
    (set occ (avx.blendv_ps occ (avx.broadcast_ss (i64.to_f32 1)) mm))
    (set s (i64.add s 1)))
  (avx.store_ps st 800 occ)
  (avx.store_ps st 736
      (avx.add_ps (avx.broadcast_ss (load.f32 sp 124))
                  (avx.mul_ps (avx.broadcast_ss (f64.to_f32 0.9))
                              (avx.mul_ps (avx.load_ps st 736)
                                          (avx.sub_ps (avx.broadcast_ss (i64.to_f32 1))
                                                      (avx.load_ps st 800))))))
  (ret))

;; 6. Блик Фонга: H = normalize(L - D), spec = max(N·H,0)^16.
(fn spec_pass ((st ptr) (sp ptr)) void
  (let (hx vec8f) (avx.sub_ps (avx.load_ps st 832) (avx.load_ps st 96)))
  (let (hy vec8f) (avx.sub_ps (avx.load_ps st 864) (avx.load_ps st 128)))
  (let (hz vec8f) (avx.sub_ps (avx.load_ps st 896) (avx.load_ps st 160)))
  (let (he vec8f) (avx.add_ps (avx.add_ps (avx.mul_ps hx hx) (avx.mul_ps hy hy)) (avx.mul_ps hz hz)))
  (let (hi vec8f) (avx.rsqrt_ps he))
  (let (half vec8f) (avx.broadcast_ss (f64.to_f32 0.5)))
  (let (three2 vec8f) (avx.broadcast_ss (f64.to_f32 1.5)))
  (set hi (avx.mul_ps hi (avx.sub_ps three2 (avx.mul_ps (avx.mul_ps half he) (avx.mul_ps hi hi)))))
  (let (nh vec8f) (avx.max_ps (avx.add_ps (avx.add_ps (avx.mul_ps (avx.load_ps st 384) (avx.mul_ps hx hi))
                                                    (avx.mul_ps (avx.load_ps st 416) (avx.mul_ps hy hi)))
                                         (avx.mul_ps (avx.load_ps st 448) (avx.mul_ps hz hi)))
                               (avx.broadcast_ss (i64.to_f32 0))))
  (set nh (avx.mul_ps nh nh))
  (set nh (avx.mul_ps nh nh))
  (set nh (avx.mul_ps nh nh))
  (set nh (avx.mul_ps nh nh))
  (avx.store_ps st 768 nh)
  (ret))

;; 7. Накопление цвета.
(fn accumulate ((st ptr) (sp ptr)) void
  (let (ks vec8f) (avx.broadcast_ss (f64.to_f32 0.7)))
  (let (lit vec8f) (avx.load_ps st 736))
  (let (att vec8f) (avx.load_ps st 288))
  (avx.store_ps st 192 (avx.add_ps (avx.load_ps st 192)
      (avx.mul_ps att (avx.add_ps (avx.mul_ps (avx.load_ps st 608) lit)
                                  (avx.mul_ps (avx.load_ps st 768) ks)))))
  (avx.store_ps st 224 (avx.add_ps (avx.load_ps st 224)
      (avx.mul_ps att (avx.add_ps (avx.mul_ps (avx.load_ps st 640) lit)
                                  (avx.mul_ps (avx.load_ps st 768) ks)))))
  (avx.store_ps st 256 (avx.add_ps (avx.load_ps st 256)
      (avx.mul_ps att (avx.add_ps (avx.mul_ps (avx.load_ps st 672) lit)
                                  (avx.mul_ps (avx.load_ps st 768) ks)))))
  (avx.store_ps st 288 (avx.mul_ps att (avx.load_ps st 704)))
  (ret))

;; 8. Отражённый луч и новое начало.
(fn reflect_pass ((st ptr) (sp ptr)) void
  (let (hit vec8f) (avx.cmp_lt_ps (avx.load_ps st 320) (avx.broadcast_ss (load.f32 sp 160))))
  (let (dn vec8f) (avx.add_ps (avx.mul_ps (avx.load_ps st 96) (avx.load_ps st 384))
                              (avx.add_ps (avx.mul_ps (avx.load_ps st 128) (avx.load_ps st 416))
                                          (avx.mul_ps (avx.load_ps st 160) (avx.load_ps st 448)))))
  (let (k vec8f) (avx.mul_ps (avx.broadcast_ss (i64.to_f32 2)) dn))
  (let (rx vec8f) (avx.sub_ps (avx.load_ps st 96) (avx.mul_ps k (avx.load_ps st 384))))
  (let (ry vec8f) (avx.sub_ps (avx.load_ps st 128) (avx.mul_ps k (avx.load_ps st 416))))
  (let (rz vec8f) (avx.sub_ps (avx.load_ps st 160) (avx.mul_ps k (avx.load_ps st 448))))
  (let (re vec8f) (avx.add_ps (avx.add_ps (avx.mul_ps rx rx) (avx.mul_ps ry ry)) (avx.mul_ps rz rz)))
  (let (ri vec8f) (avx.rsqrt_ps re))
  (let (half vec8f) (avx.broadcast_ss (f64.to_f32 0.5)))
  (let (three2 vec8f) (avx.broadcast_ss (f64.to_f32 1.5)))
  (set ri (avx.mul_ps ri (avx.sub_ps three2 (avx.mul_ps (avx.mul_ps half re) (avx.mul_ps ri ri)))))
  (let (eps vec8f) (avx.broadcast_ss (load.f32 sp 156)))
  (avx.store_ps st 96 (avx.blendv_ps (avx.load_ps st 96) (avx.mul_ps rx ri) hit))
  (avx.store_ps st 128 (avx.blendv_ps (avx.load_ps st 128) (avx.mul_ps ry ri) hit))
  (avx.store_ps st 160 (avx.blendv_ps (avx.load_ps st 160) (avx.mul_ps rz ri) hit))
  (avx.store_ps st 0 (avx.blendv_ps (avx.load_ps st 0)
      (avx.add_ps (avx.load_ps st 480) (avx.mul_ps eps (avx.load_ps st 384))) hit))
  (avx.store_ps st 32 (avx.blendv_ps (avx.load_ps st 32)
      (avx.add_ps (avx.load_ps st 512) (avx.mul_ps eps (avx.load_ps st 416))) hit))
  (avx.store_ps st 64 (avx.blendv_ps (avx.load_ps st 64)
      (avx.add_ps (avx.load_ps st 544) (avx.mul_ps eps (avx.load_ps st 448))) hit))
  (ret))

;; Один отскок.
(fn bounce ((st ptr) (sp ptr)) void
  (call reset_hit st sp)
  (call hit_sphere st sp 24 (i64.to_f32 0))
  (call hit_sphere st sp 56 (i64.to_f32 1))
  (call hit_sphere st sp 88 (i64.to_f32 2))
  (call hit_plane st sp)
  (call compute_pn st sp)
  (call sky_pass st sp)
  (call base_pass st sp)
  (call floor_pass st sp)
  (call light_dir st sp)
  (call shadow_pass st sp)
  (call spec_pass st sp)
  (call accumulate st sp)
  (call reflect_pass st sp)
  (ret))

;; Гамма-коррекция (sqrt) и запись 8 пикселей.
(fn pack ((st ptr) (img ptr) (off i64)) void
  (let (one vec8f) (avx.broadcast_ss (i64.to_f32 1)))
  (let (zero vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (k255 vec8f) (avx.broadcast_ss (i64.to_f32 255)))
  (avx.store_ps st 928
      (avx.mul_ps (avx.sqrt_ps (avx.min_ps (avx.max_ps (avx.load_ps st 192) zero) one)) k255))
  (avx.store_ps st 960
      (avx.mul_ps (avx.sqrt_ps (avx.min_ps (avx.max_ps (avx.load_ps st 224) zero) one)) k255))
  (avx.store_ps st 992
      (avx.mul_ps (avx.sqrt_ps (avx.min_ps (avx.max_ps (avx.load_ps st 256) zero) one)) k255))
  (let (i i64) 0)
  (while (i64.lt i 8)
    (let (o3 i64) (i64.mul i 3))
    (store.u8 img (i64.add off o3) (f32.to_i64 (load.f32 st (i64.add 928 (i64.mul i 4)))))
    (store.u8 img (i64.add off (i64.add o3 1)) (f32.to_i64 (load.f32 st (i64.add 960 (i64.mul i 4)))))
    (store.u8 img (i64.add off (i64.add o3 2)) (f32.to_i64 (load.f32 st (i64.add 992 (i64.mul i 4)))))
    (set i (i64.add i 1)))
  (ret))

;; Строки tid, tid+4, ... по 8 пикселей.
(fn render_rows ((base ptr) (tid i64)) void
  (let (sp ptr) (ptr.add base 64))
  (let (st ptr) (ptr.add base (i64.add 6221248 (i64.mul tid 1280))))
  (let (lanes ptr) (ptr.add base 384))
  (let (img ptr) (ptr.add base 448))
  (let (sx f32) (load.f32 sp 152))
  (let (sv f32) (load.f32 sp 168))
  (let (row i64) tid)
  (while (i64.lt row 1080)
    (let (v0 f32) (f32.add (f32.mul (f32.sub (i64.to_f32 1)
                                             (f32.mul (f32.div (i64.to_f32 (i64.add row 1)) (i64.to_f32 1080))
                                                      (i64.to_f32 2)))
                                    sv)
                           (load.f32 sp 172)))
    (let (col i64) 0)
    (while (i64.lt col 1920)
      (let (u0 f32) (f32.mul (f32.sub (f32.div (f32.mul (f32.add (i64.to_f32 col) (f64.to_f32 0.5))
                                                    (i64.to_f32 2))
                                       (i64.to_f32 1920))
                                  (i64.to_f32 1))
                            sx))
      (call build_rays st sp u0 v0 lanes)
      (call bounce st sp)
      (call bounce st sp)
      (call bounce st sp)
      (call pack st img (i64.add (i64.mul row 5760) (i64.mul col 3)))
      (set col (i64.add col 8)))
    (set row (i64.add row 4)))
  (ret))

(fn rt_worker ((base ptr)) void
  (let (tid i64) (atomic.add_i64 base 0 1))
  (call render_rows base tid)
  (let (fp ptr) (ptr.add base (i64.add 8 (i64.mul tid 8))))
  (atomic.store_i64 fp 0 1)
  (let (w i64) (sys.futex_wake fp 1))
  (ret))

(fn wait_worker ((base ptr) (tid i64)) void
  (let (fp ptr) (ptr.add base (i64.add 8 (i64.mul tid 8))))
  (let (seen i64) 0)
  (while (i64.eq seen 0)
    (let (v i64) (atomic.load_i64 fp 0))
    (if (i64.eq v 1) (set seen 1) (else (let (w i64) (sys.futex_wait fp 0)))))
  (ret))

(fn write_image ((img ptr)) void
  (let (off i64) 0)
  (while (i64.lt off 6220800)
    (let (w i64) (sys.write 1 (ptr.add img off) (i64.sub 6220800 off)))
    (if (i64.le w 0) (sys.exit 4))
    (set off (i64.add off w)))
  (ret))

(fn spawn_workers ((base ptr)) void
  (let (stacks ptr) (alloc_aligned 262144 64))
  (let (t i64) 0)
  (let (top ptr) (ptr.add stacks 65536))
  (while (i64.lt t 4)
    (thread.spawn rt_worker top base)
    (set top (ptr.add top 65536))
    (set t (i64.add t 1)))
  (ret))

(fn _start () void
  (let (base ptr) (alloc_aligned 6226432 64))
  (let (sp ptr) (ptr.add base 64))
  (call setup_scene sp)
  (let (k i64) 0)
  (while (i64.lt k 8)
    (store.f32 (ptr.add base 384) (i64.mul k 4)
               (f32.mul (i64.to_f32 k) (f32.div (f32.mul (load.f32 sp 152) (i64.to_f32 2)) (i64.to_f32 1920))))
    (set k (i64.add k 1)))
  (store.i64 base 0 0)
  (let (c i64) 0)
  (while (i64.lt c 4)
    (store.i64 base (i64.add 8 (i64.mul c 8)) 0)
    (set c (i64.add c 1)))
  (call spawn_workers base)
  (call wait_worker base 0)
  (call wait_worker base 1)
  (call wait_worker base 2)
  (call wait_worker base 3)
  (print.str "P6\n1920 1080\n255\n")
  (call write_image (ptr.add base 448))
  (sys.exit 0))
