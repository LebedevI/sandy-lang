//! Семантический анализатор и проверка типов.
//!
//! Задача модуля — жёстко пресекать всё, что не имеет смысла или не влезает
//! в набор инструкций Sandy Bridge: неизвестные операции, неверные типы,
//! обращения к необъявленным переменным, функции без `ret` и т.п.
//!
//! Таблица `builtin_sig` — единственный источник истины о допустимых
//! операциях. Всё, чего в ней нет (AVX2, FMA, BMI, AVX-512, ...), отвергается
//! с диагностикой, объясняющей причину.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Expr, FnDef, Program, Span, Stmt, Ty};

#[derive(Clone, Debug)]
pub struct SemaError {
    pub msg: String,
    pub span: Span,
}

impl std::fmt::Display for SemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (позиция {})", self.msg, self.span)
    }
}

/// Сигнатура встроенной операции.
pub struct Sig {
    pub params: &'static [Ty],
    pub ret: Ty,
}

const fn sig(params: &'static [Ty], ret: Ty) -> Sig {
    Sig { params, ret }
}

pub fn builtin_sig(op: &str) -> Option<Sig> {
    let s = match op {
        // ---- целочисленная скалярная арифметика ----
        "i64.add" | "i64.sub" | "i64.mul" => sig(&[Ty::I64, Ty::I64], Ty::I64),
        "i64.eq" | "i64.ne" | "i64.lt" | "i64.le" | "i64.gt" | "i64.ge" => {
            sig(&[Ty::I64, Ty::I64], Ty::I64)
        }

        // ---- скалярная плавающая точка (SSE2 / AVX 1.0) ----
        "f64.add" | "f64.sub" | "f64.mul" | "f64.div" => sig(&[Ty::F64, Ty::F64], Ty::F64),
        "f32.add" | "f32.sub" | "f32.mul" | "f32.div" => sig(&[Ty::F32, Ty::F32], Ty::F32),
        "f64.eq" | "f64.ne" | "f64.lt" | "f64.le" | "f64.gt" | "f64.ge" => {
            sig(&[Ty::F64, Ty::F64], Ty::I64)
        }
        "f32.eq" | "f32.ne" | "f32.lt" | "f32.le" | "f32.gt" | "f32.ge" => {
            sig(&[Ty::F32, Ty::F32], Ty::I64)
        }

        // ---- конверсии ----
        "i64.to_f64" => sig(&[Ty::I64], Ty::F64),
        "i64.to_f32" => sig(&[Ty::I64], Ty::F32),
        "f64.to_i64" => sig(&[Ty::F64], Ty::I64),
        "f32.to_i64" => sig(&[Ty::F32], Ty::I64),
        "f32.to_f64" => sig(&[Ty::F32], Ty::F64),
        "f64.to_f32" => sig(&[Ty::F64], Ty::F32),

        // ---- память: скаляры ----
        "load.i64" => sig(&[Ty::Ptr, Ty::I64], Ty::I64),
        "store.i64" => sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
        "load.f64" => sig(&[Ty::Ptr, Ty::I64], Ty::F64),
        "store.f64" => sig(&[Ty::Ptr, Ty::I64, Ty::F64], Ty::Void),
        "load.f32" => sig(&[Ty::Ptr, Ty::I64], Ty::F32),
        "store.f32" => sig(&[Ty::Ptr, Ty::I64, Ty::F32], Ty::Void),
        // Байтовый доступ: movzx / mov byte (для строк и форматирования).
        "load.u8" => sig(&[Ty::Ptr, Ty::I64], Ty::I64),
        "load.ptr" => sig(&[Ty::Ptr, Ty::I64], Ty::Ptr),
        "store.ptr" => sig(&[Ty::Ptr, Ty::I64, Ty::Ptr], Ty::Void),
        "load.u16" => sig(&[Ty::Ptr, Ty::I64], Ty::I64),
        "load.u32" => sig(&[Ty::Ptr, Ty::I64], Ty::I64),
        "store.u8" => sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
        "store.u16" => sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
        "store.u32" => sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
        "alloc_aligned" => sig(&[Ty::I64, Ty::I64], Ty::Ptr),

        // ---- целочисленное деление (cqo + idiv) ----
        "i64.div" | "i64.rem" => sig(&[Ty::I64, Ty::I64], Ty::I64),

        // ---- побитовые операции и сдвиги ----
        "i64.and" | "i64.or" | "i64.xor" => sig(&[Ty::I64, Ty::I64], Ty::I64),
        // shl/shr — логические, sar — арифметический (знаковый)
        "i64.shl" | "i64.shr" | "i64.sar" => sig(&[Ty::I64, Ty::I64], Ty::I64),

        // ---- векторы: арифметика ----
        // vec8f — 256-бит f32 в YMM (AVX 1.0)
        "avx.add_ps" | "avx.sub_ps" | "avx.mul_ps" | "avx.div_ps" | "avx.max_ps"
        | "avx.cmp_lt_ps" | "avx.and_ps" => sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
        "avx.movemask_ps" => sig(&[Ty::Vec8f], Ty::I64),
        "avx.sqrt_ps" | "avx.rsqrt_ps" => sig(&[Ty::Vec8f], Ty::Vec8f),
        "avx.sqrt_pd" => sig(&[Ty::Vec4d], Ty::Vec4d),
        "avx.blendv_ps" => sig(&[Ty::Vec8f, Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
        "avx.cmp_gt_ps" | "avx.min_ps" => sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
        "avx.cmp_lt_pd" | "avx.and_pd" => sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
        "avx.blendv_pd" => sig(&[Ty::Vec4d, Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
        "avx.max_pd" | "avx.min_pd" | "avx.cmp_gt_pd" => sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
        "avx.or_ps" | "avx.xor_ps" => sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
        "avx.or_pd" | "avx.xor_pd" => sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
        "avx.cmp_eq_ps" | "avx.cmp_ne_ps" | "avx.cmp_le_ps" | "avx.cmp_ge_ps" => {
            sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f)
        }
        "avx.cmp_eq_pd" | "avx.cmp_ne_pd" | "avx.cmp_le_pd" | "avx.cmp_ge_pd" => {
            sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d)
        }
        "avx.all_ones_ps" => sig(&[], Ty::Vec8f),
        "avx.all_ones_pd" => sig(&[], Ty::Vec4d),
        "avx.movemask_pd" => sig(&[Ty::Vec4d], Ty::I64),
        // vec4d — 256-бит f64 в YMM (AVX 1.0)
        "avx.add_pd" | "avx.sub_pd" | "avx.mul_pd" | "avx.div_pd" => {
            sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d)
        }
        // vhaddpd — AVX 1.0 (не AVX2): горизонтальное сложение пар в
        // каждой 128-битной половине.
        "avx.hadd_pd" => sig(&[Ty::Vec4d, Ty::Vec4d], Ty::Vec4d),
        // Регистровая редукция всех дорожек: vextractf128 + vaddpX + vhaddpX.
        "avx.reduce_add_pd" => sig(&[Ty::Vec4d], Ty::F64),
        "avx.reduce_add_ps" => sig(&[Ty::Vec8f], Ty::F32),
        // vec4f — 128-бит f32 в XMM (VEX-форма SSE, AVX 1.0)
        "sse.add_ps" | "sse.sub_ps" | "sse.mul_ps" | "sse.div_ps" => {
            sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f)
        }
        // vec4i — 128-бит i32 в XMM (SSE2/SSE4.1; pmulld — SSE4.1)
        "sse.add_epi32" | "sse.sub_epi32" => sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
        "sse.mul_epi32" => sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),

        // ---- векторы: память ----
        "avx.load_ps" => sig(&[Ty::Ptr, Ty::I64], Ty::Vec8f),
        "avx.store_ps" => sig(&[Ty::Ptr, Ty::I64, Ty::Vec8f], Ty::Void),
        "avx.load_pd" => sig(&[Ty::Ptr, Ty::I64], Ty::Vec4d),
        "avx.store_pd" => sig(&[Ty::Ptr, Ty::I64, Ty::Vec4d], Ty::Void),
        "sse.load_ps" => sig(&[Ty::Ptr, Ty::I64], Ty::Vec4f),
        "sse.store_ps" => sig(&[Ty::Ptr, Ty::I64, Ty::Vec4f], Ty::Void),
        "sse.load_epi32" => sig(&[Ty::Ptr, Ty::I64], Ty::Vec4i),
        "sse.store_epi32" => sig(&[Ty::Ptr, Ty::I64, Ty::Vec4i], Ty::Void),

        // ---- векторы: горизонтальные операции и извлечение половин ----
        // vhaddps есть в AVX 1.0 (не AVX2): складывает соседние пары внутри
        // каждой 128-битной половины.
        "avx.hadd_ps" => sig(&[Ty::Vec8f, Ty::Vec8f], Ty::Vec8f),
        "sse.hadd_ps" => sig(&[Ty::Vec4f, Ty::Vec4f], Ty::Vec4f),
        // vextractf128 — AVX 1.0: старшая половина ymm -> xmm.
        "avx.extract_f128_hi" => sig(&[Ty::Vec8f], Ty::Vec4f),
        // Младшая половина ymm — это тот же регистр xmm; отдельной
        // инструкции не требуется, только перемещение при dst != src.
        "avx.cast_f128_lo" => sig(&[Ty::Vec8f], Ty::Vec4f),
        // Нулевой float у vec4f — младшие 32 бита xmm.
        "sse.extract_f32_0" => sig(&[Ty::Vec4f], Ty::F32),

        // ---- векторы: заполнение скаляром ----
        "avx.broadcast_ss" => sig(&[Ty::F32], Ty::Vec8f),
        "avx.broadcast_sd" => sig(&[Ty::F64], Ty::Vec4d),
        "sse.broadcast_ss" => sig(&[Ty::F32], Ty::Vec4f),
        "sse.broadcast_epi32" => sig(&[Ty::I64], Ty::Vec4i),

        // ---- AES-NI: 128-битные блоки в XMM (Sandy Bridge, legacy SSE-формы) ----
        // На Sandy Bridge AES-NI не имеет VEX-кодировки: `vaesenc` и т.п.
        // появились только с AVX-512 (VAES), на этом CPU дают SIGILL.
        // `aesenc dst, src` — двухоперандная форма, dst является и состоянием.
        "aes.enc" | "aes.enc_last" | "aes.dec" | "aes.dec_last" => {
            sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i)
        }
        "aes.imc" => sig(&[Ty::Vec4i], Ty::Vec4i),
        // Побитовое XOR 128-битных значений: начальный AddRoundKey и CTR/CBC.
        "sse.xor_si128" => sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),

        // ---- SSE4.2 CRC32C (Castagnoli), 8 байт за инструкцию ----
        // Биты трактуются как беззнаковые; отдельного u64->i64 в языке нет,
        // поэтому результат — i64 с нулевой верхней половиной.
        "sse4.crc32_u64" => sig(&[Ty::I64, Ty::I64], Ty::I64),

        // ---- ввод-вывод ----
        // sys.write(fd, buf, len) -> число записанных байт (syscall 1).
        "sys.write" => sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
        "sys.read" => sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
        "sys.close" => sig(&[Ty::I64], Ty::I64),
        "sys.socket" => sig(&[Ty::I64, Ty::I64, Ty::I64], Ty::I64),
        "sys.setsockopt" => sig(&[Ty::I64, Ty::I64, Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
        "sys.bind" => sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
        // syscall 42: подключение к сокету (AF_UNIX — путь в sockaddr_un)
        "sys.connect" => sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
        "sys.listen" => sig(&[Ty::I64, Ty::I64], Ty::I64),
        "sys.accept" => sig(&[Ty::I64, Ty::Ptr, Ty::Ptr], Ty::I64),
        "sys.sig_ignore" => sig(&[Ty::I64], Ty::I64),
        "sys.argc" => sig(&[], Ty::I64),
        "sys.argv" => sig(&[Ty::I64], Ty::Ptr),
        "sys.open" => sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::I64),
        // syscall 102 / 217: uid процесса и чтение каталога (linux_dirent64)
        "sys.getuid" => sig(&[], Ty::I64),
        "sys.getdents64" => sig(&[Ty::I64, Ty::Ptr, Ty::I64], Ty::I64),
        "sys.fstat" => sig(&[Ty::I64, Ty::Ptr], Ty::I64),
        "sys.mmap" => sig(
            &[Ty::Ptr, Ty::I64, Ty::I64, Ty::I64, Ty::I64, Ty::I64],
            Ty::Ptr,
        ),
        "sys.munmap" => sig(&[Ty::Ptr, Ty::I64], Ty::I64),
        // syscall 228: rdi = clock_id (0 REALTIME, 1 MONOTONIC), rsi = 16-байтный timespec
        "sys.clock_gettime" => sig(&[Ty::I64, Ty::Ptr], Ty::I64),
        // монотонное время в наносекундах, без буфера у вызывающего
        "time.now_ns" => sig(&[], Ty::I64),
        "sse.broadcast_u8" => sig(&[Ty::I64], Ty::Vec4i),
        "sse.cmpeq_epi8" => sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
        "sse.and_epi32" => sig(&[Ty::Vec4i, Ty::Vec4i], Ty::Vec4i),
        "sse.movemask_epi8" => sig(&[Ty::Vec4i], Ty::I64),
        "i64.ctz" => sig(&[Ty::I64], Ty::I64),
        // Строковые литералы: адрес в .rodata и длина в байтах.
        "str.ptr" => sig(&[Ty::Ptr], Ty::Ptr),
        "str.len" => sig(&[Ty::Ptr], Ty::I64),
        // Печать в stdout: строка, знаковое i64, 64-битный hex.
        "print.str" => sig(&[Ty::Ptr], Ty::Void),
        "print.i64" => sig(&[Ty::I64], Ty::Void),
        "print.hex64" => sig(&[Ty::I64], Ty::Void),
        "print.f64" => sig(&[Ty::F64], Ty::Void),

        // ---- адресная арифметика ----
        // Без неё нельзя получить ни stack_top, ни адрес futex-слова.
        "ptr.add" => sig(&[Ty::Ptr, Ty::I64], Ty::Ptr),

        // ---- атомики и барьеры (x86-64 TSO) ----
        "atomic.load_i64" => sig(&[Ty::Ptr, Ty::I64], Ty::I64),
        "atomic.store_i64" => sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::Void),
        "atomic.add_i64" => sig(&[Ty::Ptr, Ty::I64, Ty::I64], Ty::I64),
        "cpu.pause" => sig(&[], Ty::Void),

        // ---- futex (syscall 202, private) ----
        "sys.futex_wait" => sig(&[Ty::Ptr, Ty::I64], Ty::I64),
        "sys.futex_wake" => sig(&[Ty::Ptr, Ty::I64], Ty::I64),

        // ---- системные вызовы ----
        "sys.exit" => sig(&[Ty::I64], Ty::Never),

        _ => return None,
    };
    Some(s)
}

