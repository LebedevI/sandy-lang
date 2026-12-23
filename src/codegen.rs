//! Генератор ассемблера NASM (x86-64, целевая микроархитектура Sandy Bridge).
//!
//! Стратегия: выражения вычисляются регистровым аллокатором со стековой
//! дисциплиной. Промежуточные значения живут в скретч-регистрах своего класса:
//!   * целые / указатели — `rax`, `rcx`, `rdx`, `rsi`, `rdi`, `r8`–`r11`;
//!   * float и векторы   — `xmm0`–`xmm15` / `ymm0`–`ymm15` (общий пул: на
//!     Sandy Bridge это одни и те же 16 физических регистров).
//! Все они caller-saved, поэтому внутри функции их не нужно сохранять;
//! стек используется только при исчерпании пула (>9 целых / >16 векторных
//! одновременно живых значений) и на границе `call`.
//! Локальные переменные — в кадре `[rbp-N]`.
//!
//! Используются только инструкции Sandy Bridge: базовый x86-64, SSE2,
//! SSE4.1 (`pmulld`), AVX 1.0 (VEX-формы, включая AVX-формы SSE-инструкций).
//! 256-битные операции применяются ИСКЛЮЧИТЕЛЬНО к float/double.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Stage};
use crate::sema;

pub type CodegenError = Diagnostic;

fn codegen_error(message: impl Into<String>, span: Span) -> CodegenError {
    Diagnostic::source(DiagnosticCode::Codegen, Stage::Codegen, span, message)
}

/// Диагностика кодогенерации с машинной причиной (этап 49, схема отчёта 3).
fn codegen_error_reason(
    reason: &'static str,
    message: impl Into<String>,
    span: Span,
) -> CodegenError {
    codegen_error(message, span).with_detail("reason", reason)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cls {
    Int,
    Float,
    Vec,
}

fn cls_of(t: Ty) -> Cls {
    match t {
        Ty::F32 | Ty::F64 => Cls::Float,
        Ty::Vec4i | Ty::Vec4f | Ty::Vec8f | Ty::Vec4d => Cls::Vec,
        _ => Cls::Int,
    }
}

/// Атомарная операция над 8 байтами: адрес обязан быть кратен 8, иначе
/// `mov` перестаёт быть атомарным (доступ через границу кэш-линии), а
/// `lock`-операция превращается в split lock.
fn is_atomic(op: &str) -> bool {
    matches!(op, "atomic.load_i64" | "atomic.store_i64")
}

fn align_up(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

/// Константный ноль в аргументе broadcast: `0`, `+0.0` или `(i64.to_f32 0)`.
/// Такой broadcast на Sandy Bridge заменяется на `vxorps`/`vxorpd`/`vpxor` —
/// идиому нулевой латентности без обращения к памяти. `-0.0` сюда НЕ входит:
/// он отличается знаком бита и не должен превращаться в +0.0.
fn is_const_zero(e: &Expr) -> bool {
    match e {
        Expr::Int { value, .. } => *value == 0,
        Expr::Float { value, .. } => value.to_bits() == 0,
        Expr::Call { op, args, .. } => {
            matches!(op.as_str(), "i64.to_f32" | "i64.to_f64")
                && matches!(args.as_slice(), [Expr::Int { value: 0, .. }])
        }
        _ => false,
    }
}

/// Нулевой broadcast векторного типа (этап 42, O4): `(let acc vec8f
/// (avx.broadcast_ss 0.0))` и аналоги.
fn is_vec_zero_init(ty: Ty, e: &Expr) -> bool {
    if cls_of(ty) != Cls::Vec {
        return false;
    }
    matches!(
        e,
        Expr::Call { op, args, .. }
            if args.len() == 1
                && matches!(
                    op.as_str(),
                    "avx.broadcast_ss" | "avx.broadcast_sd" | "sse.broadcast_ss"
                )
                && is_const_zero(&args[0])
    )
}

/// Операция сложения с нулевым элементом: `vaddps`/`vaddpd` (и `sse.*`
/// через тот же `vec_mnemonic`). Ноль на Sandy Bridge — `+0.0`; `vaddps
/// dst, zero_reg, X` побитово совпадает с `acc=+0; acc = acc + X`, в отличие
/// от замены на `X` (ломает знак нуля).
fn is_zero_add_op(op: &str) -> bool {
    matches!(op.split('.').nth(1).unwrap_or(""), "add_ps" | "add_pd")
}

/// Упоминает ли оператор имя переменной (для проверки первого использования
/// отложенного нулевого аккумулятора).
fn stmt_mentions_name(st: &Stmt, name: &str) -> bool {
    match st {
        Stmt::Let { value, .. } => expr_mentions(value, name),
        Stmt::Set { name: n, value, .. } => n == name || expr_mentions(value, name),
        Stmt::Ret { value, .. } => value.as_ref().is_some_and(|v| expr_mentions(v, name)),
        Stmt::If {
            cond,
            then_body,
            else_body,
            ..
        } => {
            expr_mentions(cond, name)
                || then_body.iter().any(|s| stmt_mentions_name(s, name))
                || else_body
                    .as_ref()
                    .is_some_and(|b| b.iter().any(|s| stmt_mentions_name(s, name)))
        }
        Stmt::While { cond, body, .. } => {
            expr_mentions(cond, name) || body.iter().any(|s| stmt_mentions_name(s, name))
        }
        Stmt::Expr(e) => expr_mentions(e, name),
    }
}

/// План O4 для тела `while`: переменные-векторы, объявленные нулевым
/// broadcast'ом (топ-уровень тела), чьё ПЕРВОЕ использование — ровно
/// `(set v (add v X))` без упоминания v в X. Возвращает тип (один на все) и
/// имена. Если типы разные — оптимизация не применяется.
fn zero_add_arms(body: &[Stmt]) -> Option<(Ty, Vec<String>)> {
    let mut active: Vec<(String, Ty)> = Vec::new();
    let mut armed: Vec<(String, Ty)> = Vec::new();
    for st in body {
        let mut i = 0;
        while i < active.len() {
            let (name, ty) = active[i].clone();
            if stmt_mentions_name(st, &name) {
                let ok = match st {
                    Stmt::Set { name: n, value, .. } if n == &name => match value {
                        Expr::Call { op, args, .. } if args.len() == 2 && is_zero_add_op(op) => {
                            matches!(&args[0], Expr::Ident { name: an, .. } if an == &name)
                                && !expr_mentions(&args[1], &name)
                        }
                        _ => false,
                    },
                    _ => false,
                };
                if ok {
                    armed.push((name, ty));
                }
                active.remove(i);
            } else {
                i += 1;
            }
        }
        if let Stmt::Let {
            name, ty, value, ..
        } = st
        {
            if is_vec_zero_init(*ty, value) {
                active.push((name.clone(), *ty));
            }
        }
    }
    if armed.is_empty() {
        return None;
    }
    let ty = armed[0].1;
    if armed.iter().any(|(_, t)| *t != ty) {
        return None;
    }
    Some((ty, armed.into_iter().map(|(n, _)| n).collect()))
}

/// Состояние O4 на время генерации тела `while` (этап 42).
struct ZeroLoopState {
    reg: usize,
    ty: Ty,
    armed: std::collections::BTreeSet<String>,
    /// Имя -> (регистр, тип) для уже пропущенных `let ... = broadcast 0`.
    pending: BTreeMap<String, (usize, Ty)>,
}

/// Целочисленные регистры аргументов (System V AMD64 ABI).
const ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];
/// Векторные/плавающие регистры аргументов.
const XMM_REGS: [&str; 8] = [
    "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7",
];

/// Пул скретч-регистров общего назначения: всё, кроме `rsp` и `rbp`.
const INT_POOL: [&str; 9] = ["rax", "rcx", "rdx", "rsi", "rdi", "r8", "r9", "r10", "r11"];
const INT_POOL32: [&str; 9] = [
    "eax", "ecx", "edx", "esi", "edi", "r8d", "r9d", "r10d", "r11d",
];
const INT_POOL8: [&str; 9] = ["al", "cl", "dl", "sil", "dil", "r8b", "r9b", "r10b", "r11b"];
const INT_POOL16: [&str; 9] = ["ax", "cx", "dx", "si", "di", "r8w", "r9w", "r10w", "r11w"];
/// Количество векторных регистров (xmm0–xmm15 / ymm0–ymm15).
const VEC_POOL: usize = 16;

/// Рантайм: печать знакового i64 с переводом строки (значение в rdi).
/// Только caller-saved регистры, поэтому хелперу нечего сохранять.
/// Рантайм проверки границ (`--bounds-check`): `__rt_check_bounds` получает
/// эффективный адрес в `rdi` и размер доступа в `rsi` и ищет диапазон
/// `[addr, addr+bytes)` в двух таблицах: статической `__rt_bufs` (пары
/// «адрес, размер» из `alloc_aligned`, строковых литералов и двух слотов argv:
/// таблицы указателей и диапазона строк) и динамической `__rt_mmap_tbl`,
/// которую заполняет `sys.mmap` и чистит `sys.munmap`. Разделение
/// принципиально: слот «на вызов в исходнике» терял первое отображение при
/// повторном `mmap` в цикле (ложный PANIC) и продолжал считать снятое
/// отображение валидным (пропущенный use-after-unmap).
/// Нарушение — `[sandyc] PANIC: memory out-of-bounds access` в stderr и exit 101.
///
/// Хелпер сохраняет ВСЕ регистры, которые трогает (rdi/rsi — аргументы, rax,
/// rcx, rdx, r8–r11 — рабочие), поэтому вызывающая функция продолжает работать
/// с тем же состоянием пула. Векторные регистры хелпер не трогает вообще —
/// сохранять xmm/ymm не нужно, вычисления вызывающей функции не страдают.
const RT_CHECK_BOUNDS_HEAD: &str = r#"
; ---- рантайм: проверка границ доступа к памяти ----
; rdi = адрес, rsi = размер доступа в байтах
__rt_check_bounds:
    push rdi
    push rsi
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    mov r8, rdi
    add r8, rsi                 ; конец диапазона
    jc .oob                     ; переполнение при сложении
    cmp r8, rdi
    jb .oob                     ; заворот адреса
    lea r9, [rel __rt_bufs]
    xor ecx, ecx                ; байтовое смещение в таблице (масштаб 16 не кодируется)
.next:
    cmp rcx, __rt_nbufs * 16
    jae .dyn
    mov rax, [r9 + rcx]         ; base
    mov rdx, [r9 + rcx + 8]     ; size
    cmp rdi, rax
    jb .advance
    add rax, rdx
    cmp r8, rax
    jbe .ok
.advance:
    add rcx, 16
    jmp .next
.dyn:
    mov r11, [rel __rt_mmap_seq]
.dretry:
    test r11, 1
    jz .dstart
    pause                       ; писатель обновляет таблицу — ждём чётный seq
    mov r11, [rel __rt_mmap_seq]
    jmp .dretry
.dstart:
    mov rdx, [rel __rt_nmmap]   ; сколько отображений зарегистрировано
    test rdx, rdx
    jz .dmiss
    lea r9, [rel __rt_mmap_tbl]
    xor ecx, ecx
.dnext:
    cmp rcx, rdx
    jae .dmiss
    mov rax, rcx
    shl rax, 4
    lea r10, [r9 + rax]
    mov rax, [r10]              ; base
    mov r10, [r10 + 8]          ; size
    cmp rdi, rax
    jb .dadvance
    add rax, r10
    cmp r8, rax
    jbe .dfound
.dadvance:
    inc rcx
    jmp .dnext
.dfound:
    cmp r11, [rel __rt_mmap_seq] ; совпадение валидно, только если seq не менялся
    jne .dreload
    test r11, 1
    jnz .dreload
    jmp .ok
.dmiss:
    cmp r11, [rel __rt_mmap_seq]
    jne .dreload
    jmp .oob
.dreload:
    mov r11, [rel __rt_mmap_seq]
    jmp .dretry
.oob:
    ; rsp+72 — адрес возврата (сайт guard), rsp+64 — адрес, rsp+56 — размер
    mov r8, [rsp + 72]
    mov rdi, [rsp + 64]
    mov rsi, [rsp + 56]
    jmp __rt_oob_report
.ok:
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    pop rsi
    pop rdi
    ret

; rdi = адрес, rsi = размер, r8 = адрес возврата (0 — неизвестен).
; Печатает префикс и поля addr/size/site/tid, завершает процесс кодом 101.
; Вызывается только из ветки PANIC: сохранять регистры вызывающего не нужно.
__rt_oob_report:
    push r8
    push rsi
    push rdi
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_msg]
    mov edx, __rt_oob_msg_len
    syscall
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_addr_pre]
    mov edx, 8
    syscall
    mov rdi, [rsp]
    call __rt_oob_hex
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_size_pre]
    mov edx, 8
    syscall
    mov rdi, [rsp + 8]
    call __rt_oob_hex
    ; " site="
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_site_pre]
    mov edx, 6
    syscall
    ; поиск сайта по младшим 32 битам адреса возврата (запись 8 байт)
    mov eax, [rsp + 16]
    lea r9, [rel __rt_bc_sites]
    mov rcx, __rt_nbc_sites
.oob_scan:
    test rcx, rcx
    jz .oob_unknown
    cmp eax, [r9]
    je .oob_found
    add r9, 8
    dec rcx
    jmp .oob_scan
.oob_found:
    ; файл, ":", строка, ":", колонка (u16, десятичные)
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_bc_file]
    mov edx, __rt_bc_file_len
    syscall
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_colon]
    mov edx, 1
    syscall
    movzx edi, word [r9 + 4]
    call __rt_oob_dec
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_colon]
    mov edx, 1
    syscall
    movzx edi, word [r9 + 6]
    call __rt_oob_dec
    jmp .oob_tid
.oob_unknown:
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_site_unk]
    mov edx, __rt_oob_site_unk_len
    syscall
.oob_tid:
    ; " tid=0x"
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_tid_pre]
    mov edx, 7
    syscall
    mov eax, 186
    syscall
    mov rdi, rax
    call __rt_oob_hex
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_oob_nl]
    mov edx, 1
    syscall
    mov eax, 231
    mov edi, 101
    syscall

; rdi = значение; печатает 16 hex-цифр в stderr (r8/r9/r10 не трогает)
__rt_oob_hex:
    sub rsp, 16
    mov rax, rdi
    mov rcx, 16
.hloop:
    mov edx, eax
    and edx, 15
    cmp edx, 10
    jb .hdig
    add edx, 87
    jmp .hput
.hdig:
    add edx, 48
.hput:
    mov [rsp + rcx - 1], dl
    shr rax, 4
    dec rcx
    jnz .hloop
    mov eax, 1
    mov edi, 2
    mov rsi, rsp
    mov edx, 16
    syscall
    add rsp, 16
    ret

; rdi = значение; печатает десятичную запись без ведущих нулей (r9 не трогает)
__rt_oob_dec:
    sub rsp, 16
    mov rax, rdi
    mov r10, 10
    mov rcx, 16
.dloop:
    xor edx, edx
    div r10
    add dl, 48
    mov [rsp + rcx - 1], dl
    dec rcx
    test rax, rax
    jnz .dloop
    lea rsi, [rsp + rcx]
    mov edx, 16
    sub edx, ecx
    mov eax, 1
    mov edi, 2
    syscall
    add rsp, 16
    ret

; ---- рантайм: точная регистрация argv (--bounds-check) ----
; rdi = исходный rsp ядра: [rdi] = argc, [rdi+8] = argv[0], ...
; Заполняет два слота в __rt_bufs:
;   __rt_argv_slot      — таблица указателей [rsp0, rsp0 + 8*(argc+1));
;   __rt_argv_str_slot  — объединённый диапазон строк argv
;                         [min(argv[i]), max(argv[i] + strlen(argv[i]) + 1)).
; Фиксированного окна 128 КБ больше нет (A36-05): большие аргументы — законны,
; а чтение за концом последней строки — нарушение границ.
__rt_argv_register:
    mov rax, [rdi]              ; argc
    lea rcx, [rax + 1]
    shl rcx, 3
    mov [rel __rt_argv_slot], rdi
    mov [rel __rt_argv_slot + 8], rcx
    test rax, rax
    jz .arg_done                 ; argc == 0: строковый слот остаётся 0/0
    mov r8, -1                   ; минимум начала строк
    xor r9d, r9d                 ; максимум конца строк (с завершающим \0)
    lea r10, [rdi + 8]           ; &argv[0]
    mov rdx, rax                 ; счётчик аргументов
.arg_next:
    mov rsi, [r10]               ; argv[i]
    cmp rsi, r8
    jae .arg_min_ok
    mov r8, rsi
.arg_min_ok:
    mov rcx, rsi
.arg_strlen:
    cmp byte [rcx], 0
    je .arg_end_str
    inc rcx
    jmp .arg_strlen
.arg_end_str:
    inc rcx                      ; конец включает завершающий \0
    cmp rcx, r9
    jbe .arg_max_ok
    mov r9, rcx
.arg_max_ok:
    add r10, 8
    dec rdx
    jnz .arg_next
    mov rax, r9
    sub rax, r8                  ; размер = max_end - min_start
    mov [rel __rt_argv_str_slot], r8
    mov [rel __rt_argv_str_slot + 8], rax
.arg_done:
    ret
"#;

/// Рантайм таблицы отображений: регистрация успешного `sys.mmap` и снятие
/// записей при успешном `sys.munmap`. Записи плотные (0..__rt_nmmap-1), чтобы
/// проверка границ сканировала только живые; удаление — обмен с последней.
/// Переполнение (64 живых отображения без единого `munmap`) — честный PANIC,
/// а не тихая потеря регистрации.
const RT_MMAP_TABLE: &str = r#"
; ---- рантайм: таблица отображений (sys.mmap / sys.munmap) ----
; Записи плотные (0..__rt_nmmap-1), удаление — обмен с последней.
; Каждому успешному sys.mmap выдаётся уникальный id (__rt_mmap_next_id),
; хранимый в параллельной таблице __rt_mmap_ids: sys.munmap запоминает id
; перед syscall (__rt_unmap_prepare) и после успеха удаляет именно свою
; запись (__rt_unmap_commit). Это закрывает ABA, когда ядро успевает выдать
; освобождённый адрес другому потоку до того, как первый уберёт запись.
; Писатели сериализованы спинлоком; seqlock-счётчик __rt_mmap_seq нечётный
; во время изменения и чётный в покое; читатель (__rt_check_bounds) сверяет
; seq до и после скана.
__rt_mmap_lock_acquire:
    mov rax, 1
.lk_spin:
    xchg [rel __rt_mmap_lock], rax
    test rax, rax
    jz .lk_got
    pause
    jmp .lk_spin
.lk_got:
    ret

__rt_mmap_lock_release:
    mov qword [rel __rt_mmap_lock], 0
    ret

; rdi = base, rsi = длина только что созданного отображения
__rt_mmap_track:
    push rdi
    push rsi
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    call __rt_mmap_lock_acquire
    inc qword [rel __rt_mmap_seq]
    mov rax, [rel __rt_nmmap]
    cmp rax, __rt_mmap_cap
    jae .full
    mov rcx, rax                ; индекс живой записи
    shl rax, 4
    lea r9, [rel __rt_mmap_tbl]
    add r9, rax
    lea r10, [rel __rt_mmap_ids]
    lea r10, [r10 + rcx*8]
    inc qword [rel __rt_mmap_next_id]
    mov rax, [rel __rt_mmap_next_id]
    mov [r9], rdi
    mov [r9 + 8], rsi
    mov [r10], rax
    inc qword [rel __rt_nmmap]
    inc qword [rel __rt_mmap_seq]
    call __rt_mmap_lock_release
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    pop rsi
    pop rdi
    ret
.full:
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_mmap_full_msg]
    mov edx, __rt_mmap_full_msg_len
    syscall
    mov eax, 231
    mov edi, 101
    syscall

; rdi = адрес, rsi = длина -> rax = id живой записи.
; Под --bounds-check снимать можно только диапазон, целиком лежащий в
; одном живом отображении; иначе PANIC 101. Сохраняет rdi/rsi и остальные
; регистры (кроме rax — возвращаемого id), чтобы аргументы syscall остались
; на месте.
__rt_unmap_prepare:
    push rdi
    push rsi
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    call __rt_mmap_lock_acquire
    mov r8, rdi
    add r8, rsi
    jc .full_oob
    cmp r8, rdi
    jb .full_oob
    xor ecx, ecx
.scan:
    mov rdx, [rel __rt_nmmap]
    cmp rcx, rdx
    jae .full_oob
    mov rax, rcx
    shl rax, 4
    lea r9, [rel __rt_mmap_tbl]
    add r9, rax
    mov r10, [r9]               ; base
    mov r11, [r9 + 8]           ; size
    cmp rdi, r10
    jb .next
    lea r11, [r10 + r11]
    cmp r8, r11
    jbe .found
.next:
    inc rcx
    jmp .scan
.found:
    mov rax, rcx
    shl rax, 3
    lea r9, [rel __rt_mmap_ids]
    add r9, rax
    mov rax, [r9]
    call __rt_mmap_lock_release
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rsi
    pop rdi
    ret
.full_oob:
    ; процесс завершается, блокировку снимать не нужно
    ; rsp+64 — адрес возврата, rsp+56 — адрес, rsp+48 — размер
    mov r8, [rsp + 64]
    mov rdi, [rsp + 56]
    mov rsi, [rsp + 48]
    jmp __rt_oob_report

; rdi = id записи, снятой успешным sys.munmap
__rt_unmap_commit:
    push rdi
    push rsi
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    call __rt_mmap_lock_acquire
    inc qword [rel __rt_mmap_seq]
    xor ecx, ecx
.scan:
    mov rdx, [rel __rt_nmmap]
    cmp rcx, rdx
    jae .done_locked
    mov rax, rcx
    shl rax, 3
    lea r9, [rel __rt_mmap_ids]
    add r9, rax
    cmp [r9], rdi
    je .found
    inc rcx
    jmp .scan
.found:
    dec rdx
    mov [rel __rt_nmmap], rdx
    ; база/размер: последняя запись на место найденной
    mov r8, rdx
    shl r8, 4
    lea r9, [rel __rt_mmap_tbl]
    add r9, r8
    mov rax, [r9]
    mov r10, [r9 + 8]
    mov r8, rcx
    shl r8, 4
    lea r11, [rel __rt_mmap_tbl]
    add r11, r8
    mov [r11], rax
    mov [r11 + 8], r10
    ; id: последняя на место найденной
    mov r8, rdx
    shl r8, 3
    lea r9, [rel __rt_mmap_ids]
    add r9, r8
    mov rax, [r9]
    mov r8, rcx
    shl r8, 3
    lea r11, [rel __rt_mmap_ids]
    add r11, r8
    mov [r11], rax
.done_locked:
    inc qword [rel __rt_mmap_seq]
    call __rt_mmap_lock_release
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    pop rsi
    pop rdi
    ret
"#;

/// Рантайм: невыровненный атомарный доступ. 8-байтный `mov` атомарен на
/// x86-64 только при кратности 8 (иначе доступ может пересечь кэш-линию и
/// стать неатомарным, а `lock`-операция попадает в split-lock).
const RT_ALIGN_FAIL: &str = r#"
; ---- рантайм: невыровненный атомарный доступ ----
__rt_align_fail:
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_align_msg]
    mov edx, __rt_align_msg_len
    syscall
    mov eax, 231
    mov edi, 101
    syscall
"#;

/// Рантайм: индекс `sys.argv` вне `[0, argc)`.
const RT_ARGV_FAIL: &str = r#"
; ---- рантайм: индекс argv за пределами argc ----
__rt_argv_fail:
    mov eax, 1
    mov edi, 2
    lea rsi, [rel __rt_argv_msg]
    mov edx, __rt_argv_msg_len
    syscall
    mov eax, 231
    mov edi, 101
    syscall
"#;

/// Емкость динамической таблицы отображений (`sys.mmap` без `munmap`).
pub const MMAP_CAP: usize = 64;

const RT_PRINT_I64: &str = r#"
; ---- рантайм: печать знакового i64 + '\n' (rdi = значение) ----
__rt_print_i64:
    sub rsp, 40
    mov rax, rdi
    lea rsi, [rsp+39]
    mov byte [rsi], 10
    xor r10d, r10d
    test rax, rax
    jns .digits
    mov r10d, 1
    neg rax
.digits:
    mov r9, 10
.loop:
    xor edx, edx
    div r9
    add dl, 48
    dec rsi
    mov [rsi], dl
    test rax, rax
    jnz .loop
    test r10d, r10d
    jz .write
    dec rsi
    mov byte [rsi], 45
.write:
    lea rdx, [rsp+40]
    sub rdx, rsi
    mov edi, 1
    mov eax, 1
    syscall
    add rsp, 40
    ret
"#;

/// Рантайм: печать 64-битного числа в hex с префиксом `0x` и '\n'.
const RT_PRINT_HEX64: &str = r#"
; ---- рантайм: печать hex64 + '\n' (rdi = значение) ----
__rt_print_hex64:
    sub rsp, 24
    lea rsi, [rsp+23]
    mov byte [rsi], 10
    mov rax, rdi
    mov ecx, 16
.hexloop:
    mov rdx, rax
    and rdx, 15
    cmp dl, 10
    jb .dec
    add dl, 87
    jmp .store
.dec:
    add dl, 48
.store:
    dec rsi
    mov [rsi], dl
    shr rax, 4
    dec ecx
    jnz .hexloop
    dec rsi
    mov byte [rsi], 120
    dec rsi
    mov byte [rsi], 48
    lea rdx, [rsp+24]
    sub rdx, rsi
    mov edi, 1
    mov eax, 1
    syscall
    add rsp, 24
    ret
"#;

/// Рантайм: печать f64 с 15 знаками после запятой.
/// Алгоритм: знак по старшему биту, целая часть через cvttsd2si, дробная —
/// 15 раз (умножить на 10, взять цифру, вычесть её), затем один sys_write.
const RT_PRINT_F64: &str = r#"
; ---- рантайм: печать f64 (15 знаков) + '\n' (xmm0 = значение) ----
__rt_print_f64:
    sub rsp, 64
    movq rax, xmm0
    mov r11, rax
    shr r11, 63
    btr rax, 63
    movq xmm0, rax
    cvttsd2si r9, xmm0
    cvtsi2sd xmm1, r9
    subsd xmm0, xmm1
    mov rax, 0x430C6BF526340000
    movq xmm3, rax
    mulsd xmm0, xmm3
    cvttsd2si r8, xmm0
    lea rsi, [rsp+63]
    mov byte [rsi], 10
    mov ecx, 15
