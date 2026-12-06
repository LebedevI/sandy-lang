;; nbody.sl — столкновение двух спиральных галактик (N = 2048 тел, 2D, f64).
;;
;; Физика: гравитация O(N^2) на vec4d (4 тела за итерацию внутреннего цикла),
;; сглаживание Пламмера eps2 = 0.15, интегратор Velocity Verlet (Kick-Drift-Kick)
;; с шагом dt = 0.004 и 4 подшагами на кадр.
;;
;; Параллельность: 4 постоянных воркера (thread.spawn + futex-барьер), каждый
;; считает свои 512 тел и рисует свои звёзды; барьер один на подшаг — он
;; гарантирует, что чужие позиции обновлены до чтения.
;;
;; Вывод: PPM P6 1280x720 в stdout (кадр за кадром) -> ffmpeg в mp4.
;; Диагностика (энергия, GInteractions/s, GFLOPS) — в stderr, чтобы не портить PPM.
;;
;; Запуск: nbody [frames]   (по умолчанию 300 кадров = 10 с при 30 FPS)

;; ================= инициализация =================

;; Xorshift64: состояние в памяти (единый поток на этапе init).
(fn lcg ((st ptr)) i64
  (let (x i64) (load.i64 st 0))
  (set x (i64.xor x (i64.shl x 13)))
  (set x (i64.xor x (i64.shr x 7)))
  (set x (i64.xor x (i64.shl x 17)))
  (store.i64 st 0 x)
  (ret x))

;; sin(x) на |x| <= pi/4 по схеме Горнера: x*(1 + x2*(-1/6 + x2*(1/120 + ...)))
;; коэффициенты: -1/39916800, 1/362880, -1/5040, 1/120, -1/6
(fn sin_t ((x f64)) f64
  (let (x2 f64) (f64.mul x x))
  (let (p f64) -0.00000002505210838544172)
  (set p (f64.add (f64.mul p x2) 0.0000027557319223985893))
  (set p (f64.add (f64.mul p x2) -0.0001984126984126984))
  (set p (f64.add (f64.mul p x2) 0.008333333333333333))
  (set p (f64.add (f64.mul p x2) -0.16666666666666666))
  (ret (f64.add x (f64.mul (f64.mul x x2) p))))

;; cos(x) на |x| <= pi/4: 1 + x2*(-1/2 + x2*(1/24 + x2*(-1/720 + ...)))
(fn cos_t ((x f64)) f64
  (let (x2 f64) (f64.mul x x))
  (let (p f64) -0.00000027557319223986)
  (set p (f64.add (f64.mul p x2) 0.000024801587301587302))

  (set p (f64.add (f64.mul p x2) -0.001388888888888889))
  (set p (f64.add (f64.mul p x2) 0.041666666666666664))
  (set p (f64.add (f64.mul p x2) -0.5))
  (ret (f64.add 1.0 (f64.mul x2 p))))

;; Скалярный sqrt через vsqrtpd: sqrt четырёх одинаковых значений, reduce_add_pd
;; даёт 4*sqrt, деление на 4 точно (степень двойки).
(fn sqrt1 ((x f64)) f64
  (let (v vec4d) (avx.sqrt_pd (avx.broadcast_sd x)))
  (ret (f64.mul (avx.reduce_add_pd v) 0.25)))

;; Модуль без f64.abs: |x| = sqrt(x*x).
(fn fabs ((x f64)) f64
  (ret (call sqrt1 (f64.mul x x))))