fn hint_unsupported(op: &str) -> &'static str {
    let lower = op.to_ascii_lowercase();
    if lower.contains("avx2") || lower.contains("epi32_256") || lower.contains("epi64") {
        "AVX2 и 256-битные целочисленные операции на Sandy Bridge недопустимы"
    } else if lower.contains("fma") {
        "FMA3/FMA4 на Sandy Bridge не поддерживается"
    } else if lower.starts_with("bmi")
        || lower.contains("tzcnt")
        || lower.contains("lzcnt")
        || lower.contains("pdep")
        || lower.contains("pext")
        || lower.contains("shlx")
        || lower.contains("shrx")
    {
        "BMI1/BMI2 на Sandy Bridge не поддерживается"
    } else if lower.contains("avx512") || lower.contains("zmm") {
        "AVX-512 на Sandy Bridge не поддерживается"
    } else if lower.contains("ymm") && lower.contains("epi") {
        "256-битные целочисленные операции (YMM + целые) требуют AVX2"
    } else {
        ""
    }
}

pub fn check(prog: &Program) -> Result<(), Vec<SemaError>> {
    let mut errs = Vec::new();

    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for f in &prog.fns {
        if !seen.insert(f.name.as_str()) {
            errs.push(SemaError {
                msg: format!("функция `{}` объявлена повторно", f.name),
                span: f.span,
            });
        }
    }
    if !seen.contains("_start") {
        errs.push(SemaError {
            msg: "нет точки входа: требуется функция `(fn _start () void ...)`".into(),
            span: Span::new(0, 0),
        });
    }

    for f in &prog.fns {
        if f.inline && f.name == "_start" {
            errs.push(SemaError {
                msg: "`_start` нельзя объявить как `inline fn`: точка входа вызывается ядром, а не из кода".into(),
                span: f.span,
            });
        }
        if f.name == "_start" {
            if !f.params.is_empty() {
                errs.push(SemaError {
                    msg: "`_start` не может иметь параметров: ядро передаёт argc/argv в стеке \
                          и никаких регистров не заполняет"
                        .into(),
                    span: f.span,
                });
            }
            if f.ret != Ty::Void {
                errs.push(SemaError {
                    msg: format!(
                        "`_start` обязан возвращать `void`, а не `{}`: код возврата задаётся \
                         только `(sys.exit ...)`, иначе ядро получает мусор в rax",
                        f.ret
                    ),
                    span: f.span,
                });
            }
        }
        if f.name.starts_with("__inl_") {
            errs.push(SemaError {
                msg: "имена, начинающиеся с `__inl_`, зарезервированы за встраиванием функций"
                    .into(),
                span: f.span,
            });
        }
    }

    let table: BTreeMap<&str, &FnDef> = prog.fns.iter().map(|f| (f.name.as_str(), f)).collect();

    check_inline_rules(&prog.fns, &table, &mut errs);

    for f in &prog.fns {
        check_fn(f, &table, &mut errs);
    }

    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

struct FnCtx<'a> {
    fname: &'a str,
    ret: Ty,
    fns: &'a BTreeMap<&'a str, &'a FnDef>,
    /// Стек областей видимости: параметры + каждый блок.
    scopes: Vec<BTreeMap<String, Ty>>,
    /// Все имена в функции: затенение запрещено, чтобы слоты в кадре
    /// однозначно соответствовали именам.
    names: BTreeSet<String>,
    errs: Vec<SemaError>,
}