.fracdigits:
    mov rax, r8
    xor edx, edx
    mov r10, 10
    div r10
    mov r8, rax
    add dl, 48
    dec rsi
    mov [rsi], dl
    dec ecx
    jnz .fracdigits
    dec rsi
    mov byte [rsi], 46
.intpart:
    mov rax, r9
    xor edx, edx
    mov r10, 10
    div r10
    mov r9, rax
    add dl, 48
    dec rsi
    mov [rsi], dl
    test r9, r9
    jnz .intpart
    test r11, r11
    jz .write
    dec rsi
    mov byte [rsi], 45
.write:
    lea rdx, [rsp+64]
    sub rdx, rsi
    mov edi, 1
    mov eax, 1
    syscall
    add rsp, 64
    ret
"#;

pub struct Codegen {
    out: String,
    slots: BTreeMap<String, (i32, Ty)>,
    label_id: usize,
    buf_id: usize,
    ro_id: usize,
    buffers: Vec<(String, usize, usize)>,
    consts: Vec<(String, String)>,
    /// Строки в `.rodata`: метка и байты.
    strings: Vec<(String, Vec<u8>)>,
    str_ids: BTreeMap<String, String>,
    /// `--bounds-check`: вставлять проверки границ перед каждым доступом.
    bounds_check: bool,
    /// Проверки реально вставлены — значит, нужен рантайм-хелпер и таблица.
    need_bounds_check: bool,
    /// Путь файла входа для строк `site=<file>:<line>:<col>`.
    source_path: String,
    /// Сайты guard-вызовов: метка возврата, строка и колонка AST-узла.
    bc_sites: Vec<(String, u32, u32)>,
    /// Есть атомарные операции — нужен рантайм-хелпер невыровненного доступа.
    need_align_check: bool,
    /// Используется `sys.argv` — нужен рантайм-хелпер выхода за argc.
    need_argv_check: bool,
    /// Таблица динамических отображений (`sys.mmap`/`sys.munmap`) занята.
    need_mmap_tbl: bool,
    /// Нужно ли печатать число: рантайм-хелперы добавляются только тогда.
    need_print_i64: bool,
    need_print_hex64: bool,
    need_print_f64: bool,
    /// Сдвиг rsp относительно выровненного кадра — нужен для `call`.
    depth: usize,
    fns: BTreeMap<String, (Vec<Ty>, Ty)>,
    /// Занятые регистры. Стековая дисциплина: живые — индексы `0..next`.
    int_next: usize,
    vec_next: usize,
    int_ty: [Ty; 9],
    vec_ty: [Ty; VEC_POOL],
    /// Переменные, вынесенные в регистры на время цикла (`while`).
    promoted: BTreeMap<String, (usize, Ty)>,
    /// Локальные переменные, значение которых лежит в регистре, а не в слоте.
    pinned: BTreeMap<i32, (usize, Ty)>,
    /// O4 (этап 42): нулевой вектор на время while-цикла и отложенные
    /// инициализации аккумуляторов.
    zero_loop: Option<ZeroLoopState>,
}

/// Настройки кодогенератора (флаг CLI `--bounds-check`).
#[derive(Clone, Default, Debug)]
pub struct CodegenConfig {
    /// Проверять границы каждого обращения к памяти через `__rt_check_bounds`.
    pub bounds_check: bool,
    /// Путь файла входа в том виде, как передан в CLI (для сообщений PANIC).
    pub source_path: Option<String>,
}

/// Генерация с настройками по умолчанию (проверки границ выключены).
#[allow(dead_code)]
pub fn generate(prog: &Program) -> Result<String, Vec<CodegenError>> {
    generate_with(prog, CodegenConfig::default())
}

pub fn generate_with(prog: &Program, cfg: CodegenConfig) -> Result<String, Vec<CodegenError>> {
    let fns = prog
        .fns
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                (f.params.iter().map(|p| p.ty).collect::<Vec<_>>(), f.ret),
            )
        })
        .collect();

    let mut cg = Codegen {
        out: String::new(),
        slots: BTreeMap::new(),
        label_id: 0,
        buf_id: 0,
        ro_id: 0,
        buffers: Vec::new(),
        consts: Vec::new(),
        strings: Vec::new(),
        str_ids: BTreeMap::new(),
        bounds_check: cfg.bounds_check,
        need_bounds_check: false,
        source_path: cfg
            .source_path
            .clone()
            .unwrap_or_else(|| "<input>".to_string()),
        bc_sites: Vec::new(),
        need_align_check: false,
        need_argv_check: false,
        need_mmap_tbl: false,
        need_print_i64: false,
        need_print_hex64: false,
        need_print_f64: false,
        depth: 0,
        fns,
        int_next: 0,
        vec_next: 0,
        int_ty: [Ty::I64; 9],
        vec_ty: [Ty::Void; VEC_POOL],
        promoted: BTreeMap::new(),
        pinned: BTreeMap::new(),
        zero_loop: None,
    };
    let mut errs = Vec::new();

    cg.emit_header(prog);
    for f in &prog.fns {
        if let Err(e) = cg.gen_fn(f) {
            errs.push(e);
        }
    }
    cg.emit_runtime();
    cg.emit_data();

    cg.out
        .push_str("\nsection .note.GNU-stack noalloc noexec nowrite progbits\n");

    if errs.is_empty() {
        Ok(cg.out)
    } else {
        Err(errs)
    }
}

fn collect_lets<'a>(body: &'a [Stmt], out: &mut Vec<(&'a str, Ty)>) {
    for s in body {
        match s {
            Stmt::Let { name, ty, .. } => out.push((name.as_str(), *ty)),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_lets(then_body, out);
                if let Some(e) = else_body {
                    collect_lets(e, out);
                }
            }
            Stmt::While { body, .. } => collect_lets(body, out),
            _ => {}
        }
    }
}

/// Имена, которым присваивают внутри тела (`set`), рекурсивно.
fn collect_assigned<'a>(body: &'a [Stmt], out: &mut Vec<&'a str>) {
    for s in body {
        match s {
            Stmt::Set { name, .. } => out.push(name.as_str()),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_assigned(then_body, out);
                if let Some(e) = else_body {
                    collect_assigned(e, out);
                }
            }
            Stmt::While { body, .. } => collect_assigned(body, out),
            _ => {}
        }
    }
}

/// Читает ли выражение переменную `name` (для `set`, где приёмник — тот же
/// регистр, что и читаемое значение).
fn expr_mentions(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Ident { name: n, .. } => n == name,
        Expr::Call { args, .. } => args.iter().any(|a| expr_mentions(a, name)),
        Expr::Int { .. } | Expr::Float { .. } | Expr::Str { .. } => false,
    }
}

/// Простой ромб для `cmov`-выбора: обе ветви — по одному
/// `(set x <чистое целочисленное выражение>)` с одинаковой целевой `x`.
fn cmov_rombus<'a>(
    then_body: &'a [Stmt],
    else_body: Option<&'a [Stmt]>,
) -> Option<(&'a str, &'a Expr, &'a Expr)> {
    let [
        Stmt::Set {
            name, value: vt, ..
        },
    ] = then_body
    else {
        return None;
    };
    let [
        Stmt::Set {
            name: name2,
            value: ve,
            ..
        },
    ] = else_body?
    else {
        return None;
    };
    if name != name2 || !int_pure(vt) || !int_pure(ve) {
        return None;
    }
    Some((name, vt, ve))
}

/// Чистое целочисленное выражение без вызовов функций и обращений к памяти:
/// только литералы, переменные и операции `i64.*`/`u64.*`.
fn int_pure(e: &Expr) -> bool {
    match e {
        Expr::Int { .. } | Expr::Ident { .. } => true,
        Expr::Call { op, args, .. } => {
            (op.starts_with("i64.") || op.starts_with("u64."))
                && !matches!(op.as_str(), "i64.div" | "i64.rem")
                && args.iter().all(int_pure)
        }
        _ => false,
    }
}

/// cond — это `i64.eq` (а не `i64.ne`): для маски `(... ) == 0` выбор
/// then-ветви идёт по ZF=1 (`cmovz`).
fn cond_is_eq(cond: &Expr) -> bool {
    matches!(cond, Expr::Call { op, .. } if op == "i64.eq")
}

fn is_shift_of_var_by_one(e: &Expr, name: &str) -> bool {
    matches!(e, Expr::Call { op, args, .. }
        if op == "i64.shr" && args.len() == 2
        && matches!(&args[0], Expr::Ident { name: n, .. } if n == name)
        && matches!(&args[1], Expr::Int { value: 1, .. }))
}

/// `(i64.eq X 0)` / `(i64.ne X 0)`, где `X` — `(i64.and v K)` с `K`, влезающим
/// в imm32. `test v, K` выставляет ZF в значение `((v & K) == 0)` — в точности
/// как `and` + `cmp ..., 0`, но это две инструкции вместо четырёх (`mov`/`and`/
/// `cmp` + переход) и без промежуточного регистра. С `i64.or` такая замена
/// неверна: `(v | K) == 0` выполняется только при `v == 0` И `K == 0`, а
/// `test v, K` даёт `ZF=1` всегда, когда у `v` и `K` нет общих бит.
fn mask_vs_zero<'a>(op: &str, lhs: &'a Expr, rhs: &'a Expr) -> Option<(&'a Expr, i64)> {
    if !matches!(op, "i64.eq" | "i64.ne") {
        return None;
    }
    let x = match (lhs, rhs) {
        (x, Expr::Int { value: 0, .. }) => x,
        (Expr::Int { value: 0, .. }, x) => x,
        _ => return None,
    };
    let Expr::Call { op: mop, args, .. } = x else {
        return None;
    };
    if mop.as_str() != "i64.and" || args.len() != 2 {
        return None;
    }
    // `and`/`or` коммутативны: константа может стоять с любой стороны.
    let (v, k) = match (&args[0], &args[1]) {
        (v, Expr::Int { value, .. }) => (v, *value),
        (Expr::Int { value, .. }, v) => (v, *value),
        _ => return None,
    };
    // `test r64, imm32` — единственная доступная форма.
    if i32::try_from(k).is_err() {
        return None;
    }
    Some((v, k))
}

/// Число вхождений переменной в выражение.
fn count_mentions(e: &Expr, name: &str) -> usize {
    match e {
        Expr::Ident { name: n, .. } => usize::from(n == name),
        Expr::Call { args, .. } => args.iter().map(|a| count_mentions(a, name)).sum(),
        _ => 0,
    }
}

/// Левонёсная цепочка чистых целочисленных операций `op1(op2(...(opk v r)...))`,
/// где `v` встречается в выражении РОВНО ОДИН раз — первым листом в порядке
/// вычисления. Для всех таких операций `eval` сначала вычисляет левый операнд
/// в приёмник, то есть старое значение `v` прочитано до первой записи в его
/// регистр — `(set v expr)` можно считать прямо в регистр `v`, без темпа и
/// переноса (в регрессии Этапа 15 это было неверно: `expr` мог читать `v`
/// после того, как затрёт его).
fn int_chain_into_var(e: &Expr, name: &str) -> bool {
    const OPS: &[&str] = &[
        "i64.add", "i64.sub", "i64.and", "i64.or", "i64.xor", "i64.mul", "i64.shl", "i64.shr",
        "i64.sar",
    ];
    match e {
        Expr::Ident { name: n, .. } => n == name,
        Expr::Call { op, args, .. } => {
            OPS.contains(&op.as_str())
                && args.len() == 2
                && int_chain_into_var(&args[0], name)
                && count_mentions(e, name) == 1
        }
        _ => false,
    }
}

/// Слова операнда NASM: `qword [rcx+rcx*8]` → "qword", "rcx", "rcx", "8".
fn operand_words(opnd: &str) -> impl Iterator<Item = &str> {
    opnd.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// Читает ли операнд один из алиасов регистра (полные и частичные имена).
fn operand_mentions(opnd: &str, aliases: &[&str; 4]) -> bool {
    operand_words(opnd).any(|w| aliases.contains(&w))
}

/// Читает/пишет ли строка ассемблера один из алиасов регистра. Консервативно:
/// неизвестная инструкция считается читающей и пишущей все операнды.
fn line_rw(line: &str, aliases: &[&str; 4]) -> (bool, bool) {
    let code = line.split(';').next().unwrap_or("").trim();
    if code.is_empty() || code.ends_with(':') {
        return (false, false);
    }
    let all: Vec<&str> = code.split_whitespace().collect();
    let (mnem, skip) = match all.first() {
        Some(&"lock") => (all.get(1).copied().unwrap_or(""), 2), // `lock xadd`
        Some(m) => (*m, 1),
        None => ("", 1),
    };
    let rest = all[skip.min(all.len())..].join(" ");
    let ops: Vec<&str> = rest
        .split(',')
        .map(str::trim)
        .filter(|o| !o.is_empty())
        .collect();
    let first = ops.first().map_or(false, |o| operand_mentions(o, aliases));
    let any = ops.iter().any(|o| operand_mentions(o, aliases));
    let rest_mentions = ops.len() > 1 && any;
    match mnem {
        // запись в op0, чтение op1
        "mov" | "movzx" | "movsx" | "movsxd" | "lea" => (rest_mentions, first),
        // чтение+запись op0
        "neg" | "not" | "inc" | "dec" => (first, first),
        // чтение+запись op0, чтение op1
        "add" | "sub" | "and" | "or" | "xor" | "shl" | "shr" | "sar" | "rol" | "ror" | "xadd" => {
            (any, first)
        }
        // imul rd, rs / imul rd, rs, imm: запись op0, чтение остальных
        "imul" => (rest_mentions, first),
        // только чтение
        "cmp" | "test" | "push" => (any, false),
        // только запись
        "pop" | "sete" | "setne" | "setl" | "setle" | "setg" | "setge" | "seta" | "setae"
        | "setb" | "setbe" => (false, first),
        // cqo портит rax/rdx мимо операндов
        "cqo" => (false, aliases[0] == "rax" || aliases[0] == "rdx"),
        _ => (any, any),
    }
}

/// Точка вставки отложенного инкремента: смещение конца строки с последним
/// ЧТЕНИЕМ алиаса регистра. None, если после неё регистр кто-то пишет
/// (спилл/восстановление вокруг вызова, `syscall` и т.п.) — тогда переносить
/// нельзя: запись затрёт прибавку.
fn deferred_insert_offset(text: &str, aliases: &[&str; 4]) -> Option<usize> {
    let mut last_read_end: Option<usize> = None;
    let mut write_after_read = false;
    let mut pos = 0usize;
    for line in text.split_inclusive('\n') {
        let end = pos + line.len();
        let (r, w) = line_rw(line, aliases);
        if r {
            last_read_end = Some(end);
            write_after_read = false;
        } else if w && last_read_end.is_some() {
            write_after_read = true;
        }
        pos = end;
    }
    if write_after_read {
        None
    } else {
        last_read_end
    }
}

/// Тело пригодно для отложенного инкремента: без ветвлений, возвратов и
/// вызовов, кроме «чистых» встроенных операций (арифметика, векторы, память —
/// их генерация не содержит вызовов и syscall'ов). Всё остальное (print, sys,
/// time, thread, alloc, вызовы функций) запрещает перенос: рядом с ними
/// регистры сохраняются и восстанавливаются, и простой текстовый поиск точки
/// вставки перестаёт быть корректным.
fn stmt_blocks_deferred(s: &Stmt) -> bool {
    match s {
        Stmt::If { .. } | Stmt::While { .. } | Stmt::Ret { .. } => true,
        Stmt::Let { value, .. } | Stmt::Set { value, .. } => expr_blocks_deferred(value),
        Stmt::Expr(e) => expr_blocks_deferred(e),
    }
}

fn expr_blocks_deferred(e: &Expr) -> bool {
    match e {
        Expr::Call { op, args, .. } => {
            let pure = matches!(
                op.split('.').next(),
                Some(
                    "i64"
                        | "f32"
                        | "f64"
                        | "avx"
                        | "sse"
                        | "sse4"
                        | "load"
                        | "store"
                        | "atomic"
                        | "ptr"
                        | "aes"
                        | "cpu"
                )
            );
            !pure || args.iter().any(expr_blocks_deferred)
        }
        _ => false,
    }
}

/// `(i64.mul X K)` с `K ∈ {3,5,9}` — операнд и масштаб для lea `[X+X*K]`.
fn mul_scale(e: &Expr) -> Option<(&Expr, i32)> {
    let Expr::Call { op, args, .. } = e else {
        return None;
    };
    if op != "i64.mul" || args.len() != 2 {
        return None;
    }
    let scale = |k: i64| -> Option<i32> {
        match k {
            3 => Some(2),
            5 => Some(4),
            9 => Some(8),
            _ => None,
        }
    };
    match (&args[0], &args[1]) {
        (x, Expr::Int { value, .. }) => Some((x, scale(*value)?)),
        (Expr::Int { value, .. }, x) => Some((x, scale(*value)?)),
        _ => None,
    }
}

/// Доказуемо неотрицательное значение (Этап 30): константа ≥ 0, `and` с
/// неотрицательной маской, беззнаковый сдвиг вправо на ≥ 1, произведение и
/// сумма неотрицательных. Только для них `div/rem` на степень двойки можно
/// заменять `shr/and` — для отрицательных знаковое деление округляет к нулю,
/// а `shr` дал бы огромное положительное.
fn provably_non_negative(e: &Expr) -> bool {
    match e {
        Expr::Int { value, .. } => *value >= 0,
        Expr::Call { op, args, .. } => match op.as_str() {
            "i64.and" => args
                .iter()
                .any(|a| matches!(a, Expr::Int { value, .. } if *value >= 0)),
            "i64.shr" => matches!(&args[1], Expr::Int { value, .. } if *value >= 1),
            "i64.mul" | "i64.add" => args.iter().all(provably_non_negative),
            _ => false,
        },
        _ => false,
    }
}

/// Первый операнд выражения — сама переменная (`(set v (op v ...))`)?
/// В этом случае вычисление в регистр `v` безопасно: левый операнд читается
/// оттуда же и ничего не затирает.
fn lhs_is_self(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Call { args, .. } => {
            matches!(args.first(), Some(Expr::Ident { name: n, .. }) if n == name)
        }
        _ => false,
    }
}

/// Мнемоника элемент-в-элемент векторной операции (VEX: dst = src1 op src2).
/// `Ty::Vec4i` — целочисленные (paddd/pand), иначе ps/pd.
fn vec_mnemonic(op: &str, ty: Ty) -> Option<&'static str> {
    let name = op.split('.').nth(1).unwrap_or("");
    if ty == Ty::Vec4i {
        Some(match name {
            "add_epi32" => "vpaddd",
            "sub_epi32" => "vpsubd",
            "mul_epi32" => "vpmulld",
            "xor_si128" => "vpxor",
            _ => return None,
        })
    } else {
        Some(match name {
            "add_ps" => "vaddps",
            "sub_ps" => "vsubps",
            "mul_ps" => "vmulps",
            "div_ps" => "vdivps",
            "max_ps" => "vmaxps",
            "min_ps" => "vminps",
            "and_ps" => "vandps",
            "or_ps" => "vorps",
            "xor_ps" => "vxorps",
            "cmp_lt_ps" | "cmp_gt_ps" | "cmp_le_ps" | "cmp_ge_ps" | "cmp_eq_ps" | "cmp_ne_ps" => {
                "vcmpps"
            }
            "hadd_ps" => "vhaddps",
            "add_pd" => "vaddpd",
            "sub_pd" => "vsubpd",
            "mul_pd" => "vmulpd",
            "div_pd" => "vdivpd",
            "max_pd" => "vmaxpd",
            "min_pd" => "vminpd",
            "and_pd" => "vandpd",
            "or_pd" => "vorpd",
            "xor_pd" => "vxorpd",
            "cmp_lt_pd" | "cmp_gt_pd" | "cmp_le_pd" | "cmp_ge_pd" | "cmp_eq_pd" | "cmp_ne_pd" => {
                "vcmppd"
            }
            "hadd_pd" => "vhaddpd",
            _ => return None,
        })
    }
}

/// Операции, которые `vec_bin` умеет считать на месте (dst = первый операнд).
fn is_vec_bin_op(op: &str) -> bool {
    vec_mnemonic(op, Ty::Vec4i).is_some() || vec_mnemonic(op, Ty::Vec8f).is_some()
}

/// Коммутативные операции: `(set v (op w v))` эквивалентно `(op v w)`,
/// поэтому переменную можно оставить приёмником. `hadd` сюда НЕ входит:
/// `vhaddps` складывает соседние пары внутри каждого операнда, порядок важен.
fn vec_commutative(op: &str) -> bool {
    matches!(
        op.split('.').nth(1).unwrap_or(""),
        "add_ps"
            | "mul_ps"
            | "min_ps"
            | "max_ps"
            | "and_ps"
            | "or_ps"
            | "xor_ps"
            | "add_pd"
            | "mul_pd"
            | "max_pd"
            | "min_pd"
            | "and_pd"
            | "or_pd"
            | "xor_pd"
            | "add_epi32"
            | "mul_epi32"
            | "xor_si128"
    )
}

/// Переменная встречается только по «левой цепочке»: `(op (op (op v a) b) c)`.
/// Такое выражение можно считать прямо в регистр `v` — каждый шаг читает
/// старое значение до перезаписи. Правая ветка любой операции не должна
/// упоминать `v`: иначе она прочитает уже испорченное значение.
fn left_spine_only(e: &Expr, name: &str) -> bool {
    if !expr_mentions(e, name) {
        return true;
    }
    match e {
        Expr::Ident { name: n, .. } => n == name,
        Expr::Call { op, args, .. } if args.len() == 2 && is_vec_bin_op(op) => {
            !expr_mentions(&args[1], name) && left_spine_only(&args[0], name)
        }
        _ => false,
    }
}

/// `(op w v)` для коммутативной `op`, где `w` не трогает `v`:
/// приёмником можно оставить сам `v`.
fn vec_swap<'a>(e: &'a Expr, name: &str) -> Option<(&'a str, &'a Expr)> {
    if let Expr::Call { op, args, .. } = e {
        if args.len() == 2
            && is_vec_bin_op(op)
            && vec_commutative(op)
            && matches!(&args[1], Expr::Ident { name: n, .. } if n == name)
            && !expr_mentions(&args[0], name)
        {
            return Some((op.as_str(), &args[0]));
        }
    }
    None
}

/// Имена, объявленные через `let` внутри тела, рекурсивно.
fn collect_declared<'a>(body: &'a [Stmt], out: &mut Vec<&'a str>) {
    for s in body {
        match s {
            Stmt::Let { name, .. } => out.push(name.as_str()),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_declared(then_body, out);
                if let Some(e) = else_body {
                    collect_declared(e, out);
                }
            }
            Stmt::While { body, .. } => collect_declared(body, out),
            _ => {}
        }
    }
}

/// Имена, которые читаются в теле (`expr`/условия), рекурсивно.
fn collect_reads<'a>(body: &'a [Stmt], out: &mut Vec<&'a str>) {
    fn expr<'a>(e: &'a Expr, out: &mut Vec<&'a str>) {
        match e {
            Expr::Ident { name, .. } => out.push(name.as_str()),
            Expr::Call { args, .. } => {
                for a in args {
                    expr(a, out);
                }
            }
            _ => {}
        }
    }
    for s in body {
        match s {
            Stmt::Let { value, .. } | Stmt::Set { value, .. } => expr(value, out),
            Stmt::Ret { value, .. } => {
                if let Some(v) = value {
                    expr(v, out);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                expr(cond, out);
                collect_reads(then_body, out);
                if let Some(e) = else_body {
                    collect_reads(e, out);
                }
            }
            Stmt::While { cond, body, .. } => {
                expr(cond, out);
                collect_reads(body, out);
            }
            Stmt::Expr(e) => expr(e, out),
        }
    }
}

/// Есть ли в теле вызов пользовательской функции. Такой вызов затрёт
/// caller-saved регистры, поэтому промоция переменных в этом цикле
/// небезопасна.
fn has_user_call(body: &[Stmt]) -> bool {
    fn expr_has(e: &Expr) -> bool {
        match e {
            Expr::Call { op, args, .. } => op == "call" || args.iter().any(expr_has),
            _ => false,
        }
    }
    fn stmt_has(s: &Stmt) -> bool {
        match s {
            Stmt::Let { value, .. } | Stmt::Set { value, .. } => expr_has(value),
            Stmt::Ret { value, .. } => value.as_ref().is_some_and(expr_has),
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                expr_has(cond)
                    || then_body.iter().any(stmt_has)
                    || else_body.as_ref().is_some_and(|b| b.iter().any(stmt_has))
            }
            Stmt::While { cond, body, .. } => expr_has(cond) || body.iter().any(stmt_has),
            Stmt::Expr(e) => expr_has(e),
        }
    }
    body.iter().any(stmt_has)
}

/// Прямое условие для `cmp` + переход «если истина».
fn direct_cc(op: &str) -> Option<&'static str> {
    Some(match op {
        "i64.eq" => "je",
        "i64.ne" => "jne",
        "i64.lt" => "jl",
        "i64.le" => "jle",
        "i64.gt" => "jg",
        "i64.ge" => "jge",
        _ => return None,
    })
}

/// Инвертированное условие для `cmp` + переход «если ложь».
fn invert_cc(op: &str) -> Option<&'static str> {
    Some(match op {
        "i64.eq" => "jne",
        "i64.ne" => "je",
        "i64.lt" => "jge",
        "i64.le" => "jg",
        "i64.gt" => "jle",
        "i64.ge" => "jl",
        _ => return None,
    })
}

impl Codegen {
    fn ins(&mut self, s: &str) {
        let _ = writeln!(self.out, "    {s}");
    }

    fn label(&mut self, s: &str) {
        let _ = writeln!(self.out, "{s}:");
    }

    fn comment(&mut self, s: &str) {
        let _ = writeln!(self.out, "    ; {s}");
    }

    fn new_label(&mut self, kind: &str) -> String {
        self.label_id += 1;
        // Без ведущей точки: `.` в NASM делает метку локальной для
        // предшествующей метки, а нам нужны уникальные имена в файле.
        format!("lbl_{kind}_{}", self.label_id)
    }

