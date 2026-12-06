;; ml_infer.sl — автономный инференс-рантайм: читает model.slm с диска,
;; проверяет целостность и гоняет сеть 64->64->8 на 4 ядрах.
;;
;;   ./ml_infer <model_path>        (например, ./ml_infer model.slm)
;;
;; Zero-copy: sys.mmap отображает файл, заголовок — первые 32 байта, веса
;; начинаются со смещения 32 (кратно 32), поэтому avx.load_ps читает их
;; прямо из отображённой страницы, без копирования в .bss.
;;
;; Валидация (иначе — код возврата 2):
;;   1. размер файла ровно 18 752 (sys.fstat, st_size по смещению 48);
;;   2. magic "SNDY_SLM";
;;   3. CRC32C 18 720 байт весов аппаратным sse4.crc32_u64 (Castagnoli,
;;      init 0xFFFFFFFF, финальный XOR 0xFFFFFFFF).
;;
;; Раскладка общей памяти (base):
;;   PAT    0     (8 паттернов по 256 = 2048)
;;   X      2048  (256)   вход
;;   T      2304  (32)    one-hot
;;   Z1     2368  (256)   пред-активация скрытого слоя
;;   H1     2624  (256)   после ReLU
;;   Y      2880  (32)    логиты
;;   SUMS   2912  (32)    суммы предсказаний по потокам
;;   DONE   2944  (8)
;;   MODEL  2952  (8)     ptr на mmap
;;   DESC   2968  (4*64 -> 3224), tid в +0
;;   ST     3224  (256)   буфер stat
;;   THREAD 4096 + tid*16384: x 0, z1 1024, h1 1280, y 1536, стек до 16384
;;   всего 69 632

;; ---------- печать ----------
(fn strlen0 ((p ptr)) i64
  (let (n i64) 0)
  (while (i64.ne (load.u8 p n) 0)
    (set n (i64.add n 1)))
  (ret n))

(fn puts0 ((p ptr)) void
  (sys.write 1 p (call strlen0 p))
  (ret))

(fn eputs0 ((p ptr)) void
  (sys.write 2 p (call strlen0 p))
  (ret))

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

(fn epnum ((p ptr) (v i64)) void
  (let (i i64) 32)
  (let (x i64) v)
  (while (i64.gt x 0)
    (set i (i64.sub i 1))
    (store.u8 p i (i64.add 48 (i64.rem x 10)))
    (set x (i64.div x 10)))
  (let (z i64) (i64.eq v 0))
  (if (i64.eq z 1) (set i 31) (else (set i i)))
  (if (i64.eq z 1) (store.u8 p 31 48) (else (set i i)))
  (sys.write 2 (ptr.add p i) (i64.sub 32 i))
  (ret))