impl<'a> FnCtx<'a> {
    fn error(&mut self, msg: impl Into<String>, span: Span) {
        self.errs.push(SemaError {
            msg: msg.into(),
            span,
        });
    }

    fn lookup(&mut self, name: &str, span: Span) -> Option<Ty> {
        for scope in self.scopes.iter().rev() {
            if let Some(t) = scope.get(name) {
                return Some(*t);
            }
        }
        self.error(format!("переменная `{name}` не объявлена"), span);
        None
    }

    fn declare(&mut self, name: &str, ty: Ty, span: Span) {
        if name.starts_with("__inl_") || name.starts_with("__vec_") {
            self.error(
                format!(
                    "имя `{name}` зарезервировано: префиксы `__inl_` и `__vec_` используются компилятором"
                ),
                span,
            );
            return;
        }
        if !self.names.insert(name.to_string()) {
            self.error(
                format!("переменная `{name}` уже объявлена в этой функции"),
                span,
            );
            return;
        }
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), ty);
        }
    }

    fn expr_ty(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::Int { .. } => Ty::I64,
            Expr::Float { .. } => Ty::F64,
            Expr::Str { .. } => Ty::Ptr,
            Expr::Ident { name, span } => self.lookup(name, *span).unwrap_or(Ty::Never),
            Expr::Call { op, args, span } => self.call_ty(op, args, *span),
        }
    }

    fn call_ty(&mut self, op: &str, args: &[Expr], span: Span) -> Ty {
        if op == "call" {
            return self.user_call_ty(args, span);
        }
        if op == "thread.spawn" {
            return self.spawn_ty(args, span);
        }

        let Some(sig) = builtin_sig(op) else {
            let hint = hint_unsupported(op);
            let msg = if hint.is_empty() {
                format!("неизвестная операция `{op}`")
            } else {
                format!("операция `{op}` запрещена: {hint}")
            };
            self.error(msg, span);
            return Ty::Never;
        };

        if args.len() != sig.params.len() {
            self.error(
                format!(
                    "операция `{op}` ожидает {} арг., получено {}",
                    sig.params.len(),
                    args.len()
                ),
                span,
            );
            return sig.ret;
        }

        for (i, (arg, want)) in args.iter().zip(sig.params.iter()).enumerate() {
            let got = self.expr_ty(arg);
            if got == Ty::Never {
                continue; // ошибка уже зафиксирована
            }
            let ok = got == *want
                || (*want == Ty::U64 || *want == Ty::Ptr)
                    && matches!(arg, Expr::Int { value, .. } if *value >= 0);
            if !ok {
                self.error(
                    format!(
                        "аргумент {} операции `{op}`: ожидался тип `{want}`, получен `{got}`",
                        i + 1
                    ),
                    arg.span(),
                );
            }
        }

        if op == "alloc_aligned" {
            self.check_alloc(args, span);
        }

        // Строковые операции принимают только литерал: длина известна на
        // этапе компиляции, а не из значения-указателя.
        if matches!(op, "str.ptr" | "str.len" | "print.str")
            && !matches!(args.first(), Some(Expr::Str { .. }))
        {
            self.error(
                format!("операция `{op}` требует строковый литерал в аргументе"),
                span,
            );
        }

        sig.ret
    }

    fn check_alloc(&mut self, args: &[Expr], span: Span) {
        for (i, arg) in args.iter().enumerate() {
            match arg {
                Expr::Int { value, .. } if *value > 0 => {}
                Expr::Int { value, span } => {
                    self.error(
                        format!(
                            "аргумент {} `alloc_aligned` должен быть > 0, получено {value}",
                            i + 1
                        ),
                        *span,
                    );
                }
                other => self.error(
                    "`alloc_aligned` принимает только целые константы",
                    other.span(),
                ),
            }
        }
        if let (Expr::Int { value: size, .. }, Expr::Int { value: align, .. }) =
            (&args[0], &args[1])
        {
            if align & (align - 1) != 0 {
                self.error(
                    format!("выравнивание {align} должно быть степенью двойки"),
                    span,
                );
            }
            if size < align {
                self.error(
                    format!("размер буфера {size} меньше выравнивания {align}"),
                    span,
                );
            }
        }
    }

    fn user_call_ty(&mut self, args: &[Expr], span: Span) -> Ty {
        let Some(first) = args.first() else {
            self.error("`call` требует имя функции первым аргументом", span);
            return Ty::Never;
        };
        let Expr::Ident { name, span: nspan } = first else {
            self.error(
                "первый аргумент `call` должен быть именем функции",
                first.span(),
            );
            return Ty::Never;
        };
        let Some(callee) = self.fns.get(name.as_str()) else {
            self.error(format!("функция `{name}` не найдена"), *nspan);
            return Ty::Never;
        };
        let params: Vec<(String, Ty)> = callee
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty))
            .collect();
        let ret = callee.ret;
        let cname = callee.name.clone();

        let given = &args[1..];
        if given.len() != params.len() {
            self.error(
                format!(
                    "функция `{cname}` ожидает {} арг., передано {}",
                    params.len(),
                    given.len()
                ),
                span,
            );
            return ret;
        }
        for (i, (arg, (pname, want))) in given.iter().zip(params.iter()).enumerate() {
            let got = self.expr_ty(arg);
            if got == Ty::Never {
                continue;
            }
            let ok = got == *want
                || (*want == Ty::U64 || *want == Ty::Ptr)
                    && matches!(arg, Expr::Int { value, .. } if *value >= 0);
            if !ok {
                self.error(
                    format!("аргумент {} функции `{cname}` (параметр `{pname}`): ожидался `{want}`, получен `{got}`", i + 1),
                    arg.span(),
                );
            }
        }
        ret
    }

    /// `(thread.spawn fn stack_top arg)`: воркер обязан иметь вид
    /// `(fn имя ((arg ptr)) void ...)`.
    fn spawn_ty(&mut self, args: &[Expr], span: Span) -> Ty {
        let Some(first) = args.first() else {
            self.error("`thread.spawn` требует имя функции-воркера", span);
            return Ty::Never;
        };
        let Expr::Ident { name, span: nspan } = first else {
            self.error(
                "первый аргумент `thread.spawn` должен быть именем функции",
                first.span(),
            );
            return Ty::Never;
        };
        let Some(callee) = self.fns.get(name.as_str()) else {
            self.error(format!("функция `{name}` не найдена"), *nspan);
            return Ty::Never;
        };
        if callee.params.len() != 1 || callee.params[0].ty != Ty::Ptr || callee.ret != Ty::Void {
            self.error(
                format!("воркер `{name}` должен иметь вид `(fn {name} ((arg ptr)) void ...)`"),
                *nspan,
            );
        }
        if callee.inline {
            // Тело inline-функции встраивается в места вызова, а сама функция
            // удаляется из программы (inline::run), поэтому символа `name` в
            // объектном файле нет. `thread.spawn` берёт адрес воркера
            // (`lea rax, [rel name]`), и nasm падал бы с «symbol not defined» —
            // диагностика должна быть на этапе анализа, а не ассемблера.
            self.error(
                format!(
                    "воркер `{name}` не может быть `inline fn`: тело такой функции \
                     встраивается в место вызова, и адреса `{name}` в бинарнике нет"
                ),
                *nspan,
            );
        }
        if args.len() != 3 {
            self.error(
                format!(
                    "`thread.spawn` ожидает 3 аргумента (fn stack_top arg), получено {}",
                    args.len().saturating_sub(1)
                ),
                span,
            );
            return Ty::I64;
        }
        for i in [1usize, 2usize] {
            let got = self.expr_ty(&args[i]);
            if got != Ty::Never && got != Ty::Ptr {
                let literal_ok = matches!(&args[i], Expr::Int { value, .. } if *value >= 0);
                if !literal_ok {
                    self.error(
                        format!(
                            "аргумент {} `thread.spawn`: ожидался `ptr`, получен `{got}`",
                            i + 1
                        ),
                        args[i].span(),
                    );
                }
            }
        }
        Ty::I64
    }

    /// Проверяет блок операторов в новой области видимости.
    /// Возвращает true, если выполнение после блока не продолжается.
    fn check_block(&mut self, body: &[Stmt]) -> bool {
        self.scopes.push(BTreeMap::new());
        let mut diverged_at: Option<Span> = None;

        for s in body {
            if let Some(prev) = diverged_at {
                self.error(
                    format!("недостижимый код: после позиции {prev} выполнение уже завершено"),
                    s.span(),
                );
            } else if self.check_stmt(s) {
                diverged_at = Some(s.span());
            }
        }

        self.scopes.pop();
        diverged_at.is_some()
    }

    /// Возвращает true, если после этого оператора управление не продолжается.
    fn check_stmt(&mut self, s: &Stmt) -> bool {
        match s {
            Stmt::Let {
                name,
                ty,
                value,
                span,
            } => {
                if matches!(ty, Ty::Void | Ty::Never) {
                    self.error(format!("нельзя объявить переменную типа `{ty}`"), *span);
                }
                let vty = self.expr_ty(value);
                if vty != Ty::Never && vty != *ty {
                    let literal_ok = (*ty == Ty::U64 || *ty == Ty::Ptr)
                        && matches!(value, Expr::Int { value, .. } if *value >= 0);
                    if !literal_ok {
                        self.error(
                            format!("`let {name}: {ty}`: инициализатор имеет тип `{vty}`"),
                            value.span(),
                        );
                    }
                }
                self.declare(name, *ty, *span);
                false
            }
            Stmt::Set { name, value, span } => {
                let target = self.lookup(name, *span);
                let vty = self.expr_ty(value);
                if let Some(t) = target {
                    if vty != Ty::Never && vty != t {
                        let literal_ok = (t == Ty::U64 || t == Ty::Ptr)
                            && matches!(value, Expr::Int { value, .. } if *value >= 0);
                        if !literal_ok {
                            self.error(
                                format!("`set {name}`: ожидался тип `{t}`, получен `{vty}`"),
                                value.span(),
                            );
                        }
                    }
                }
                false
            }
            Stmt::Ret { value, span } => {
                match (self.ret, value) {
                    (Ty::Void, None) => {}
                    (Ty::Void, Some(v)) => {
                        let vt = self.expr_ty(v);
                        if vt != Ty::Never {
                            self.error(
                                format!(
                                    "функция `{}` объявлена как void, но возвращает `{vt}`",
                                    self.fname
                                ),
                                *span,
                            );
                        }
                    }
                    (ret, None) => {
                        self.error(
                            format!(
                                "функция `{}` должна вернуть значение типа `{ret}`",
                                self.fname
                            ),
                            *span,
                        );
                    }
                    (ret, Some(v)) => {
                        let vt = self.expr_ty(v);
                        if vt != Ty::Never && vt != ret {
                            let literal_ok = (ret == Ty::U64 || ret == Ty::Ptr)
                                && matches!(v, Expr::Int { value, .. } if *value >= 0);
                            if !literal_ok {
                                self.error(
                                    format!("`ret`: ожидался тип `{ret}`, получен `{vt}`"),
                                    v.span(),
                                );
                            }
                        }
                    }
                }
                true
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                self.check_cond(cond, "if");
                let then_div = self.check_block(then_body);
                let else_div = match else_body {
                    Some(b) => self.check_block(b),
                    None => false,
                };
                if then_body.is_empty() && else_body.is_none() {
                    self.error("пустая форма `if`: нет ни одной ветви", *span);
                }
                then_div && else_div && else_body.is_some()
            }
            Stmt::While { cond, body, span } => {
                self.check_cond(cond, "while");
                if expr_has_inline_call(cond, self.fns) {
                    self.error(
                        "вызов `inline fn` в условии `while` не поддерживается: вынесите его в тело цикла",
                        cond.span(),
                    );
                }
                if body.is_empty() {
                    self.error("пустое тело `while`", *span);
                }
                self.check_block(body);
                // `while` с заведомо ненулевым условием не завершается штатно.
                matches!(cond, Expr::Int { value, .. } if *value != 0)
            }
            Stmt::Expr(e) => self.expr_ty(e) == Ty::Never,
        }
    }

    fn check_cond(&mut self, cond: &Expr, form: &str) {
        let t = self.expr_ty(cond);
        if t != Ty::Never && t != Ty::I64 {
            self.error(
                format!("условие `{form}` должно иметь тип `i64`, получен `{t}`"),
                cond.span(),
            );
        }
    }
}