    fn emit_header(&mut self, prog: &Program) {
        self.out
            .push_str("; Сгенерировано компилятором SandyLang\n");
        self.out
            .push_str("; Цель: x86-64 (Sandy Bridge, AVX 1.0, без AVX2/FMA/BMI)\n");
        self.out
            .push_str("; Синтаксис: NASM, System V AMD64 ABI\n\n");
        self.out.push_str("default rel\n");
        if prog.fns.iter().any(|f| f.name == "_start") {
            self.out.push_str("global _start\n");
        }
        self.out.push_str("\nsection .text\n");
    }

    /// Рантайм-хелперы добавляются только если ими пользуются.
    fn emit_runtime(&mut self) {
        if self.need_print_i64 {
            self.out.push_str(RT_PRINT_I64);
        }
        if self.need_print_hex64 {
            self.out.push_str(RT_PRINT_HEX64);
        }
        if self.need_print_f64 {
            self.out.push_str(RT_PRINT_F64);
        }
        if self.need_bounds_check {
            self.out.push_str(RT_CHECK_BOUNDS_HEAD);
        }
        if self.need_mmap_tbl {
            self.out.push_str(RT_MMAP_TABLE);
        }
        if self.need_align_check {
            self.out.push_str(RT_ALIGN_FAIL);
        }
        if self.need_argv_check {
            self.out.push_str(RT_ARGV_FAIL);
        }
    }

    fn emit_data(&mut self) {
        let consts = std::mem::take(&mut self.consts);
        let strings = std::mem::take(&mut self.strings);
        let bufs = std::mem::take(&mut self.buffers);
        if !consts.is_empty() || !strings.is_empty() {
            self.out.push_str("\nsection .rodata\n");
            for (label, directive) in consts {
                let _ = writeln!(self.out, "alignb 8\n{label}: {directive}");
            }
            for (label, bytes) in &strings {
                let _ = writeln!(self.out, "{label}:");
                if bytes.is_empty() {
                    let _ = writeln!(self.out, "    db 0");
                } else {
                    for chunk in bytes.chunks(16) {
                        let list: Vec<String> =
                            chunk.iter().map(|b| format!("0x{b:02x}")).collect();
                        let _ = writeln!(self.out, "    db {}", list.join(", "));
                    }
                    // C-строка: `sys.open`/libc-подобные вызовы ждут \0,
                    // а длина литерала для `print.str`/`sys.write` известна
                    // компилятору и от этого байта не зависит.
                    let _ = writeln!(self.out, "    db 0");
                }
            }
        }
        // Сообщения PANIC попадают в `.rodata` только если их рантайм реально
        // вставлен — иначе в бинарнике остаются мёртвые строки.
        let mut msgs: Vec<(&str, &[u8])> = Vec::new();
        if self.need_bounds_check {
            // Таблица дескрипторов «адрес, размер» в .data: адреса буферов и
            // строк известны линкеру, два слота argv заполняет
            // __rt_argv_register в `_start`, а отображения mmap живут в
            // отдельной динамической таблице.
            let _ = writeln!(self.out, "\nsection .data");
            let n_total = bufs.len() + strings.len() + 2;
            let _ = writeln!(self.out, "__rt_nbufs equ {n_total}");
            let _ = writeln!(self.out, "__rt_mmap_cap equ {MMAP_CAP}");
            self.out.push_str("alignb 16\n__rt_bufs:\n");
            for (label, size, _) in &bufs {
                let _ = writeln!(self.out, "    dq {label}\n    dq {size}");
            }
            for (label, bytes) in &strings {
                // +1 — завершающий \0 в .rodata: сканирование литерала как
                // C-строки (strlen-цикл, пути для sys.open) обязано быть
                // законным, иначе под --bounds-check такие программы падают
                // ложным PANIC на последнем байте.
                let _ = writeln!(self.out, "    dq {label}\n    dq {}", bytes.len() + 1);
            }
            self.out.push_str(
                "__rt_argv_slot:\n    dq 0\n    dq 0\n__rt_argv_str_slot:\n    dq 0\n    dq 0\n",
            );
            msgs.push((
                "__rt_oob_msg",
                b"[sandyc] PANIC: memory out-of-bounds access",
            ));
            msgs.push(("__rt_oob_addr_pre", b" addr=0x"));
            msgs.push(("__rt_oob_size_pre", b" size=0x"));
            msgs.push(("__rt_oob_tid_pre", b" tid=0x"));
            msgs.push(("__rt_oob_site_pre", b" site="));
            msgs.push(("__rt_oob_site_unk", b"?"));
            msgs.push(("__rt_oob_colon", b":"));
            msgs.push(("__rt_oob_nl", b"\n"));
        }
        if self.need_align_check {
            msgs.push((
                "__rt_align_msg",
                b"[sandyc] PANIC: unaligned atomic access (8-byte alignment required)\n",
            ));
        }
        if self.need_argv_check {
            msgs.push((
                "__rt_argv_msg",
                b"[sandyc] PANIC: argv index out of range\n",
            ));
        }
        if self.need_mmap_tbl {
            msgs.push((
                "__rt_mmap_full_msg",
                b"[sandyc] PANIC: too many memory mappings (limit 64, munmap unused)\n",
            ));
        }
        if !msgs.is_empty() {
            self.out.push_str("\nsection .rodata\n");
            for (label, bytes) in msgs {
                let _ = writeln!(self.out, "{label}_len equ {}", bytes.len());
                let _ = writeln!(self.out, "{label}:");
                for chunk in bytes.chunks(16) {
                    let list: Vec<String> = chunk.iter().map(|b| format!("0x{b:02x}")).collect();
                    let _ = writeln!(self.out, "    db {}", list.join(", "));
                }
            }
        }
        if self.need_bounds_check {
            let sites = std::mem::take(&mut self.bc_sites);
            self.out.push_str("\nsection .rodata\n");
            let _ = writeln!(self.out, "__rt_bc_file_len equ {}", self.source_path.len());
            self.out.push_str("__rt_bc_file:\n");
            if self.source_path.is_empty() {
                self.out.push_str("    db 0\n");
            } else {
                for chunk in self.source_path.as_bytes().chunks(16) {
                    let list: Vec<String> = chunk.iter().map(|b| format!("0x{b:02x}")).collect();
                    let _ = writeln!(self.out, "    db {}", list.join(", "));
                }
            }
            self.out.push_str("alignb 8\n__rt_bc_sites:\n");
            for (label, line, col) in &sites {
                let _ = writeln!(self.out, "    dd {label}");
                let _ = writeln!(self.out, "    dw {}", (*line).min(u16::MAX as u32));
                let _ = writeln!(self.out, "    dw {}", (*col).min(u16::MAX as u32));
            }
            let _ = writeln!(self.out, "__rt_nbc_sites equ {}", sites.len());
        }
        self.out.push_str("\nsection .bss\n");
        self.out.push_str("alignb 8\n__rt_initial_rsp: resq 1");
        if self.need_bounds_check {
            let _ = writeln!(self.out, "\n__rt_nmmap: resq 1");
            let _ = writeln!(self.out, "__rt_mmap_lock: resq 1");
            let _ = writeln!(self.out, "__rt_mmap_seq: resq 1");
            let _ = writeln!(self.out, "__rt_mmap_next_id: resq 1");
            let _ = writeln!(self.out, "alignb 16\n__rt_mmap_tbl: resq {}", MMAP_CAP * 2);
            let _ = writeln!(self.out, "__rt_mmap_ids: resq {}", MMAP_CAP);
        }
        if !bufs.is_empty() {
            self.out.push('\n');
            for (label, size, align) in bufs {
                let _ = writeln!(self.out, "alignb {align}\n{label}: resb {size}");
            }
        } else {
            self.out.push('\n');
        }
    }

    /// Метка строки в `.rodata`; одинаковые литералы переиспользуют метку.
    fn intern_str(&mut self, s: &str) -> String {
        if let Some(label) = self.str_ids.get(s) {
            return label.clone();
        }
        let label = format!("str_{}", self.str_ids.len());
        self.str_ids.insert(s.to_string(), label.clone());
        self.strings.push((label.clone(), s.as_bytes().to_vec()));
        label
    }

    fn f64_const(&mut self, v: f64) -> String {
        self.ro_id += 1;
        let label = format!("f64c_{}", self.ro_id);
        self.consts
            .push((label.clone(), format!("dq 0x{:016x}", v.to_bits())));
        label
    }