;; f32 как «целое.6 знаков»; знак берётся из целой части (f32.to_i64(-0.14) == 0)
(fn pfx ((p ptr) (v f32)) void
  (let (s i64) (f32.to_i64 (f32.mul v (i64.to_f32 1000000))))
  (let (neg i64) (i64.lt s 0))
  (if (i64.eq neg 1) (set s (i64.sub 0 s)) (else (set s s)))
  (if (i64.eq neg 1) (sys.write 1 "-" 1) (else (set s s)))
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

(fn phex ((p ptr) (v i64)) void
  (let (i i64) 16)
  (let (x i64) v)
  (while (i64.gt x 0)
    (set i (i64.sub i 1))
    (let (n i64) (i64.rem x 16))
    (if (i64.lt n 10)
        (store.u8 p i (i64.add 48 n))
        (else (store.u8 p i (i64.add 87 n))))
    (set x (i64.div x 16)))
  (while (i64.gt i 8)
    (set i (i64.sub i 1))
    (store.u8 p i 48))
  (sys.write 1 (ptr.add p 8) 8)
  (ret))

;; ---------- сеть ----------
;; z1 = B1 + W1^T x; h1 = relu(z1); y = B2 + W2 h1   (wm = веса в mmap)
;; Скрытый слой считается блоком из 8 нейронов: восемь независимых
;; аккумуляторов vec8f скрывают латентность vaddps (~3 такта) и убирают
;; 7 из 8 broadcast'ов входа.
(fn forward ((wm ptr) (x ptr) (z1 ptr) (h1 ptr) (y ptr)) void
  (let (a0 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a1 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a2 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a3 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a4 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a5 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a6 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (a7 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (let (i i64) 0)
  (while (i64.lt i 64)
    (let (xv vec8f) (avx.broadcast_ss (load.f32 x (i64.mul i 4))))
    (let (row i64) (i64.mul i 256))
    (set a0 (avx.add_ps a0 (avx.mul_ps xv (avx.load_ps wm row))))
    (set a1 (avx.add_ps a1 (avx.mul_ps xv (avx.load_ps wm (i64.add row 32)))))
    (set a2 (avx.add_ps a2 (avx.mul_ps xv (avx.load_ps wm (i64.add row 64)))))
    (set a3 (avx.add_ps a3 (avx.mul_ps xv (avx.load_ps wm (i64.add row 96)))))
    (set a4 (avx.add_ps a4 (avx.mul_ps xv (avx.load_ps wm (i64.add row 128)))))
    (set a5 (avx.add_ps a5 (avx.mul_ps xv (avx.load_ps wm (i64.add row 160)))))
    (set a6 (avx.add_ps a6 (avx.mul_ps xv (avx.load_ps wm (i64.add row 192)))))
    (set a7 (avx.add_ps a7 (avx.mul_ps xv (avx.load_ps wm (i64.add row 224)))))
    (set i (i64.add i 1)))
  (let (zz vec8f) (avx.broadcast_ss (i64.to_f32 0)))
  (set a0 (avx.add_ps a0 (avx.load_ps wm 16384)))
  (set a1 (avx.add_ps a1 (avx.load_ps wm 16416)))
  (set a2 (avx.add_ps a2 (avx.load_ps wm 16448)))
  (set a3 (avx.add_ps a3 (avx.load_ps wm 16480)))
  (set a4 (avx.add_ps a4 (avx.load_ps wm 16512)))
  (set a5 (avx.add_ps a5 (avx.load_ps wm 16544)))
  (set a6 (avx.add_ps a6 (avx.load_ps wm 16576)))
  (set a7 (avx.add_ps a7 (avx.load_ps wm 16608)))
  (avx.store_ps z1 0 a0)
  (avx.store_ps z1 32 a1)
  (avx.store_ps z1 64 a2)
  (avx.store_ps z1 96 a3)
  (avx.store_ps z1 128 a4)
  (avx.store_ps z1 160 a5)
  (avx.store_ps z1 192 a6)
  (avx.store_ps z1 224 a7)
  (avx.store_ps h1 0 (avx.max_ps a0 zz))
  (avx.store_ps h1 32 (avx.max_ps a1 zz))
  (avx.store_ps h1 64 (avx.max_ps a2 zz))
  (avx.store_ps h1 96 (avx.max_ps a3 zz))
  (avx.store_ps h1 128 (avx.max_ps a4 zz))
  (avx.store_ps h1 160 (avx.max_ps a5 zz))
  (avx.store_ps h1 192 (avx.max_ps a6 zz))
  (avx.store_ps h1 224 (avx.max_ps a7 zz))
  (let (k i64) 0)
  (while (i64.lt k 8)
    (let (acc2 vec8f) (avx.broadcast_ss (i64.to_f32 0)))
    (let (j i64) 0)
    (while (i64.lt j 64)
      (let (off2 i64) (i64.add (i64.mul k 256) (i64.mul j 4)))
      (set acc2 (avx.add_ps acc2 (avx.mul_ps (avx.load_ps wm (i64.add 16640 off2)) (avx.load_ps h1 (i64.mul j 4)))))
      (set j (i64.add j 8)))
    (let (sd f32) (avx.reduce_add_ps acc2))
    (store.f32 y (i64.mul k 4) (f32.add (load.f32 wm (i64.add 18688 (i64.mul k 4))) sd))
    (set k (i64.add k 1)))
  (ret))

(fn argmax ((y ptr)) i64
  (let (best i64) 0)
  (let (bv f32) (load.f32 y 0))
  (let (k i64) 1)
  (while (i64.lt k 8)
    (let (yk f32) (load.f32 y (i64.mul k 4)))
    (let (gt i64) (i64.gt (f32.to_i64 (f32.mul (f32.sub yk bv) (i64.to_f32 1000000))) 0))
    (if (i64.eq gt 1) (set best k) (else (set best best)))
    (if (i64.eq gt 1) (set bv yk) (else (set bv bv)))
    (set k (i64.add k 1)))
  (ret best))

;; чистый паттерн класса c -> x
(fn load_pat ((pat ptr) (x ptr) (c i64)) void
  (let (src ptr) (ptr.add pat (i64.mul c 256)))
  (let (o i64) 0)
  (while (i64.lt o 256)
    (avx.store_ps x o (avx.load_ps src o))
    (set o (i64.add o 32)))
  (ret))

;; ---------- валидация ----------
(fn crc_block ((p ptr) (n i64)) i64
  (let (acc i64) 4294967295)
  (let (o i64) 0)
  (while (i64.lt o n)
    (let (t i64) (sse4.crc32_u64 acc (load.i64 p o)))
    (set acc t)
    (set o (i64.add o 8)))
  (ret (i64.sub 4294967295 acc)))

(fn die_size ((base ptr) (got i64)) void
  (call eputs0 "ml_infer: bad file size ")
  (call epnum (ptr.add base 3992) got)
  (call eputs0 " (expected 18752 bytes)\n")
  (sys.exit 2))

(fn die_magic ((base ptr) (got i64)) void
  (call eputs0 "ml_infer: bad magic in model header: ")
  (call phex (ptr.add base 3992) got)
  (call eputs0 "\n")
  (sys.exit 2))

(fn die_crc ((want i64) (got i64)) void
  (call eputs0 "\nml_infer: CRC32C mismatch - model file is corrupted\n")
  (sys.exit 2))

;; ---------- потоки ----------
(fn thread_body ((dp ptr)) void
  (let (tid i64) (load.i64 dp 0))
  (let (back i64) (i64.sub 0 (i64.add 2968 (i64.mul tid 64))))
  (let (base ptr) (ptr.add dp back))
  (let (model ptr) (load.ptr base 2952))
  (let (wm ptr) (ptr.add model 32))
  (let (pat ptr) (ptr.add base 0))
  (let (tp ptr) (ptr.add base (i64.add 4096 (i64.mul tid 16384))))
  (let (x ptr) tp)
  (let (z1 ptr) (ptr.add tp 1024))
  (let (h1 ptr) (ptr.add tp 1280))
  (let (y ptr) (ptr.add tp 1536))
  (let (i i64) 0)
  (let (acc i64) 0)
  (while (i64.lt i 250000)
    (let (c i64) (i64.rem i 8))
    (call load_pat pat x c)
    (call forward wm x z1 h1 y)
    (set acc (i64.add acc (call argmax y)))
    (set i (i64.add i 1)))
  (store.i64 base (i64.add 2912 (i64.mul tid 8)) acc)
  (atomic.add_i64 base 2944 1)
  (sys.futex_wake (ptr.add base 2944) 1)
  (ret))

(fn spawn_all ((base ptr)) void
  (atomic.store_i64 base 2944 0)
  (let (t i64) 0)
  (while (i64.lt t 4)
    (store.i64 base (i64.add 2968 (i64.mul t 64)) t)
    (let (tp ptr) (ptr.add base (i64.add 4096 (i64.mul t 16384))))
    (let (stop ptr) (ptr.add tp 16384))
    (let (dp ptr) (ptr.add base (i64.add 2968 (i64.mul t 64))))
    (thread.spawn thread_body stop dp)
    (set t (i64.add t 1)))
  (ret))

(fn wait_all ((base ptr)) void
  (let (go i64) 1)
  (while (i64.eq go 1)
    (let (d i64) (atomic.load_i64 base 2944))
    (if (i64.ge d 4)
        (set go 0)
        (else (sys.futex_wait (ptr.add base 2944) d))))
  (ret))

;; ---------- контрольный прогон 8 классов ----------
(fn checkpoint ((base ptr)) i64
  (let (model ptr) (load.ptr base 2952))
  (let (wm ptr) (ptr.add model 32))
  (let (x ptr) (ptr.add base 2048))
  (let (z1 ptr) (ptr.add base 2368))
  (let (h1 ptr) (ptr.add base 2624))
  (let (y ptr) (ptr.add base 2880))
  (let (ok i64) 0)
  (let (c i64) 0)
  (while (i64.lt c 8)
    (call load_pat (ptr.add base 0) x c)
    (call forward wm x z1 h1 y)
    (if (i64.eq (call argmax y) c)
        (set ok (i64.add ok 1))
        (else (set ok ok)))
    (set c (i64.add c 1)))
  (ret ok))

;; ---------- паттерны (те же 8, что при обучении) ----------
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

(fn init_patterns ((base ptr)) void
  (store.i64 base 3480 0)
  (store.i64 base 3488 0)
  (store.i64 base 3496 0)
  (store.i64 base 3504 255)
  (store.i64 base 3512 0)
  (store.i64 base 3520 0)
  (store.i64 base 3528 0)
  (store.i64 base 3536 0)
  (store.i64 base 3544 8)
  (store.i64 base 3552 8)
  (store.i64 base 3560 8)
  (store.i64 base 3568 8)
  (store.i64 base 3576 8)
  (store.i64 base 3584 8)
  (store.i64 base 3592 8)
  (store.i64 base 3600 8)
  (store.i64 base 3608 1)
  (store.i64 base 3616 2)
  (store.i64 base 3624 4)
  (store.i64 base 3632 8)
  (store.i64 base 3640 16)
  (store.i64 base 3648 32)
  (store.i64 base 3656 64)
  (store.i64 base 3664 128)
  (store.i64 base 3672 128)
  (store.i64 base 3680 64)
  (store.i64 base 3688 32)
  (store.i64 base 3696 16)
  (store.i64 base 3704 8)
  (store.i64 base 3712 4)
  (store.i64 base 3720 2)
  (store.i64 base 3728 1)
  (store.i64 base 3736 0)
  (store.i64 base 3744 0)
  (store.i64 base 3752 60)
  (store.i64 base 3760 60)
  (store.i64 base 3768 60)
  (store.i64 base 3776 60)
  (store.i64 base 3784 0)
  (store.i64 base 3792 0)
  (store.i64 base 3800 255)
  (store.i64 base 3808 0)
  (store.i64 base 3816 0)
  (store.i64 base 3824 0)
  (store.i64 base 3832 0)
  (store.i64 base 3840 0)
  (store.i64 base 3848 0)
  (store.i64 base 3856 0)
  (store.i64 base 3864 0)
  (store.i64 base 3872 0)
  (store.i64 base 3880 0)
  (store.i64 base 3888 0)
  (store.i64 base 3896 0)
  (store.i64 base 3904 0)
  (store.i64 base 3912 0)
  (store.i64 base 3920 255)
  (store.i64 base 3928 85)
  (store.i64 base 3936 170)
  (store.i64 base 3944 85)
  (store.i64 base 3952 170)
  (store.i64 base 3960 85)
  (store.i64 base 3968 170)
  (store.i64 base 3976 85)
  (store.i64 base 3984 170)
  (let (c i64) 0)
  (while (i64.lt c 8)
    (call fill_pat (ptr.add base (i64.mul c 256)) (ptr.add base (i64.add 3480 (i64.mul c 64))))
    (set c (i64.add c 1)))
  (ret))

;; ---------- main ----------
(fn load_model ((base ptr) (path ptr)) void
  (let (st ptr) (ptr.add base 3224))
  (let (fd i64) (sys.open path 0 0))
  (if (i64.lt fd 0) (call die_open path) (else (set fd fd)))
  (let (rc i64) (sys.fstat fd st))
  (let (size i64) (load.i64 st 48))
  (if (i64.ne size 18752) (call die_size base size) (else (set size size)))
  (let (m ptr) (sys.mmap 0 size 1 2 fd 0))
  (store.ptr base 2952 m)
  (let (void1 i64) (sys.close fd))
  (print.str "model ")
  (call puts0 path)
  (print.str "\n  size   = ")
  (print.i64 18752)
  (let (magic i64) (load.i64 m 0))
  (if (i64.eq magic 5569918508135108179)
      (print.str "  magic  = SNDY_SLM ok\n")
      (else (call die_magic base magic)))
  (let (want i64) (load.i64 m 16))
  (let (got i64) (call crc_block (ptr.add m 32) 18720))
  (print.str "  crc32c = ")
  (call phex (ptr.add base 3992) got)
  (if (i64.eq want got)
      (print.str " (ok)\n")
      (else (call die_crc want got)))
  (ret))

(fn die_open ((path ptr)) void
  (call eputs0 "ml_infer: cannot open ")
  (call eputs0 path)
  (call eputs0 "\n")
  (sys.exit 2))

(fn run ((path ptr)) void
  (let (base ptr) (alloc_aligned 70016 64))
  (call init_patterns base)
  (call load_model base path)
  (let (ok i64) (call checkpoint base))
  (print.str "checkpoint: ")
  (call pnum (ptr.add base 3992) ok)
  (print.str " of 8 classes correct\n")
  (if (i64.lt ok 8) (call die_accuracy ok) (else (set ok ok)))
  (print.str "inference: 1000000 passes on 4 cores, zero-copy from mmap\n")
  (call spawn_all base)
  (call wait_all base)
  (let (total i64) 0)
  (let (i i64) 0)
  (while (i64.lt i 4)
    (set total (i64.add total (load.i64 base (i64.add 2912 (i64.mul i 8)))))
    (set i (i64.add i 1)))
  (print.str "  sum of predicted classes (expect 3500000): ")
  (print.i64 total)
  (sys.exit 0))

(fn die_accuracy ((ok i64)) void
  (call eputs0 "ml_infer: checkpoint failed\n")
  (sys.exit 3))

(fn usage () void
  (print.str "usage: ml_infer <model_path>\n")
  (sys.exit 2))

(fn _start () void
  (if (i64.lt (sys.argc) 2)
      (call usage)
      (else (call run (sys.argv 1))))
  (sys.exit 0))