/// Класс параметра по System V AMD64: целочисленный (регистры общего
/// назначения) или векторный/плавающий (xmm/ymm). Пулы независимы.
fn abi_is_int(ty: Ty) -> bool {
    matches!(ty, Ty::I64 | Ty::U64 | Ty::Ptr)
}

fn check_fn(f: &FnDef, table: &BTreeMap<&str, &FnDef>, all_errs: &mut Vec<SemaError>) {
    let mut ctx = FnCtx {
        fname: &f.name,
        ret: f.ret,
        fns: table,
        scopes: vec![BTreeMap::new()],
        names: BTreeSet::new(),
        errs: Vec::new(),
    };

    for p in &f.params {
        if matches!(p.ty, Ty::Void | Ty::Never) {
            ctx.error(
                format!("параметр `{}` не может иметь тип `{}`", p.name, p.ty),
                p.span,
            );
        }
        ctx.declare(&p.name, p.ty, p.span);
    }

    // System V AMD64: 6 целочисленных регистров и 8 XMM. Кодоген раздаёт
    // аргументы именно по этим пулам, а пролог молча пропускает параметры
    // сверх лимита (слот остаётся неинициализированным), поэтому проверка
    // обязана стоять здесь — на объявлении функции, а не только на вызове.
    let ints = f.params.iter().filter(|p| abi_is_int(p.ty)).count();
    let vecs = f.params.len() - ints;
    if ints > 6 {
        ctx.error(
            format!(
                "у функции `{}` {ints} целочисленных параметров, а System V AMD64 передаёт \
                 только 6 (rdi, rsi, rdx, rcx, r8, r9): передавай базовый указатель и считай \
                 остальные адреса через `ptr.add`",
                f.name
            ),
            f.span,
        );
    }
    if vecs > 8 {
        ctx.error(
            format!(
                "у функции `{}` {vecs} векторных/плавающих параметров, а System V AMD64 \
                 передаёт только 8 (xmm0–xmm7)",
                f.name
            ),
            f.span,
        );
    }

    if f.body.is_empty() {
        ctx.error(format!("функция `{}` имеет пустое тело", f.name), f.span);
    }

    let diverts = ctx.check_block(&f.body);

    // Функция с не-void типом обязана закончиться `ret` или расходящимся
    // вызовом (sys.exit / бесконечный цикл).
    if f.ret != Ty::Void && !diverts {
        ctx.error(
            format!(
                "функция `{}` возвращает `{}`, но не заканчивается на `ret`",
                f.name, f.ret
            ),
            f.span,
        );
    }

    all_errs.extend(ctx.errs);
}