;; Одна галактика: ядро + 1023 звезды в диске R in [0.8, 7.0],
;; круговая скорость v = sqrt(G*M_core/r), вращение по/против часовой.
(fn place ((g i64) (ctx ptr)) void
  (let (st ptr) (alloc_aligned 64 64))
  (if (i64.eq g 0)
    (store.i64 st 0 0x2545F4914F6CDD1D)
    (else (store.i64 st 0 0x1234567890ABCDEF)))
  (let (px ptr) (load.ptr ctx 0))
  (let (py ptr) (load.ptr ctx 8))
  (let (vx ptr) (load.ptr ctx 16))
  (let (vy ptr) (load.ptr ctx 24))
  (let (ms ptr) (load.ptr ctx 48))
  (let (base i64) (i64.mul g 1024))
  (let (o i64) (i64.mul base 8))
  ;; ядро — тело 0 (галактика A) или 1024 (B)
  (if (i64.eq g 0)
    (store.f64 px o -7.5)
    (store.f64 py o -2.5)
    (store.f64 vx o 0.85)
    (store.f64 vy o 0.25)
    (store.f64 ms o 800.0)
    (else
      (store.f64 px o 7.5)
      (store.f64 py o 2.5)
      (store.f64 vx o -0.85)
      (store.f64 vy o -0.25)
      (store.f64 ms o 650.0)))
  (let (cx f64) (load.f64 px o))
  (let (cy f64) (load.f64 py o))
  (let (cvx f64) (load.f64 vx o))
  (let (cvy f64) (load.f64 vy o))
  (let (mc f64) (load.f64 ms o))
  (let (k i64) 1)
  (while (i64.lt k 1024)
    (let (i i64) (i64.add base k))
    (let (oi i64) (i64.mul i 8))
    ;; радиус: u in [0,1), r = 0.8 + 6.2*u
    (let (r1 i64) (i64.and (i64.shr (call lcg st) 11) 0x3FFFFFFF))
    (let (u f64) (f64.mul (i64.to_f64 r1) 0.0000000009313225746154785))
    (let (r f64) (f64.add 0.8 (f64.mul u 6.2)))
    ;; угол: квадрант q и x in [-pi/4, pi/4] (sin/cos Тейлора точны на этом отрезке)
    (let (q i64) (i64.and (call lcg st) 3))
    (let (r3 i64) (i64.and (i64.shr (call lcg st) 11) 0x3FFFFFFF))
    (let (u3 f64) (f64.mul (i64.to_f64 r3) 0.0000000009313225746154785))
    (let (x f64) (f64.mul (f64.sub u3 0.5) 1.5707963267948966))
    (let (s f64) (call sin_t x))
    (let (c f64) (call cos_t x))
    ;; (cos t, sin t) по квадранту
    (let (ct f64) c)
    (let (sn f64) s)
    (if (i64.eq q 1)
      (set ct (f64.sub 0.0 s))
      (set sn c)
      (else (set ct ct)))
    (if (i64.eq q 2)
      (set ct (f64.sub 0.0 c))
      (set sn (f64.sub 0.0 s))
      (else (set ct ct)))
    (if (i64.eq q 3)
      (set ct s)
      (set sn (f64.sub 0.0 c))
      (else (set ct ct)))
    ;; позиция: центр + r*(cos, sin)
    (store.f64 px oi (f64.add cx (f64.mul r ct)))
    (store.f64 py oi (f64.add cy (f64.mul r sn)))
    ;; скорость: центр + v_circ * направление вращения, с разбросом 12%
    ;; (без него звёзды идут строго по окружностям и диск выглядит кольцами)
    (let (r4 i64) (i64.and (i64.shr (call lcg st) 11) 0x3FFFFFFF))
    (let (u4 f64) (f64.mul (i64.to_f64 r4) 0.0000000009313225746154785))
    (let (jit f64) (f64.add 1.0 (f64.mul (f64.sub u4 0.5) 0.12)))
    ;; круговая скорость для СГЛАЖЕННОГО потенциала:
    ;; v^2 = G*M*r^2 / (r^2+eps2)^1.5, eps2 = 0.4
    (let (r2s f64) (f64.add (f64.mul r r) 0.4))
    (let (r3s f64) (f64.mul r2s (call sqrt1 r2s)))
    (let (vc f64)
      (f64.mul jit (call sqrt1 (f64.div (f64.mul mc (f64.mul r r)) r3s))))
    (if (i64.eq g 0)
      ;; против часовой: (-sin, cos)
      (store.f64 vx oi (f64.add cvx (f64.mul vc (f64.sub 0.0 sn))))
      (store.f64 vy oi (f64.add cvy (f64.mul vc ct)))
      (else
        ;; по часовой: (sin, -cos)
        (store.f64 vx oi (f64.add cvx (f64.mul vc sn)))
        (store.f64 vy oi (f64.add cvy (f64.mul vc (f64.sub 0.0 ct))))))
    (store.f64 ms oi 0.05)
    (set k (i64.add k 1)))
  (ret))

