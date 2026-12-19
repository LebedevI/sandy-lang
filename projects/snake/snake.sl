;; SandyLang Snake — игра в окне X11 без libc, Xlib и внешних библиотек.
;;
;; Запуск:  ./snake [путь-к-X-сокету]
;; Проверка логики без X-сервера: ./snake --self-test
;; Управление: стрелки/WASD, R — заново, Esc — выход.
;;
;; X-сокет создаётся с SOCK_NONBLOCK. Во время рукопожатия rd_wait повторяет
;; чтение при EAGAIN, а игровой цикл после него обрабатывает события без ожидания.
;; Ход выполняется каждые 120 мс по CLOCK_MONOTONIC.
;;
;; Память g (8 КБ): 256 координат x (+0), 256 координат y (+2048),
;; длина +4096, направление +4104, следующее +4112, еда +4120/+4128,
;; генератор +4136, счёт +4144, состояние +4152.
;; st, tx, rx и xa повторяют проект x11_window; st+80 — байты частичного события.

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

;; Блокирующее по смыслу чтение на неблокирующем X-сокете: EAGAIN = -11.
(fn rd_wait ((fd i64) (p ptr) (n i64)) i64
  (let (got i64) 0)
  (let (r i64) 1)
  (while (i64.lt got n)
    (set r (sys.read fd (ptr.add p got) (i64.sub n got)))
    (if (i64.gt r 0)
        (set got (i64.add got r))
        (else (if (i64.eq r -11) (cpu.pause) (else (ret got))))))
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
  (if (i64.lt (call rd_wait (load.i64 st 0) rx 8) 8) (ret -9) (else (set tx tx)))
  (if (i64.ne (load.u8 rx 0) 1) (ret -10) (else (set tx tx)))
  (let (ex i64) (i64.mul (load.u16 rx 6) 4))
  (if (i64.gt ex 60000) (ret -11) (else (set ex ex)))
  (if (i64.lt (call rd_wait (load.i64 st 0) (ptr.add rx 8) ex) ex)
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
  (let (fd i64) (sys.socket 1 2049 0))
  (if (i64.lt fd 0) (ret fd) (else (store.i64 st 0 fd)))
  (call bzero tx 128)
  (store.u16 tx 0 1)
  (call cp2 tx 2 xa 16384 pl)
  (let (c i64) (sys.connect fd tx (i64.add 2 pl)))
  (if (i64.and (i64.lt c 0) (i64.ne c -115)) (ret c) (else (set c c)))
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
  ;; CreateWindow: 640x672, поле 24x24 клетки по 24 пикселя.
  (store.u8 tx 0 1)
  (store.u16 tx 2 10)
  (store.u32 tx 4 win)
  (store.u32 tx 8 (load.i64 st 40))
  (store.u16 tx 12 160)
  (store.u16 tx 14 60)
  (store.u16 tx 16 640)
  (store.u16 tx 18 672)
  (store.u16 tx 20 0)
  (store.u16 tx 22 1)
  (store.u32 tx 24 0)
  (store.u32 tx 28 (i64.or 2 0x800))
  (store.u32 tx 32 0x00203040)
  (store.u32 tx 36 (i64.or (i64.or 0x8000 1) (i64.or 0x20000 4)))
  (call xw (load.i64 st 0) tx 40)
  ;; WM_NAME = "Sandy Snake"
  (store.u8 tx 0 18)
  (store.u16 tx 2 9)
  (store.u32 tx 4 win)
  (store.u32 tx 8 39)
  (store.u32 tx 12 31)
  (store.u8 tx 16 8)
  (store.u32 tx 20 11)
  (call cp tx 24 "Sandy Snake" 11)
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

;; ImageText8 в произвольной точке окна.
(fn textat ((st ptr) (tx ptr) (pos i64) (s ptr) (n i64) (color i64)) i64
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
  (store.u16 tx 28 (i64.and pos 0xFFFF))
  (store.u16 tx 30 (i64.and (i64.shr pos 16) 0xFFFF))
  (call cp tx 32 s n)
  (ret (call xw (load.i64 st 0) tx (i64.add 32 (i64.mul (i64.div (i64.add n 3) 4) 4)))))

(fn text ((st ptr) (tx ptr) (y i64) (s ptr) (n i64) (color i64)) i64
  (ret (call textat st tx (i64.or 28 (i64.shl y 16)) s n color)))

;; ------------------------------------------------------- игровая логика

(fn next_rand ((g ptr)) i64
  (let (r i64) (i64.add (i64.mul (load.i64 g 4136) 6364136223846793007)
                        1442695040888963407))
  (store.i64 g 4136 r)
  (ret (i64.and r 0x7fffffff)))

(fn place_food ((g ptr)) i64
  (let (valid i64) 0)
  (let (i i64) 0)
  (while (i64.eq valid 0)
    (store.i64 g 4120 (i64.rem (call next_rand g) 24))
    (store.i64 g 4128 (i64.rem (call next_rand g) 24))
    (set valid 1)
    (set i 0)
    (while (i64.lt i (load.i64 g 4096))
      (if (i64.and (i64.eq (load.i64 g 4120) (load.i64 g (i64.mul i 8)))
                   (i64.eq (load.i64 g 4128) (load.i64 g (i64.add 2048 (i64.mul i 8)))))
          (set valid 0)
          (else (set valid valid)))
      (set i (i64.add i 1))))
  (ret 0))

(fn reset_game ((g ptr)) i64
  (store.i64 g 4096 3)
  (store.i64 g 4104 1)
  (store.i64 g 4112 1)
  (store.i64 g 4144 0)
  (store.i64 g 4152 0)
  (store.i64 g 0 12)
  (store.i64 g 8 11)
  (store.i64 g 16 10)
  (store.i64 g 2048 12)
  (store.i64 g 2056 12)
  (store.i64 g 2064 12)
  (call place_food g)
  (ret 0))

;; Направления: 0 — вверх, 1 — вправо, 2 — вниз, 3 — влево.
(fn turn ((g ptr) (nd i64)) i64
  (let (d i64) (load.i64 g 4104))
  (if (i64.or (i64.lt nd 0) (i64.gt nd 3)) (ret 0) (else (set nd nd)))
  (if (i64.or (i64.or (i64.and (i64.eq d 0) (i64.eq nd 2))
                      (i64.and (i64.eq d 2) (i64.eq nd 0)))
              (i64.or (i64.and (i64.eq d 1) (i64.eq nd 3))
                      (i64.and (i64.eq d 3) (i64.eq nd 1))))
      (ret 0)
      (else (store.i64 g 4112 nd)))
  (ret 1))

(fn step ((g ptr)) i64
  (if (i64.ne (load.i64 g 4152) 0) (ret 0) (else (set g g)))
  (store.i64 g 4104 (load.i64 g 4112))
  (let (d i64) (load.i64 g 4104))
  (let (nx i64) (load.i64 g 0))
  (let (ny i64) (load.i64 g 2048))
  (if (i64.eq d 0) (set ny (i64.sub ny 1)) (else (set ny ny)))
  (if (i64.eq d 2) (set ny (i64.add ny 1)) (else (set ny ny)))
  (if (i64.eq d 1) (set nx (i64.add nx 1)) (else (set nx nx)))
  (if (i64.eq d 3) (set nx (i64.sub nx 1)) (else (set nx nx)))
  (if (i64.or (i64.or (i64.lt nx 0) (i64.ge nx 24))
              (i64.or (i64.lt ny 0) (i64.ge ny 24)))
      (store.i64 g 4152 1)
      (else (set g g)))
  (if (i64.ne (load.i64 g 4152) 0) (ret 0) (else (set g g)))
  (let (eat i64) 0)
  (if (i64.and (i64.eq nx (load.i64 g 4120)) (i64.eq ny (load.i64 g 4128)))
      (set eat 1)
      (else (set eat eat)))
  (let (limit i64) (load.i64 g 4096))
  (if (i64.eq eat 0) (set limit (i64.sub limit 1)) (else (set limit limit)))
  (let (i i64) 1)
  (let (hit i64) 0)
  (while (i64.and (i64.lt i limit) (i64.eq hit 0))
    (let (bx i64) (load.i64 g (i64.mul i 8)))
    (let (by i64) (load.i64 g (i64.add 2048 (i64.mul i 8))))
    (if (i64.and (i64.eq nx bx) (i64.eq ny by))
        (set hit 1)
        (else (set hit hit)))
    (set i (i64.add i 1)))
  (if (i64.eq hit 1)
      (store.i64 g 4152 1)
      (else (set g g)))
  (if (i64.ne (load.i64 g 4152) 0) (ret 0) (else (set g g)))
  (let (new_len i64) (i64.add (load.i64 g 4096) eat))
  (if (i64.gt new_len 256)
      (store.i64 g 4152 2)
      (else (set g g)))
  (if (i64.ne (load.i64 g 4152) 0) (ret 0) (else (set g g)))
  (set i (i64.sub new_len 1))
  (while (i64.gt i 0)
    (store.i64 g (i64.mul i 8) (load.i64 g (i64.mul (i64.sub i 1) 8)))
    (store.i64 g (i64.add 2048 (i64.mul i 8))
               (load.i64 g (i64.add 2048 (i64.mul (i64.sub i 1) 8))))
    (set i (i64.sub i 1)))
  (store.i64 g 0 nx)
  (store.i64 g 2048 ny)
  (store.i64 g 4096 new_len)
  (if (i64.eq eat 1)
      (store.i64 g 4144 (i64.add (load.i64 g 4144) 1))
      (else (set g g)))
  (if (i64.eq eat 1) (call place_food g) (else (set g g)))
  (ret 0))

;; ----------------------------------------------------------- отрисовка

(fn paint ((st ptr) (tx ptr) (rx ptr) (g ptr)) i64
  (call fill st tx 0x02A0028000000000 0x00101820)
  (call text st tx 24 "SNAKE - SandyLang" 17 0x00FFFFFF)
  (call cp rx 1024 "SCORE " 6)
  (let (score_len i64) (call pdec rx 1030 (load.i64 g 4144)))
  (set score_len (i64.sub score_len 1024))
  (call text st tx 44 (ptr.add rx 1024) score_len 0x00A0C0D0)
  (call fill st tx 0x02480248003C001C 0x00304858)
  (call fill st tx 0x0240024000400020 0x00182830)
  (let (food_x i64) (load.i64 g 4120))
  (let (food_y i64) (load.i64 g 4128))
  (set food_x (i64.mul food_x 24))
  (set food_y (i64.mul food_y 24))
  (set food_x (i64.add food_x 34))
  (set food_y (i64.add food_y 66))
  (set food_y (i64.shl food_y 16))
  (let (food_rect i64) (i64.or food_x food_y))
  (set food_rect (i64.or food_rect 0x0014001400000000))
  (call fill st tx food_rect 0x00FF5555)
  (let (i i64) 0)
  (let (color i64) 0)
  (while (i64.lt i (load.i64 g 4096))
    (if (i64.eq i 0) (set color 0x0088FF88) (else (set color 0x0038C878)))
    (let (body_x i64) (load.i64 g (i64.mul i 8)))
    (let (body_y i64) (load.i64 g (i64.add 2048 (i64.mul i 8))))
    (set body_x (i64.mul body_x 24))
    (set body_y (i64.mul body_y 24))
    (set body_x (i64.add body_x 34))
    (set body_y (i64.add body_y 66))
    (set body_y (i64.shl body_y 16))
    (let (body_rect i64) (i64.or body_x body_y))
    (set body_rect (i64.or body_rect 0x0014001400000000))
    (call fill st tx body_rect color)
    (set i (i64.add i 1)))
  (if (i64.ne (load.i64 g 4152) 0)
      (call fill st tx 0x0068019001180078 0x00101018)
      (else (set g g)))
  (if (i64.eq (load.i64 g 4152) 1)
      (call textat st tx (i64.or 264 (i64.shl 316 16)) "GAME OVER" 9 0x00FF6666)
      (else (set g g)))
  (if (i64.eq (load.i64 g 4152) 2)
      (call textat st tx (i64.or 272 (i64.shl 316 16)) "YOU WIN" 7 0x0088FF88)
      (else (set g g)))
  (if (i64.ne (load.i64 g 4152) 0)
      (call textat st tx (i64.or 224 (i64.shl 348 16)) "Press R to restart" 18 0x00FFFFFF)
      (else (set g g)))
  (ret 0))

;; ------------------------------------------------------- цикл событий

(fn xerr ((rx ptr)) i64
  (print.str "X error code ")
  (print.i64 (load.u8 rx 1))
  (ret 0))

;; 0 = выйти, 1 = событие обработано, 2 = событий пока нет.
(fn evone ((st ptr) (tx ptr) (rx ptr) (g ptr)) i64
  (let (pending i64) (load.i64 st 80))
  (let (n i64) (sys.read (load.i64 st 0) (ptr.add rx pending) (i64.sub 32 pending)))
  (if (i64.eq n -11) (ret 2) (else (set n n)))
  (if (i64.le n 0) (ret 0) (else (set n n)))
  (set pending (i64.add pending n))
  (store.i64 st 80 pending)
  (if (i64.lt pending 32) (ret 2) (else (set pending pending)))
  (store.i64 st 80 0)
  (let (code i64) (i64.and (load.u8 rx 0) 127))
  (if (i64.eq code 0) (call xerr rx) (else (set code code)))
  (if (i64.eq code 12) (call paint st tx rx g) (else (set code code)))
  (if (i64.eq code 2)
      (let (key i64) (load.u8 rx 1))
      (if (i64.eq key 9) (ret 0) (else (set key key)))
      (if (i64.or (i64.eq key 27) (i64.eq key 36)) (call reset_game g) (else (set key key)))
      (let (nd i64) (load.i64 g 4112))
      (if (i64.or (i64.eq key 111) (i64.eq key 25)) (set nd 0) (else (set nd nd)))
      (if (i64.or (i64.eq key 114) (i64.eq key 40)) (set nd 1) (else (set nd nd)))
      (if (i64.or (i64.eq key 116) (i64.eq key 39)) (set nd 2) (else (set nd nd)))
      (if (i64.or (i64.eq key 113) (i64.eq key 38)) (set nd 3) (else (set nd nd)))
      (call turn g nd)
      (else (set code code)))
  (if (i64.eq code 33) (ret 0) (else (set code code)))
  (if (i64.eq code 17) (ret 0) (else (set code code)))
  (ret 1))

(fn evloop ((st ptr) (tx ptr) (rx ptr) (g ptr)) i64
  (let (run i64) 1)
  (let (last i64) (time.now_ns))
  (while (i64.eq run 1)
    (let (ev i64) 1)
    (while (i64.and (i64.eq run 1) (i64.eq ev 1))
      (set ev (call evone st tx rx g))
      (if (i64.eq ev 0) (set run 0) (else (set run run))))
    (if (i64.eq run 1)
        (let (now i64) (time.now_ns))
        (if (i64.ge (i64.sub now last) 120000000)
            (call step g)
            (set last now)
            (call paint st tx rx g)
            (else (cpu.pause)))
        (else (set run run))))
  (ret 0))

;; ------------------------------------------------------- самопроверка

(fn expect ((value i64) (code i64)) void
  (if (i64.ne value 1)
      (print.str "snake self-test failed: ")
      (print.i64 code)
      (sys.exit code)))

(fn self_test ((g ptr)) i64
  (call reset_game g)
  (call expect (i64.eq (load.i64 g 4096) 3) 1)
  (call expect (i64.eq (load.i64 g 4144) 0) 2)
  (store.i64 g 4120 13)
  (store.i64 g 4128 12)
  (call step g)
  (call expect (i64.eq (load.i64 g 4096) 4) 3)
  (call expect (i64.eq (load.i64 g 4144) 1) 4)
  (call expect (i64.eq (load.i64 g 0) 13) 5)
  (call expect (i64.eq (call turn g 3) 0) 6)
  (call expect (i64.eq (load.i64 g 4112) 1) 7)

  (call reset_game g)
  (store.i64 g 0 23)
  (store.i64 g 2048 5)
  (store.i64 g 4120 0)
  (store.i64 g 4128 0)
  (call step g)
  (call expect (i64.eq (load.i64 g 4152) 1) 8)

  (call reset_game g)
  (store.i64 g 4096 5)
  (store.i64 g 4104 0)
  (store.i64 g 4112 0)
  (store.i64 g 0 5)
  (store.i64 g 8 4)
  (store.i64 g 16 4)
  (store.i64 g 24 5)
  (store.i64 g 32 6)
  (store.i64 g 2048 5)
  (store.i64 g 2056 5)
  (store.i64 g 2064 4)
  (store.i64 g 2072 4)
  (store.i64 g 2080 4)
  (store.i64 g 4120 0)
  (store.i64 g 4128 0)
  (call step g)
  (call expect (i64.eq (load.i64 g 4152) 1) 9)

  (call reset_game g)
  (store.i64 g 4096 4)
  (store.i64 g 4104 0)
  (store.i64 g 4112 0)
  (store.i64 g 0 5)
  (store.i64 g 8 4)
  (store.i64 g 16 4)
  (store.i64 g 24 5)
  (store.i64 g 2048 5)
  (store.i64 g 2056 5)
  (store.i64 g 2064 4)
  (store.i64 g 2072 4)
  (store.i64 g 4120 0)
  (store.i64 g 4128 0)
  (call step g)
  (call expect (i64.eq (load.i64 g 4152) 0) 10)
  (call expect (i64.eq (load.i64 g 0) 5) 11)
  (call expect (i64.eq (load.i64 g 2048) 4) 12)
  (print.str "snake self-test: ok\n")
  (ret 0))

(fn fail ((r i64)) void
  (print.str "X11 error: ")
  (print.i64 r)
  (sys.exit 1))

(fn setupwin ((st ptr) (tx ptr) (rx ptr) (g ptr)) i64
  (call mkwin st tx)
  (call paint st tx rx g)
  (ret (call evloop st tx rx g)))

(fn _start () void
  (let (g ptr) (alloc_aligned 8192 64))
  (call bzero g 8192)
  (store.i64 g 4136 (time.now_ns))
  (if (i64.gt (sys.argc) 1)
      (if (i64.eq (call eqp (sys.argv 1) 0 "--self-test" 11) 1)
          (call self_test g)
          (sys.exit 0)))
  (call reset_game g)
  (let (st ptr) (alloc_aligned 256 64))
  (let (tx ptr) (alloc_aligned 8192 64))
  (let (rx ptr) (alloc_aligned 65536 64))
  (let (xa ptr) (alloc_aligned 131072 64))
  (call bzero st 256)
  (let (r i64) (call xconnect st tx rx xa))
  (if (i64.lt r 0) (call fail r) (else (call setupwin st tx rx g)))
  (sys.exit 0))