// ---------- проверки `inline fn` ----------

/// Есть ли в выражении вызов inline-функции (на любой глубине).
fn expr_has_inline_call(e: &Expr, table: &BTreeMap<&str, &FnDef>) -> bool {
    match e {
        Expr::Call { op, args, .. } => {
            if op == "call" {
                if let Some(Expr::Ident { name, .. }) = args.first() {
                    if table.get(name.as_str()).is_some_and(|f| f.inline) {
                        return true;
                    }
                }
            }
            args.iter().any(|a| expr_has_inline_call(a, table))
        }
        _ => false,
    }
}

fn collect_callees_expr(e: &Expr, out: &mut Vec<String>) {
    if let Expr::Call { op, args, .. } = e {
        if op == "call" {
            if let Some(Expr::Ident { name, .. }) = args.first() {
                out.push(name.clone());
            }
        }
        for a in args {
            collect_callees_expr(a, out);
        }
    }
}

fn collect_callees_stmts(body: &[Stmt], out: &mut Vec<String>) {
    for s in body {
        match s {
            Stmt::Let { value, .. } | Stmt::Set { value, .. } => collect_callees_expr(value, out),
            Stmt::Ret { value, .. } => {
                if let Some(v) = value {
                    collect_callees_expr(v, out);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                collect_callees_expr(cond, out);
                collect_callees_stmts(then_body, out);
                if let Some(e) = else_body {
                    collect_callees_stmts(e, out);
                }
            }
            Stmt::While { cond, body, .. } => {
                collect_callees_expr(cond, out);
                collect_callees_stmts(body, out);
            }
            Stmt::Expr(e) => collect_callees_expr(e, out),
        }
    }
}

fn collect_rets(body: &[Stmt], out: &mut Vec<Span>) {
    for s in body {
        match s {
            Stmt::Ret { span, .. } => out.push(*span),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_rets(then_body, out);
                if let Some(e) = else_body {
                    collect_rets(e, out);
                }
            }
            Stmt::While { body, .. } => collect_rets(body, out),
            _ => {}
        }
    }
}