;; ================= физика =================

;; Ускорение тела i от всех N тел: 4 тела за итерацию внутреннего цикла.
;; Тело на себя даёт dx=dy=0 и ровно нулевой вклад, деления на ноль нет
;; благодаря eps2 (сглаживание Пламмера).
(fn acc_body ((i i64) (px ptr) (py ptr) (ms ptr) (axp ptr) (ayp ptr)) void
  (let (off i64) (i64.mul i 8))
  (let (xi vec4d) (avx.broadcast_sd (load.f64 px off)))
  (let (yi vec4d) (avx.broadcast_sd (load.f64 py off)))
  (let (accx vec4d) (avx.broadcast_sd 0.0))
  (let (accy vec4d) (avx.broadcast_sd 0.0))
  (let (eps vec4d) (avx.broadcast_sd 0.4))
  (let (j i64) 0)
  (while (i64.lt j 16384)
    (let (dx vec4d) (avx.sub_pd (avx.load_pd px j) xi))
    (let (dy vec4d) (avx.sub_pd (avx.load_pd py j) yi))
    (let (r2 vec4d)
      (avx.add_pd (avx.add_pd (avx.mul_pd dx dx) (avx.mul_pd dy dy)) eps))
    (let (r3 vec4d) (avx.mul_pd r2 (avx.sqrt_pd r2)))
    (let (inv vec4d) (avx.div_pd (avx.load_pd ms j) r3))
    (set accx (avx.add_pd accx (avx.mul_pd dx inv)))
    (set accy (avx.add_pd accy (avx.mul_pd dy inv)))
    (set j (i64.add j 32)))
  (store.f64 axp off (avx.reduce_add_pd accx))
  (store.f64 ayp off (avx.reduce_add_pd accy))
  (ret))

;; Ускорения для полосы тел [s, e).
(fn acc_range ((ctx ptr) (s i64) (e i64)) void
  (let (px ptr) (load.ptr ctx 0))
  (let (py ptr) (load.ptr ctx 8))
  (let (ms ptr) (load.ptr ctx 48))
  (let (ax ptr) (load.ptr ctx 32))
  (let (ay ptr) (load.ptr ctx 40))
  (let (i i64) s)
  (while (i64.lt i e)
    (call acc_body i px py ms ax ay)
    (set i (i64.add i 1)))
  (ret))

;; v += dtk * a  (0.002 — полушаг, 0.004 — полный)
(fn kick ((ctx ptr) (s i64) (e i64) (dtk f64)) void
  (let (vx ptr) (load.ptr ctx 16))
  (let (vy ptr) (load.ptr ctx 24))
  (let (ax ptr) (load.ptr ctx 32))
  (let (ay ptr) (load.ptr ctx 40))
  (let (i i64) s)
  (while (i64.lt i e)
    (let (o i64) (i64.mul i 8))
    (store.f64 vx o (f64.add (load.f64 vx o) (f64.mul dtk (load.f64 ax o))))
    (store.f64 vy o (f64.add (load.f64 vy o) (f64.mul dtk (load.f64 ay o))))
    (set i (i64.add i 1)))
  (ret))

