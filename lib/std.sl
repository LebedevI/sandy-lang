;; lib/std.sl — стандартная библиотека SandyLang (E54-06).
;; Обычная программа на SandyLang: подключается директивой
;; (import "../lib/std.sl") и не требует новых операций или рантайма.

;; ---- константы syscall/mmap/socket ----
(const O_RDONLY 0)
(const O_WRONLY 1)
(const O_RDWR 2)
(const O_CREAT 64)
(const O_TRUNC 512)
(const O_APPEND 1024)
(const FILE_MODE 420)      ; 0644
(const SOCK_STREAM 1)
(const SOCK_NONBLOCK 2049) ; O_NONBLOCK | SOCK_STREAM
(const MAP_PRIVATE 2)
(const MAP_ANONYMOUS 32)
(const PROT_RW 3)

;; ---- память ----
(fn memzero ((p ptr) (n i64)) void
  (let (mz_i i64) 0)
  (while (i64.lt mz_i n)
    (store.u8 p mz_i 0)
    (set mz_i (i64.add mz_i 1)))
  (ret))

(fn memcpy ((dst ptr) (src ptr) (n i64)) void
  (let (mc_i i64) 0)
  (while (i64.lt mc_i n)
    (store.u8 dst mc_i (load.u8 src mc_i))
    (set mc_i (i64.add mc_i 1)))
  (ret))

(fn memeq ((a ptr) (b ptr) (n i64)) i64
  (let (me_i i64) 0)
  (while (i64.lt me_i n)
    (if (i64.ne (load.u8 a me_i) (load.u8 b me_i))
      (ret 0))
    (set me_i (i64.add me_i 1)))
  (ret 1))

;; ---- C-строки ----
(fn strlen_c ((p ptr)) i64
  (let (sl_i i64) 0)
  (while (i64.ne (load.u8 p sl_i) 0)
    (set sl_i (i64.add sl_i 1)))
  (ret sl_i))

(fn strcmp_c ((a ptr) (b ptr)) i64
  (let (sc_i i64) 0)
  (while (i64.ne (load.u8 a sc_i) 0)
    (if (i64.ne (load.u8 a sc_i) (load.u8 b sc_i))
      (if (i64.lt (load.u8 a sc_i) (load.u8 b sc_i))
        (ret -1)
        (else (ret 1))))
    (set sc_i (i64.add sc_i 1)))
  (if (i64.ne (load.u8 b sc_i) 0)
    (ret -1))
  (ret 0))

(fn strtol ((s ptr)) i64
  (let (st_i i64) 0)
  (let (st_neg i64) 0)
  (let (st_val i64) 0)
  (let (st_done i64) 0)
  (if (i64.eq (load.u8 s 0) 45)
    (set st_neg 1)
    (set st_i 1))
  (while (i64.eq st_done 0)
    (let (st_c i64) (load.u8 s st_i))
    (if (i64.and (i64.ge st_c 48) (i64.le st_c 57))
      (set st_val (i64.add (i64.mul st_val 10) (i64.sub st_c 48)))
      (else (set st_done 1)))
    (if (i64.eq st_done 0)
      (set st_i (i64.add st_i 1))))
  (if (i64.ne st_neg 0)
    (ret (i64.sub 0 st_val))
    (else (ret st_val))))

;; ---- ввод/вывод ----
(fn write_all ((fd i64) (p ptr) (n i64)) i64
  (let (wa_left i64) n)
  (let (wa_off i64) 0)
  (while (i64.gt wa_left 0)
    (let (wa_r i64) (sys.write fd (ptr.add p wa_off) wa_left))
    (if (i64.lt wa_r 0)
      (ret wa_r))
    (if (i64.eq wa_r 0)
      (ret -5))
    (set wa_off (i64.add wa_off wa_r))
    (set wa_left (i64.sub wa_left wa_r)))
  (ret 0))