    fn ty_of(&self, e: &Expr) -> Ty {
        match e {
            Expr::Int { .. } => Ty::I64,
            Expr::Float { .. } => Ty::F64,
            Expr::Str { .. } => Ty::Ptr,
            Expr::Ident { name, .. } => self.slots.get(name).map(|(_, t)| *t).unwrap_or(Ty::I64),
            Expr::Call { op, args, .. } => {
                if op == "call" {
                    if let Some(Expr::Ident { name, .. }) = args.first() {
                        return self.fns.get(name).map(|(_, r)| *r).unwrap_or(Ty::Void);
                    }
                    Ty::Void
                } else {
                    sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::Void)
                }
            }
        }
    }

    // ---------- регистровый аллокатор ----------

    fn rn(&self, ty: Ty, idx: usize) -> String {
        match cls_of(ty) {
            Cls::Int => INT_POOL[idx].to_string(),
            Cls::Float => format!("xmm{idx}"),
            Cls::Vec => {
                if ty.is_ymm() {
                    format!("ymm{idx}")
                } else {
                    format!("xmm{idx}")
                }
            }
        }
    }

    fn alloc(&mut self, ty: Ty) -> Option<usize> {
        let r = match cls_of(ty) {
            Cls::Int => {
                if self.int_next >= INT_POOL.len() {
                    None
                } else {
                    let i = self.int_next;
                    self.int_next += 1;
                    self.int_ty[i] = ty;
                    Some(i)
                }
            }
            _ => {
                if self.vec_next >= VEC_POOL {
                    None
                } else {
                    let i = self.vec_next;
                    self.vec_next += 1;
                    self.vec_ty[i] = ty;
                    Some(i)
                }
            }
        };
        r
    }

    fn alloc_or(&mut self, ty: Ty, span: Span) -> Result<usize, CodegenError> {
        self.alloc(ty).ok_or_else(|| {
            codegen_error_reason(
                "scratch_exhausted",
                "выражение слишком сложное: исчерпан пул скретч-регистров",
                span,
            )
        })
    }

    fn free(&mut self, ty: Ty, idx: usize) {
        match cls_of(ty) {
            Cls::Int => {
                debug_assert_eq!(idx + 1, self.int_next, "несоблюдён стековый порядок");
                self.int_next = idx;
            }
            _ => {
                debug_assert_eq!(idx + 1, self.vec_next, "несоблюдён стековый порядок");
                self.vec_next = idx;
            }
        }
    }

    /// Слить «прижатые» значения в их слоты и освободить регистры.
    /// Вызывается на границах блоков (ветки `if`, тело цикла, вход в цикл),
    /// где выше прижатых регистров нет временных значений.
    fn flush_pins(&mut self) {
        self.flush_pins_dead(&std::collections::BTreeSet::new());
    }

    /// То же, но для переменных, объявленных внутри блока (`dead` — смещения
    /// их слотов), запись в память пропускается: за пределами блока они не
    /// видны, следующая итерация/ветка объявит их заново. Регистры при этом
    /// всё равно освобождаются в стековом порядке.
    fn flush_pins_dead(&mut self, dead: &std::collections::BTreeSet<i32>) {
        if self.pinned.is_empty() {
            return;
        }
        // BTreeMap не умеет drain(): забираем таблицу целиком (порядок обхода
        // у BTreeMap лексикографический по смещению — детерминированный).
        let mut entries: Vec<(i32, usize, Ty)> = std::mem::take(&mut self.pinned)
            .into_iter()
            .map(|(off, (idx, ty))| (off, idx, ty))
            .collect();
        // Свобождать надо в порядке, обратном выделению.
        entries.sort_by(|a, b| b.1.cmp(&a.1));
        for (off, idx, ty) in entries {
            if !dead.contains(&off) {
                self.store_slot(off, ty, idx);
            }
            self.free(ty, idx);
        }
    }

    /// Смещения слотов переменных, объявленных внутри блока.
    fn block_dead_slots(&self, body: &[Stmt]) -> std::collections::BTreeSet<i32> {
        let mut names = Vec::new();
        collect_declared(body, &mut names);
        names
            .iter()
            .filter_map(|n| self.slots.get(*n).map(|(off, _)| *off))
            .collect()
    }

    /// Регистр под значение оператора: при нехватке пула сначала сливаются
    /// прижатые локальные переменные.
    fn stmt_alloc(&mut self, ty: Ty, span: Span) -> Result<usize, CodegenError> {
        if let Some(i) = self.alloc(ty) {
            return Ok(i);
        }
        self.flush_pins();
        self.alloc_or(ty, span)
    }

    // ---------- стек только для переполнения пула и границ `call` ----------

    fn spill_reg(&mut self, ty: Ty, idx: usize) {
        let r = self.rn(ty, idx);
        self.spill_named(ty, &r);
    }

    fn spill_named(&mut self, ty: Ty, r: &str) {
        match cls_of(ty) {
            Cls::Int => {
                self.ins(&format!("push {r}"));
                self.depth += 8;
            }
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins("sub rsp, 16");
                self.ins(&format!("{m} [rsp], {r}"));
                self.depth += 16;
            }
            Cls::Vec => {
                let (sz, m) = if ty.is_ymm() {
                    (32, "vmovups")
                } else if ty == Ty::Vec4i {
                    (16, "vmovdqu")
                } else {
                    (16, "vmovups")
                };
                self.ins(&format!("sub rsp, {sz}"));
                self.ins(&format!("{m} [rsp], {r}"));
                self.depth += sz;
            }
        }
    }

    fn restore_named(&mut self, ty: Ty, r: &str) {
        match cls_of(ty) {
            Cls::Int => {
                self.ins(&format!("pop {r}"));
                self.depth -= 8;
            }
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins(&format!("{m} {r}, [rsp]"));
                self.ins("add rsp, 16");
                self.depth -= 16;
            }
            Cls::Vec => {
                let (sz, m) = if ty.is_ymm() {
                    (32, "vmovups")
                } else if ty == Ty::Vec4i {
                    (16, "vmovdqu")
                } else {
                    (16, "vmovups")
                };
                self.ins(&format!("{m} {r}, [rsp]"));
                self.ins(&format!("add rsp, {sz}"));
                self.depth -= sz;
            }
        }
    }

    fn drop_spill(&mut self, ty: Ty) {
        let sz = match cls_of(ty) {
            Cls::Int => 8,
            Cls::Float => 16,
            Cls::Vec => {
                if ty.is_ymm() {
                    32
                } else {
                    16
                }
            }
        };
        self.ins(&format!("add rsp, {sz}"));
        self.depth -= sz;
    }

    // ---------- доступ к слотам кадра ----------

    /// Операнд значения переменной: регистр, если она прижата, иначе слот.
    fn slot_or_pin(&self, name: &str) -> String {
        let (off, _) = self.slots[name];
        if let Some((idx, pty)) = self.pinned.get(&off).copied() {
            return self.rn(pty, idx);
        }
        if cls_of(self.slots[name].1) == Cls::Int {
            format!("qword [rbp{off}]")
        } else {
            format!("[rbp{off}]")
        }
    }

    fn load_slot(&mut self, off: i32, ty: Ty, idx: usize) {
        if let Some((pidx, pty)) = self.pinned.get(&off).copied() {
            if pidx != idx {
                let (src, d) = (self.rn(pty, pidx), self.rn(ty, idx));
                match cls_of(ty) {
                    Cls::Int => self.ins(&format!("mov {d}, {src}")),
                    _ => self.ins(&format!("vmovaps {d}, {src}")),
                }
            }
            return;
        }
        let r = self.rn(ty, idx);
        match cls_of(ty) {
            Cls::Int => self.ins(&format!("mov {r}, [rbp{off}]")),
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins(&format!("{m} {r}, [rbp{off}]"));
            }
            Cls::Vec => {
                let m = if ty == Ty::Vec4i {
                    "vmovdqu"
                } else {
                    "vmovups"
                };
                self.ins(&format!("{m} {r}, [rbp{off}]"));
            }
        }
    }

    fn store_slot(&mut self, off: i32, ty: Ty, idx: usize) {
        let r = self.rn(ty, idx);
        match cls_of(ty) {
            Cls::Int => self.ins(&format!("mov [rbp{off}], {r}")),
            Cls::Float => {
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.ins(&format!("{m} [rbp{off}], {r}"));
            }
            Cls::Vec => {
                let m = if ty == Ty::Vec4i {
                    "vmovdqu"
                } else {
                    "vmovups"
                };
                self.ins(&format!("{m} [rbp{off}], {r}"));
            }
        }
    }

    // ---------- функции ----------

    fn gen_fn(&mut self, f: &FnDef) -> Result<(), CodegenError> {
        self.slots.clear();
        self.promoted.clear();
        self.pinned.clear();
        self.int_next = 0;
        self.vec_next = 0;
        // `_start` получает управление сразу от ядра: его rsp выровнен по 16,
        // а после `push rbp` сдвиг составляет 8 байт. У обычной функции
        // возвратный адрес уже лежит на стеке, поэтому сдвига нет.
        self.depth = if f.name == "_start" { 8 } else { 0 };

        let mut declared: Vec<(&str, Ty)> =
            f.params.iter().map(|p| (p.name.as_str(), p.ty)).collect();
        collect_lets(&f.body, &mut declared);

        let mut offset = 0usize;
        for (name, ty) in &declared {
            let size = align_up(ty.size_bytes().max(1), 8);
            offset += size;
            self.slots
                .insert((*name).to_string(), (-(offset as i32), *ty));
        }
        let frame = align_up(offset, 16);

        let _ = write!(self.out, "\n; ---- функция {} ----\n", f.name);
        self.label(&f.name);

        self.comment("пролог: кадр стека");
        self.ins("push rbp");
        self.ins("mov rbp, rsp");
        if frame > 0 {
            self.ins(&format!("sub rsp, {frame}"));
        }
        if f.name == "_start" {
            // Исходный rsp ядра: [rsp] = argc, [rsp+8] = argv[0], ... После
            // `push rbp` он равен rbp+8 — сохраняем, пока не затёрли.
            self.ins("lea rax, [rbp + 8]");
            self.ins("mov [rel __rt_initial_rsp], rax");
            if self.bounds_check {
                // argv — легальная память: регистрируем точные диапазоны.
                // Строки argv имеют длину, неизвестную на этапе компиляции,
                // поэтому __rt_argv_register сканирует их и заполняет два
                // слота: таблицу указателей и диапазон строк (A36-05).
                self.need_bounds_check = true;
                self.ins("mov rdi, rax");
                self.ins("call __rt_argv_register");
            }
        }

        // Перелив входящих аргументов в слоты кадра.
        let mut ints = 0usize;
        let mut vecs = 0usize;
        for p in &f.params {
            let Some((off, _)) = self.slots.get(&p.name).copied() else {
                continue;
            };
            match cls_of(p.ty) {
                Cls::Int => {
                    if ints < ARG_REGS.len() {
                        self.ins(&format!("mov [rbp{off}], {}", ARG_REGS[ints]));
                        ints += 1;
                    }
                }
                Cls::Float => {
                    if vecs < XMM_REGS.len() {
                        let m = if p.ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                        self.ins(&format!("{m} [rbp{off}], {}", XMM_REGS[vecs]));
                        vecs += 1;
                    }
                }
                Cls::Vec => {
                    if vecs < XMM_REGS.len() {
                        let reg = if p.ty.is_ymm() {
                            format!("ymm{vecs}")
                        } else {
                            format!("xmm{vecs}")
                        };
                        let m = if p.ty == Ty::Vec4i {
                            "vmovdqu"
                        } else {
                            "vmovups"
                        };
                        self.ins(&format!("{m} [rbp{off}], {reg}"));
                        vecs += 1;
                    }
                }
            }
        }

        let ended = self.gen_block(&f.body)?;

        if !ended {
            self.comment("эпилог");
            self.ins("leave");
            self.ins("ret");
        }
        Ok(())
    }

    fn gen_block(&mut self, body: &[Stmt]) -> Result<bool, CodegenError> {
        // Смещения слотов, объявленных НЕПОСРЕДСТВЕННО в этом блоке:
        // освобождать прижатые регистры можно только для них (переменные
        // внешних блоков видны и после выхода из вложенного блока).
        let mut own_offsets: std::collections::BTreeSet<i32> = Default::default();
        for s in body {
            if let Stmt::Let { name, .. } = s {
                if let Some((off, _)) = self.slots.get(name) {
                    own_offsets.insert(*off);
                }
            }
        }
        let mut ended = false;
        for (i, s) in body.iter().enumerate() {
            if ended {
                break;
            }
            ended = self.gen_stmt(s)?;
            if !ended {
                self.release_dead_inline_pins(&body[i + 1..], &own_offsets);
            }
        }
        Ok(ended)
    }

    /// Освободить прижатые регистры встроенных временных (`__inl_*`),
    /// объявленных в этом блоке и больше не читаемых в его оставшейся части.
    ///
    /// Каждое место встраивания (`inline fn` и автоинлайнинг) объявляет
    /// уникальные `__inl_<id>_*`; раньше они оставались прижатыми до конца
    /// функции, и несколько вызовов маленькой функции в одном блоке
    /// исчерпывали пул скретч-регистров («выражение слишком сложное»).
    /// Освобождаем только верхние регистры пула — стековая дисциплина
    /// аллокатора не нарушается; значение умершей переменной в слот не
    /// пишется (её больше никто не прочитает).
    fn release_dead_inline_pins(
        &mut self,
        rest: &[Stmt],
        own_offsets: &std::collections::BTreeSet<i32>,
    ) {
        if self.pinned.is_empty() {
            return;
        }
        let mut reads: Vec<&str> = Vec::new();
        collect_reads(rest, &mut reads);
        loop {
            let mut freed_any = false;
            for want_int in [true, false] {
                let top = if want_int {
                    self.int_next
                } else {
                    self.vec_next
                };
                if top == 0 {
                    continue;
                }
                let idx = top - 1;
                let cand: Option<(i32, usize, Ty)> = self
                    .pinned
                    .iter()
                    .find(|(_, v)| {
                        let (i, ty) = **v;
                        i == idx && (cls_of(ty) == Cls::Int) == want_int
                    })
                    .map(|(&off, v)| (off, v.0, v.1));
                let Some((off, pidx, ty)) = cand else {
                    continue;
                };
                if !own_offsets.contains(&off) {
                    continue;
                }
                let Some(name) = self
                    .slots
                    .iter()
                    .find(|(_, (o, _))| *o == off)
                    .map(|(n, _)| n.clone())
                else {
                    continue;
                };
                if !name.starts_with("__inl_") || reads.iter().any(|r| *r == name) {
                    continue;
                }
                self.pinned.remove(&off);
                self.free(ty, pidx);
                freed_any = true;
            }
            if !freed_any {
                break;
            }
        }
    }

    /// O4: если `name` — отложенный нулевой аккумулятор и `value` ровно
    /// `(add name X)` (X без `name`), вернуть операцию и X, сняв ожидание.
    /// При несовпадении (не должно случаться после `zero_add_arms`) вернуть
    /// ноль в регистр аккумулятора и пропустить оптимизацию.
    fn take_zero_pending_add(&mut self, name: &str, value: &Expr) -> Option<(String, Expr)> {
        let has = self
            .zero_loop
            .as_ref()
            .is_some_and(|z| z.pending.contains_key(name));
        if !has {
            return None;
        }
        let parsed = match value {
            Expr::Call { op, args, .. }
                if args.len() == 2
                    && is_zero_add_op(op)
                    && matches!(&args[0], Expr::Ident { name: an, .. } if an == name)
                    && !expr_mentions(&args[1], name) =>
            {
                Some((op.clone(), args[1].clone()))
            }
            _ => None,
        };
        let zreg = {
            let zl = self.zero_loop.as_mut().unwrap();
            zl.pending.remove(name);
            zl.reg
        };
        if parsed.is_none() {
            let (off, ty) = self.slots[name];
            if let Some((idx, _)) = self.pinned.get(&off).copied() {
                let rd = self.rn(ty, idx);
                let rz = self.rn(ty, zreg);
                if rd != rz {
                    self.ins(&format!("vmovaps {rd}, {rz}"));
                }
            }
            return None;
        }
        parsed
    }

    /// O4: эмитит `vaddps/pd acc, zero_reg, X` для отложенного аккумулятора.
    fn emit_zero_pending_add(
        &mut self,
        name: &str,
        op: &str,
        rhs: &Expr,
        span: Span,
    ) -> Result<(), CodegenError> {
        let (off, ty) = self.slots[name];
        let promoted_hit = self.promoted.contains_key(name);
        let idx = if let Some((pidx, _)) = self.promoted.get(name).copied() {
            pidx
        } else if let Some((i, _)) = self.pinned.get(&off).copied() {
            i
        } else {
            self.stmt_alloc(ty, span)?
        };
        let mnem = vec_mnemonic(op, ty).unwrap_or("vaddps");
        let rd = self.rn(ty, idx);
        let zreg = self
            .zero_loop
            .as_ref()
            .map(|z| z.reg)
            .expect("zero_loop исчез во время эмиссии");
        let rz = self.rn(ty, zreg);
        let rhs_ident_reg = match rhs {
            Expr::Ident { name: rname, .. } => self.reg_of_var(rname, ty),
            _ => None,
        };
        if let Some(i) = rhs_ident_reg {
            let rs = self.rn(ty, i);
            self.ins(&format!("{mnem} {rd}, {rz}, {rs}"));
        } else if let Some(m) = self.mem_of(rhs) {
            self.ins(&format!("{mnem} {rd}, {rz}, {m}"));
        } else {
            let t = self.alloc_or(ty, rhs.span())?;
            self.eval(rhs, t, ty)?;
            let rt = self.rn(ty, t);
            self.ins(&format!("{mnem} {rd}, {rz}, {rt}"));
            self.free(ty, t);
        }
        if !promoted_hit {
            self.pinned.insert(off, (idx, ty));
        }
        Ok(())
    }

    fn gen_stmt(&mut self, s: &Stmt) -> Result<bool, CodegenError> {
        match s {
            Stmt::Let { name, value, .. } => {
                self.comment(&format!("(let {name} ...)"));
                let (off, ty) = self.slots[name];
                // Значение остаётся в регистре («прижато» к своему слоту):
                // запись в память — только при переполнении пула или на
                // границе блока.
                let idx = match self.pinned.get(&off).copied() {
                    Some((i, _)) => i,
                    None => self.stmt_alloc(ty, s.span())?,
                };
                // O4: нулевой аккумулятор цикла не инициализируем `vxorps`'ом
                // на каждой итерации — первый `(set v (add v X))` возьмёт
                // нулевой регистр цикла как левый операнд (см. zero_add_arms).
                let deferred_zero = self
                    .zero_loop
                    .as_ref()
                    .is_some_and(|z| z.armed.contains(name));
                if deferred_zero {
                    if let Some(z) = self.zero_loop.as_mut() {
                        z.pending.insert(name.clone(), (idx, ty));
                    }
                } else {
                    self.eval(value, idx, ty)?;
                }
                self.pinned.insert(off, (idx, ty));
                Ok(false)
            }
            Stmt::Set { name, value, .. } => {
                self.comment(&format!("(set {name} ...)"));
                // O4: (set acc (add acc X)) для отложенного нулевого
                // аккумулятора — одна инструкция `vaddps acc, zero, X`.
                if let Some((op_str, rhs)) = self.take_zero_pending_add(name, value) {
                    self.emit_zero_pending_add(name, &op_str, &rhs, s.span())?;
                    return Ok(false);
                }
                // Если выражение читает саму переменную, вычислять в её же
                // регистр нельзя: первый операнд затрёт старое значение,
                // которое понадобится правому. Считаем в темп и переносим.
                let self_read = expr_mentions(value, name);
                let mut target: Option<(usize, Ty)> = None;
                let mut promoted_hit = false;
                if let Some((pidx, pty)) = self.promoted.get(name).copied() {
                    if !self_read {
                        self.eval(value, pidx, pty)?;
                        return Ok(false);
                    }
                    promoted_hit = true;
                    target = Some((pidx, pty));
                }
                let (off, ty) = self.slots[name];
                if target.is_none()
                    && !self.pinned.contains_key(&off)
                    && self.try_mem_rmw(name, value, off, ty)
                {
                    return Ok(false);
                }
                let idx = match target {
                    Some((i, _)) => i,
                    None => match self.pinned.get(&off).copied() {
                        Some((i, _)) => i,
                        None => self.stmt_alloc(ty, s.span())?,
                    },
                };
                // Векторная аккумуляция на месте: `(set acc (op ... acc ...))`
                // можно считать прямо в регистр acc. Иначе получается копия
                // через темп — лишний 256-битный vmovaps, который на Sandy
                // Bridge занимает порт и удваивает время горячего цикла.
                let vec_left = cls_of(ty) != Cls::Int && left_spine_only(value, name);
                if !self_read || lhs_is_self(value, name) || vec_left {
                    self.eval(value, idx, ty)?;
                } else if let Some((op, lhs)) = vec_swap(value, name) {
                    // коммутативная операция, переменная во втором операнде:
                    // приёмник остаётся v, lhs берём как есть (регистр или темп)
                    let mnem = vec_mnemonic(op, ty).unwrap_or("vmovaps");
                    let rd = self.rn(ty, idx);
                    let known = match lhs {
                        Expr::Ident { name: ln, .. } => self.reg_of_var(ln, ty),
                        _ => None,
                    };
                    match known {
                        Some(i) => {
                            let rt = self.rn(ty, i);
                            self.ins(&format!("{mnem} {rd}, {rd}, {rt}"));
                        }
                        None => {
                            let t = self.alloc_or(ty, value.span())?;
                            self.eval(lhs, t, ty)?;
                            let rt = self.rn(ty, t);
                            self.ins(&format!("{mnem} {rd}, {rd}, {rt}"));
                            self.free(ty, t);
                        }
                    }
                } else if int_chain_into_var(value, name) {
                    // Единственное чтение v — первым листом в порядке вычисления
                    // (левонёсная цепочка add/sub/and/or/xor/mul/shift): старое
                    // значение прочитано до записи, считаем прямо в регистр v —
                    // без темпа и переноса `mov dst, t` (Этап 30).
                    self.eval(value, idx, ty)?;
                } else {
                    let t = self.alloc_or(ty, s.span())?;
                    self.eval(value, t, ty)?;
                    let (src, dst) = (self.rn(ty, t), self.rn(ty, idx));
                    match cls_of(ty) {
                        Cls::Int => self.ins(&format!("mov {dst}, {src}")),
                        _ => self.ins(&format!("vmovaps {dst}, {src}")),
                    }
                    self.free(ty, t);
                }
                // Промотированную переменную не прижимаем: иначе flush_pins
                // освободит её регистр, а промоция продолжит в него писать.
                if !promoted_hit {
                    self.pinned.insert(off, (idx, ty));
                }
                Ok(false)
            }
            Stmt::Ret { value, .. } => {
                self.comment("(ret ...)");
                if let Some(v) = value {
                    let ty = self.ty_of(v);
                    let idx = self.alloc_or(ty, s.span())?;
                    self.eval(v, idx, ty)?;
                    if idx != 0 {
                        let (src, dst) = (self.rn(ty, idx), self.rn(ty, 0));
                        match cls_of(ty) {
                            Cls::Int => self.ins(&format!("mov {dst}, {src}")),
                            _ => self.ins(&format!("vmovaps {dst}, {src}")),
                        }
                    }
                    self.free(ty, idx);
                }
                self.ins("leave");
                self.ins("ret");
                Ok(true)
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                // Этап 33: простой ромб `(if c (set x a) (else (set x b)))` с
                // чистыми целочисленными ветвями считается без перехода:
                // обе ветви вычисляются и выбор делается `cmov` — на
                // непредсказуемых ветвлениях (50/50) это убирает промахи
                // предсказателя. С `--bounds-check` — обычные переходы.
                if !self.bounds_check {
                    if let Some((name, vt, ve)) = cmov_rombus(then_body, else_body.as_deref()) {
                        if let Some(res) = self.gen_cmov_select(name, cond, vt, ve)? {
                            return Ok(res);
                        }
                    }
                }
                let else_lbl = self.new_label("else");
                let end_lbl = self.new_label("endif");
                self.comment("(if ...)");
                // Слоты должны быть актуальны ДО ветвления: путь, который не
                // тронет переменную, прочитает её из слота после `if`.
                self.flush_pins();
                self.gen_cond(cond, &else_lbl, false)?;
                let then_div = self.gen_block(then_body)?;
                // Выход из ветки: прижатые значения сбрасываются в слоты,
                // иначе другой путь оставит в регистре мусор. Переменные,
                // объявленные внутри ветки, наружу не видны — их не пишем.
                let dead = self.block_dead_slots(then_body);
                self.flush_pins_dead(&dead);
                if !then_div {
                    self.ins(&format!("jmp {end_lbl}"));
                }
                self.label(&else_lbl);
                let else_div = match else_body {
                    Some(b) => {
                        let d = self.gen_block(b)?;
                        let dead = self.block_dead_slots(b);
                        self.flush_pins_dead(&dead);
                        d
                    }
                    None => false,
                };
                self.label(&end_lbl);
                Ok(then_div && else_div && else_body.is_some())
            }
            Stmt::While { cond, body, .. } => {
                let cond_lbl = self.new_label("while_cond");
                let end_lbl = self.new_label("while_end");
                self.comment("(while ...)");
                let zero_plan = zero_add_arms(body);
                let promoted = self.begin_loop_promotion(body);
                // O4: один нулевой вектор на цикл, если в теле есть
                // объявленные нулевым broadcast'ом аккумуляторы, чья первая
                // операция — `(set acc (add acc X))`. Регистр берём только
                // при запасе пула, чтобы не спровоцировать спиллы.
                let mut zero_state: Option<ZeroLoopState> = None;
                if let Some((zty, armed)) = zero_plan {
                    if self.vec_next + 3 < VEC_POOL {
                        if let Some(z) = self.alloc(zty) {
                            let zr = self.rn(zty, z);
                            let mnem = if zty == Ty::Vec4d { "vxorpd" } else { "vxorps" };
                            self.comment("(нулевой вектор цикла — один vxor на цикл)");
                            self.ins(&format!("{mnem} {zr}, {zr}, {zr}"));
                            zero_state = Some(ZeroLoopState {
                                reg: z,
                                ty: zty,
                                armed: armed.into_iter().collect(),
                                pending: BTreeMap::new(),
                            });
                        }
                    }
                }
                let saved_zero = std::mem::replace(&mut self.zero_loop, zero_state);
                // Вращение цикла: условие проверяется внизу, тело
                // выполняется без лишнего безусловного перехода.
                let body_lbl = self.new_label("while_body");
                self.ins(&format!("jmp {cond_lbl}"));
                self.label(&body_lbl);
                // Этап 30: отложенный инкремент счётчика — если паттерн не
                // подошёл, тело эмитится как обычно.
                if !self.try_deferred_increment(body)? {
                    self.gen_block(body)?;
                }
                // Тело может не выполниться ни разу — прижатые значения
                // нельзя выпускать за пределы цикла. Локальные для тела
                // переменные в память не пишутся: снаружи их не видно.
                let dead = self.block_dead_slots(body);
                self.flush_pins_dead(&dead);
                self.label(&cond_lbl);
                self.gen_cond(cond, &body_lbl, true)?;
                self.label(&end_lbl);
                // Регистр нулевого вектора освобождаем до выхода из промоции
                // (он выделен после промотированных регистров — вершина пула).
                let cur_zero = self.zero_loop.take();
                debug_assert!(
                    cur_zero.as_ref().is_none_or(|z| z.pending.is_empty()),
                    "отложенная нулевая инициализация не была использована"
                );
                if let Some(zs) = cur_zero {
                    self.free(zs.ty, zs.reg);
                }
                self.zero_loop = saved_zero;
                self.end_loop_promotion(promoted);
                Ok(matches!(cond, Expr::Int { value, .. } if *value != 0))
            }
            Stmt::Expr(e) => {
                // Результат выражения-оператора не нужен: считаем во временный
                // регистр (или в rax, если это `sys.exit`).
                let ty = self.ty_of(e);
                if ty == Ty::Void || ty == Ty::Never {
                    let idx = self.alloc_or(Ty::I64, e.span())?;
                    self.eval(e, idx, Ty::I64)?;
                    self.free(Ty::I64, idx);
                } else {
                    let idx = self.alloc_or(ty, e.span())?;
                    self.eval(e, idx, ty)?;
                    self.free(ty, idx);
                }
                Ok(matches!(e, Expr::Call { op, .. } if op == "sys.exit"))
            }
        }
    }

    /// `cmov`-выбор вместо ветвления для ромба `(if c (set x a) (else (set x b))).
    /// Порядок как в `Stmt::Set`: результат оказывается в регистре выбора,
    /// который прижимается к слоту `x` (или пишется в промотированный/прижатый
    /// регистр). Условие считается первым, затем обе ветви — старое `x`
    /// прочитано до записи, поэтому порядок чтений совпадает с семантикой
    /// переходов (вычисляется только одна ветвь, но обе чистые — без разницы).
    /// Возвращает `Ok(None)`, если ромб не подошёл (тип `x` не i64/u64), —
    /// вызывающий код генерирует обычные переходы.
    fn gen_cmov_select(
        &mut self,
        name: &str,
        cond: &Expr,
        vt: &Expr,
        ve: &Expr,
    ) -> Result<Option<bool>, CodegenError> {
        let (off, ty) = self.slots[name];
        if !matches!(ty, Ty::I64 | Ty::U64) {
            return Ok(None);
        }
        // Как и обычный путь `if`, сначала сливаем прижатые регистры:
        // ветвление — граница блока, без слива три регистра выбора могут
        // не поместиться в пул при уже прижатых значениях.
        self.flush_pins();
        self.comment(&format!("(if ... (set {name} ...) (else ...)) -> cmov"));

        // `(x & 1) ==/!= 0`, одна из ветвей `x >>= 1`: после `shr x, 1`
        // флаг CF равен старому младшему биту, поэтому отдельные `test`
        // и регистр значения сдвига не нужны. Другая ветвь вычисляется до
        // разрушения старого x, а результат выбирается прямо в регистр x.
        let parity = match cond {
            Expr::Call { op, args, .. } if args.len() == 2 => {
                match mask_vs_zero(op, &args[0], &args[1]) {
                    Some((Expr::Ident { name: v, .. }, 1)) => v == name,
                    _ => false,
                }
            }
            _ => false,
        };
        let shift_other = if is_shift_of_var_by_one(vt, name) {
            Some((ve, true))
        } else if is_shift_of_var_by_one(ve, name) {
            Some((vt, false))
        } else {
            None
        };
        if parity {
            if let (Some((other, shift_then)), Some(&(pidx, _))) =
                (shift_other, self.promoted.get(name))
            {
                let v_other = self.alloc_or(ty, other.span())?;
                self.eval(other, v_other, ty)?;
                let ro = INT_POOL[v_other].to_string();
                let rx = self.rn(ty, pidx).to_string();
                self.ins(&format!("shr {rx}, 1"));
                let cc = if shift_then == cond_is_eq(cond) {
                    "cmovc"
                } else {
                    "cmovnc"
                };
                self.ins(&format!("{cc} {rx}, {ro}"));
                self.free(ty, v_other);
                return Ok(Some(false));
            }
        }

        // Порядок выделения стековый: результат `v_else` окажется НИЖЕ
        // временных cidx/v_then — тогда его прижатие к слоту `x` не оставляет
        // «дыр» в пуле (инвариант аллокатора: прижатые регистры всегда на
        // вершине стека, flush_pins освобождает их в порядке, обратном
        // выделению). Условие считается последним: `test`+`cmov` идут сразу
        // за ним, до того как временные регистры освобождены. Условие и обе
        // ветви чистые и читают старое `x` — порядок вычислений произвольный.
        let v_else = self.alloc_or(ty, ve.span())?;
        self.eval(ve, v_else, ty)?;
        let v_then = self.alloc_or(ty, vt.span())?;
        self.eval(vt, v_then, ty)?;
        let (re, rt) = (INT_POOL[v_else].to_string(), INT_POOL[v_then].to_string());
        // Условие-маска `(i64.eq|ne (i64.and v K) 0)`: `test rv, K` сразу
        // выставляет ZF в значение условия — материализация 0/1 через setcc
        // не нужна. Иначе условие считается в регистр (сравнения дают 0/1,
        // прочие int — «истина» = ненулевое, как у `gen_cond`).
        let mask = match cond {
            Expr::Call { op, args, .. } if args.len() == 2 => mask_vs_zero(op, &args[0], &args[1]),
            _ => None,
        };
        if let Some((v, k)) = mask {
            // `test` операнд не меняет: переменную можно тестировать прямо
            // в её (промотированном/прижатом) регистре — без копии в темп.
            let known = match v {
                Expr::Ident { name, .. } => self.reg_of_var(name, Ty::I64),
                _ => None,
            };
            if let Some(ri) = known {
                let rr = self.rn(Ty::I64, ri);
                self.ins(&format!("test {rr}, {k}"));
                let cc = if cond_is_eq(cond) { "cmovz" } else { "cmovnz" };
                self.ins(&format!("{cc} {re}, {rt}"));
            } else {
                let rv = self.alloc_or(Ty::I64, v.span())?;
                self.eval(v, rv, Ty::I64)?;
                let rr = INT_POOL[rv].to_string();
                self.ins(&format!("test {rr}, {k}"));
                // cond истинно ⇔ (v & K) == 0 ⇔ ZF=1.
                let cc = if cond_is_eq(cond) { "cmovz" } else { "cmovnz" };
                self.ins(&format!("{cc} {re}, {rt}"));
                self.free(Ty::I64, rv);
            }
            self.free(ty, v_then);
        } else {
            let cidx = self.alloc_or(Ty::I64, cond.span())?;
            self.eval(cond, cidx, Ty::I64)?;
            let rc = INT_POOL[cidx].to_string();
            self.ins(&format!("test {rc}, {rc}"));
            self.ins(&format!("cmovnz {re}, {rt}"));
            self.free(Ty::I64, cidx);
            self.free(ty, v_then);
        }
        // Присвоить выбранное значение x (порядок освобождения — стековый).
        if let Some(&(pidx, _)) = self.promoted.get(name) {
            if pidx != v_else {
                self.ins(&format!("mov {}, {re}", INT_POOL[pidx]));
            }
            self.free(ty, v_else);
        } else if let Some(&(pidx, _)) = self.pinned.get(&off) {
            if pidx != v_else {
                self.ins(&format!("mov {}, {re}", INT_POOL[pidx]));
            }
            self.free(ty, v_else);
        } else {
            // Старый путь ветвлений после `endif` не оставлял `x` прижатой
            // (flush_pins в конце веток сливал всё в слоты) — повторяем это,
            // чтобы не тратить лишний регистр пула: запись напрямую в слот.
            // Переменные горячих циклов обычно промотированы (ветка выше) и
            // живут в регистре на всём цикле.
            let re = INT_POOL[v_else].to_string();
            self.ins(&format!("mov [rbp{off}], {re}"));
            self.free(ty, v_else);
        }
        Ok(Some(false))
    }

    /// `(set x (i64.add x КОНСТ))` и `(set x (i64.sub x КОНСТ))` — прямо
    /// в память слота, без промежуточного регистра.
    fn try_mem_rmw(&mut self, name: &str, value: &Expr, off: i32, ty: Ty) -> bool {
        if cls_of(ty) != Cls::Int {
            return false;
        }
        let Expr::Call { op, args, .. } = value else {
            return false;
        };
        if args.len() != 2 {
            return false;
        }
        let Expr::Ident { name: src, .. } = &args[0] else {
            return false;
        };
        if src != name {
            return false;
        }
        let Expr::Int { value: imm, .. } = &args[1] else {
            return false;
        };
        // `add qword [mem], imm` принимает только sign-extended imm32.
        if i32::try_from(*imm).is_err() {
            return false;
        }
        match op.as_str() {
            "i64.add" => self.ins(&format!("add qword [rbp{off}], {imm}")),
            "i64.sub" => self.ins(&format!("sub qword [rbp{off}], {imm}")),
            _ => return false,
        }
        true
    }

    /// Этап 30: «отложенный инкремент» счётчика цикла (Sandy Bridge). Если
    /// последним оператором тела `while` идёт `(set c (i64.add|sub c K))`,
    /// переменная `c` промотирована в регистр, а остальное тело прямолинейно
    /// (нет ветвлений и вызовов), то прибавка переносится на место сразу ПОСЛЕ
    /// последнего чтения регистра `c` в теле. Инкремент перестаёт ждать
    /// результат всей цепочки выражений, а `cmp` условия получает новое `c`
    /// на такт раньше (b1_int: 495 → 405 млн тактов). Перенос безопасен:
    /// после точки вставки регистр никто не пишет (иначе отказ), значит ни
    /// одно чтение в текущей итерации новое значение не увидит, а условие
    /// цикла — как и раньше — инкрементированное.
    ///
    /// Возвращает true, если тело сгенерировано (с переносом или без).
    fn try_deferred_increment(&mut self, body: &[Stmt]) -> Result<bool, CodegenError> {
        let Some((last, head)) = body.split_last() else {
            return Ok(false);
        };
        let Stmt::Set { name: c, value, .. } = last else {
            return Ok(false);
        };
        let Expr::Call { op, args, .. } = value else {
            return Ok(false);
        };
        let (mnem, k) = match (op.as_str(), args.as_slice()) {
            ("i64.add", [Expr::Ident { name: a, .. }, Expr::Int { value: k, .. }])
            | ("i64.sub", [Expr::Ident { name: a, .. }, Expr::Int { value: k, .. }])
                if a == c =>
            {
                match op.as_str() {
                    "i64.add" => ("add", *k),
                    _ => ("sub", *k),
                }
            }
            _ => return Ok(false),
        };
        // `add/sub r64, imm32` — sign-extended imm32.
        if i32::try_from(k).is_err() {
            return Ok(false);
        }
        let Some((pidx, pty)) = self.promoted.get(c).copied() else {
            return Ok(false);
        };
        if cls_of(pty) != Cls::Int || pidx >= INT_POOL.len() {
            return Ok(false);
        }
        if head.iter().any(stmt_blocks_deferred) {
            return Ok(false);
        }

        let aliases = [
            INT_POOL[pidx],
            INT_POOL32[pidx],
            INT_POOL16[pidx],
            INT_POOL8[pidx],
        ];
        let c_reg = INT_POOL[pidx];

        let body_start = self.out.len();
        self.gen_block(head)?;
        let region = self.out[body_start..].to_string();
        match deferred_insert_offset(&region, &aliases) {
            Some(off) => {
                self.out
                    .insert_str(body_start + off, &format!("    {mnem} {c_reg}, {k}\n"));
            }
            None => {
                // Чтений регистра в теле нет (или перенос невозможен):
                // инкремент остаётся последним оператором.
                self.gen_block(std::slice::from_ref(last))?;
            }
        }
        Ok(true)
    }

    /// Выносит переменные цикла в регистры: сначала те, которым в теле
    /// присваивают, затем читаемые (указатели на буферы и т.п.).
    /// Возвращает (имя, регистр, тип, нужно ли писать обратно в слот).
    /// Промоция невозможна, если в теле есть `call`: callee затрёт регистры.
    ///
    /// Переменные, уже «прижатые» к регистру (например, `a`/`b` встроенной
    /// inline-функции внутри внешнего цикла), забираются вместе с регистром:
    /// ни сброса в слот, ни обратной загрузки на границе вложенного цикла.
    fn begin_loop_promotion(&mut self, body: &[Stmt]) -> Vec<(String, usize, Ty, bool)> {
        let mut added: Vec<(String, usize, Ty, bool)> = Vec::new();
        if has_user_call(body) {
            self.flush_pins();
            return added;
        }
        let mut assigned = Vec::new();
        collect_assigned(body, &mut assigned);
        let mut reads = Vec::new();
        collect_reads(body, &mut reads);
        let mut declared = Vec::new();
        collect_declared(body, &mut declared);

        // Порядок важен: сначала присваиваемые, потом читаемые.
        let mut candidates: Vec<(&str, bool)> = Vec::new();
        for name in assigned.iter().copied() {
            if !candidates.iter().any(|(n, _)| *n == name) {
                candidates.push((name, true));
            }
        }
        for name in reads.iter().copied() {
            if !candidates.iter().any(|(n, _)| *n == name) {
                candidates.push((name, false));
            }
        }

        let mut pending: Vec<(&str, bool)> = Vec::new();
        // Все прижатые переменные уже занимают регистры: забираем их как
        // промотированные (write_back = true). Так на границе цикла нет ни
        // сброса в слот, ни обратной загрузки, и сохраняется стековый порядок
        // пула: промотированные регистры остаются ниже временных.
        let pins: Vec<(i32, usize, Ty)> = std::mem::take(&mut self.pinned)
            .into_iter()
            .map(|(off, (idx, ty))| (off, idx, ty))
            .collect();
        for (off, idx, ty) in pins {
            let name = self
                .slots
                .iter()
                .find(|(_, (o, _))| *o == off)
                .map(|(n, _)| n.clone());
            match name {
                Some(name) => {
                    self.promoted.insert(name.clone(), (idx, ty));
                    added.push((name, idx, ty, true));
                }
                // Слот без имени невозможен: вернуть на место, чтобы не потерять.
                None => {
                    self.pinned.insert(off, (idx, ty));
                }
            }
        }
        debug_assert!(self.pinned.is_empty());

        for (name, is_assigned) in candidates {
            if declared.contains(&name) || self.promoted.contains_key(name) {
                continue;
            }
            let Some((_, ty)) = self.slots.get(name).copied() else {
                continue;
            };
            if matches!(ty, Ty::Void | Ty::Never) {
                continue;
            }
            pending.push((name, is_assigned));
        }

        // Оставляем место под временные значения выражений: «прижатые»
        // верхнеуровневые let-ы уже занимают регистры на всю функцию, и
        // без гарантированного запаса дальнейший alloc_or падает с «исчерпан
        // пул скретч-регистров» (воспроизводилось: 2+ цикла, 3 указателя,
        // ни одного вызова — в том числе без авто­векторизации).
        let int_cap = (self.int_next + 5).min(INT_POOL.len() - 3);
        let vec_cap = (self.vec_next + 6).min(VEC_POOL - 4);

        for (name, is_assigned) in pending {
            let Some((off, ty)) = self.slots.get(name).copied() else {
                continue;
            };
            let cap = match cls_of(ty) {
                Cls::Int => int_cap,
                _ => vec_cap,
            };
            let used = match cls_of(ty) {
                Cls::Int => self.int_next,
                _ => self.vec_next,
            };
            if used >= cap {
                continue;
            }
            let Some(idx) = self.alloc(ty) else {
                continue;
            };
            self.load_slot(off, ty, idx);
            self.promoted.insert(name.to_string(), (idx, ty));
            added.push((name.to_string(), idx, ty, is_assigned));
        }
        added
    }

    /// Выход из цикла: изменённые переменные не сбрасываются в память сразу,
    /// а «прижимаются» к своим слотам — следующий оператор прочитает их из
    /// регистра. В слоты они уйдут только при переполнении пула или на
    /// границе блока (`flush_pins`).
    fn end_loop_promotion(&mut self, mut added: Vec<(String, usize, Ty, bool)>) {
        // Сначала более высокие регистры: освобождать можно только вершину пула.
        added.sort_by(|a, b| b.1.cmp(&a.1));
        for (name, idx, ty, write_back) in added {
            self.promoted.remove(&name);
            let Some((off, _)) = self.slots.get(&name).copied() else {
                self.free(ty, idx);
                continue;
            };
            let at_top = match cls_of(ty) {
                Cls::Int => idx + 1 == self.int_next,
                _ => idx + 1 == self.vec_next,
            };
            if write_back || !at_top {
                // Значение остаётся в регистре и «прижимается» к слоту.
                self.pinned.insert(off, (idx, ty));
            } else {
                self.free(ty, idx);
            }
        }
    }

    /// Целочисленный операнд в регистре: промотированная переменная отдаётся
    /// как есть, остальное вычисляется во временный регистр пула (его
    /// возвращаем вторым элементом — вызывающий обязан освободить).
    fn int_operand(
        &mut self,
        e: &Expr,
        span: Span,
    ) -> Result<(String, Option<usize>), CodegenError> {
        if let Expr::Ident { name, .. } = e {
            if let Some((pidx, pty)) = self.promoted.get(name).copied() {
                if cls_of(pty) == Cls::Int {
                    return Ok((self.rn(pty, pidx), None));
                }
            }
        }
        let d = self.alloc_or(Ty::I64, span)?;
        self.eval(e, d, Ty::I64)?;
        Ok((self.rn(Ty::I64, d), Some(d)))
    }

    /// Ветвление по условию. `when_true` выбирает, на какое значение условия
    /// прыгать (для вращённого цикла нужен переход «если истина»).
    fn gen_cond(&mut self, cond: &Expr, lbl: &str, when_true: bool) -> Result<(), CodegenError> {
        self.comment("(условие)");
        if let Expr::Call { op, args, .. } = cond {
            let cc = if when_true {
                direct_cc(op)
            } else {
                invert_cc(op)
            };
            if let (Some(jcc), 2) = (cc, args.len()) {
                // `(i64.eq (i64.and v K) 0)` -> `test v, K`: флаги те же,
                // инструкций вдвое меньше (mov/and/cmp/jcc -> test/jcc).
                if let Some((v, k)) = mask_vs_zero(op, &args[0], &args[1]) {
                    let (rd, tmp) = self.int_operand(v, cond.span())?;
                    self.ins(&format!("test {rd}, {k}"));
                    self.ins(&format!("{jcc} {lbl}"));
                    if let Some(d) = tmp {
                        self.free(Ty::I64, d);
                    }
                    return Ok(());
                }
                // Левый операнд — сразу регистр, если он уже там (промоция).
                let (rd, tmp) = self.int_operand(&args[0], cond.span())?;
                match &args[1] {
                    // `cmp r64, imm64` не кодируется: NASM молча обрезает
                    // константу до imm32, поэтому всё, что не влезает в
                    // sign-extended imm32, сперва грузим в регистр.
                    Expr::Int { value, span } => {
                        if i32::try_from(*value).is_ok() {
                            self.ins(&format!("cmp {rd}, {value}"));
                        } else {
                            let t = self.alloc_or(Ty::I64, *span)?;
                            let rt = self.rn(Ty::I64, t);
                            self.ins(&format!("mov {rt}, {value}"));
                            self.ins(&format!("cmp {rd}, {rt}"));
                            self.free(Ty::I64, t);
                        }
                    }
                    Expr::Ident { name, .. } => {
                        if let Some((pidx, pty)) = self.promoted.get(name).copied() {
                            let rp = self.rn(pty, pidx);
                            self.ins(&format!("cmp {rd}, {rp}"));
                        } else {
                            let src = self.slot_or_pin(name);
                            self.ins(&format!("cmp {rd}, {src}"));
                        }
                    }
                    other => {
                        let t = self.alloc_or(Ty::I64, other.span())?;
                        self.eval(other, t, Ty::I64)?;
                        let rt = self.rn(Ty::I64, t);
                        self.ins(&format!("cmp {rd}, {rt}"));
                        self.free(Ty::I64, t);
                    }
                }
                self.ins(&format!("{jcc} {lbl}"));
                if let Some(d) = tmp {
                    self.free(Ty::I64, d);
                }
                return Ok(());
            }
        }
        let d = self.alloc_or(Ty::I64, cond.span())?;
        self.eval(cond, d, Ty::I64)?;
        let rd = self.rn(Ty::I64, d);
        self.ins(&format!("test {rd}, {rd}"));
        self.ins(&format!("{} {lbl}", if when_true { "jnz" } else { "jz" }));
        self.free(Ty::I64, d);
        Ok(())
    }

    // ---------- выражения ----------

    /// Вычислить `e` в уже занятый регистр `dst` (индекс из пула).
    fn eval(&mut self, e: &Expr, dst: usize, ty: Ty) -> Result<(), CodegenError> {
        match e {
            Expr::Int { value, .. } => {
                let r = self.rn(ty, dst);
                self.ins(&format!("mov {r}, {value}"));
            }
            Expr::Float { value, .. } => {
                let label = self.f64_const(*value);
                self.comment(&format!("f64 {value}"));
                let r = self.rn(Ty::F64, dst);
                self.ins(&format!("vmovsd {r}, [rel {label}]"));
            }
            Expr::Ident { name, span } => {
                if let Some((pidx, pty)) = self.promoted.get(name).copied() {
                    if pidx != dst {
                        let (src, d) = (self.rn(pty, pidx), self.rn(pty, dst));
                        match cls_of(pty) {
                            Cls::Int => self.ins(&format!("mov {d}, {src}")),
                            _ => self.ins(&format!("vmovaps {d}, {src}")),
                        }
                    }
                    return Ok(());
                }
                match self.slots.get(name).copied() {
                    Some((off, sty)) => self.load_slot(off, sty, dst),
                    None => {
                        return Err(codegen_error_reason(
                            "no_slot",
                            format!("нет слота для `{name}`"),
                            *span,
                        )
                        .with_detail("name", name.as_str()));
                    }
                }
            }
            Expr::Str { value, .. } => {
                let label = self.intern_str(value);
                let r = self.rn(Ty::Ptr, dst);
                self.ins(&format!("lea {r}, [rel {label}]"));
            }
            Expr::Call { op, args, span } => return self.eval_op(op, args, *span, dst, ty),
        }
        Ok(())
    }

    fn eval_op(
        &mut self,
        op: &str,
        args: &[Expr],
        span: Span,
        dst: usize,
        ty: Ty,
    ) -> Result<(), CodegenError> {
        match op {
            "call" => self.gen_user_call(args, span, dst, ty),

            "i64.add" | "i64.sub" | "i64.mul" | "i64.eq" | "i64.ne" | "i64.lt" | "i64.le"
            | "i64.gt" | "i64.ge" | "i64.and" | "i64.or" | "i64.xor" => {
                self.int_bin(op, &args[0], &args[1], dst)
            }
            "i64.shl" | "i64.shr" | "i64.sar" => self.int_shift(op, &args[0], &args[1], dst, span),
            "sys.clock_gettime" => self.sys_clock_gettime(args, dst, span),
            "time.now_ns" => self.time_now_ns(dst),

            "f64.add" | "f64.sub" | "f64.mul" | "f64.div" => {
                self.fp_bin(op, Ty::F64, &args[0], &args[1], dst)
            }
            "f32.add" | "f32.sub" | "f32.mul" | "f32.div" => {
                self.fp_bin(op, Ty::F32, &args[0], &args[1], dst)
            }
            "f64.eq" | "f64.ne" | "f64.lt" | "f64.le" | "f64.gt" | "f64.ge" => {
                self.fp_cmp(op, Ty::F64, &args[0], &args[1], dst, span)
            }
            "f32.eq" | "f32.ne" | "f32.lt" | "f32.le" | "f32.gt" | "f32.ge" => {
                self.fp_cmp(op, Ty::F32, &args[0], &args[1], dst, span)
            }

            "i64.to_f64" => {
                self.comment("(i64.to_f64)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let (ri, rd) = (self.rn(Ty::I64, t), self.rn(Ty::F64, dst));
                self.ins(&format!("vcvtsi2sd {rd}, {rd}, {ri}"));
                self.free(Ty::I64, t);
                Ok(())
            }
            "i64.to_f32" => {
                self.comment("(i64.to_f32)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let (ri, rd) = (self.rn(Ty::I64, t), self.rn(Ty::F32, dst));
                self.ins(&format!("vcvtsi2ss {rd}, {rd}, {ri}"));
                self.free(Ty::I64, t);
                Ok(())
            }
            "f64.to_i64" => {
                self.comment("(f64.to_i64)");
                let t = self.alloc_or(Ty::F64, span)?;
                self.eval(&args[0], t, Ty::F64)?;
                let (rs, rd) = (self.rn(Ty::F64, t), self.rn(Ty::I64, dst));
                self.ins(&format!("vcvttsd2si {rd}, {rs}"));
                self.free(Ty::F64, t);
                Ok(())
            }
            "f32.to_i64" => {
                self.comment("(f32.to_i64)");
                let t = self.alloc_or(Ty::F32, span)?;
                self.eval(&args[0], t, Ty::F32)?;
                let (rs, rd) = (self.rn(Ty::F32, t), self.rn(Ty::I64, dst));
                self.ins(&format!("vcvttss2si {rd}, {rs}"));
                self.free(Ty::F32, t);
                Ok(())
            }
            "f32.to_f64" => {
                self.comment("(f32.to_f64)");
                let rd = self.rn(Ty::F64, dst);
                // `(f32.to_f64 (sse.extract_f32_0 v))`: младший f32 уже лежит
                // в xmm-регистре v, отдельная копия не нужна — конвертируем
                // прямо из него (как делает gcc).
                if let Expr::Call {
                    op: inner_op,
                    args: inner_args,
                    ..
                } = &args[0]
                {
                    if inner_op == "sse.extract_f32_0" && inner_args.len() == 1 {
                        if let Expr::Ident { name, .. } = &inner_args[0] {
                            if let Some(idx) = self.reg_of_var(name, Ty::Vec4f) {
                                let rs = self.rn(Ty::Vec4f, idx);
                                self.ins(&format!("vcvtss2sd {rd}, {rd}, {rs}"));
                                return Ok(());
                            }
                        }
                    }
                }
                let t = self.alloc_or(Ty::F32, span)?;
                self.eval(&args[0], t, Ty::F32)?;
                let rs = self.rn(Ty::F32, t);
                self.ins(&format!("vcvtss2sd {rd}, {rd}, {rs}"));
                self.free(Ty::F32, t);
                Ok(())
            }

            "load.i64" | "load.f64" | "load.f32" | "load.u8" | "load.u16" | "load.u32"
            | "load.ptr" => self.gen_load(op, &args[0], &args[1], dst, ty, span),
            "store.i64" | "store.f64" | "store.f32" | "store.u8" | "store.u16" | "store.u32"
            | "store.ptr" => self.gen_store(op, &args[0], &args[1], &args[2], span),

            "i64.div" | "i64.rem" => self.int_div(op, &args[0], &args[1], dst, span),

            // ---- ввод-вывод и строки ----
            "sys.write" => self.sys_write(&args[0], &args[1], &args[2], dst, span),
            "sys.read" => self.sys_n(0, args, dst, span),
            "sys.close" => self.sys_n(3, args, dst, span),
            "sys.socket" => self.sys_n(41, args, dst, span),
            "sys.setsockopt" => self.sys_n(54, args, dst, span),
            "sys.bind" => self.sys_n(49, args, dst, span),
            "sys.connect" => self.sys_n(42, args, dst, span),
            "sys.listen" => self.sys_n(50, args, dst, span),
            "sys.accept" => self.sys_n(43, args, dst, span),
            "sys.sig_ignore" => self.sys_sig_ignore(&args[0], dst, span),
            "sys.argc" => self.sys_argc(dst),
            "sys.argv" => self.sys_argv(&args[0], dst, span),
            "sys.open" => self.sys_n(2, args, dst, span),
            "sys.getuid" => self.sys_n(102, args, dst, span),
            "sys.getdents64" => self.sys_n(217, args, dst, span),
            "sys.fstat" => self.sys_n(5, args, dst, span),
            "sys.mmap" => self.sys_mmap(args, dst, span),
            "sys.munmap" => self.sys_munmap(args, dst, span),
            "i64.ctz" => {
                self.comment("(i64.ctz ...)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let (rs, rd) = (INT_POOL[t].to_string(), self.rn(Ty::I64, dst));
                if rs != rd {
                    self.ins(&format!("bsf {rd}, {rs}"));
                } else {
                    self.ins(&format!("bsf {rd}, {rs}"));
                }
                self.free(Ty::I64, t);
                Ok(())
            }
            "sse.broadcast_u8" => {
                self.comment("(sse.broadcast_u8 ...)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let rd = self.rn(Ty::Vec4i, dst);
                self.ins(&format!("vmovd {rd}, {}", INT_POOL32[t]));
                self.ins(&format!("vpunpcklbw {rd}, {rd}, {rd}"));
                self.ins(&format!("vpunpcklwd {rd}, {rd}, {rd}"));
                self.ins(&format!("vpshufd {rd}, {rd}, 0"));
                self.free(Ty::I64, t);
                Ok(())
            }
            "sse.cmpeq_epi8" => {
                self.comment("(sse.cmpeq_epi8 ...)");
                let a = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[0], a, Ty::Vec4i)?;
                let b = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[1], b, Ty::Vec4i)?;
                let (ra, rb) = (self.rn(Ty::Vec4i, a), self.rn(Ty::Vec4i, b));
                let rd = self.rn(Ty::Vec4i, dst);
                self.ins(&format!("vpcmpeqb {rd}, {ra}, {rb}"));
                self.free(Ty::Vec4i, b);
                self.free(Ty::Vec4i, a);
                Ok(())
            }
            "sse.and_epi32" => {
                self.comment("(sse.and_epi32 ...)");
                let a = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[0], a, Ty::Vec4i)?;
                let b = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[1], b, Ty::Vec4i)?;
                let (ra, rb) = (self.rn(Ty::Vec4i, a), self.rn(Ty::Vec4i, b));
                let rd = self.rn(Ty::Vec4i, dst);
                self.ins(&format!("vpand {rd}, {ra}, {rb}"));
                self.free(Ty::Vec4i, b);
                self.free(Ty::Vec4i, a);
                Ok(())
            }
            "sse.movemask_epi8" => {
                self.comment("(sse.movemask_epi8 ...)");
                let a = self.alloc_or(Ty::Vec4i, span)?;
                self.eval(&args[0], a, Ty::Vec4i)?;
                let rd = self.rn(Ty::I64, dst);
                let rd32 = self.reg_n(&rd, &INT_POOL32);
                self.ins(&format!("vpmovmskb {rd32}, {}", self.rn(Ty::Vec4i, a)));
                self.free(Ty::Vec4i, a);
                Ok(())
            }
            "str.ptr" => {
                let Expr::Str { value, .. } = &args[0] else {
                    return Err(codegen_error_reason(
                        "string_literal_required",
                        "`str.ptr` требует строковый литерал",
                        span,
                    )
                    .with_detail("operation", "str.ptr"));
                };
                let label = self.intern_str(value);
                let rd = self.rn(Ty::Ptr, dst);
                self.comment("(str.ptr)");
                self.ins(&format!("lea {rd}, [rel {label}]"));
                Ok(())
            }
            "str.len" => {
                let Expr::Str { value, .. } = &args[0] else {
                    return Err(codegen_error_reason(
                        "string_literal_required",
                        "`str.len` требует строковый литерал",
                        span,
                    )
                    .with_detail("operation", "str.len"));
                };
                let rd = self.rn(Ty::I64, dst);
                self.comment("(str.len)");
                self.ins(&format!("mov {rd}, {}", value.len()));
                Ok(())
            }
            "print.str" => self.print_str(&args[0], dst),
            "print.f64" => self.print_f64(&args[0], dst, span),
            "print.i64" | "print.hex64" => {
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let label = if op == "print.i64" {
                    self.need_print_i64 = true;
                    "__rt_print_i64"
                } else {
                    self.need_print_hex64 = true;
                    "__rt_print_hex64"
                };
                self.call_rt(label, &[(t, Ty::I64)], Ty::Void, dst)?;
                self.free(Ty::I64, t);
                Ok(())
            }

            "avx.reduce_add_pd" => self.reduce_vec(&args[0], dst, Ty::Vec4d, "pd"),
            "avx.reduce_add_ps" => self.reduce_vec(&args[0], dst, Ty::Vec8f, "ps"),

            // ---- адресная арифметика, атомики, futex, потоки ----
            "ptr.add" => {
                self.eval(&args[0], dst, Ty::Ptr)?;
                let rd = self.rn(Ty::Ptr, dst);
                self.comment("(ptr.add)");
                if let Expr::Int { value, .. } = &args[1] {
                    if i32::try_from(*value).is_ok() {
                        self.ins(&format!("add {rd}, {value}"));
                        return Ok(());
                    }
                }
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[1], t, Ty::I64)?;
                let rt = self.rn(Ty::I64, t);
                self.ins(&format!("add {rd}, {rt}"));
                self.free(Ty::I64, t);
                Ok(())
            }
            "atomic.load_i64" => {
                self.gen_load("atomic.load_i64", &args[0], &args[1], dst, Ty::I64, span)
            }
            "atomic.store_i64" => {
                self.gen_store("atomic.store_i64", &args[0], &args[1], &args[2], span)
            }
            "atomic.add_i64" => self.atomic_add(&args[0], &args[1], &args[2], dst, span),
            "cpu.pause" => {
                self.comment("(cpu.pause)");
                self.ins("pause");
                Ok(())
            }
            "sys.futex_wait" | "sys.futex_wake" => self.futex(op, &args[0], &args[1], dst, span),
            "thread.spawn" => self.gen_spawn(args, span, dst),

            "avx.load_ps" | "avx.load_pd" | "sse.load_ps" | "sse.load_epi32" => {
                self.gen_vec_load(op, &args[0], &args[1], dst, ty, span)
            }
            "avx.store_ps" | "avx.store_pd" | "sse.store_ps" | "sse.store_epi32" => {
                self.gen_vec_store(op, &args[0], &args[1], &args[2], span)
            }

            "avx.add_ps" | "avx.sub_ps" | "avx.mul_ps" | "avx.div_ps" | "avx.max_ps"
            | "avx.cmp_lt_ps" | "avx.and_ps" | "avx.or_ps" | "avx.xor_ps" | "avx.cmp_lt_pd"
            | "avx.cmp_gt_pd" | "avx.and_pd" | "avx.or_pd" | "avx.xor_pd" | "avx.max_pd"
            | "avx.min_pd" | "avx.cmp_eq_ps" | "avx.cmp_ne_ps" | "avx.cmp_le_ps"
            | "avx.cmp_ge_ps" | "avx.cmp_eq_pd" | "avx.cmp_ne_pd" | "avx.cmp_le_pd"
            | "avx.cmp_ge_pd" | "avx.cmp_gt_ps" | "avx.min_ps" | "avx.add_pd" | "avx.sub_pd"
            | "avx.mul_pd" | "avx.div_pd" | "avx.hadd_ps" | "avx.hadd_pd" | "sse.add_ps"
            | "sse.sub_ps" | "sse.mul_ps" | "sse.div_ps" | "sse.hadd_ps" | "sse.add_epi32"
            | "sse.sub_epi32" | "sse.mul_epi32" | "sse.xor_si128" => {
                let vty = sema::builtin_sig(op).map(|s| s.ret).unwrap_or(Ty::Void);
                self.vec_bin(op, vty, &args[0], &args[1], dst)
            }

            // ---- AES-NI и CRC32C (Sandy Bridge) ----
            "aes.enc" | "aes.enc_last" | "aes.dec" | "aes.dec_last" => {
                self.aes_round(op, &args[0], &args[1], dst)
            }
            "aes.imc" => self.aes_imc(&args[0], dst),
            "sse4.crc32_u64" => self.crc32_u64(&args[0], &args[1], span, dst),

            // Старшая половина ymm -> xmm: vextractf128 (AVX 1.0).
            "avx.extract_f128_hi" => {
                self.comment("(avx.extract_f128_hi)");
                // Переменная уже в регистре — извлекаем напрямую, без
                // 256-битной копии `vmovaps ymm_tmp, ymm_src` перед
                // vextractf128 (она шла через один порт и не устранялась).
                if let Expr::Ident { name, .. } = &args[0] {
                    if let Some(idx) = self.reg_of_var(name, Ty::Vec8f) {
                        let rs = self.rn(Ty::Vec8f, idx);
                        let rd = self.rn(ty, dst);
                        self.ins(&format!("vextractf128 {rd}, {rs}, 1"));
                        return Ok(());
                    }
                }
                let s = self.alloc_or(Ty::Vec8f, span)?;
                self.eval(&args[0], s, Ty::Vec8f)?;
                let (rs, rd) = (format!("ymm{s}"), self.rn(ty, dst));
                self.ins(&format!("vextractf128 {rd}, {rs}, 1"));
                self.free(Ty::Vec8f, s);
                Ok(())
            }
            // Младшая половина ymm — тот же физический регистр: копия нужна,
            // только если регистр результата другой, и достаточно 128-битной
            // (256-битный vmovaps на Sandy Bridge дорог и не устраняется).
            "avx.cast_f128_lo" => {
                self.comment("(avx.cast_f128_lo)");
                if let Expr::Ident { name, .. } = &args[0] {
                    if let Some(idx) = self.reg_of_var(name, Ty::Vec8f) {
                        let rs = self.rn(Ty::Vec4f, idx);
                        let rd = self.rn(ty, dst);
                        if rd != rs {
                            self.ins(&format!("vmovaps {rd}, {rs}"));
                        }
                        return Ok(());
                    }
                }
                self.eval(&args[0], dst, Ty::Vec8f)?;
                Ok(())
            }
            // Нулевой f32 у vec4f — младшие 32 бита того же xmm.
            "sse.extract_f32_0" => {
                // Нулевой f32 — младшие 32 бита того же xmm.
                self.comment("(sse.extract_f32_0)");
                self.eval(&args[0], dst, Ty::Vec4f)?;
                Ok(())
            }

            // Поэлементный sqrt/rsqrt и блендинг по маске (AVX 1.0).
            // f64 -> f32 (vcvtsd2ss): константы сцены удобнее задавать литералами.
            "f64.to_f32" => {
                self.comment("(f64.to_f32)");
                let t = self.alloc_or(Ty::F64, span)?;
                self.eval(&args[0], t, Ty::F64)?;
                let (rs, rd) = (self.rn(Ty::F64, t), self.rn(ty, dst));
                self.ins(&format!("vcvtsd2ss {rd}, {rd}, {rs}"));
                self.free(Ty::F64, t);
                Ok(())
            }
            // `avx.sqrt_ps`/`avx.rsqrt_ps` — 8 × f32, `avx.sqrt_pd` — 4 × f64.
            // У rsqrtpd (оценка 1/sqrt) в AVX 1.0 нет аналога для double:
            // точный корень даёт только vsqrtpd.
            "avx.sqrt_ps" | "avx.rsqrt_ps" | "avx.sqrt_pd" => {
                self.comment(&format!("({op})"));
                let (mnem, vty) = match op {
                    "avx.sqrt_ps" => ("vsqrtps", Ty::Vec8f),
                    "avx.rsqrt_ps" => ("vrsqrtps", Ty::Vec8f),
                    _ => ("vsqrtpd", Ty::Vec4d),
                };
                let t = self.alloc_or(vty, span)?;
                self.eval(&args[0], t, vty)?;
                let (rs, rd) = (self.rn(vty, t), self.rn(ty, dst));
                self.ins(&format!("{mnem} {rd}, {rs}"));
                self.free(vty, t);
                Ok(())
            }
            // vblendvps/pd dst, a, b, mask: slot из b, если старший бит mask = 1.
            // Маску считаем первой (не держим живыми a/b на время and/or/cmp);
            // b допускает память/слот, a — живой регистр без лишней копии.
            "avx.blendv_ps" | "avx.blendv_pd" => {
                let vty = ty;
                let mnem = if op == "avx.blendv_pd" {
                    "vblendvpd"
                } else {
                    "vblendvps"
                };
                self.comment(&format!("({op})"));
                let m = self.alloc_or(vty, span)?;
                self.eval(&args[2], m, vty)?;
                let mut a_tmp = None;
                let ra = match &args[0] {
                    Expr::Ident { name, .. } => match self.reg_of_var(name, vty) {
                        Some(i) => format!("ymm{i}"),
                        None => {
                            let t = self.alloc_or(vty, span)?;
                            self.eval(&args[0], t, vty)?;
                            a_tmp = Some(t);
                            format!("ymm{t}")
                        }
                    },
                    _ => {
                        let t = self.alloc_or(vty, span)?;
                        self.eval(&args[0], t, vty)?;
                        a_tmp = Some(t);
                        format!("ymm{t}")
                    }
                };
                let mut b_tmp = None;
                let rb = if let Some(mem) = self.mem_of(&args[1]) {
                    mem
                } else {
                    match &args[1] {
                        Expr::Ident { name, .. } => match self.promoted.get(name).copied() {
                            Some((i, pty)) => self.rn(pty, i),
                            None => self.slot_or_pin(name),
                        },
                        _ => {
                            let t = self.alloc_or(vty, span)?;
                            self.eval(&args[1], t, vty)?;
                            b_tmp = Some(t);
                            format!("ymm{t}")
                        }
                    }
                };
                let (rm, rd) = (format!("ymm{m}"), self.rn(vty, dst));
                self.ins(&format!("{mnem} {rd}, {ra}, {rb}, {rm}"));
                if let Some(t) = b_tmp {
                    self.free(vty, t);
                }
                if let Some(t) = a_tmp {
                    self.free(vty, t);
                }
                self.free(vty, m);
                Ok(())
            }
            // Маска all-ones во всех ланках: vcmpps/pd с предикатом 15 (_CMP_TRUE_UQ).
            "avx.all_ones_ps" | "avx.all_ones_pd" => {
                let (vty, mnem) = if op == "avx.all_ones_pd" {
                    (Ty::Vec4d, "vcmppd")
                } else {
                    (Ty::Vec8f, "vcmpps")
                };
                self.comment(&format!("({op})"));
                let rd = self.rn(vty, dst);
                self.ins(&format!("vxorps {rd}, {rd}, {rd}"));
                self.ins(&format!("{mnem} {rd}, {rd}, {rd}, 15"));
                Ok(())
            }

            // Сборка знаковых битов маски сравнения в i64: vmovmskps/vmovmskpd.
            "avx.movemask_ps" | "avx.movemask_pd" => {
                self.comment(&format!("({op})"));
                let (vty, mnem) = if op == "avx.movemask_pd" {
                    (Ty::Vec4d, "vmovmskpd")
                } else {
                    (Ty::Vec8f, "vmovmskps")
                };
                let s = self.alloc_or(vty, span)?;
                self.eval(&args[0], s, vty)?;
                let (rs, rd) = (format!("ymm{s}"), self.rn(ty, dst));
                self.ins(&format!("{mnem} {rd}, {rs}"));
                self.free(vty, s);
                Ok(())
            }

            "avx.broadcast_ss" | "avx.broadcast_sd" | "sse.broadcast_ss" => {
                // Нулевой broadcast — идиома зануления: xor регистра с самим
                // собой распознаётся на переименовании и стоит 0 тактов.
                if is_const_zero(&args[0]) {
                    let mnem = if op == "avx.broadcast_sd" {
                        "vxorpd"
                    } else {
                        "vxorps"
                    };
                    self.comment(&format!("({op}) — зануление через {mnem}"));
                    let rd = self.rn(ty, dst);
                    self.ins(&format!("{mnem} {rd}, {rd}, {rd}"));
                    return Ok(());
                }
                self.gen_broadcast(op, &args[0], dst, ty)
            }
            "sse.broadcast_epi32" => {
                self.comment("(sse.broadcast_epi32)");
                if is_const_zero(&args[0]) {
                    let rd = self.rn(Ty::Vec4i, dst);
                    self.ins(&format!("vpxor {rd}, {rd}, {rd}"));
                    return Ok(());
                }
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let (ri32, rd) = (INT_POOL32[t].to_string(), self.rn(Ty::Vec4i, dst));
                self.ins(&format!("vmovd {rd}, {ri32}"));
                self.ins(&format!("vpshufd {rd}, {rd}, 0"));
                self.free(Ty::I64, t);
                Ok(())
            }

            "alloc_aligned" => {
                let label = self.new_buffer(args, span)?;
                let rd = self.rn(Ty::Ptr, dst);
                self.comment(&format!("(alloc_aligned) -> {label}"));
                self.ins(&format!("lea {rd}, [rel {label}]"));
                Ok(())
            }

            "sys.exit" => {
                // exit_group(231), а не exit(60): 60 завершает только текущий
                // поток, и в многопоточной программе код возврата процесса
                // доставался последнему завершившемуся потоку (воркер выходил
                // с 0 и затирал код родителя). PANIC-пути тоже используют 231.
                self.comment("(sys.exit code) -> syscall 231 (exit_group)");
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(&args[0], t, Ty::I64)?;
                let rt = self.rn(Ty::I64, t);
                if rt != "rdi" {
                    self.ins(&format!("mov rdi, {rt}"));
                }
                self.ins("mov eax, 231");
                self.ins("syscall");
                self.free(Ty::I64, t);
                Ok(())
            }

            other => Err(codegen_error_reason(
                "unsupported_operation",
                format!("генерация для операции `{other}` не реализована"),
                span,
            )
            .with_detail("operation", other)),
        }
    }

    fn setcc(&mut self, op: &str, dst: usize) {
        let cc = match op {
            "i64.eq" => "sete",
            "i64.ne" => "setne",
            "i64.lt" => "setl",
            "i64.le" => "setle",
            "i64.gt" => "setg",
            "i64.ge" => "setge",
            _ => unreachable!(),
        };
        let (r8, r64) = (INT_POOL8[dst], INT_POOL[dst]);
        self.ins(&format!("{cc} {r8}"));
        self.ins(&format!("movzx {r64}, {r8}"));
    }

    /// `(i64.shl|shr|sar a n)`. Постоянный сдвиг кодируется как `imm8`,
    /// переменный — только через `cl`: BMI2 (`shlx`/`shrx`) на Sandy Bridge
    /// нет. `rcx` входит в пул скретч-регистров, поэтому его либо освобождают,
    /// либо сохраняют на стек (сдвигаемое значение при этом остаётся в rcx —
    /// тогда сдвиг делается прямо в сохранённом слоте).
    fn int_shift(
        &mut self,
        op: &str,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        let mnem = match op {
            "i64.shl" => "shl",
            "i64.shr" => "shr",
            _ => "sar",
        };
        self.comment(&format!("({op} ...)"));
        self.eval(lhs, dst, Ty::I64)?;
        let rd = self.rn(Ty::I64, dst);

        // x86 маскирует счётчик шестью битами — повторяем это для константы.
        if let Expr::Int { value, .. } = rhs {
            let n = (*value as u64) & 63;
            self.ins(&format!("{mnem} {rd}, {n}"));
            return Ok(());
        }

        let t = self.alloc_or(Ty::I64, span)?;
        self.eval(rhs, t, Ty::I64)?;
        let rt = self.rn(Ty::I64, t);
        if rt == "rcx" {
            // счётчик уже в cl
            self.ins(&format!("{mnem} {rd}, cl"));
        } else if rd == "rcx" {
            // сдвигаемое значение в rcx: сдвигаем его прямо в стеке
            self.ins("push rcx");
            self.ins(&format!("mov rcx, {rt}"));
            self.ins(&format!("{mnem} qword [rsp], cl"));
            self.ins("pop rcx");
        } else if self.int_next > 1 {
            // rcx занят живой переменной пула
            self.ins("push rcx");
            self.ins(&format!("mov rcx, {rt}"));
            self.ins(&format!("{mnem} {rd}, cl"));
            self.ins("pop rcx");
        } else {
            self.ins(&format!("mov rcx, {rt}"));
            self.ins(&format!("{mnem} {rd}, cl"));
        }
        self.free(Ty::I64, t);
        Ok(())
    }

    /// `(sys.clock_gettime clock_id ts)` — syscall 228. Буфер 16 байт
    /// (`tv_sec` + `tv_nsec`) под `--bounds-check` проверяется до вызова.
    fn sys_clock_gettime(
        &mut self,
        args: &[Expr],
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(sys.clock_gettime ...)");
        let saved = self.save_live_for_call(&[(Ty::I64, dst)], dst, Ty::I64);
        let t0 = self.alloc_or(Ty::I64, span)?;
        self.eval(&args[0], t0, Ty::I64)?;
        let t1 = self.alloc_or(Ty::Ptr, span)?;
        self.eval(&args[1], t1, Ty::Ptr)?;
        self.spill_reg(Ty::I64, t0);
        self.spill_reg(Ty::Ptr, t1);
        if self.bounds_check {
            // живые регистры уже в стеке, поэтому вызов рантайма ничего не портит
            self.need_bounds_check = true;
            self.ins("mov rdi, [rsp]");
            self.ins("mov esi, 16");
            self.bc_call(span);
        }
        // стек: [rsp] = буфер (сдвинут последним), [rsp+8] = clock_id
        self.restore_named(Ty::Ptr, "rsi");
        self.restore_named(Ty::I64, "rdi");
        self.ins("mov eax, 228");
        self.ins("syscall");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        // освобождать строго в обратном порядке: пул регистров — стек
        self.free(Ty::Ptr, t1);
        self.free(Ty::I64, t0);
        Ok(())
    }

    /// `(time.now_ns)` — CLOCK_MONOTONIC (1) в наносекундах: timespec на стеке,
    /// `tv_sec * 1e9 + tv_nsec`, без буфера у вызывающего.
    fn time_now_ns(&mut self, dst: usize) -> Result<(), CodegenError> {
        self.comment("(time.now_ns)");
        let saved = self.save_live_for_call(&[(Ty::I64, dst)], dst, Ty::I64);
        self.ins("sub rsp, 16");
        self.ins("mov rdi, 1");
        self.ins("mov rsi, rsp");
        self.ins("mov eax, 228");
        self.ins("syscall");
        self.ins("mov rax, [rsp]");
        self.ins("imul rax, rax, 1000000000");
        self.ins("add rax, [rsp + 8]");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.ins("add rsp, 16");
        self.restore_live(&saved);
        Ok(())
    }

    fn int_bin(
        &mut self,
        op: &str,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let is_cmp = matches!(
            op,
            "i64.eq" | "i64.ne" | "i64.lt" | "i64.le" | "i64.gt" | "i64.ge"
        );
        let arith = match op {
            "i64.add" => "add",
            "i64.sub" => "sub",
            "i64.and" => "and",
            "i64.or" => "or",
            "i64.xor" => "xor",
            _ => "",
        };

        // `(i64.xor x x)` — заведомый ноль: xor reg, reg короче и быстрее.
        if op == "i64.xor" {
            if let (Expr::Ident { name: a, .. }, Expr::Ident { name: b, .. }) = (lhs, rhs) {
                if a == b {
                    self.eval(lhs, dst, Ty::I64)?;
                    let rd = self.rn(Ty::I64, dst);
                    self.ins(&format!("xor {rd}, {rd}"));
                    return Ok(());
                }
            }
        }

        // `(i64.eq (i64.and v K) 0)` как ЗНАЧЕНИЕ: test + setcc вместо
        // материализации маски (mov/and/cmp/setcc). Флаги test — те же, что у
        // `and` с последующим сравнением с нулём.
        if is_cmp {
            if let Some((v, k)) = mask_vs_zero(op, lhs, rhs) {
                self.eval(v, dst, Ty::I64)?;
                let rd = self.rn(Ty::I64, dst);
                self.ins(&format!("test {rd}, {k}"));
                self.setcc(op, dst);
                return Ok(());
            }
        }

        // 1. Правый операнд — константа: второй регистр не нужен, но только
        //    если она влезает в sign-extended imm32. `cmp/add/imul r64, imm64`
        //    в x86-64 не кодируется, NASM молча обрезает такое значение.
        if let Expr::Int { value, span } = rhs {
            // `(i64.add (i64.mul X K) C)` для K ∈ {3,5,9} — одна lea с
            // масштабом и смещением вместо imul+add (нечётное плечо Коллатца:
            // `3n+1` за 3 такта вместо 4). ДО вычисления lhs, чтобы не
            // считать умножение дважды.
            if op == "i64.add" && i32::try_from(*value).is_ok() {
                if let Some((x, s)) = mul_scale(lhs) {
                    let known = match x {
                        Expr::Ident { name, .. } => self.reg_of_var(name, Ty::I64),
                        _ => None,
                    };
                    if let Some(ri) = known.filter(|ri| *ri != dst) {
                        let rd = self.rn(Ty::I64, dst);
                        let rx = self.rn(Ty::I64, ri);
                        self.ins(&format!("lea {rd}, [{rx}+{rx}*{s}+{value}]"));
                    } else {
                        self.eval(x, dst, Ty::I64)?;
                        let rd = self.rn(Ty::I64, dst);
                        self.ins(&format!("lea {rd}, [{rd}+{rd}*{s}+{value}]"));
                    }
                    return Ok(());
                }
            }
            self.eval(lhs, dst, Ty::I64)?;
            let rd = self.rn(Ty::I64, dst);
            let fits_imm32 = i32::try_from(*value).is_ok();
            if !fits_imm32 {
                let t = self.alloc_or(Ty::I64, *span)?;
                let rt = self.rn(Ty::I64, t);
                self.ins(&format!("mov {rt}, {value}"));
                if is_cmp {
                    self.ins(&format!("cmp {rd}, {rt}"));
                    self.setcc(op, dst);
                } else if op == "i64.mul" {
                    self.ins(&format!("imul {rd}, {rt}"));
                } else {
                    self.ins(&format!("{arith} {rd}, {rt}"));
                }
                self.free(Ty::I64, t);
                return Ok(());
            }
            if is_cmp {
                self.ins(&format!("cmp {rd}, {value}"));
                self.setcc(op, dst);
            } else if op == "i64.mul" {
                // Этап 30: сдвиг/lea вместо imul — латентность 1 такт вместо 3.
                match *value {
                    0 => self.ins(&format!("xor {rd}, {rd}")),
                    1 => {} // значение уже в rd
                    2 | 4 | 8 => self.ins(&format!("shl {rd}, {}", value.trailing_zeros())),
                    3 => self.ins(&format!("lea {rd}, [{rd}+{rd}*2]")),
                    5 => self.ins(&format!("lea {rd}, [{rd}+{rd}*4]")),
                    9 => self.ins(&format!("lea {rd}, [{rd}+{rd}*8]")),
                    _ => self.ins(&format!("imul {rd}, {rd}, {value}")),
                }
            } else {
                self.ins(&format!("{arith} {rd}, {value}"));
            }
            return Ok(());
        }

        // 3. Правый операнд — загрузка через промотированный указатель.
        if let Some(m) = self.mem_of(rhs) {
            self.eval(lhs, dst, Ty::I64)?;
            let rd = self.rn(Ty::I64, dst);
            if is_cmp {
                self.ins(&format!("cmp {rd}, {m}"));
                self.setcc(op, dst);
            } else if op == "i64.mul" {
                self.ins(&format!("imul {rd}, {m}"));
            } else {
                self.ins(&format!("{arith} {rd}, {m}"));
            }
            return Ok(());
        }

        // 4. Правый операнд — переменная: регистр (промоция) или слот кадра.
        if let Expr::Ident { name, .. } = rhs {
            let promoted = self.promoted.get(name).copied();
            self.eval(lhs, dst, Ty::I64)?;
            let rd = self.rn(Ty::I64, dst);
            let src = match promoted {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            if is_cmp {
                self.ins(&format!("cmp {rd}, {src}"));
                self.setcc(op, dst);
            } else if op == "i64.mul" {
                self.ins(&format!("imul {rd}, {src}"));
            } else {
                self.ins(&format!("{arith} {rd}, {src}"));
            }
            return Ok(());
        }

        // 3. Общий случай: два регистра.
        self.eval(lhs, dst, Ty::I64)?;
        match self.alloc(Ty::I64) {
            Some(t) => {
                self.eval(rhs, t, Ty::I64)?;
                let (rd, rt) = (self.rn(Ty::I64, dst), self.rn(Ty::I64, t));
                if is_cmp {
                    self.ins(&format!("cmp {rd}, {rt}"));
                    self.setcc(op, dst);
                } else if op == "i64.mul" {
                    self.ins(&format!("imul {rd}, {rt}"));
                } else {
                    self.ins(&format!("{arith} {rd}, {rt}"));
                }
                self.free(Ty::I64, t);
            }
            None => {
                // Пул исчерпан: левый операнд — на стек, правый — в dst.
                self.spill_reg(Ty::I64, dst);
                self.eval(rhs, dst, Ty::I64)?;
                let rd = self.rn(Ty::I64, dst);
                if is_cmp {
                    self.ins(&format!("cmp qword [rsp], {rd}"));
                    self.setcc(op, dst);
                } else if op == "i64.mul" {
                    self.ins(&format!("imul {rd}, qword [rsp]"));
                } else if op == "i64.add" {
                    self.ins(&format!("add {rd}, qword [rsp]"));
                } else if op == "i64.sub" {
                    // lhs - rhs = -(rhs - lhs)
                    self.ins(&format!("neg {rd}"));
                    self.ins(&format!("add {rd}, qword [rsp]"));
                } else {
                    self.ins(&format!("{arith} {rd}, qword [rsp]"));
                }
                self.drop_spill(Ty::I64);
            }
        }
        Ok(())
    }

    fn fp_bin(
        &mut self,
        op: &str,
        ty: Ty,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let sfx = if ty == Ty::F32 { "ss" } else { "sd" };
        let mnem = match op.split('.').nth(1).unwrap_or("") {
            "add" => format!("vadd{sfx}"),
            "sub" => format!("vsub{sfx}"),
            "mul" => format!("vmul{sfx}"),
            "div" => format!("vdiv{sfx}"),
            other => {
                return Err(codegen_error_reason(
                    "unknown_float_op",
                    format!("неизвестная вещественная операция `{other}`"),
                    Span::default(),
                )
                .with_detail("operation", other));
            }
        };

        self.eval(lhs, dst, ty)?;
        let rd = self.rn(ty, dst);

        if let Expr::Ident { name, .. } = rhs {
            let src = match self.promoted.get(name).copied() {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            self.ins(&format!("{mnem} {rd}, {rd}, {src}"));
            return Ok(());
        }

        if let Some(m) = self.mem_of(rhs) {
            self.ins(&format!("{mnem} {rd}, {rd}, {m}"));
            return Ok(());
        }

        match self.alloc(ty) {
            Some(t) => {
                self.eval(rhs, t, ty)?;
                let rt = self.rn(ty, t);
                self.ins(&format!("{mnem} {rd}, {rd}, {rt}"));
                self.free(ty, t);
            }
            None => {
                // Пул исчерпан. VEX-форма требует src1 в регистре, поэтому
                // оба операнда временно лежат в стеке: lhs возвращаем в dst,
                // rhs остаётся операндом памяти.
                let m = if ty == Ty::F32 { "vmovss" } else { "vmovsd" };
                self.spill_reg(ty, dst);
                self.eval(rhs, dst, ty)?;
                self.spill_reg(ty, dst);
                self.ins(&format!("{m} {rd}, [rsp+16]"));
                self.ins(&format!("{mnem} {rd}, {rd}, [rsp]"));
                self.ins("add rsp, 32");
                self.depth -= 32;
            }
        }
        Ok(())
    }

    fn fp_cmp(
        &mut self,
        op: &str,
        ty: Ty,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let sfx = if ty == Ty::F32 { "ss" } else { "sd" };
        let cmp_mnem = format!("vcomi{sfx}");
        let kind = op.split('.').nth(1).unwrap_or("");
        // Для lt/le операнды меняются местами: a < b <=> b > a (seta),
        // a <= b <=> b >= a (setae). На NaN vcomis* ставит CF=1, ZF=1,
        // поэтому seta/setae дают 0; == требует sete и setnp, != — setne или setp.
        let swap = matches!(kind, "lt" | "le");
        let (first, second) = if swap { (rhs, lhs) } else { (lhs, rhs) };

        let bt = if matches!(kind, "eq" | "ne") {
            Some(self.alloc_or(Ty::I64, span)?)
        } else {
            None
        };

        // dst — регистр I64-пула (результат сравнения), операнды — из FP-пула.
        let ft = self.alloc_or(ty, span)?;
        self.eval(first, ft, ty)?;
        let rf = self.rn(ty, ft);
        if let Expr::Ident { name, .. } = second {
            let src = match self.promoted.get(name).copied() {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            self.ins(&format!("{cmp_mnem} {rf}, {src}"));
        } else if let Some(m) = self.mem_of(second) {
            self.ins(&format!("{cmp_mnem} {rf}, {m}"));
        } else {
            let t = self.alloc_or(ty, span)?;
            self.eval(second, t, ty)?;
            let rt = self.rn(ty, t);
            self.ins(&format!("{cmp_mnem} {rf}, {rt}"));
            self.free(ty, t);
        }
        self.free(ty, ft);

        let r8 = INT_POOL8[dst];
        match kind {
            "lt" | "gt" => self.ins(&format!("seta {r8}")),
            "le" | "ge" => self.ins(&format!("setae {r8}")),
            "eq" | "ne" => {
                let b = bt.unwrap();
                let rb8 = INT_POOL8[b];
                self.ins(&format!(
                    "{} {rb8}",
                    if kind == "eq" { "setnp" } else { "setp" }
                ));
                self.ins(&format!(
                    "{} {r8}",
                    if kind == "eq" { "sete" } else { "setne" }
                ));
                self.ins(&format!(
                    "{} {r8}, {rb8}",
                    if kind == "eq" { "and" } else { "or" }
                ));
                self.free(Ty::I64, b);
            }
            _ => unreachable!(),
        }
        self.ins(&format!("movzx {}, {r8}", INT_POOL[dst]));
        Ok(())
    }

    fn vec_bin(
        &mut self,
        op: &str,
        ty: Ty,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let mnem = match vec_mnemonic(op, ty) {
            Some(m) => m,
            None => {
                return Err(codegen_error_reason(
                    "unknown_vector_op",
                    format!(
                        "неизвестная векторная операция `{}`",
                        op.split('.').nth(1).unwrap_or("")
                    ),
                    Span::default(),
                )
                .with_detail("operation", op));
            }
        };

        // vcmpps/pd: ordered-предикаты IEEE-754 (на NaN — 0, кроме NEQ_UQ=4).
        let imm = if op.ends_with("cmp_eq_ps") || op.ends_with("cmp_eq_pd") {
            ", 0" // _CMP_EQ_OQ
        } else if op.ends_with("cmp_lt_ps") || op.ends_with("cmp_lt_pd") {
            ", 1" // _CMP_LT_OQ
        } else if op.ends_with("cmp_le_ps") || op.ends_with("cmp_le_pd") {
            ", 2" // _CMP_LE_OQ
        } else if op.ends_with("cmp_ne_ps") || op.ends_with("cmp_ne_pd") {
            ", 4" // _CMP_NEQ_UQ
        } else if op.ends_with("cmp_ge_ps") || op.ends_with("cmp_ge_pd") {
            ", 13" // _CMP_GE_OQ
        } else if op.ends_with("cmp_gt_ps") || op.ends_with("cmp_gt_pd") {
            ", 14" // _CMP_GT_OQ (6 — это NLE_US с unordered, не подходит для IEEE-754)
        } else {
            ""
        };

        // VEX трёхоперандный: src1 не обязан совпадать с dst. Если левый
        // операнд уже лежит в регистре (промоция/прижатие), копию
        // `vmovaps dst, lhs` делать не нужно — просто подставляем его как src1.
        let lhs_promoted = match lhs {
            Expr::Ident { name, .. } => self.reg_of_var(name, ty),
            _ => None,
        };

        // Память разрешена только последним операндом VEX. Для коммутативной
        // операции, если слева загрузка, а справа регистр/выражение, меняем
        // порядок: rhs -> src1, lhs -> [mem]. Иначе `vmovups temp,[...]`
        // + `vmulps dst, src1, temp` превращается в одну инструкцию.
        if lhs_promoted.is_none() && vec_commutative(op) {
            if let Some(m) = self.mem_of(lhs) {
                let rd = self.rn(ty, dst);
                if let Expr::Ident { name, .. } = rhs {
                    if let Some(i) = self.reg_of_var(name, ty) {
                        let rs = self.rn(ty, i);
                        self.ins(&format!("{mnem} {rd}, {rs}, {m}{imm}"));
                        return Ok(());
                    }
                }
                self.eval(rhs, dst, ty)?;
                self.ins(&format!("{mnem} {rd}, {rd}, {m}{imm}"));
                return Ok(());
            }
        }

        let rd = self.rn(ty, dst);
        let s1 = match lhs_promoted {
            Some(i) => {
                let r = self.rn(ty, i);
                r
            }
            None => {
                self.eval(lhs, dst, ty)?;
                rd.clone()
            }
        };

        if let Expr::Ident { name, .. } = rhs {
            let src = match self.promoted.get(name).copied() {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            self.ins(&format!("{mnem} {rd}, {s1}, {src}{imm}"));
            return Ok(());
        }

        if let Some(m) = self.mem_of(rhs) {
            self.ins(&format!("{mnem} {rd}, {s1}, {m}{imm}"));
            return Ok(());
        }

        match self.alloc(ty) {
            Some(t) => {
                self.eval(rhs, t, ty)?;
                let rt = self.rn(ty, t);
                self.ins(&format!("{mnem} {rd}, {s1}, {rt}{imm}"));
                self.free(ty, t);
            }
            None => {
                // Пул исчерпан. VEX-форма: src1 обязан быть регистром,
                // src2 может быть памятью. Кладём lhs и rhs в стек, lhs
                // возвращаем в dst, rhs остаётся операндом памяти.
                // lhs не копировали в dst — копируем сейчас, иначе стековый
                // путь запишет результат в регистр живой переменной
                let d = self.rn(ty, dst);
                if lhs_promoted.is_some() && s1 != d {
                    self.ins(&format!("vmovaps {d}, {s1}"));
                }
                let sz = ty.size_bytes();
                let m = if ty == Ty::Vec4i {
                    "vmovdqu"
                } else {
                    "vmovups"
                };
                self.spill_reg(ty, dst);
                self.eval(rhs, dst, ty)?;
                self.spill_reg(ty, dst);
                self.ins(&format!("{m} {d}, [rsp+{sz}]"));
                self.ins(&format!("{mnem} {d}, {d}, [rsp]{imm}"));
                self.ins(&format!("add rsp, {}", sz * 2));
                self.depth -= sz * 2;
            }
        }
        Ok(())
    }

    /// Раунд AES-NI. На Sandy Bridge форма без VEX: `aesenc dst, src`, где
    /// `dst` уже содержит состояние и перезаписывается результатом
    /// (`vaesenc` из AVX-512 на этом CPU даёт SIGILL).
    fn aes_round(
        &mut self,
        op: &str,
        state: &Expr,
        key: &Expr,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let mnem = match op {
            "aes.enc" => "aesenc",
            "aes.enc_last" => "aesenclast",
            "aes.dec" => "aesdec",
            "aes.dec_last" => "aesdeclast",
            other => {
                return Err(codegen_error_reason(
                    "unknown_aes_op",
                    format!("неизвестная AES-операция `{other}`"),
                    Span::default(),
                )
                .with_detail("operation", other));
            }
        };
        self.eval(state, dst, Ty::Vec4i)?;
        let rd = self.rn(Ty::Vec4i, dst);

        if let Expr::Ident { name, .. } = key {
            let src = match self.promoted.get(name).copied() {
                Some((pidx, pty)) => self.rn(pty, pidx),
                None => self.slot_or_pin(name),
            };
            self.ins(&format!("{mnem} {rd}, {src}"));
            return Ok(());
        }
        // Раундовый ключ прямо из памяти: aesenc умеет `xmm, m128`.
        if let Some(m) = self.mem_of(key) {
            self.ins(&format!("{mnem} {rd}, {m}"));
            return Ok(());
        }
        let t = self.alloc_or(Ty::Vec4i, key.span())?;
        self.eval(key, t, Ty::Vec4i)?;
        let rt = self.rn(Ty::Vec4i, t);
        self.ins(&format!("{mnem} {rd}, {rt}"));
        self.free(Ty::Vec4i, t);
        Ok(())
    }

    /// `aesimc dst, src` — InvMixColumns раундового ключа (подготовка ключей
    /// для эквивалентного обратного шифра).
    fn aes_imc(&mut self, src: &Expr, dst: usize) -> Result<(), CodegenError> {
        self.comment("(aes.imc)");
        self.eval(src, dst, Ty::Vec4i)?;
        let rd = self.rn(Ty::Vec4i, dst);
        // Источник и приёмник совпадают: aesimc читает регистр до записи.
        self.ins(&format!("aesimc {rd}, {rd}"));
        Ok(())
    }

    /// `crc32 r64, r64` — CRC32C сразу для 8 байт; верхние 32 бита
    /// результата обнуляются (тип `i64`, биты трактуются как беззнаковые).
    fn crc32_u64(
        &mut self,
        acc: &Expr,
        data: &Expr,
        span: Span,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment("(sse4.crc32_u64)");
        self.eval(acc, dst, Ty::I64)?;
        let rd = self.rn(Ty::I64, dst);
        match self.value_reg(data) {
            Some(rs) => self.ins(&format!("crc32 {rd}, {rs}")),
            None => {
                let t = self.alloc_or(Ty::I64, span)?;
                self.eval(data, t, Ty::I64)?;
                let rs = self.rn(Ty::I64, t);
                self.ins(&format!("crc32 {rd}, {rs}"));
                self.free(Ty::I64, t);
            }
        }
        Ok(())
    }

    /// Знаковое деление/остаток: `idiv` берёт делимое из `rdx:rax`, поэтому
    /// rdx и rax на время операции сохраняются, если в них есть чужие
    /// значения, а делитель переселяется из rax/rdx в свободный регистр.
    fn int_div(
        &mut self,
        op: &str,
        lhs: &Expr,
        rhs: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        // Этап 30: деление/остаток на степень двойки для доказуемо
        // неотрицательного делимого — `shr`/`and` (1 такт) вместо `idiv`
        // (~40 тактов, не конвейеризируется на Sandy Bridge). Знаковый
        // вариант НЕ подходит: C-семантика округляет к нулю.
        if let Expr::Int { value: d, .. } = rhs {
            if *d > 0 && (*d & (*d - 1)) == 0 && provably_non_negative(lhs) {
                self.eval(lhs, dst, Ty::I64)?;
                let rd = self.rn(Ty::I64, dst);
                let shift = d.trailing_zeros();
                if op == "i64.div" {
                    if shift > 0 {
                        self.ins(&format!("shr {rd}, {shift}"));
                    }
                } else {
                    match d - 1 {
                        0 => self.ins(&format!("xor {rd}, {rd}")),
                        m => self.ins(&format!("and {rd}, {m}")),
                    }
                }
                return Ok(());
            }
        }
        self.eval(lhs, dst, Ty::I64)?;
        let t = self.alloc_or(Ty::I64, span)?;
        self.eval(rhs, t, Ty::I64)?;

        let mut divisor = t;
        let mut extra = None;
        if divisor == 0 || divisor == 2 {
            let s = self.alloc_or(Ty::I64, span)?;
            self.ins(&format!(
                "mov {}, {}",
                self.rn(Ty::I64, s),
                self.rn(Ty::I64, t)
            ));
            divisor = s;
            extra = Some(s);
        }

        // Сохраняем чужие rax/rdx: cqo и idiv их перезапишут.
        let mut saved: Vec<usize> = Vec::new();
        for idx in [0usize, 2usize] {
            if idx == dst || idx == divisor || extra == Some(idx) {
                continue;
            }
            if idx < self.int_next {
                self.spill_reg(Ty::I64, idx);
                saved.push(idx);
            }
        }

        if dst != 0 {
            self.ins(&format!("mov rax, {}", self.rn(Ty::I64, dst)));
        }
        self.ins("cqo");
        self.ins(&format!("idiv {}", self.rn(Ty::I64, divisor)));

        let src = if op == "i64.rem" { 2usize } else { 0usize };
        if dst != src {
            self.ins(&format!(
                "mov {}, {}",
                self.rn(Ty::I64, dst),
                self.rn(Ty::I64, src)
            ));
        }
        for idx in saved.iter().rev() {
            let r = self.rn(Ty::I64, *idx);
            self.restore_named(Ty::I64, &r);
        }
        if let Some(s) = extra {
            self.free(Ty::I64, s);
        }
        self.free(Ty::I64, t);
        Ok(())
    }

    /// `sys.write(fd, buf, len)` — syscall 1. Аргументы кладутся в стек и
    /// снимаются прямо в rdi/rsi/rdx (это снимает проблему перекрытия
    /// регистров), syscall затирает rax/rcx/r11 — живые значения сохраняются.
    fn sys_write(
        &mut self,
        fd: &Expr,
        buf: &Expr,
        len: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(sys.write ...)");
        let t0 = self.alloc_or(Ty::I64, span)?;
        self.eval(fd, t0, Ty::I64)?;
        let t1 = self.alloc_or(Ty::Ptr, span)?;
        self.eval(buf, t1, Ty::Ptr)?;
        let t2 = self.alloc_or(Ty::I64, span)?;
        self.eval(len, t2, Ty::I64)?;

        let args = [(Ty::I64, t0), (Ty::Ptr, t1), (Ty::I64, t2)];
        let saved = self.save_live_for_call(&args, dst, Ty::I64);
        self.spill_reg(Ty::I64, t0);
        self.spill_reg(Ty::Ptr, t1);
        self.spill_reg(Ty::I64, t2);
        if self.bounds_check {
            // Проверяем [buf, buf+len) до syscall: ядро копирует туда/оттуда
            // память, и без guard обращение мимо буфера проходило бы мимо
            // модели --bounds-check. [rsp] = len, [rsp+8] = buf.
            self.need_bounds_check = true;
            self.ins("mov rdi, [rsp + 8]");
            self.ins("mov rsi, [rsp]");
            self.bc_call(span);
        }
        self.restore_named(Ty::I64, "rdx");
        self.restore_named(Ty::Ptr, "rsi");
        self.restore_named(Ty::I64, "rdi");
        self.ins("mov eax, 1");
        self.ins("syscall");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        self.free(Ty::I64, t2);
        self.free(Ty::Ptr, t1);
        self.free(Ty::I64, t0);
        Ok(())
    }

    /// `print.str`: литерал уже в `.rodata`, пишем его одним syscall.
    fn print_str(&mut self, arg: &Expr, dst: usize) -> Result<(), CodegenError> {
        let Expr::Str { value, .. } = arg else {
            return Err(codegen_error_reason(
                "string_literal_required",
                "`print.str` требует строковый литерал",
                arg.span(),
            )
            .with_detail("operation", "print.str"));
        };
        let label = self.intern_str(value);
        let len = value.len();
        self.comment("(print.str)");
        let mut saved: Vec<(Ty, usize)> = Vec::new();
        for i in 0..self.int_next {
            if i == dst {
                continue;
            }
            saved.push((self.int_ty[i], i));
        }
        for i in 0..self.vec_next {
            saved.push((self.vec_ty[i], i));
        }
        for (t, i) in &saved {
            self.spill_reg(*t, *i);
        }
        self.ins("mov edi, 1");
        self.ins(&format!("lea rsi, [rel {label}]"));
        self.ins(&format!("mov edx, {len}"));
        self.ins("mov eax, 1");
        self.ins("syscall");
        self.restore_live(&saved);
        Ok(())
    }

    /// Регистровая редукция вектора: vextractf128 + vaddpX + vhaddpX.
    /// Результат — скаляр в младших 32/64 битах xmm{dst}.
    fn reduce_vec(
        &mut self,
        src: &Expr,
        dst: usize,
        vty: Ty,
        sfx: &str,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("(avx.reduce_add_{sfx})"));
        self.eval(src, dst, vty)?;
        let t = self.alloc_or(vty, src.span())?;
        self.ins(&format!("vextractf128 xmm{t}, ymm{dst}, 1"));
        self.ins(&format!("vadd{sfx} xmm{dst}, xmm{dst}, xmm{t}"));
        self.ins(&format!("vhadd{sfx} xmm{dst}, xmm{dst}, xmm{dst}"));
        if sfx == "ps" {
            self.ins(&format!("vhadd{sfx} xmm{dst}, xmm{dst}, xmm{dst}"));
        }
        self.free(vty, t);
        Ok(())
    }

    /// `print.f64`: значение в xmm0, остальное — в рантайм-хелпере.
    fn print_f64(&mut self, arg: &Expr, dst: usize, span: Span) -> Result<(), CodegenError> {
        self.comment("(print.f64)");
        let t = self.alloc_or(Ty::F64, span)?;
        self.eval(arg, t, Ty::F64)?;
        let saved = self.save_live_for_call(&[(Ty::F64, t)], dst, Ty::Void);
        self.ins(&format!("vmovsd xmm0, {}", self.rn(Ty::F64, t)));
        let pad = (16 - self.depth % 16) % 16;
        if pad > 0 {
            self.ins(&format!("sub rsp, {pad}"));
            self.depth += pad;
        }
        self.ins("call __rt_print_f64");
        if pad > 0 {
            self.ins(&format!("add rsp, {pad}"));
            self.depth -= pad;
        }
        self.restore_live(&saved);
        self.free(Ty::F64, t);
        self.need_print_f64 = true;
        Ok(())
    }

    /// Сохранить живые регистры пула на стек (кроме `skip` и dst результата).
    /// `skip` типизирован: индексы целочисленного и векторного пулов считаются
    /// независимо, поэтому сравнивать их без класса типа нельзя.
    /// Регистр, в котором значение переменной уже лежит (промоция или
    /// прижатие). Позволяет не копировать операнд в темп.
    fn reg_of_var(&self, name: &str, ty: Ty) -> Option<usize> {
        if let Some((i, t)) = self.promoted.get(name).copied() {
            if t == ty {
                return Some(i);
            }
        }
        if let Some((off, t)) = self.slots.get(name).copied() {
            if t == ty {
                if let Some((i, _)) = self.pinned.get(&off).copied() {
                    return Some(i);
                }
            }
        }
        None
    }

    fn save_live_for_call(
        &mut self,
        skip: &[(Ty, usize)],
        dst: usize,
        rty: Ty,
    ) -> Vec<(Ty, usize)> {
        let mut saved: Vec<(Ty, usize)> = Vec::new();
        let int_res = rty != Ty::Void && cls_of(rty) == Cls::Int;
        let vec_res = rty != Ty::Void && cls_of(rty) != Cls::Int;
        for i in 0..self.int_next {
            if skip.iter().any(|(t, r)| *r == i && cls_of(*t) == Cls::Int) {
                continue;
            }
            if int_res && i == dst {
                continue;
            }
            saved.push((self.int_ty[i], i));
        }
        for i in 0..self.vec_next {
            if skip.iter().any(|(t, r)| *r == i && cls_of(*t) != Cls::Int) {
                continue;
            }
            if vec_res && i == dst {
                continue;
            }
            saved.push((self.vec_ty[i], i));
        }
        for (t, i) in &saved {
            self.spill_reg(*t, *i);
        }
        saved
    }

    fn restore_live(&mut self, saved: &[(Ty, usize)]) {
        for (t, i) in saved.iter().rev() {
            let r = self.rn(*t, *i);
            self.restore_named(*t, &r);
        }
    }

    /// `lock xadd [addr+off], val` — атомарное сложение, возвращает прежнее
    /// значение (в регистре, который был прибавлен).
    fn atomic_add(
        &mut self,
        ptr: &Expr,
        off: &Expr,
        val: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment("(atomic.add_i64 ...)");
        let t = self.alloc_or(Ty::I64, span)?;
        self.eval(val, t, Ty::I64)?;
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        self.guard(&m, 8, span)?;
        self.align_guard(&m);
        let rt = self.rn(Ty::I64, t);
        self.ins(&format!("lock xadd qword {m}, {rt}"));
        if dst != t {
            self.ins(&format!("mov {}, {}", self.rn(Ty::I64, dst), rt));
        }
        if let Some(x) = idx_tmp {
            self.free(Ty::I64, x);
        }
        if let Some(x) = base_tmp {
            self.free(Ty::Ptr, x);
        }
        self.free(Ty::I64, t);
        Ok(())
    }

    /// futex, syscall 202: WAIT_PRIVATE (128) / WAKE_PRIVATE (129).
    fn futex(
        &mut self,
        op: &str,
        addr: &Expr,
        val: &Expr,
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ...)"));
        let t0 = self.alloc_or(Ty::Ptr, span)?;
        self.eval(addr, t0, Ty::Ptr)?;
        let t1 = self.alloc_or(Ty::I64, span)?;
        self.eval(val, t1, Ty::I64)?;

        let args = [(Ty::Ptr, t0), (Ty::I64, t1)];
        let saved = self.save_live_for_call(&args, dst, Ty::I64);
        self.spill_reg(Ty::Ptr, t0);
        self.spill_reg(Ty::I64, t1);
        if self.bounds_check {
            // futex-слово — 4 байта; [rsp] = val, [rsp+8] = addr.
            // Выравнивание по 4 проверяет само ядро (невыровненный futex
            // возвращает -EINVAL, а не портит память), bounds-check ловит
            // адрес вне зарегистрированных буферов.
            self.need_bounds_check = true;
            self.ins("mov rdi, [rsp + 8]");
            self.ins("mov esi, 4");
            self.bc_call(span);
        }
        self.restore_named(Ty::I64, "rdx");
        self.restore_named(Ty::Ptr, "rdi");
        let code = if op == "sys.futex_wait" { 128 } else { 129 };
        self.ins(&format!("mov esi, {code}"));
        self.ins("xor r10d, r10d");
        self.ins("xor r8d, r8d");
        self.ins("xor r9d, r9d");
        self.ins("mov eax, 202");
        self.ins("syscall");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        self.free(Ty::I64, t1);
        self.free(Ty::Ptr, t0);
        Ok(())
    }

    /// `thread.spawn`: clone(CLONE_VM|FS|FILES|SIGHAND|THREAD|SYSVSEM).
    ///
    /// На вершине нового стека лежат два слова: `[rsp]` — адрес воркера,
    /// `[rsp+8]` — аргумент. Ребёнок снимает их, выравнивает rsp по 16,
    /// вызывает воркер и завершает поток `exit(2)` (syscall 60), не трогая
    /// родителя. Регистры родителя, которые затрёт syscall, сохранены на его
    /// же стеке — ребёнок к ним не обращается (у него свой стек).
    fn gen_spawn(&mut self, args: &[Expr], span: Span, dst: usize) -> Result<(), CodegenError> {
        let Expr::Ident { name, .. } = &args[0] else {
            return Err(codegen_error_reason(
                "spawn_requires_function_name",
                "первый аргумент `thread.spawn` должен быть именем функции",
                span,
            ));
        };
        let fname = name.clone();
        self.comment(&format!("(thread.spawn {fname} ...)"));

        let top = self.alloc_or(Ty::Ptr, span)?;
        self.eval(&args[1], top, Ty::Ptr)?;
        let a = self.alloc_or(Ty::Ptr, span)?;
        self.eval(&args[2], a, Ty::Ptr)?;

        let saved = self.save_live_for_call(&[(Ty::Ptr, top), (Ty::Ptr, a)], dst, Ty::I64);

        // Оба значения уезжают в стек: последовательность clone использует
        // rsi и rax как скретч, а это регистры пула. Раньше `mov rsi, top`
        // затирал живой аргумент, если тот оказался в rsi (например,
        // прижатая переменная `base`), и воркер получал stack_top вместо
        // своего аргумента. После двух push: [rsp] = top, [rsp+8] = arg.
        self.spill_reg(Ty::Ptr, a);
        self.spill_reg(Ty::Ptr, top);
        self.ins("mov rsi, [rsp]");
        self.ins("and rsi, -16");
        if self.bounds_check {
            // Заголовок стека потока [top-16, top) пишется в память
            // пользовательского stack_top; невалидная вершина должна давать
            // PANIC 101, а не тихую порчу .bss/стека или SIGSEGV.
            self.need_bounds_check = true;
            self.ins("mov rdi, [rsp]");
            self.ins("and rdi, -16");
            self.ins("sub rdi, 16");
            self.ins("mov esi, 16");
            self.bc_call(span);
            self.ins("mov rsi, [rsp]");
            self.ins("and rsi, -16");
        }
        self.ins(&format!("lea rax, [rel {fname}]"));
        self.ins("mov [rsi-16], rax");
        self.ins("mov rax, [rsp+8]");
        self.ins("mov [rsi-8], rax");
        self.ins("sub rsi, 16");
        self.ins("mov edi, 0x50F00");
        self.ins("xor edx, edx");
        self.ins("xor r10d, r10d");
        self.ins("xor r8d, r8d");
        self.ins("mov eax, 56");
        self.ins("syscall");

        let child = self.new_label("spawn_child");
        let end = self.new_label("spawn_end");
        self.ins("test rax, rax");
        self.ins(&format!("jz {child}"));
        // Только родитель снимает свои два слова: у ребёнка rsp — это уже
        // новый стек, и `add rsp, 16` там съел бы адрес воркера.
        self.ins("add rsp, 16");
        self.depth -= 16;
        if dst != 0 {
            self.ins(&format!("mov {}, rax", self.rn(Ty::I64, dst)));
        }
        self.restore_live(&saved);
        self.ins(&format!("jmp {end}"));

        self.label(&child);
        self.ins("mov r9, [rsp]");
        self.ins("mov rdi, [rsp+8]");
        self.ins("add rsp, 16");
        self.ins("xor ebp, ebp");
        self.ins("call r9");
        self.ins("xor edi, edi");
        self.ins("mov eax, 60");
        self.ins("syscall");
        self.label(&end);

        self.free(Ty::Ptr, a);
        self.free(Ty::Ptr, top);
        Ok(())
    }

    /// Вызов внутреннего рантайм-хелпера: аргументы через rdi/rsi/rdx,
    /// живые регистры сохраняются, rsp выравнивается по 16.
    fn call_rt(
        &mut self,
        label: &str,
        args: &[(usize, Ty)],
        rty: Ty,
        dst: usize,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("(call {label})"));
        let idx: Vec<(Ty, usize)> = args.iter().map(|(r, t)| (*t, *r)).collect();
        let saved = self.save_live_for_call(&idx, dst, rty);
        for (r, t) in args {
            self.spill_reg(*t, *r);
        }
        let abi = ["rdi", "rsi", "rdx"];
        for i in (0..args.len()).rev() {
            self.restore_named(args[i].1, abi[i]);
        }
        let pad = (16 - self.depth % 16) % 16;
        if pad > 0 {
            self.ins(&format!("sub rsp, {pad}"));
            self.depth += pad;
        }
        self.ins(&format!("call {label}"));
        if pad > 0 {
            self.ins(&format!("add rsp, {pad}"));
            self.depth -= pad;
        }
        if rty != Ty::Void && dst != 0 {
            self.ins(&format!("mov {}, rax", self.rn(rty, dst)));
        }
        self.restore_live(&saved);
        Ok(())
    }

    /// Операнд памяти для «чистой» загрузки через промотированный указатель
    /// (`p` уже в регистре). Для переменной в слоте так делать нельзя: слот
    /// хранит сам адрес, и `[rbp-8+rax]` указывал бы в кадр, а не в буфер.
    /// Под `--bounds-check` загрузка идёт через gen_load/gen_vec_load с guard.
    fn mem_of(&self, e: &Expr) -> Option<String> {
        if self.bounds_check {
            return None;
        }
        let Expr::Call { op, args, .. } = e else {
            return None;
        };
        if args.len() != 2 {
            return None;
        }
        if !matches!(
            op.as_str(),
            "load.i64"
                | "load.f64"
                | "load.f32"
                | "avx.load_ps"
                | "avx.load_pd"
                | "sse.load_ps"
                | "sse.load_epi32"
        ) {
            return None;
        }
        let Expr::Ident { name, .. } = &args[0] else {
            return None;
        };
        let (pidx, pty) = self.promoted.get(name).copied()?;
        if cls_of(pty) != Cls::Int {
            return None;
        }
        // Смещение сворачивается в base+index*scale+disp тем же `simple_off`,
        // что и при обычной загрузке: в векторных циклах это
        // `(i64.mul __vec_iv_i K)` — без этого загрузка в vmul/vadd не
        // складывалась и эмитился отдельный vmovups.
        let suffix = self.simple_off(&args[1])?;
        Some(format!("[{}{suffix}]", INT_POOL[pidx]))
    }

    fn gen_broadcast(
        &mut self,
        op: &str,
        arg: &Expr,
        dst: usize,
        ty: Ty,
    ) -> Result<(), CodegenError> {
        let (mnem, src_ty, elem) = match op {
            "avx.broadcast_ss" => ("vbroadcastss", Ty::F32, "dword"),
            "avx.broadcast_sd" => ("vbroadcastsd", Ty::F64, "qword"),
            _ => ("vbroadcastss", Ty::F32, "dword"),
        };
        // На Sandy Bridge легальна ТОЛЬКО форма с источником в памяти:
        // регистровая форма `vbroadcastss ymm, xmm` появилась в AVX2
        // и вызывает SIGILL. Проверено на живом Xeon E3-1270.
        self.comment(&format!("({op}) — broadcast из памяти"));
        let rd = self.rn(ty, dst);
        if let Expr::Ident { name, .. } = arg {
            let (off, _) = self.slots[name];
            // Значение может жить в регистре (промоция/пин): vbroadcastss/sd
            // на Sandy Bridge читает ТОЛЬКО память, поэтому слот синхронизируем.
            let live = self
                .promoted
                .get(name)
                .copied()
                .or_else(|| self.pinned.get(&off).copied());
            if let Some((pidx, pty)) = live {
                let m = if pty == Ty::F32 { "vmovss" } else { "vmovsd" };
                let src = self.rn(pty, pidx);
                self.ins(&format!("{m} [rbp{off}], {src}"));
            }
            self.ins(&format!("{mnem} {rd}, {elem} [rbp{off}]"));
            return Ok(());
        }
        let t = self.alloc_or(src_ty, arg.span())?;
        self.eval(arg, t, src_ty)?;
        let rt = self.rn(src_ty, t);
        self.ins("sub rsp, 16");
        let m = if src_ty == Ty::F32 {
            "vmovss"
        } else {
            "vmovsd"
        };
        self.ins(&format!("{m} [rsp], {rt}"));
        self.ins(&format!("{mnem} {rd}, {elem} [rsp]"));
        self.ins("add rsp, 16");
        self.free(src_ty, t);
        Ok(())
    }

    /// Регистр, в котором лежит целочисленная переменная (промоция или пин),
    /// если она вообще в регистре.
    fn value_reg(&self, e: &Expr) -> Option<String> {
        let Expr::Ident { name, .. } = e else {
            return None;
        };
        if let Some((idx, ty)) = self.promoted.get(name).copied() {
            if cls_of(ty) == Cls::Int {
                return Some(INT_POOL[idx].to_string());
            }
        }
        let (slot, ty) = *self.slots.get(name)?;
        if cls_of(ty) != Cls::Int {
            return None;
        }
        let (idx, _) = self.pinned.get(&slot).copied()?;
        Some(INT_POOL[idx].to_string())
    }

    /// Хвост адреса (`+rax+32`, `-16`, ``), если смещение сворачивается
    /// в base+index+disp без вычислений в регистрах.
    fn simple_off(&self, off: &Expr) -> Option<String> {
        fn disp(v: i64) -> String {
            if v == 0 {
                String::new()
            } else if v < 0 {
                format!("{v}")
            } else {
                format!("+{v}")
            }
        }
        match off {
            Expr::Int { value, .. } => Some(disp(*value)),
            Expr::Ident { .. } => self.value_reg(off).map(|r| format!("+{r}")),
            Expr::Call { op, args, .. } if op == "i64.mul" && args.len() == 2 => {
                let (var, k) = match (&args[0], &args[1]) {
                    (Expr::Ident { .. }, Expr::Int { value, .. }) => (&args[0], *value),
                    (Expr::Int { value, .. }, Expr::Ident { .. }) => (&args[1], *value),
                    _ => return None,
                };
                if !matches!(k, 2 | 4 | 8) {
                    return None;
                }
                let r = self.value_reg(var)?;
                Some(format!("+{r}*{k}"))
            }
            Expr::Call { op, args, .. } if args.len() == 2 => {
                let sign: i64 = match op.as_str() {
                    "i64.add" => 1,
                    "i64.sub" => -1,
                    _ => return None,
                };
                let Expr::Int { value, .. } = &args[1] else {
                    return None;
                };
                let base = self.simple_off(&args[0])?;
                // Не больше одного индексного регистра в операнде.
                if base.matches('+').count() > 1 {
                    return None;
                }
                Some(format!("{base}{}", disp(value.checked_mul(sign)?)))
            }
            _ => None,
        }
    }

    /// Операнд памяти для `ptr + off`: `[rcx]`, `[rcx+rax]`, `[rcx+rax+32]`.
    /// Указатель из слота подгружается в скретч-регистр (слот хранит сам
    /// адрес, поэтому в base+index его подставлять нельзя), а невыразимое
    /// смещение считается в отдельный индексный регистр — базовый регистр
    /// (особенно промотированный указатель) не мутируется.
    /// Возвращает (операнд, временный базовый, временный индексный);
    /// освобождать в обратном порядке: сначала индексный, потом базовый.
    fn addr_operand(
        &mut self,
        ptr: &Expr,
        off: &Expr,
    ) -> Result<(String, Option<usize>, Option<usize>), CodegenError> {
        let base = match ptr {
            Expr::Ident { name, .. } => {
                let (slot, _) = self.slots[name];
                match self.promoted.get(name).copied() {
                    Some((pidx, pty)) if cls_of(pty) == Cls::Int => {
                        (INT_POOL[pidx].to_string(), None)
                    }
                    _ => match self.pinned.get(&slot).copied() {
                        Some((pidx, pty)) if cls_of(pty) == Cls::Int => {
                            (INT_POOL[pidx].to_string(), None)
                        }
                        _ => {
                            let t = self.alloc_or(Ty::Ptr, ptr.span())?;
                            self.ins(&format!("mov {}, [rbp{slot}]", INT_POOL[t]));
                            (INT_POOL[t].to_string(), Some(t))
                        }
                    },
                }
            }
            _ => {
                let t = self.alloc_or(Ty::Ptr, ptr.span())?;
                self.gen_ptr_into(ptr, t)?;
                (INT_POOL[t].to_string(), Some(t))
            }
        };

        let (suffix, idx_tmp) = match self.simple_off(off) {
            Some(s) => (s, None),
            None => {
                let t = self.alloc_or(Ty::I64, off.span())?;
                self.eval(off, t, Ty::I64)?;
                (format!("+{}", INT_POOL[t]), Some(t))
            }
        };
        Ok((format!("[{}{suffix}]", base.0), base.1, idx_tmp))
    }

    /// Значение-указатель в регистре `dst` (для `alloc_aligned` — сразу `lea`).
    fn gen_ptr_into(&mut self, ptr: &Expr, dst: usize) -> Result<(), CodegenError> {
        match ptr {
            Expr::Call {
                op,
                args,
                span: bspan,
            } if op == "alloc_aligned" => {
                let label = self.new_buffer(args, *bspan)?;
                self.comment(&format!("(alloc_aligned) -> {label}"));
                self.ins(&format!("lea {}, [rel {label}]", INT_POOL[dst]));
                Ok(())
            }
            _ => self.eval(ptr, dst, Ty::Ptr),
        }
    }

    fn new_buffer(&mut self, args: &[Expr], span: Span) -> Result<String, CodegenError> {
        let (
            Expr::Int {
                value: size,
                span: sspan,
            },
            Expr::Int { value: align, .. },
        ) = (&args[0], &args[1])
        else {
            return Err(codegen_error_reason(
                "alloc_requires_constants",
                "`alloc_aligned` принимает только целые константы",
                span,
            ));
        };
        let size = *size as usize;
        let align = *align as usize;
        if size == 0 || align == 0 || align & (align - 1) != 0 || size < align {
            return Err(codegen_error_reason(
                "alloc_invalid_constants",
                "`alloc_aligned`: размер > 0, выравнивание — степень двойки, размер ≥ выравнивания",
                *sspan,
            ));
        }
        self.buf_id += 1;
        let label = format!("buf_{}", self.buf_id);
        self.buffers.push((label.clone(), size, align));
        Ok(label)
    }

    /// Проверка границ перед обращением к памяти (только с `--bounds-check`).
    ///
    /// Стоимость — семь инструкций и НОЛЬ регистров пула: адрес уезжает в rdi,
    /// а старые rdi/rsi спасаются `push`/`pop`. Это принципиально: `alloc_or`
    /// под адрес добивает пул, и на плотном коде (`mlp_engine`) компилятор
    /// падал бы с «исчерпан пул скретч-регистров» из-за одного флага.
    /// Операнды памяти в этом кодогене всегда `[rbp-X]` или `[reg+off]`, где
    /// reg из пула (rsp не используется), поэтому сдвиг стека на 16 байт
    /// операнд не меняет.
    fn guard(&mut self, mem: &str, bytes: usize, span: Span) -> Result<(), CodegenError> {
        if !self.bounds_check {
            return Ok(());
        }
        self.need_bounds_check = true;
        self.ins("push rdi");
        self.ins("push rsi");
        self.ins(&format!("lea rdi, {mem}"));
        self.ins(&format!("mov esi, {bytes}"));
        self.bc_call(span);
        self.ins("pop rsi");
        self.ins("pop rdi");
        Ok(())
    }

    /// Вызов `__rt_check_bounds` с регистрацией сайта: метка сразу после
    /// `call` даёт рантайму адрес возврата, по которому в таблице ищется
    /// `site=<file>:<line>:<col>` для сообщения PANIC.
    fn bc_call(&mut self, span: Span) {
        self.need_bounds_check = true;
        self.ins("call __rt_check_bounds");
        let id = self.bc_sites.len();
        let label = format!("bc_site_{id}");
        self.bc_sites.push((label.clone(), span.line, span.col));
        self.label(&label);
    }

    /// Проверка выравнивания адреса под атомарную операцию.
    ///
    /// Стоимость — четыре инструкции и НОЛЬ регистров пула: адрес считается в
    /// rdi, который сохраняется `push`/`pop` (та же схема, что у `guard`).
    /// Проверка стоит всегда, а не только под `--bounds-check`: модель памяти
    /// (`atomic.*` = атомарно) верна лишь для адресов, кратных 8, а программа
    /// может получить невыровненный указатель динамически (`ptr.add p 1`), и
    /// тогда статическая проверка невозможна.
    fn align_guard(&mut self, mem: &str) {
        self.need_align_check = true;
        self.ins("push rdi");
        self.ins(&format!("lea rdi, {mem}"));
        self.ins("test edi, 7");
        self.ins("jnz __rt_align_fail");
        self.ins("pop rdi");
    }

    fn gen_load(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        dst: usize,
        ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off)"));
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        let width = match op {
            "load.u8" => 1,
            "load.u16" => 2,
            "load.u32" | "load.f32" => 4,
            _ => 8,
        };
        self.guard(&m, width, span)?;
        if is_atomic(op) {
            self.align_guard(&m);
        }
        let rd = self.rn(ty, dst);
        match op {
            "load.i64" | "load.ptr" | "atomic.load_i64" => self.ins(&format!("mov {rd}, {m}")),
            "load.f64" => self.ins(&format!("vmovsd {rd}, {m}")),
            "load.f32" => self.ins(&format!("vmovss {rd}, {m}")),
            "load.u8" => self.ins(&format!("movzx {rd}, byte {m}")),
            "load.u16" => self.ins(&format!("movzx {rd}, word {m}")),
            "load.u32" => {
                let r32 = self.reg_n(&rd, &INT_POOL32);
                self.ins(&format!("mov {r32}, dword {m}"));
            }
            _ => unreachable!(),
        }
        if let Some(t) = idx_tmp {
            self.free(Ty::I64, t);
        }
        if let Some(t) = base_tmp {
            self.free(Ty::Ptr, t);
        }
        Ok(())
    }

    fn gen_store(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        val: &Expr,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off value)"));
        let vty = self.ty_of(val);
        let direct = match val {
            Expr::Ident { name, .. } => self.var_reg(name, vty),
            _ => None,
        };
        let mut tmp: Option<usize> = None;
        let rv = match direct {
            Some(r) => r,
            None => {
                let v = self.alloc_or(vty, span)?;
                self.eval(val, v, vty)?;
                tmp = Some(v);
                self.rn(vty, v)
            }
        };
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        let width = match op {
            "store.u8" => 1,
            "store.u16" => 2,
            "store.u32" | "store.f32" => 4,
            _ => 8,
        };
        self.guard(&m, width, span)?;
        if is_atomic(op) {
            self.align_guard(&m);
        }
        match op {
            "store.i64" | "store.ptr" | "atomic.store_i64" => self.ins(&format!("mov {m}, {rv}")),
            "store.f64" => self.ins(&format!("vmovsd {m}, {rv}")),
            "store.f32" => self.ins(&format!("vmovss {m}, {rv}")),
            "store.u8" => {
                let r8 = self.reg8(&rv);
                self.ins(&format!("mov byte {m}, {r8}"));
            }
            "store.u16" => {
                let r16 = self.reg_n(&rv, &INT_POOL16);
                self.ins(&format!("mov word {m}, {r16}"));
            }
            "store.u32" => {
                let r32 = self.reg_n(&rv, &INT_POOL32);
                self.ins(&format!("mov dword {m}, {r32}"));
            }
            _ => unreachable!(),
        }
        if let Some(t) = idx_tmp {
            self.free(Ty::I64, t);
        }
        if let Some(t) = base_tmp {
            self.free(Ty::Ptr, t);
        }
        if let Some(v) = tmp {
            self.free(vty, v);
        }
        Ok(())
    }

    fn gen_vec_load(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        dst: usize,
        ty: Ty,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off)"));
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        let width = if ty.is_ymm() { 32 } else { 16 };
        self.guard(&m, width, span)?;
        let rd = self.rn(ty, dst);
        match op {
            "avx.load_ps" | "avx.load_pd" => self.ins(&format!("vmovups {rd}, {m}")),
            "sse.load_ps" => self.ins(&format!("vmovups {rd}, {m}")),
            "sse.load_epi32" => self.ins(&format!("vmovdqu {rd}, {m}")),
            _ => unreachable!(),
        }
        if let Some(t) = idx_tmp {
            self.free(Ty::I64, t);
        }
        if let Some(t) = base_tmp {
            self.free(Ty::Ptr, t);
        }
        Ok(())
    }

    /// 8-битное имя того же регистра (`rax` -> `al`).
    /// 16/32-битное имя регистра из пула (для `word`/`dword`-операндов).
    fn reg_n(&self, r64: &str, table: &[&'static str; 9]) -> String {
        INT_POOL
            .iter()
            .position(|r| *r == r64)
            .map(|i| table[i].to_string())
            .unwrap_or_else(|| table[0].to_string())
    }

    /// `(sys.argc)` — число аргументов процесса (читает сохранённый rsp).
    fn sys_argc(&mut self, dst: usize) -> Result<(), CodegenError> {
        self.comment("(sys.argc)");
        let saved = self.save_live_for_call(&[(Ty::I64, dst)], dst, Ty::I64);
        self.ins("mov rax, [rel __rt_initial_rsp]");
        self.ins("mov rax, [rax]");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        Ok(())
    }

    /// `(sys.argv idx)` — `argv[idx]` (C-строка, уже с \0).
    ///
    /// Индекс проверяется по `argc` в рантайме (всегда, не только под
    /// `--bounds-check`): без проверки `sys.argv 100000` читал случайную
    /// память и падал SIGSEGV вместо понятного PANIC.
    fn sys_argv(&mut self, idx: &Expr, dst: usize, span: Span) -> Result<(), CodegenError> {
        self.comment("(sys.argv ...)");
        let t = self.alloc_or(Ty::I64, span)?;
        self.eval(idx, t, Ty::I64)?;
        let saved = self.save_live_for_call(&[(Ty::I64, t), (Ty::Ptr, dst)], dst, Ty::Ptr);
        self.spill_reg(Ty::I64, t);
        self.restore_named(Ty::I64, "rsi");
        self.need_argv_check = true;
        let fail = self.new_label("argv_oob");
        let done = self.new_label("argv_done");
        self.ins("mov rax, [rel __rt_initial_rsp]");
        self.ins("mov rdx, [rax]"); // argc
        self.ins("test rsi, rsi");
        self.ins(&format!("js {fail}")); // отрицательный индекс
        self.ins("cmp rsi, rdx");
        self.ins(&format!("jae {fail}")); // idx >= argc
        self.ins("lea rax, [rax + rsi*8 + 8]");
        self.ins("mov rax, [rax]");
        self.ins(&format!("jmp {done}"));
        self.label(&fail);
        self.ins("call __rt_argv_fail");
        self.label(&done);
        if dst != 0 {
            let d = self.rn(Ty::Ptr, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        self.free(Ty::I64, t);
        Ok(())
    }

    /// `(sys.mmap ...)`: 6 аргументов (4-й уходит в r10, 6-й — в r9).
    /// С `--bounds-check` успешный результат регистрируется в динамической
    /// таблице отображений (`__rt_mmap_track`), иначе чтение из отображённого
    /// файла давало бы ложный PANIC.
    fn sys_mmap(&mut self, args: &[Expr], dst: usize, span: Span) -> Result<(), CodegenError> {
        self.comment("(sys.mmap ...)");
        let saved = self.save_live_for_call(&[(Ty::Ptr, dst)], dst, Ty::Ptr);
        let mut tys: Vec<Ty> = Vec::new();
        let mut regs: Vec<(Ty, usize)> = Vec::new();
        for a in args {
            let t = self.ty_of(a);
            let r = self.alloc_or(t, span)?;
            self.eval(a, r, t)?;
            self.spill_reg(t, r);
            self.free(t, r);
            tys.push(t);
            regs.push((t, 0));
        }
        let track = self.bounds_check;
        if track {
            self.need_bounds_check = true;
            self.need_mmap_tbl = true;
        }
        const ABI: [&str; 6] = ["rdi", "rsi", "rdx", "r10", "r8", "r9"];
        for i in (0..regs.len()).rev() {
            self.restore_named(tys[i], ABI[i]);
        }
        self.ins("mov eax, 9");
        self.ins("syscall");
        if track {
            // Отрицательный результат — это -errno: регистрировать нечего.
            // Запись идёт в динамическую таблицу: `mmap` в цикле больше не
            // теряет предыдущие отображения (слот «на вызов в исходнике»
            // хранил только последнее).
            let skip = self.new_label("mmap_err");
            self.ins("test rax, rax");
            self.ins(&format!("js {skip}"));
            self.ins("mov rdi, rax");
            self.ins("call __rt_mmap_track");
            self.label(&skip);
        }
        if dst != 0 {
            let d = self.rn(Ty::Ptr, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        Ok(())
    }

    /// `(sys.munmap addr len)`: снимает отображение и (под `--bounds-check`)
    /// убирает его из динамической таблицы. Без удаления записи проверка
    /// границ продолжала считать снятый диапазон валидным — use-after-munmap
    /// проходил мимо неё и падал SIGSEGV вместо PANIC.
    ///
    /// Запись удаляется только при успехе (`rax == 0`): неудачный `munmap`
    /// не должен стирать действительное отображение. Частичное снятие
    /// (пересечение с записью) убирает запись целиком — консервативно:
    /// остаток диапазона перестаёт считаться валидным (ложный PANIC), но
    /// ложного «валидно» не возникает.
    fn sys_munmap(&mut self, args: &[Expr], dst: usize, span: Span) -> Result<(), CodegenError> {
        if !self.bounds_check {
            return self.sys_n(11, args, dst, span);
        }
        self.comment("(sys.munmap ...)");
        self.need_bounds_check = true;
        self.need_mmap_tbl = true;
        let saved = self.save_live_for_call(&[], dst, Ty::I64);
        let mut tys: Vec<Ty> = Vec::new();
        for a in args {
            let t = self.ty_of(a);
            let r = self.alloc_or(t, span)?;
            self.eval(a, r, t)?;
            self.spill_reg(t, r);
            self.free(t, r);
            tys.push(t);
        }
        const ABI: [&str; 2] = ["rdi", "rsi"];
        for i in (0..tys.len()).rev() {
            self.restore_named(tys[i], ABI[i]);
        }
        if self.bounds_check {
            // Снимать под --bounds-check можно только диапазон, целиком
            // лежащий в одном живом mmap-отображении; __rt_unmap_prepare
            // возвращает id этого отображения (иначе PANIC 101). Невыровненный
            // адрес или нулевая длина заведомо отвергаются ядром (EINVAL) без
            // снятия страниц — оставляем id=0 и прежний контракт.
            self.ins("push 0");
            self.depth += 8;
            let no_prep = self.new_label("munmap_noprep");
            self.ins("test rdi, 4095");
            self.ins(&format!("jnz {no_prep}"));
            self.ins("test rsi, rsi");
            self.ins(&format!("jz {no_prep}"));
            self.ins("call __rt_unmap_prepare");
            let lbl = {
                let id = self.bc_sites.len();
                let name = format!("bc_site_{id}");
                self.bc_sites.push((name.clone(), span.line, span.col));
                name
            };
            self.label(&lbl);
            self.ins("mov [rsp], rax");
            self.label(&no_prep);
        }
        self.ins("mov eax, 11");
        self.ins("syscall");
        let skip = self.new_label("munmap_err");
        self.ins("test rax, rax");
        self.ins(&format!("jnz {skip}"));
        if self.bounds_check {
            // Успех: удаляем именно свою запись по запомненному id (ABA при
            // переиспользовании адреса ядром больше не стирает чужую запись).
            self.ins("pop rdi");
            self.ins("call __rt_unmap_commit");
            let after = self.new_label("munmap_done");
            self.ins(&format!("jmp {after}"));
            self.label(&skip);
            self.ins("add rsp, 8");
            self.label(&after);
            self.depth -= 8;
        } else {
            self.label(&skip);
        }
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        Ok(())
    }

    /// `(sys.sig_ignore sig)` — rt_sigaction(sig, SIG_IGN) без структуры в
    /// пользовательской памяти: кадр {SIG_IGN,0,0,0} строится на стеке.
    /// Без этого запись в закрытый клиентом сокет убивает процесс SIGPIPE.
    fn sys_sig_ignore(&mut self, sig: &Expr, dst: usize, span: Span) -> Result<(), CodegenError> {
        self.comment("(sys.sig_ignore ...)");
        let t0 = self.alloc_or(Ty::I64, span)?;
        self.eval(sig, t0, Ty::I64)?;
        let saved = self.save_live_for_call(&[(Ty::I64, t0)], dst, Ty::I64);
        self.spill_reg(Ty::I64, t0);
        // сначала снимаем аргумент со стека (push/pop — LIFO), потом двигаем rsp:
        // иначе pop заберёт слово из кадра sigaction и rsp разъедется
        self.restore_named(Ty::I64, "rdi");
        self.ins("sub rsp, 32");
        self.ins("mov qword [rsp], 1");
        self.ins("mov qword [rsp + 8], 0");
        self.ins("mov qword [rsp + 16], 0");
        self.ins("mov qword [rsp + 24], 0");
        self.ins("mov rsi, rsp");
        self.ins("xor edx, edx");
        self.ins("mov r10d, 8");
        self.ins("mov eax, 13");
        self.ins("syscall");
        self.ins("add rsp, 32");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        self.free(Ty::I64, t0);
        Ok(())
    }

    /// Проверка указателей-аргументов системного вызова под `--bounds-check`.
    /// Вызывается, когда аргументы уже лежат на стеке (`[rsp]` — последний,
    /// каждый по 8 байт), но ещё не разобраны в ABI-регистры. Для пар
    /// «буфер+длина» передаёт длину в rsi (динамическую), для структур —
    /// фиксированный размер; `sys.accept` дополнительно проверяет буфер
    /// адреса клиента по значению `*addrlen`.
    fn syscall_bounds_guard(&mut self, nr: i64, n: usize, span: Span) {
        if !self.bounds_check {
            return;
        }
        let off = |i: usize| 8 * (n - 1 - i);
        match nr {
            0 | 42 | 49 | 217 if n >= 3 => {
                // sys.read: fd, buf, len; sys.connect/bind: fd, sockaddr*, len;
                // sys.getdents64: fd, buf, len.
                self.need_bounds_check = true;
                self.ins(&format!("mov rdi, [rsp + {}]", off(1)));
                self.ins(&format!("mov rsi, [rsp + {}]", off(2)));
                self.bc_call(span);
            }
            5 if n >= 2 => {
                // sys.fstat: fd, st (struct stat = 144 байта).
                self.need_bounds_check = true;
                self.ins(&format!("mov rdi, [rsp + {}]", off(1)));
                self.ins("mov esi, 144");
                self.bc_call(span);
            }
            54 if n >= 5 => {
                // sys.setsockopt: fd, level, optname, optval, optlen.
                self.need_bounds_check = true;
                self.ins(&format!("mov rdi, [rsp + {}]", off(3)));
                self.ins(&format!("mov rsi, [rsp + {}]", off(4)));
                self.bc_call(span);
            }
            43 if n >= 3 => {
                // sys.accept: fd, addr, addrlen*. Сначала addrlen (4 байта),
                // затем addr по значению *addrlen; NULL/0 пропускаются
                // (ядро само отвергнет или проигнорирует их).
                self.need_bounds_check = true;
                self.ins(&format!("mov rdi, [rsp + {}]", off(2)));
                self.ins("mov esi, 4");
                self.bc_call(span);
                let skip = self.new_label("accept_bounds");
                self.ins(&format!("mov rdi, [rsp + {}]", off(2)));
                self.ins("mov esi, dword [rdi]");
                self.ins(&format!("mov rdi, [rsp + {}]", off(1)));
                self.ins("test rdi, rdi");
                self.ins(&format!("jz {skip}"));
                self.ins("test esi, esi");
                self.ins(&format!("jz {skip}"));
                self.bc_call(span);
                self.label(&skip);
            }
            _ => {}
        }
    }

    /// Системный вызов ядра с 1–5 целочисленными аргументами.
    fn sys_n(
        &mut self,
        nr: i64,
        args: &[Expr],
        dst: usize,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("(syscall {nr} ...)"));
        // Живые регистры сохраняем ДО вычисления аргументов: у mmap/accept их
        // до шести, и «сначала посчитать всё, потом сохранить» упирается в пул.
        let saved = self.save_live_for_call(&[(Ty::I64, dst)], dst, Ty::I64);
        let mut tys: Vec<Ty> = Vec::new();
        let mut regs: Vec<(Ty, usize)> = Vec::new();
        for a in args {
            let t = self.ty_of(a);
            let r = self.alloc_or(t, span)?;
            self.eval(a, r, t)?;
            // Сразу в стек: держать шесть аргументов в регистрах пул не даёт.
            self.spill_reg(t, r);
            self.free(t, r);
            tys.push(t);
            regs.push((t, 0));
        }
        self.syscall_bounds_guard(nr, args.len(), span);
        const ABI: [&str; 6] = ["rdi", "rsi", "rdx", "r10", "r8", "r9"];
        for i in (0..regs.len()).rev() {
            self.restore_named(tys[i], ABI[i]);
        }
        self.ins(&format!("mov eax, {nr}"));
        self.ins("syscall");
        if dst != 0 {
            let d = self.rn(Ty::I64, dst);
            self.ins(&format!("mov {d}, rax"));
        }
        self.restore_live(&saved);
        Ok(())
    }

    fn reg8(&self, r64: &str) -> String {
        INT_POOL
            .iter()
            .position(|r| *r == r64)
            .map(|i| INT_POOL8[i].to_string())
            .unwrap_or_else(|| "al".to_string())
    }

    /// Регистр, в котором уже лежит переменная `name` нужного типа
    /// (промоция или пин), без обращения к слоту.
    fn var_reg(&self, name: &str, ty: Ty) -> Option<String> {
        if let Some((idx, t)) = self.promoted.get(name).copied() {
            if t == ty {
                return Some(self.rn(t, idx));
            }
        }
        let (off, sty) = *self.slots.get(name)?;
        if sty != ty {
            return None;
        }
        let (idx, t) = self.pinned.get(&off).copied()?;
        if t == ty { Some(self.rn(t, idx)) } else { None }
    }

    fn gen_vec_store(
        &mut self,
        op: &str,
        ptr: &Expr,
        off: &Expr,
        val: &Expr,
        span: Span,
    ) -> Result<(), CodegenError> {
        self.comment(&format!("({op} ptr off value)"));
        let vty = self.ty_of(val);
        // Значение уже в регистре (промоция/пин) — пишем напрямую, без копии.
        let direct = match val {
            Expr::Ident { name, .. } => self.var_reg(name, vty),
            _ => None,
        };
        let mut tmp: Option<usize> = None;
        let rv = match direct {
            Some(r) => r,
            None => {
                let v = self.alloc_or(vty, span)?;
                self.eval(val, v, vty)?;
                tmp = Some(v);
                self.rn(vty, v)
            }
        };
        let (m, base_tmp, idx_tmp) = self.addr_operand(ptr, off)?;
        let width = if vty.is_ymm() { 32 } else { 16 };
        self.guard(&m, width, span)?;
        match op {
            "avx.store_ps" | "avx.store_pd" => self.ins(&format!("vmovups {m}, {rv}")),
            "sse.store_ps" => self.ins(&format!("vmovups {m}, {rv}")),
            "sse.store_epi32" => self.ins(&format!("vmovdqu {m}, {rv}")),
            _ => unreachable!(),
        }
        if let Some(t) = idx_tmp {
            self.free(Ty::I64, t);
        }
        if let Some(t) = base_tmp {
            self.free(Ty::Ptr, t);
        }
        if let Some(v) = tmp {
            self.free(vty, v);
        }
        Ok(())
    }

    fn gen_user_call(
        &mut self,
        args: &[Expr],
        span: Span,
        dst: usize,
        rty: Ty,
    ) -> Result<(), CodegenError> {
        let Some(Expr::Ident { name, .. }) = args.first() else {
            return Err(codegen_error_reason(
                "call_requires_function_name",
                "первый аргумент `call` должен быть именем функции",
                span,
            ));
        };
        let Some((params, _ret)) = self.fns.get(name).cloned() else {
            return Err(codegen_error_reason(
                "function_not_found",
                format!("функция `{name}` не найдена"),
                span,
            )
            .with_detail("name", name.as_str()));
        };

        self.comment(&format!("(call {name} ...)"));
        let given = &args[1..];

        // 1. Живые значения пула сохраняем на стек ДО аргументов: пул
        //    пересекается с rdi/rsi/rdx/rcx/r8/r9 и xmm/ymm0..7, поэтому
        //    снятие аргументов в ABI-регистры затёрло бы закреплённые
        //    переменные. `dst` жив до вызова только формально.

        // 3. Живые значения пула сохраняем ДО снятия аргументов в ABI-регистры:
        //    пул пересекается с rdi/rsi/rdx/rcx/r8/r9 и xmm/ymm0..7, поэтому
        //    раздача аргументов затёрла бы закреплённые переменные.
        //    `dst` жив до вызова только формально: его перезапишет результат.
        let mut saved: Vec<(Ty, usize)> = Vec::new();
        let is_int_res = cls_of(rty) == Cls::Int && rty != Ty::Void;
        for i in 0..self.int_next {
            if is_int_res && i == dst {
                continue;
            }
            saved.push((self.int_ty[i], i));
        }
        for i in 0..self.vec_next {
            if !is_int_res && rty != Ty::Void && i == dst {
                continue;
            }
            saved.push((self.vec_ty[i], i));
        }
        for (t, i) in &saved {
            self.spill_reg(*t, *i);
        }

        // 1. Вычисляем аргументы и складываем их в стек в порядке объявления.
        let mut tys = Vec::with_capacity(given.len());
        for (arg, pty) in given.iter().zip(params.iter()) {
            let _ = pty;
            let t = self.ty_of(arg);
            let r = self.alloc_or(t, arg.span())?;
            self.eval(arg, r, t)?;
            self.spill_reg(t, r);
            self.free(t, r);
            tys.push(t);
        }

        // 2. Раздаём регистры по System V ABI: целые и векторные — независимо.
        let mut ints = 0usize;
        let mut vecs = 0usize;
        let mut dsts = Vec::with_capacity(tys.len());
        for t in &tys {
            match cls_of(*t) {
                Cls::Int => {
                    if ints >= ARG_REGS.len() {
                        return Err(codegen_error_reason(
                            "too_many_int_args",
                            "слишком много целочисленных аргументов (максимум 6)",
                            span,
                        ));
                    }
                    dsts.push(ARG_REGS[ints].to_string());
                    ints += 1;
                }
                Cls::Float | Cls::Vec => {
                    if vecs >= XMM_REGS.len() {
                        return Err(codegen_error_reason(
                            "too_many_vec_args",
                            "слишком много векторных аргументов (максимум 8)",
                            span,
                        ));
                    }
                    let base = if t.is_ymm() { "ymm" } else { "xmm" };
                    dsts.push(format!("{base}{vecs}"));
                    vecs += 1;
                }
            }
        }

        // 4. Теперь безопасно снимаем аргументы со стека в ABI-регистры.
        for i in (0..tys.len()).rev() {
            let t = tys[i];
            let d = dsts[i].clone();
            self.restore_named(t, &d);
        }

        // 5. Выравниваем rsp по 16 байт перед call (System V AMD64 ABI).
        let pad = (16 - self.depth % 16) % 16;
        if pad > 0 {
            self.ins(&format!("sub rsp, {pad}"));
            self.depth += pad;
        }
        self.ins(&format!("call {name}"));
        if pad > 0 {
            self.ins(&format!("add rsp, {pad}"));
            self.depth -= pad;
        }

        // 6. Результат — в rax/xmm0/ymm0 по ABI; при необходимости переносим.
        if rty != Ty::Void {
            if cls_of(rty) == Cls::Int || rty == Ty::Void {
                if dst != 0 {
                    let (src, d) = (self.rn(rty, 0), self.rn(rty, dst));
                    self.ins(&format!("mov {d}, {src}"));
                }
            } else if dst != 0 {
                let (src, d) = (self.rn(rty, 0), self.rn(rty, dst));
                self.ins(&format!("vmovaps {d}, {src}"));
            }
        }

        // 7. Возвращаем сохранённые живые значения.
        for (t, i) in saved.iter().rev() {
            let r = self.rn(*t, *i);
            self.restore_named(*t, &r);
        }
        Ok(())
    }
}