;; x += dt * v
(fn drift ((ctx ptr) (s i64) (e i64) (dt f64)) void
  (let (px ptr) (load.ptr ctx 0))
  (let (py ptr) (load.ptr ctx 8))
  (let (vx ptr) (load.ptr ctx 16))
  (let (vy ptr) (load.ptr ctx 24))
  (let (i i64) s)
  (while (i64.lt i e)
    (let (o i64) (i64.mul i 8))
    (store.f64 px o (f64.add (load.f64 px o) (f64.mul dt (load.f64 vx o))))
    (store.f64 py o (f64.add (load.f64 py o) (f64.mul dt (load.f64 vy o))))
    (set i (i64.add i 1)))
  (ret))

;; ================= рендеринг =================

;; Сложение с насыщением до 255 (аддитивное свечение, байт не переполняется).
(fn sat8 ((a i64) (b i64)) i64
  (let (s i64) (i64.add a b))
  (if (i64.gt s 255) (ret 255) (else (ret s))))

;; Приглушить строки [r0, r1): каждый байт умножить на 3/4 (шлейфы звёзд).
(fn dim_rows ((fb ptr) (r0 i64) (r1 i64)) void
  (let (off i64) (i64.mul r0 3840))
  (let (end i64) (i64.mul r1 3840))
  (while (i64.lt off end)
    (store.u8 fb off (i64.shr (i64.mul (load.u8 fb off) 3) 2))
    (set off (i64.add off 1)))
  (ret))

;; Пиксель (sx, sy): rgb = r + g*256 + b*65536, аддитивно с насыщением.
(fn plot ((fb ptr) (sx i64) (sy i64) (rgb i64)) void
  (if (i64.lt sx 0) (ret) (else (set sx sx)))
  (if (i64.ge sx 1280) (ret) (else (set sx sx)))
  (if (i64.lt sy 0) (ret) (else (set sy sy)))
  (if (i64.ge sy 720) (ret) (else (set sy sy)))
  (let (o i64) (i64.add (i64.mul sy 3840) (i64.mul sx 3)))
  (store.u8 fb o (call sat8 (load.u8 fb o) (i64.and rgb 255)))
  (store.u8 fb (i64.add o 1)
    (call sat8 (load.u8 fb (i64.add o 1)) (i64.and (i64.shr rgb 8) 255)))
  (store.u8 fb (i64.add o 2)
    (call sat8 (load.u8 fb (i64.add o 2)) (i64.and (i64.shr rgb 16) 255)))
  (ret))

;; Пиксель звезды: цвет ЗАМЕЩАЕТСЯ (без накопления) — иначе в плотной части
;; диска аддитивное свечение выбеливает и голубые, и золотые звёзды.
(fn plot_set ((fb ptr) (sx i64) (sy i64) (rgb i64)) void
  (if (i64.lt sx 0) (ret) (else (set sx sx)))
  (if (i64.ge sx 1280) (ret) (else (set sx sx)))
  (if (i64.lt sy 0) (ret) (else (set sy sy)))
  (if (i64.ge sy 720) (ret) (else (set sy sy)))
  (let (o i64) (i64.add (i64.mul sy 3840) (i64.mul sx 3)))
  (store.u8 fb o (i64.and rgb 255))
  (store.u8 fb (i64.add o 1) (i64.and (i64.shr rgb 8) 255))
  (store.u8 fb (i64.add o 2) (i64.and (i64.shr rgb 16) 255))
  (ret))

;; Звезда: мировые координаты -> экранные (53.33 px на единицу мира).
(fn splat ((fb ptr) (px ptr) (py ptr) (i i64) (rgb i64)) void
  (let (o i64) (i64.mul i 8))
  (let (fx f64) (load.f64 px o))
  (let (fy f64) (load.f64 py o))
  (let (sx i64) (f64.to_i64 (f64.add 640.0 (f64.mul fx 53.333333333333336))))
  (let (sy i64) (f64.to_i64 (f64.sub 360.0 (f64.mul fy 53.333333333333336))))
  ;; 2x2: одиночный пиксель при кодировании в yuv420p (4:2:0) теряет цвет —
  ;; хрома усредняется по блоку 2x2 и звёзды становятся серыми
  (call plot_set fb sx sy rgb)
  (call plot_set fb (i64.add sx 1) sy rgb)
  (call plot_set fb sx (i64.add sy 1) rgb)
  (call plot_set fb (i64.add sx 1) (i64.add sy 1) rgb)
  (ret))

