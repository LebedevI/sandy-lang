;; SandyLang: живое окно в X11 «сырым» протоколом.
;; Без libc, без Xlib и без единого внешнего .so: только syscall —
;; socket(AF_UNIX) -> /tmp/.X11-unix/X0, рукопожатие с MIT-MAGIC-COOKIE-1
;; из /run/user/<uid>/xauth_*, CreateWindow/MapWindow, рисование
;; PolyFillRectangle + ImageText8 (встроенный шрифт "fixed"), цикл событий.
;;
;; Запуск:  ./x11_window [путь-к-X-сокету]   (по умолчанию /tmp/.X11-unix/X0)
;; Выход:   любая клавиша в окне, клик мышью или закрытие окна крестиком.
;;
;; Раскладка памяти:
;;   st (256 Б):  +0 fd  +8 win  +16 gc  +24 font  +32 id-base  +40 root
;;                +48 width  +56 height  +64 vlen  +72 длина пути к сокету
;;   xa (128 КБ): +0    "/run/user/<uid>/"   +256 имя xauth-файла
;;                +512  полный путь          +1024 dirent64 / тело файла
;;                +16384 путь к X-сокету
;;   tx (8 КБ)  — исходящие запросы,  rx (64 КБ) — ответы и события.

;; ---------------------------------------------------------------- утилиты

(fn bzero ((p ptr) (n i64)) i64
  (let (i i64) 0)
  (while (i64.lt i n)
    (store.i64 p i 0)
    (set i (i64.add i 8)))
  (ret 0))

(fn cp ((d ptr) (off i64) (s ptr) (n i64)) i64
  (let (k i64) 0)
  (while (i64.lt k n)
    (store.u8 d (i64.add off k) (load.u8 s k))
    (set k (i64.add k 1)))
  (ret (i64.add off n)))

;; копия C-строки, вернуть длину
(fn cpz ((d ptr) (off i64) (s ptr)) i64
  (let (k i64) 0)
  (while (i64.gt (load.u8 s k) 0)
    (store.u8 d (i64.add off k) (load.u8 s k))
    (set k (i64.add k 1)))
  (ret k))

(fn cp2 ((d ptr) (doff i64) (s ptr) (soff i64) (n i64)) i64
  (let (k i64) 0)
  (while (i64.lt k n)
    (store.u8 d (i64.add doff k) (load.u8 s (i64.add soff k)))
    (set k (i64.add k 1)))
  (ret (i64.add doff n)))

;; 1, если n байт по адресу p+o совпадают с литералом s
(fn eqp ((p ptr) (o i64) (s ptr) (m i64)) i64
  (let (k i64) 0)
  (let (ok i64) 1)
  (while (i64.and (i64.lt k m) (i64.eq ok 1))
    (if (i64.eq (load.u8 p (i64.add o k)) (load.u8 s k))
        (set k (i64.add k 1))
        (else (set ok 0))))
  (ret ok))

;; поиск подстроки: смещение или -1
(fn findp ((p ptr) (n i64) (s ptr) (m i64)) i64
  (let (i i64) 0)
  (let (ok i64) -1)
  (while (i64.and (i64.lt i n) (i64.lt ok 0))
    (if (i64.eq (call eqp p i s m) 1)
        (set ok i)
        (else (set i (i64.add i 1)))))
  (ret ok))

;; дочитать ровно n байт (read может вернуть меньше); вернуть сколько есть
(fn rd ((fd i64) (p ptr) (n i64)) i64
  (let (got i64) 0)
  (let (r i64) 1)
  (while (i64.and (i64.lt got n) (i64.gt r 0))
    (set r (sys.read fd (ptr.add p got) (i64.sub n got)))
    (if (i64.gt r 0) (set got (i64.add got r)) (else (set got got))))
  (ret got))

;; десятичная запись числа без ведущих нулей, вернуть новый offset
(fn pdec ((d ptr) (off i64) (v i64)) i64
  (let (o i64) off)
  (let (n i64) v)
  (let (p i64) 1)
  (while (i64.ge (i64.div n p) 10) (set p (i64.mul p 10)))
  (while (i64.gt p 0)
    (store.u8 d o (i64.add 48 (i64.div n p)))
    (set n (i64.rem n p))
    (set o (i64.add o 1))
    (set p (i64.div p 10)))
  (ret o))

(fn xw ((fd i64) (tx ptr) (n i64)) i64
  (let (w i64) (sys.write fd tx n))
  (ret w))

;; ------------------------------------------------- поиск xauth-файла

;; "/run/user/<uid>/" в xa+0, вернуть длину
(fn dirpath ((xa ptr)) i64
  (let (o i64) (call cp xa 0 "/run/user/" 10))
  (set o (call pdec xa o (sys.getuid)))
  (store.u8 xa o 47)
  (store.u8 xa (i64.add o 1) 0)
  (ret (i64.add o 1)))