;; Десятичная запись i64 в buf+off; возвращает число записанных байт.
(fn pdec_at ((buf ptr) (off i64) (v i64)) i64
  (let (pd_neg i64) 0)
  (let (pd_zero i64) 0)
  (let (pd_start i64) off)
  (let (pd_pos i64) off)
  (if (i64.eq v 0)
    (set pd_zero 1))
  (if (i64.lt v 0)
    (set pd_neg 1))
  (if (i64.eq pd_neg 0)
    (set v (i64.sub 0 v)))
  (set pd_start (i64.add off pd_neg))
  (set pd_pos pd_start)
  (if (i64.ne pd_neg 0)
    (store.u8 buf off 45))
  (if (i64.eq v 0)
    (store.u8 buf pd_start 48)
    (else
      (while (i64.lt v 0)
        (let (pd_d i64) (i64.sub 0 (i64.rem v 10)))
        (store.u8 buf pd_pos (i64.add 48 pd_d))
        (set pd_pos (i64.add pd_pos 1))
        (set v (i64.div v 10)))
      (let (pd_l i64) pd_start)
      (let (pd_r i64) (i64.sub pd_pos 1))
      (while (i64.lt pd_l pd_r)
        (let (pd_tmp i64) (load.u8 buf pd_l))
        (store.u8 buf pd_l (load.u8 buf pd_r))
        (store.u8 buf pd_r pd_tmp)
        (set pd_l (i64.add pd_l 1))
        (set pd_r (i64.sub pd_r 1)))))
  (if (i64.ne pd_zero 0)
    (set pd_pos (i64.add pd_pos 1)))
  (ret (i64.sub pd_pos off)))

(fn pnum ((buf ptr) (v i64)) i64
  (ret (call pdec_at buf 0 v)))

;; Десятичная запись f32: знак, целая часть, '.', 6 цифр (усечение).
(fn pfx ((buf ptr) (v f32)) i64
  (let (pf_pos i64) 0)
  (let (pf_zero f32) (i64.to_f32 0))
  (let (pf_neg i64) (f32.lt v pf_zero))
  (let (pf_abs f32) v)
  (if (i64.ne pf_neg 0)
    (set pf_abs (f32.sub pf_zero v)))
  (if (i64.ne pf_neg 0)
    (store.u8 buf pf_pos 45)
    (set pf_pos (i64.add pf_pos 1)))
  (let (pf_ip i64) (f32.to_i64 pf_abs))
  (set pf_pos (i64.add pf_pos (call pdec_at buf pf_pos pf_ip)))
  (store.u8 buf pf_pos 46)
  (set pf_pos (i64.add pf_pos 1))
  (let (pf_frac f32) (f32.sub pf_abs (i64.to_f32 pf_ip)))
  (let (pf_digits i64)
    (f32.to_i64 (f32.mul pf_frac (i64.to_f32 1000000))))
  (if (i64.gt pf_digits 999999)
    (set pf_digits 999999))
  (let (pf_div i64) 100000)
  (let (pf_rem i64) pf_digits)
  (let (pf_k i64) 0)
  (while (i64.lt pf_k 6)
    (let (pf_digit i64) (i64.div pf_rem pf_div))
    (store.u8 buf pf_pos (i64.add 48 pf_digit))
    (set pf_pos (i64.add pf_pos 1))
    (set pf_rem (i64.rem pf_rem pf_div))
    (set pf_div (i64.div pf_div 10))
    (set pf_k (i64.add pf_k 1)))
  (ret pf_pos))

;; ---- ГПСЧ: Xorshift64 с положительной маской ----
(fn rng_next ((state_ptr ptr)) i64
  (let (rn_x i64) (load.i64 state_ptr 0))
  (set rn_x (i64.xor rn_x (i64.shl rn_x 13)))
  (set rn_x (i64.xor rn_x (i64.shr rn_x 7)))
  (set rn_x (i64.xor rn_x (i64.shl rn_x 17)))
  (set rn_x (i64.and rn_x 9223372036854775807))
  (store.i64 state_ptr 0 rn_x)
  (ret rn_x))

(fn rng_f32 ((state_ptr ptr)) f32
  (let (rf_x i64) (call rng_next state_ptr))
  (let (rf_bits i64) (i64.and (i64.shr rf_x 39) 16777215))
  (ret (f32.div (i64.to_f32 rf_bits) (i64.to_f32 16777216))))

;; ---- futex-синхронизация ----
(fn wait_ne ((counter_ptr ptr) (old i64)) i64
  (let (wn_cur i64) (atomic.load_i64 counter_ptr 0))
  (while (i64.eq wn_cur old)
    (sys.futex_wait counter_ptr wn_cur)
    (set wn_cur (atomic.load_i64 counter_ptr 0)))
  (ret wn_cur))

(fn wake_all ((addr ptr) (n i64)) i64
  (ret (sys.futex_wake addr n)))