;; Ядро галактики — квадрат 3x3 того же цвета.
(fn splat_core ((fb ptr) (px ptr) (py ptr) (i i64) (rgb i64)) void
  (let (o i64) (i64.mul i 8))
  (let (fx f64) (load.f64 px o))
  (let (fy f64) (load.f64 py o))
  (let (sx i64) (f64.to_i64 (f64.add 640.0 (f64.mul fx 53.333333333333336))))
  (let (sy i64) (f64.to_i64 (f64.sub 360.0 (f64.mul fy 53.333333333333336))))
  (let (dx i64) -1)
  (while (i64.le dx 1)
    (let (dy i64) -1)
    (while (i64.le dy 1)
      (call plot fb (i64.add sx dx) (i64.add sy dy) rgb)
      (set dy (i64.add dy 1)))
    (set dx (i64.add dx 1)))
  (ret))

;; Кадр: приглушение своих строк + звёзды своей полосы.
(fn render ((ctx ptr) (slot i64)) void
  (let (fb ptr) (load.ptr ctx 56))
  (let (px ptr) (load.ptr ctx 0))
  (let (py ptr) (load.ptr ctx 8))
  (let (r0 i64) (i64.mul slot 180))
  (call dim_rows fb r0 (i64.add r0 180))
  (let (s i64) (i64.mul slot 512))
  (let (e i64) (i64.add s 512))
  (let (i i64) s)
  (while (i64.lt i e)
    (if (i64.lt i 1024)
      (if (i64.eq i 0)
        (call splat_core fb px py i 0xFFFFFF)
        (else (call splat fb px py i 0xDC912E)))
      (else
        (if (i64.eq i 1024)
          (call splat_core fb px py i 0xC8F0FF)
          (else (call splat fb px py i 0x50A5E6)))))
    (set i (i64.add i 1)))
  (ret))

;; ================= синхронизация =================

;; Барьер на 4 воркера БЕЗ сброса счётчика: монотонный счётчик приходов,
;; каждый ждёт, пока он дойдёт до следующей границы кратности 4.
;; Вариант «последний обнуляет счётчик» ловит ABA: поток, пришедший сразу после
;; обнуления, принимает чужой барьер за свой и засыпает до следующего — это
;; давало редкие зависания под нагрузкой (ffmpeg на пайпе).
(fn barrier ((ctx ptr)) void
  (let (bc ptr) (ptr.add ctx 80))
  (let (c i64) (atomic.add_i64 bc 0 1))
  ;; последний пришедший будит остальных (без wake спящие не проснутся)
  (if (i64.eq (i64.rem c 4) 3)
    (let (w i64) (sys.futex_wake bc 4))
    (else (set c c)))
  (let (target i64) (i64.mul (i64.add (i64.div c 4) 1) 4))
  (let (cur i64) (atomic.load_i64 bc 0))
  (while (i64.lt cur target)
    (let (r i64) (sys.futex_wait bc cur))
    (set cur (atomic.load_i64 bc 0)))
  (ret))

;; Один подшаг: velocity Verlet (kick-drift | barrier | acc | kick).
(fn substep ((ctx ptr) (s i64) (e i64)) void
  (call kick ctx s e 0.002)
  (call drift ctx s e 0.004)
  (call barrier ctx)
  (call acc_range ctx s e)
  (call kick ctx s e 0.002)
  ;; второй барьер: следующий подшаг пишет x в drift, а отстающий поток мог
  ;; ещё читать x в acc — без барьера результат зависел бы от планировщика
  (call barrier ctx)
  (ret))

;; ================= воркер =================