;; имя файла, начинающегося с "xauth_", из каталога xa+0 -> xa+256
(fn findent ((xa ptr) (n i64)) i64
  (let (off i64) 0)
  (let (res i64) -1)
  (while (i64.and (i64.lt off n) (i64.lt res 0))
    (if (i64.eq (call eqp (ptr.add xa 1024) (i64.add off 19) "xauth_" 6) 1)
        (set res off)
        (else (set off (i64.add off (load.u16 (ptr.add xa 1024) (i64.add off 16)))))))
  (if (i64.lt res 0) (ret -1) (else (set res res)))
  (let (q i64) (i64.add res 19))
  (let (k i64) 0)
  (while (i64.gt (load.u8 (ptr.add xa 1024) (i64.add q k)) 0)
    (store.u8 xa (i64.add 256 k) (load.u8 (ptr.add xa 1024) (i64.add q k)))
    (set k (i64.add k 1)))
  (store.u8 xa (i64.add 256 k) 0)
  (ret k))

;; открыть каталог и найти в нём xauth_*
(fn findxauth ((xa ptr)) i64
  (let (d i64) (sys.open xa 0x10000 0))
  (if (i64.lt d 0) (ret -1) (else (set d d)))
  (let (n i64) (sys.getdents64 d (ptr.add xa 1024) 8192))
  (sys.close d)
  (if (i64.le n 0) (ret -2) (else (set n n)))
  (ret (call findent xa n)))

;; xa+0 (dl) + xa+256 (nl) -> xa+512, вернуть длину
(fn joinpath ((xa ptr) (dl i64) (nl i64)) i64
  (let (p2 i64) (call cp2 xa 512 xa 0 dl))
  (set p2 (call cp xa p2 (ptr.add xa 256) nl))
  (store.u8 xa p2 0)
  (ret p2))

;; полный путь xauth-файла в xa+512, вернуть длину или <0
(fn authpath ((xa ptr)) i64
  (let (dl i64) (call dirpath xa))
  (let (nl i64) (call findxauth xa))
  (if (i64.lt nl 0) (ret nl) (else (set nl nl)))
  (ret (call joinpath xa dl nl)))

;; смещение 16-байтной куки в xa или <0
(fn readcookie ((xa ptr)) i64
  (if (i64.lt (call authpath xa) 0) (ret -3) (else (set xa xa)))
  (let (fd i64) (sys.open (ptr.add xa 512) 0 0))
  (if (i64.lt fd 0) (ret -4) (else (set fd fd)))
  (let (n i64) (call rd fd (ptr.add xa 1024) 8192))
  (sys.close fd)
  (if (i64.le n 0) (ret -5) (else (set n n)))
  (let (off i64) (call findp (ptr.add xa 1024) n "MIT-MAGIC-COOKIE-1" 18))
  (if (i64.lt off 0) (ret -6) (else (set off off)))
  (ret (i64.add (i64.add 1024 off) 20)))

;; ------------------------------------------------ соединение и setup

;; запрос Setup в tx: 'l', 11.0, кука MIT-MAGIC-COOKIE-1 (48 байт)
(fn mkhello ((tx ptr) (xa ptr)) i64
  (let (co i64) (call readcookie xa))
  (if (i64.lt co 0) (ret co) (else (set co co)))
  (call bzero tx 64)
  (store.u8 tx 0 108)
  (store.u16 tx 2 11)
  (store.u16 tx 6 18)
  (store.u16 tx 8 16)
  (call cp tx 12 "MIT-MAGIC-COOKIE-1" 18)
  (call cp2 tx 32 xa co 16)
  (ret 0))

;; разбор Setup: id-base, root, размеры экрана
(fn parsesetup ((st ptr) (rx ptr)) i64
  (store.i64 st 32 (load.u32 rx 12))
  (let (vlen i64) (load.u16 rx 24))
  (store.i64 st 64 vlen)
  (let (off i64) (i64.and (i64.add (i64.add 40 vlen) 3) -4))
  (set off (i64.add off (i64.mul (load.u8 rx 29) 8)))
  (store.i64 st 40 (load.u32 rx off))
  (store.i64 st 48 (load.u16 rx (i64.add off 20)))
  (store.i64 st 56 (load.u16 rx (i64.add off 22)))
  (ret 0))