/// Достижима ли `start` из `node` по графу вызовов (DFS).
fn reaches(
    start: &str,
    node: &str,
    table: &BTreeMap<&str, &FnDef>,
    seen: &mut BTreeSet<String>,
) -> bool {
    let Some(f) = table.get(node) else {
        return false;
    };
    let mut callees = Vec::new();
    collect_callees_stmts(&f.body, &mut callees);
    for c in callees {
        if c == start {
            return true;
        }
        if table.contains_key(c.as_str())
            && seen.insert(c.clone())
            && reaches(start, &c, table, seen)
        {
            return true;
        }
    }
    false
}

fn check_inline_rules(fns: &[FnDef], table: &BTreeMap<&str, &FnDef>, errs: &mut Vec<SemaError>) {
    for f in fns.iter().filter(|f| f.inline) {
        let mut rets = Vec::new();
        collect_rets(&f.body, &mut rets);
        let last_is_ret = matches!(f.body.last(), Some(Stmt::Ret { .. }));
        if rets.len() > 1 || (!rets.is_empty() && !last_is_ret) {
            errs.push(SemaError {
                msg: format!(
                    "`inline fn {}`: поддерживается только один `ret` — последним оператором тела (ранние возвраты из `if`/`while` пока не инлайнятся)",
                    f.name
                ),
                span: rets[0],
            });
        }
    }

    // Рекурсия через inline-функцию (в том числе косвенная, через обычные
    // функции) делает встраивание бесконечным.
    for f in fns.iter().filter(|f| f.inline) {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        seen.insert(f.name.clone());
        if reaches(&f.name, &f.name, table, &mut seen) {
            errs.push(SemaError {
                msg: format!(
                    "`inline fn {}` рекурсивна: встраивание такой функции невозможно",
                    f.name
                ),
                span: f.span,
            });
        }
    }
}