(fn worker ((arg ptr)) void
  (let (ctx ptr) arg)
  (let (slot i64) (atomic.add_i64 ctx 96 1))
  (let (s i64) (i64.mul slot 512))
  (let (e i64) (i64.add s 512))
  ;; начальное ускорение: барьер гарантирует, что все тела расставлены
  (call barrier ctx)
  (call acc_range ctx s e)
  ;; барьер после стартового acc: иначе шустрый поток успеет сдвинуть x в
  ;; первом подшаге, пока отстающий ещё читает x в стартовом acc
  (call barrier ctx)
  (let (seen i64) 0)
  (let (quit i64) 0)
  (while (i64.eq quit 0)
    (let (f i64) (atomic.load_i64 ctx 64))
    (if (i64.eq f seen)
      (let (r i64) (sys.futex_wait (ptr.add ctx 64) f))
      (else
        (set seen f)
        (if (i64.gt f 300)
          (set quit 1)
          (else
            (call substep ctx s e)
            (call substep ctx s e)
            (call substep ctx s e)
            (call substep ctx s e)
            (call render ctx slot)
            (let (d i64) (atomic.add_i64 ctx 72 1))
            (let (w i64) (sys.futex_wake (ptr.add ctx 72) 1)))))))
  (ret))

;; ================= энергия =================

;; E = E_kin + E_pot. E_pot по всем парам дважды -> 0.5; вклад «тело на себя»
;; (m_i^2/sqrt(eps2)) вычитается аналитически.
(fn energy ((ctx ptr) (out ptr)) void
  (let (px ptr) (load.ptr ctx 0))
  (let (py ptr) (load.ptr ctx 8))
  (let (vx ptr) (load.ptr ctx 16))
  (let (vy ptr) (load.ptr ctx 24))
  (let (ms ptr) (load.ptr ctx 48))
  (let (kin f64) 0.0)
  (let (i i64) 0)
  (while (i64.lt i 2048)
    (let (o i64) (i64.mul i 8))
    (let (vxi f64) (load.f64 vx o))
    (let (vyi f64) (load.f64 vy o))
    (let (v2 f64) (f64.add (f64.mul vxi vxi) (f64.mul vyi vyi)))
    (set kin (f64.add kin (f64.mul (f64.mul (load.f64 ms o) v2) 0.5)))
    (set i (i64.add i 1)))
  (store.f64 out 0 kin)
  (let (pot f64) 0.0)
  (let (a i64) 0)
  (while (i64.lt a 2048)
    (set pot (f64.add pot (call pot_body a px py ms)))
    (set a (i64.add a 1)))
  (let (sumsq f64) 0.0)
  (let (j i64) 0)
  (while (i64.lt j 2048)
    (let (oj i64) (i64.mul j 8))
    (let (mj f64) (load.f64 ms oj))
    (set sumsq (f64.add sumsq (f64.mul mj mj)))
    (set j (i64.add j 1)))
  ;; 1/sqrt(0.15) = 2.581988897471611
  (set pot (f64.sub pot (f64.mul sumsq 1.5811388300841898)))
  (store.f64 out 8 (f64.mul pot -0.5))
  (ret))

;; Сумма m_i*m_j/r_ij по всем j (векторно, 4 тела за итерацию).
(fn pot_body ((i i64) (px ptr) (py ptr) (ms ptr)) f64
  (let (off i64) (i64.mul i 8))
  (let (miv vec4d) (avx.broadcast_sd (load.f64 ms off)))
  (let (xi vec4d) (avx.broadcast_sd (load.f64 px off)))
  (let (yi vec4d) (avx.broadcast_sd (load.f64 py off)))
  (let (acc vec4d) (avx.broadcast_sd 0.0))
  (let (eps vec4d) (avx.broadcast_sd 0.4))
  (let (j i64) 0)
  (while (i64.lt j 16384)
    (let (dx vec4d) (avx.sub_pd (avx.load_pd px j) xi))
    (let (dy vec4d) (avx.sub_pd (avx.load_pd py j) yi))
    (let (r2 vec4d)
      (avx.add_pd (avx.add_pd (avx.mul_pd dx dx) (avx.mul_pd dy dy)) eps))
    (let (mi_mj vec4d) (avx.mul_pd (avx.load_pd ms j) miv))
    (set acc (avx.add_pd acc (avx.div_pd mi_mj (avx.sqrt_pd r2))))
    (set j (i64.add j 32)))
  (ret (avx.reduce_add_pd acc)))