(fn handshake ((st ptr) (tx ptr) (rx ptr) (xa ptr)) i64
  (if (i64.ne (call mkhello tx xa) 0) (ret -7) (else (set tx tx)))
  (if (i64.ne (call xw (load.i64 st 0) tx 48) 48) (ret -8) (else (set tx tx)))
  (if (i64.lt (call rd (load.i64 st 0) rx 8) 8) (ret -9) (else (set tx tx)))
  (if (i64.ne (load.u8 rx 0) 1) (ret -10) (else (set tx tx)))
  (let (ex i64) (i64.mul (load.u16 rx 6) 4))
  (if (i64.gt ex 60000) (ret -11) (else (set ex ex)))
  (if (i64.lt (call rd (load.i64 st 0) (ptr.add rx 8) ex) ex)
      (ret -12)
      (else (set ex ex)))
  (ret (call parsesetup st rx)))

;; путь к сокету X: argv[1] или /tmp/.X11-unix/X0; длина -> st+72, байты -> xa+16384
(fn setpath ((st ptr) (xa ptr)) i64
  (let (n i64) 0)
  (if (i64.gt (sys.argc) 1)
      (set n (call cpz xa 16384 (sys.argv 1)))
      (else (set n (call cpz xa 16384 "/tmp/.X11-unix/X0"))))
  (store.i64 st 72 n)
  (ret n))

(fn xconnect ((st ptr) (tx ptr) (rx ptr) (xa ptr)) i64
  (let (pl i64) (call setpath st xa))
  (let (fd i64) (sys.socket 1 1 0))
  (if (i64.lt fd 0) (ret fd) (else (store.i64 st 0 fd)))
  (call bzero tx 128)
  (store.u16 tx 0 1)
  (call cp2 tx 2 xa 16384 pl)
  (let (c i64) (sys.connect fd tx (i64.add 2 pl)))
  (if (i64.lt c 0) (ret c) (else (set c c)))
  (ret (call handshake st tx rx xa)))

;; --------------------------------------------------- окно и рисование

(fn mkwin ((st ptr) (tx ptr)) i64
  (let (win i64) (i64.or (load.i64 st 32) 1))
  (let (gc i64) (i64.or (load.i64 st 32) 2))
  (let (fnt i64) (i64.or (load.i64 st 32) 3))
  (store.i64 st 8 win)
  (store.i64 st 16 gc)
  (store.i64 st 24 fnt)
  (call bzero tx 512)
  ;; CreateWindow: 640x400 в точке (160,120), фон #203040, события
  (store.u8 tx 0 1)
  (store.u16 tx 2 10)
  (store.u32 tx 4 win)
  (store.u32 tx 8 (load.i64 st 40))
  (store.u16 tx 12 160)
  (store.u16 tx 14 120)
  (store.u16 tx 16 640)
  (store.u16 tx 18 400)
  (store.u16 tx 20 0)
  (store.u16 tx 22 1)
  (store.u32 tx 24 0)
  (store.u32 tx 28 (i64.or 2 0x800))
  (store.u32 tx 32 0x00203040)
  (store.u32 tx 36 (i64.or (i64.or 0x8000 1) (i64.or 0x20000 4)))
  (call xw (load.i64 st 0) tx 40)
  ;; WM_NAME = "SandyLang"
  (store.u8 tx 0 18)
  (store.u16 tx 2 9)
  (store.u32 tx 4 win)
  (store.u32 tx 8 39)
  (store.u32 tx 12 31)
  (store.u8 tx 16 8)
  (store.u32 tx 20 9)
  (call cp tx 24 "SandyLang" 9)
  (call xw (load.i64 st 0) tx 36)
  ;; MapWindow
  (store.u8 tx 0 8)
  (store.u16 tx 2 2)
  (store.u32 tx 4 win)
  (call xw (load.i64 st 0) tx 8)
  ;; CreateGC: fg/bg/graphics-exposures (4 + 4+4+4+12 = 28 байт = 7 единиц)
  (store.u8 tx 0 55)
  (store.u16 tx 2 7)
  (store.u32 tx 4 gc)
  (store.u32 tx 8 win)
  (store.u32 tx 12 (i64.or (i64.or 4 8) 0x10000))
  (store.u32 tx 16 0x00FFFFFF)
  (store.u32 tx 20 0x00000000)
  (store.u32 tx 24 0)
  (call xw (load.i64 st 0) tx 28)
  ;; OpenFont "fixed"
  (store.u8 tx 0 45)
  (store.u16 tx 2 5)
  (store.u32 tx 4 fnt)
  (store.u16 tx 8 5)
  (call cp tx 12 "fixed" 5)
  (call xw (load.i64 st 0) tx 20)
  ;; ChangeGC: GCFont
  (store.u8 tx 0 56)
  (store.u16 tx 2 4)
  (store.u32 tx 4 gc)
  (store.u32 tx 8 0x4000)
  (store.u32 tx 12 fnt)
  (call xw (load.i64 st 0) tx 16)
  (ret 0))