;; ================= вывод =================

;; Записать буфер целиком (частичные записи в пайп).
(fn write_all ((fd i64) (buf ptr) (len i64)) void
  (let (off i64) 0)
  (let (left i64) len)
  (while (i64.gt left 0)
    (let (n i64) (sys.write fd (ptr.add buf off) left))
    (if (i64.gt n 0)
      (set off (i64.add off n))
      (set left (i64.sub left n))
      (else (set left 0))))
  (ret))

;; Десятичное число в fd (диагностика), цифры от старшего разряда.
(fn wnum ((fd i64) (v i64)) void
  (let (buf ptr) (alloc_aligned 32 32))
  (let (n i64) 0)
  (let (x i64) v)
  (if (i64.lt x 0)
    (store.u8 buf 0 45)
    (set n 1)
    (set x (i64.sub 0 x))
    (else (set n n)))
  (let (p i64) 1000000000000000000)
  (let (started i64) 0)
  (while (i64.gt p 0)
    (let (d i64) (i64.div x p))
    (if (i64.gt d 0) (set started 1) (else (set started started)))
    (if (i64.eq started 1)
      (store.u8 buf n (i64.add 48 d))
      (set n (i64.add n 1))
      (else (set n n)))
    (set x (i64.sub x (i64.mul d p)))
    (set p (i64.div p 10)))
  (if (i64.eq started 0)
    (store.u8 buf n 48)
    (set n (i64.add n 1))
    (else (set n n)))
  (call write_all fd buf n)
  (ret))

;; Число кадров из argv[1].
(fn atoi ((p ptr)) i64
  (let (v i64) 0)
  (let (go i64) 1)
  (let (i i64) 0)
  (while (i64.eq go 1)
    (let (c i64) (load.u8 p i))
    (if (i64.ge c 48)
      (if (i64.le c 57)
        (set v (i64.add (i64.mul v 10) (i64.sub c 48)))
        (set i (i64.add i 1))
        (else (set go 0)))
      (else (set go 0))))
  (ret v))

;; ================= main =================

;; Выделение массивов: каждый указатель сразу уезжает в контекст, чтобы в
;; кадре функции не жило больше одной-двух переменных (пул 9 регистров).
(fn setup ((ctx ptr)) void
  (store.ptr ctx 0 (alloc_aligned 16384 64))
  (store.ptr ctx 8 (alloc_aligned 16384 64))
  (store.ptr ctx 16 (alloc_aligned 16384 64))
  (store.ptr ctx 24 (alloc_aligned 16384 64))
  (store.ptr ctx 32 (alloc_aligned 16384 64))
  (store.ptr ctx 40 (alloc_aligned 16384 64))
  (store.ptr ctx 48 (alloc_aligned 16384 64))
  (store.ptr ctx 56 (alloc_aligned 2764800 64))
  (store.i64 ctx 64 0)
  (store.i64 ctx 72 0)
  (store.i64 ctx 80 0)
  (store.i64 ctx 88 0)
  (store.i64 ctx 96 0)
  (ret))

;; Четыре постоянных воркера, у каждого свой стек 64 КБ внутри одного буфера.
(fn spawn_all ((ctx ptr)) void
  (let (stk ptr) (alloc_aligned 262208 64))
  (let (a i64) (thread.spawn worker (ptr.add stk 65600) ctx))
  (let (b i64) (thread.spawn worker (ptr.add stk 131136) ctx))
  (let (c i64) (thread.spawn worker (ptr.add stk 196672) ctx))
  (let (d i64) (thread.spawn worker (ptr.add stk 262208) ctx))
  (ret))

;; Кадры: публикуем номер кадра, ждём, пока все 4 воркера его нарисуют,
;; и отдаём кадр в stdout (PPM идёт потоком в ffmpeg).
(fn run ((ctx ptr) (frames i64)) void
  (let (fb ptr) (load.ptr ctx 56))
  ;; заголовок PPM — только в файловом режиме; для пайпа в ffmpeg (rawvideo)
  ;; он не нужен и мешал бы: второй аргумент командной строки отключает его
  (if (i64.eq (load.i64 ctx 144) 0)
    (sys.write 1 "P6\n1280 720\n255\n" 16)
    (else (set fb fb)))
  (let (f i64) 0)
  (while (i64.lt f frames)
    (atomic.store_i64 ctx 64 (i64.add f 1))
    (sys.futex_wake (ptr.add ctx 64) 4)
    (let (want i64) (i64.mul (i64.add f 1) 4))
    (let (done i64) 0)
    (while (i64.lt done want)
      (set done (atomic.load_i64 ctx 72))
      (cpu.pause))
    (call write_all 1 fb 2764800)
    (set f (i64.add f 1)))
  (ret))

;; Диагностика в stderr: счётчики, скорость и дрейф энергии.
(fn diag ((frames i64) (el i64) (drift f64)) void
  (let (steps i64) (i64.mul frames 4))
  (let (inter i64) (i64.mul (i64.mul steps 2048) 2048))
  (sys.write 2 "frames=" 7)
  (call wnum 2 frames)
  (sys.write 2 " steps=" 7)
  (call wnum 2 steps)
  (sys.write 2 " interactions=" 14)
  (call wnum 2 inter)
  (sys.write 2 " elapsed_ns=" 12)
  (call wnum 2 el)
  (let (gix i64) (i64.div (i64.mul inter 1000) el))
  (sys.write 2 " GInter_s_x1000=" 16)
  (call wnum 2 gix)
  ;; 19 операций с плавающей точкой на взаимодействие
  (let (gfx i64) (i64.div (i64.mul (i64.mul inter 19) 100) el))
  (sys.write 2 " GFLOPS_x100=" 13)
  (call wnum 2 gfx)
  (sys.write 2 " energy_drift_x1e9=" 19)
  (call wnum 2 (f64.to_i64 (f64.mul drift 1000000000.0)))
  (sys.write 2 "\n" 1)
  (ret))

(fn _start () void
  (let (ctx ptr) (alloc_aligned 256 64))
  (call setup ctx)

  (let (frames i64) 300)
  (if (i64.gt (sys.argc) 1)
    (set frames (call atoi (sys.argv 1)))
    (else (set frames frames)))

  (store.i64 ctx 144 0)
  (if (i64.gt (sys.argc) 2)
    (store.i64 ctx 144 1)
    (else (store.i64 ctx 144 0)))

  (call place 0 ctx)
  (call place 1 ctx)

  ;; энергия до старта
  (call energy ctx (ptr.add ctx 128))
  (let (e0 f64) (f64.add (load.f64 ctx 128) (load.f64 ctx 136)))

  (sys.write 2 "nbody: N=2048, 2 galax, vec4d, 4 threads\n" 41)

  (let (t0 i64) (time.now_ns))
  (call spawn_all ctx)
  (call run ctx frames)
  (let (t1 i64) (time.now_ns))

  ;; энергия после последнего кадра -> относительный дрейф
  (call energy ctx (ptr.add ctx 128))
  (let (e1 f64) (f64.add (load.f64 ctx 128) (load.f64 ctx 136)))
  (let (drift f64) (f64.div (call fabs (f64.sub e1 e0)) (call fabs e0)))
  (sys.write 2 " E0_x1000=" 9)
  (call wnum 2 (f64.to_i64 (f64.mul e0 1000.0)))
  (sys.write 2 " E1_x1000=" 9)
  (call wnum 2 (f64.to_i64 (f64.mul e1 1000.0)))
  (sys.write 2 "\n" 1)
  (call diag frames (i64.sub t1 t0) drift)

  (sys.exit 0))