;; прямоугольник: rect = x | y<<16 | w<<32 | h<<48
(fn fill ((st ptr) (tx ptr) (rect i64) (color i64)) i64
  (store.u8 tx 0 56)
  (store.u16 tx 2 4)
  (store.u32 tx 4 (load.i64 st 16))
  (store.u32 tx 8 4)
  (store.u32 tx 12 color)
  (store.u8 tx 16 70)
  (store.u16 tx 18 5)
  (store.u32 tx 20 (load.i64 st 8))
  (store.u32 tx 24 (load.i64 st 16))
  (store.u16 tx 28 (i64.and rect 0xFFFF))
  (store.u16 tx 30 (i64.and (i64.shr rect 16) 0xFFFF))
  (store.u16 tx 32 (i64.and (i64.shr rect 32) 0xFFFF))
  (store.u16 tx 34 (i64.and (i64.shr rect 48) 0xFFFF))
  (ret (call xw (load.i64 st 0) tx 36)))

;; ImageText8 в точке (28, y)
(fn text ((st ptr) (tx ptr) (y i64) (s ptr) (n i64) (color i64)) i64
  (store.u8 tx 0 56)
  (store.u16 tx 2 4)
  (store.u32 tx 4 (load.i64 st 16))
  (store.u32 tx 8 4)
  (store.u32 tx 12 color)
  (store.u8 tx 16 76)
  (store.u8 tx 17 n)
  (store.u16 tx 18 (i64.add 4 (i64.div (i64.add n 3) 4)))
  (store.u32 tx 20 (load.i64 st 8))
  (store.u32 tx 24 (load.i64 st 16))
  (store.u16 tx 28 28)
  (store.u16 tx 30 y)
  (call cp tx 32 s n)
  (ret (call xw (load.i64 st 0) tx (i64.add 32 (i64.mul (i64.div (i64.add n 3) 4) 4)))))

;; вся картинка: фон, рамка, 8 столбиков, две строки текста
(fn paint ((st ptr) (tx ptr)) i64
  (call fill st tx 0x0190028000000000 0x00FF2A55)
  (call fill st tx (i64.or (i64.or 12 (i64.shl 12 16)) (i64.or (i64.shl 616 32) (i64.shl 376 48))) 0x00232B36)
  (let (i i64) 0)
  (let (c i64) 0)
  (let (x i64) 0)
  (while (i64.lt i 8)
    (set x (i64.add 28 (i64.mul i 72)))
    (if (i64.eq (i64.rem i 2) 0) (set c 0x00FFD166) (else (set c 0x002A9BFF)))
    (call fill st tx
          (i64.or (i64.or x (i64.shl 130 16))
                  (i64.or (i64.shl 56 32) (i64.shl 56 48)))
          c)
    (set i (i64.add i 1)))
  (call text st tx 60 "SandyLang on raw X11" 20 0x00FFFFFF)
  (call text st tx 250 "no libc, no Xlib - syscalls only" 32 0x008FA8BF)
  (ret 0))

;; ------------------------------------------------------- цикл событий

(fn evone ((st ptr) (tx ptr) (rx ptr)) i64
  (let (n i64) (call rd (load.i64 st 0) rx 32))
  (if (i64.lt n 32) (ret 0) (else (set n n)))
  (let (code i64) (i64.and (load.u8 rx 0) 127))
  (if (i64.eq code 0) (call xerr rx) (else (set code code)))
  (if (i64.eq code 12) (call paint st tx) (else (set code code)))
  (if (i64.eq code 2) (ret 0) (else (set code code)))
  (if (i64.eq code 4) (ret 0) (else (set code code)))
  (if (i64.eq code 33) (ret 0) (else (set code code)))
  (ret 1))

(fn xerr ((rx ptr)) i64
  (print.str "X error code ")
  (print.i64 (load.u8 rx 1))
  (ret 0))

(fn evloop ((st ptr) (tx ptr) (rx ptr)) i64
  (let (run i64) 1)
  (while (i64.eq run 1)
    (set run (call evone st tx rx)))
  (ret 0))

(fn fail ((r i64)) void
  (print.str "X11 error: ")
  (print.i64 r)
  (sys.exit 1))

(fn setupwin ((st ptr) (tx ptr) (rx ptr)) i64
  (call mkwin st tx)
  (call paint st tx)
  (ret (call evloop st tx rx)))

(fn _start () void
  (let (st ptr) (alloc_aligned 256 64))
  (let (tx ptr) (alloc_aligned 8192 64))
  (let (rx ptr) (alloc_aligned 65536 64))
  (let (xa ptr) (alloc_aligned 131072 64))
  (call bzero st 256)
  (let (r i64) (call xconnect st tx rx xa))
  (if (i64.lt r 0) (call fail r) (else (call setupwin st tx rx)))
  (sys.exit 0))
