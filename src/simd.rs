//! Семантика векторных/SIMD-операций эталонной модели (этап 39, уровень L4).
//!
//! Покрыты все операции `sse.*`/`avx.*`/`aes.*`/`sse4.*` (кроме загрузок и
//! сохранений в память — они в `interp`, и `avx.rsqrt_ps`: приближённая
//! инструкция, зависящая от таблицы кремния, — модель её не повторяет и
//! возвращает `Unsupported`; генератор её не порождает).
//!
//! Семантика — по `SPEC.md` §6.5–6.11: покомпонентные операции IEEE-754,
//! маски сравнений — все единицы в слоте, `blendv` берёт `b` при старшем
//! бите маски, `hadd`/`reduce_add` — в точном порядке сложений инструкций,
//! AES — один раунд FIPS 197 (state — 16 байт, первый байт по младшему
//! адресу, т.е. младший байт lane 0), CRC32C — Castagnoli (0x82F63B78),
//! сырой (без инверсии входа/выхода).

use crate::interp::Value;

/// Ошибка SIMD-операции модели.
#[derive(Clone, Debug, PartialEq)]
pub enum SimdError {
    Unsupported(String),
    TypeError,
}

fn get4i(v: Value) -> Result<[i32; 4], SimdError> {
    match v {
        Value::Vec4i(a) => Ok(a),
        _ => Err(SimdError::TypeError),
    }
}

fn get4f(v: Value) -> Result<[f32; 4], SimdError> {
    match v {
        Value::Vec4f(a) => Ok(a),
        _ => Err(SimdError::TypeError),
    }
}

fn get8f(v: Value) -> Result<[f32; 8], SimdError> {
    match v {
        Value::Vec8f(a) => Ok(a),
        _ => Err(SimdError::TypeError),
    }
}

fn get4d(v: Value) -> Result<[f64; 4], SimdError> {
    match v {
        Value::Vec4d(a) => Ok(a),
        _ => Err(SimdError::TypeError),
    }
}

fn get_i64(v: Value) -> Result<i64, SimdError> {
    match v {
        Value::I64(x) => Ok(x),
        _ => Err(SimdError::TypeError),
    }
}

fn get_f32(v: Value) -> Result<f32, SimdError> {
    match v {
        Value::F32(x) => Ok(x),
        _ => Err(SimdError::TypeError),
    }
}

fn get_f64(v: Value) -> Result<f64, SimdError> {
    match v {
        Value::F64(x) => Ok(x),
        _ => Err(SimdError::TypeError),
    }
}

fn need2(args: &[Value]) -> Result<(Value, Value), SimdError> {
    if args.len() == 2 {
        Ok((args[0], args[1]))
    } else {
        Err(SimdError::TypeError)
    }
}

fn need1(args: &[Value]) -> Result<Value, SimdError> {
    if args.len() == 1 {
        Ok(args[0])
    } else {
        Err(SimdError::TypeError)
    }
}

fn need3(args: &[Value]) -> Result<(Value, Value, Value), SimdError> {
    if args.len() == 3 {
        Ok((args[0], args[1], args[2]))
    } else {
        Err(SimdError::TypeError)
    }
}

// ---------------------------------------------------------------------------
// Байтовые представления векторов
// ---------------------------------------------------------------------------

fn i32_lanes_to_bytes(v: [i32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, lane) in v.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&lane.to_le_bytes());
    }
    out
}

fn bytes_to_i32_lanes(b: [u8; 16]) -> [i32; 4] {
    let mut out = [0i32; 4];
    for (i, lane) in out.iter_mut().enumerate() {
        *lane = i32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
    }
    out
}

// ---------------------------------------------------------------------------
// AES (FIPS 197) и CRC32C
// ---------------------------------------------------------------------------

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

fn xtime(b: u8) -> u8 {
    (b << 1) ^ if b & 0x80 != 0 { 0x1b } else { 0 }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    r
}

fn sub_bytes(s: &mut [u8; 16]) {
    for x in s.iter_mut() {
        *x = SBOX[*x as usize];
    }
}

fn inv_sub_bytes(s: &mut [u8; 16]) {
    for x in s.iter_mut() {
        *x = INV_SBOX[*x as usize];
    }
}

/// `arr[col*4 + row]` — как в FIPS 197 (`in[0] = s[0][0]`,
/// `in[1] = s[1][0]`, ...).
fn shift_rows(s: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for row in 0..4 {
        for col in 0..4 {
            out[col * 4 + row] = s[((col + row) % 4) * 4 + row];
        }
    }
    out
}

fn inv_shift_rows(s: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for row in 0..4 {
        for col in 0..4 {
            out[col * 4 + row] = s[((col + 4 - row) % 4) * 4 + row];
        }
    }
    out
}

fn mix_columns(s: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for col in 0..4 {
        let a0 = s[col * 4];
        let a1 = s[col * 4 + 1];
        let a2 = s[col * 4 + 2];
        let a3 = s[col * 4 + 3];
        out[col * 4] = gf_mul(a0, 2) ^ gf_mul(a1, 3) ^ a2 ^ a3;
        out[col * 4 + 1] = a0 ^ gf_mul(a1, 2) ^ gf_mul(a2, 3) ^ a3;
        out[col * 4 + 2] = a0 ^ a1 ^ gf_mul(a2, 2) ^ gf_mul(a3, 3);
        out[col * 4 + 3] = gf_mul(a0, 3) ^ a1 ^ a2 ^ gf_mul(a3, 2);
    }
    out
}

fn inv_mix_columns(s: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for col in 0..4 {
        let a0 = s[col * 4];
        let a1 = s[col * 4 + 1];
        let a2 = s[col * 4 + 2];
        let a3 = s[col * 4 + 3];
        out[col * 4] = gf_mul(a0, 0x0e) ^ gf_mul(a1, 0x0b) ^ gf_mul(a2, 0x0d) ^ gf_mul(a3, 0x09);
        out[col * 4 + 1] =
            gf_mul(a0, 0x09) ^ gf_mul(a1, 0x0e) ^ gf_mul(a2, 0x0b) ^ gf_mul(a3, 0x0d);
        out[col * 4 + 2] =
            gf_mul(a0, 0x0d) ^ gf_mul(a1, 0x09) ^ gf_mul(a2, 0x0e) ^ gf_mul(a3, 0x0b);
        out[col * 4 + 3] =
            gf_mul(a0, 0x0b) ^ gf_mul(a1, 0x0d) ^ gf_mul(a2, 0x09) ^ gf_mul(a3, 0x0e);
    }
    out
}

fn xor16(a: &[u8; 16], b: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = a[i] ^ b[i];
    }
    out
}

/// CRC32C Castagnoli: сырое `crc32 r64, r64` (8 байт данных, без инверсии).
pub fn crc32c_u64(acc: i64, data: i64) -> i64 {
    let mut crc = acc as u32;
    let mut d = data as u64;
    for _ in 0..8 {
        crc ^= (d & 0xff) as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
        d >>= 8;
    }
    crc as i64
}

// ---------------------------------------------------------------------------
// Диспетчер SIMD-операций
// ---------------------------------------------------------------------------

/// Выполнить переносимую операцию слоя 1 (`vec.add`/`vec.mul`/`vec.splat`) с
/// семантикой по типу вектора `ty` (E59-02). `vec.load`/`vec.store` работают
/// с памятью и моделируются в `interp`; здесь для них — `Unsupported`.
///
/// Семантика: покоординатное сложение/умножение (целые `vec4i` — с
/// переполнением по модулю 2^32, как `vpaddd`/`vpmulld`; float — IEEE-754);
/// `vec.splat` заполняет все ланки скаляром элемента (`vec4i` берёт младшие
/// 32 бита `i64`).
pub fn eval_vec(op: &str, ty: crate::ast::Ty, args: &[Value]) -> Result<Value, SimdError> {
    use crate::ast::Ty;
    use crate::vec::VecOp;
    let Some(kind) = crate::vec::vec_op(op) else {
        return Err(SimdError::Unsupported(format!(
            "операция `{op}` не относится к переносимому слою vec.*"
        )));
    };
    match kind {
        VecOp::Add | VecOp::Mul => {
            let (a, b) = need2(args)?;
            let add = kind == VecOp::Add;
            match ty {
                Ty::Vec4i => {
                    let (a, b) = (get4i(a)?, get4i(b)?);
                    let mut out = [0i32; 4];
                    for i in 0..4 {
                        out[i] = if add {
                            a[i].wrapping_add(b[i])
                        } else {
                            a[i].wrapping_mul(b[i])
                        };
                    }
                    Ok(Value::Vec4i(out))
                }
                Ty::Vec4f => {
                    let (a, b) = (get4f(a)?, get4f(b)?);
                    let mut out = [0f32; 4];
                    for i in 0..4 {
                        out[i] = if add { a[i] + b[i] } else { a[i] * b[i] };
                    }
                    Ok(Value::Vec4f(out))
                }
                Ty::Vec8f => {
                    let (a, b) = (get8f(a)?, get8f(b)?);
                    let mut out = [0f32; 8];
                    for i in 0..8 {
                        out[i] = if add { a[i] + b[i] } else { a[i] * b[i] };
                    }
                    Ok(Value::Vec8f(out))
                }
                Ty::Vec4d => {
                    let (a, b) = (get4d(a)?, get4d(b)?);
                    let mut out = [0f64; 4];
                    for i in 0..4 {
                        out[i] = if add { a[i] + b[i] } else { a[i] * b[i] };
                    }
                    Ok(Value::Vec4d(out))
                }
                _ => Err(SimdError::TypeError),
            }
        }
        VecOp::Splat => {
            let x = need1(args)?;
            match ty {
                Ty::Vec4i => Ok(Value::Vec4i([get_i64(x)? as i32; 4])),
                Ty::Vec4f => Ok(Value::Vec4f([get_f32(x)?; 4])),
                Ty::Vec8f => Ok(Value::Vec8f([get_f32(x)?; 8])),
                Ty::Vec4d => Ok(Value::Vec4d([get_f64(x)?; 4])),
                _ => Err(SimdError::TypeError),
            }
        }
        VecOp::Load | VecOp::Store => Err(SimdError::Unsupported(format!(
            "`{op}` обращается к памяти — модель L4 выполняет её в interp"
        ))),
    }
}

/// Выполнить SIMD-операцию `op` над значениями `args`.
pub fn eval(op: &str, args: &[Value]) -> Result<Value, SimdError> {
    match op {
        // Переносимый слой vec.* без явного типа: тип вектора берётся из
        // операндов (для `vec.splat` f32 неоднозначен — нужен `eval_vec`).
        "vec.add" | "vec.mul" => {
            let ty = match args.first() {
                Some(Value::Vec4i(_)) => crate::ast::Ty::Vec4i,
                Some(Value::Vec4f(_)) => crate::ast::Ty::Vec4f,
                Some(Value::Vec8f(_)) => crate::ast::Ty::Vec8f,
                Some(Value::Vec4d(_)) => crate::ast::Ty::Vec4d,
                _ => return Err(SimdError::TypeError),
            };
            return eval_vec(op, ty, args);
        }
        "vec.splat" => {
            let ty = match args.first() {
                Some(Value::I64(_)) => crate::ast::Ty::Vec4i,
                Some(Value::F64(_)) => crate::ast::Ty::Vec4d,
                Some(Value::F32(_)) => {
                    return Err(SimdError::Unsupported(
                        "vec.splat f32: тип вектора неоднозначен (vec4f/vec8f) — нужен eval_vec с типом"
                            .to_string(),
                    ));
                }
                _ => return Err(SimdError::TypeError),
            };
            return eval_vec(op, ty, args);
        }
        // ------------------------- SSE / vec4i -------------------------
        "sse.add_epi32" | "sse.sub_epi32" | "sse.mul_epi32" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4i(a)?, get4i(b)?);
            let mut out = [0i32; 4];
            for i in 0..4 {
                out[i] = match op {
                    "sse.add_epi32" => a[i].wrapping_add(b[i]),
                    "sse.sub_epi32" => a[i].wrapping_sub(b[i]),
                    _ => a[i].wrapping_mul(b[i]),
                };
            }
            Ok(Value::Vec4i(out))
        }
        "sse.and_epi32" | "sse.xor_si128" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4i(a)?, get4i(b)?);
            let mut out = [0i32; 4];
            for i in 0..4 {
                out[i] = if op == "sse.and_epi32" {
                    a[i] & b[i]
                } else {
                    a[i] ^ b[i]
                };
            }
            Ok(Value::Vec4i(out))
        }
        "sse.broadcast_epi32" => {
            let v = get_i64(need1(args)?)?;
            let lane = v as i32;
            Ok(Value::Vec4i([lane; 4]))
        }
        "sse.broadcast_u8" => {
            let v = get_i64(need1(args)?)?;
            let bytes = [(v as u8); 16];
            Ok(Value::Vec4i(bytes_to_i32_lanes(bytes)))
        }
        "sse.cmpeq_epi8" => {
            let (a, b) = need2(args)?;
            let (a, b) = (i32_lanes_to_bytes(get4i(a)?), i32_lanes_to_bytes(get4i(b)?));
            let mut out = [0u8; 16];
            for i in 0..16 {
                out[i] = if a[i] == b[i] { 0xff } else { 0x00 };
            }
            Ok(Value::Vec4i(bytes_to_i32_lanes(out)))
        }
        "sse.movemask_epi8" => {
            let a = i32_lanes_to_bytes(get4i(need1(args)?)?);
            let mut mask = 0i64;
            for (i, byte) in a.iter().enumerate() {
                if byte & 0x80 != 0 {
                    mask |= 1 << i;
                }
            }
            Ok(Value::I64(mask))
        }
        "sse.broadcast_ss" => {
            let x = get_f32(need1(args)?)?;
            Ok(Value::Vec4f([x; 4]))
        }
        "sse.add_ps" | "sse.sub_ps" | "sse.mul_ps" | "sse.div_ps" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4f(a)?, get4f(b)?);
            let mut out = [0f32; 4];
            for i in 0..4 {
                out[i] = match op {
                    "sse.add_ps" => a[i] + b[i],
                    "sse.sub_ps" => a[i] - b[i],
                    "sse.mul_ps" => a[i] * b[i],
                    _ => a[i] / b[i],
                };
            }
            Ok(Value::Vec4f(out))
        }
        "sse.hadd_ps" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4f(a)?, get4f(b)?);
            Ok(Value::Vec4f([
                a[0] + a[1],
                a[2] + a[3],
                b[0] + b[1],
                b[2] + b[3],
            ]))
        }
        "sse.extract_f32_0" => {
            let a = get4f(need1(args)?)?;
            Ok(Value::F32(a[0]))
        }

        // ------------------------- AVX / vec8f -------------------------
        "avx.add_ps" | "avx.sub_ps" | "avx.mul_ps" | "avx.div_ps" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get8f(a)?, get8f(b)?);
            let mut out = [0f32; 8];
            for i in 0..8 {
                out[i] = match op {
                    "avx.add_ps" => a[i] + b[i],
                    "avx.sub_ps" => a[i] - b[i],
                    "avx.mul_ps" => a[i] * b[i],
                    _ => a[i] / b[i],
                };
            }
            Ok(Value::Vec8f(out))
        }
        "avx.min_ps" | "avx.max_ps" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get8f(a)?, get8f(b)?);
            let mut out = [0f32; 8];
            for i in 0..8 {
                out[i] = if op == "avx.min_ps" {
                    if a[i] < b[i] { a[i] } else { b[i] }
                } else if a[i] > b[i] {
                    a[i]
                } else {
                    b[i]
                };
            }
            Ok(Value::Vec8f(out))
        }
        "avx.sqrt_ps" => {
            let a = get8f(need1(args)?)?;
            let mut out = [0f32; 8];
            for i in 0..8 {
                out[i] = a[i].sqrt();
            }
            Ok(Value::Vec8f(out))
        }
        "avx.rsqrt_ps" => Err(SimdError::Unsupported(format!(
            "avx.rsqrt_ps не моделируется: приближённая инструкция (~12 бит), зависит от таблицы {}; генератор её не порождает",
            crate::target::active().microarch_display
        ))),
        "avx.and_ps" | "avx.or_ps" | "avx.xor_ps" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get8f(a)?, get8f(b)?);
            let mut out = [0f32; 8];
            for i in 0..8 {
                let (x, y) = (a[i].to_bits(), b[i].to_bits());
                let r = match op {
                    "avx.and_ps" => x & y,
                    "avx.or_ps" => x | y,
                    _ => x ^ y,
                };
                out[i] = f32::from_bits(r);
            }
            Ok(Value::Vec8f(out))
        }
        "avx.cmp_eq_ps" | "avx.cmp_ne_ps" | "avx.cmp_lt_ps" | "avx.cmp_le_ps" | "avx.cmp_gt_ps"
        | "avx.cmp_ge_ps" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get8f(a)?, get8f(b)?);
            let mut out = [0f32; 8];
            for i in 0..8 {
                let cond = match op {
                    "avx.cmp_eq_ps" => a[i] == b[i],
                    "avx.cmp_ne_ps" => a[i] != b[i],
                    "avx.cmp_lt_ps" => a[i] < b[i],
                    "avx.cmp_le_ps" => a[i] <= b[i],
                    "avx.cmp_gt_ps" => a[i] > b[i],
                    _ => a[i] >= b[i],
                };
                out[i] = f32::from_bits(if cond { 0xFFFF_FFFF } else { 0 });
            }
            Ok(Value::Vec8f(out))
        }
        "avx.all_ones_ps" => Ok(Value::Vec8f([f32::from_bits(0xFFFF_FFFF); 8])),
        "avx.all_ones_pd" => Ok(Value::Vec4d([f64::from_bits(0xFFFF_FFFF_FFFF_FFFF); 4])),
        "avx.blendv_ps" => {
            let (a, b, m) = need3(args)?;
            let (a, b, m) = (get8f(a)?, get8f(b)?, get8f(m)?);
            let mut out = [0f32; 8];
            for i in 0..8 {
                out[i] = if m[i].to_bits() >> 31 != 0 {
                    b[i]
                } else {
                    a[i]
                };
            }
            Ok(Value::Vec8f(out))
        }
        "avx.blendv_pd" => {
            let (a, b, m) = need3(args)?;
            let (a, b, m) = (get4d(a)?, get4d(b)?, get4d(m)?);
            let mut out = [0f64; 4];
            for i in 0..4 {
                out[i] = if m[i].to_bits() >> 63 != 0 {
                    b[i]
                } else {
                    a[i]
                };
            }
            Ok(Value::Vec4d(out))
        }
        "avx.broadcast_ss" => {
            let x = get_f32(need1(args)?)?;
            Ok(Value::Vec8f([x; 8]))
        }
        "avx.broadcast_sd" => {
            let x = get_f64(need1(args)?)?;
            Ok(Value::Vec4d([x; 4]))
        }
        "avx.hadd_ps" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get8f(a)?, get8f(b)?);
            Ok(Value::Vec8f([
                a[0] + a[1],
                a[2] + a[3],
                b[0] + b[1],
                b[2] + b[3],
                a[4] + a[5],
                a[6] + a[7],
                b[4] + b[5],
                b[6] + b[7],
            ]))
        }
        "avx.hadd_pd" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4d(a)?, get4d(b)?);
            Ok(Value::Vec4d([
                a[0] + a[1],
                b[0] + b[1],
                a[2] + a[3],
                b[2] + b[3],
            ]))
        }
        "avx.reduce_add_ps" => {
            let v = get8f(need1(args)?)?;
            let s0 = v[0] + v[4];
            let s1 = v[1] + v[5];
            let s2 = v[2] + v[6];
            let s3 = v[3] + v[7];
            let t0 = s0 + s1;
            let t1 = s2 + s3;
            Ok(Value::F32(t0 + t1))
        }
        "avx.reduce_add_pd" => {
            let v = get4d(need1(args)?)?;
            let s0 = v[0] + v[2];
            let s1 = v[1] + v[3];
            Ok(Value::F64(s0 + s1))
        }
        "avx.cast_f128_lo" => {
            let v = get8f(need1(args)?)?;
            Ok(Value::Vec4f([v[0], v[1], v[2], v[3]]))
        }
        "avx.extract_f128_hi" => {
            let v = get8f(need1(args)?)?;
            Ok(Value::Vec4f([v[4], v[5], v[6], v[7]]))
        }
        "avx.movemask_ps" => {
            let v = get8f(need1(args)?)?;
            let mut mask = 0i64;
            for (i, x) in v.iter().enumerate() {
                if x.to_bits() >> 31 != 0 {
                    mask |= 1 << i;
                }
            }
            Ok(Value::I64(mask))
        }
        "avx.movemask_pd" => {
            let v = get4d(need1(args)?)?;
            let mut mask = 0i64;
            for (i, x) in v.iter().enumerate() {
                if x.to_bits() >> 63 != 0 {
                    mask |= 1 << i;
                }
            }
            Ok(Value::I64(mask))
        }

        // ------------------------- AVX / vec4d -------------------------
        "avx.add_pd" | "avx.sub_pd" | "avx.mul_pd" | "avx.div_pd" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4d(a)?, get4d(b)?);
            let mut out = [0f64; 4];
            for i in 0..4 {
                out[i] = match op {
                    "avx.add_pd" => a[i] + b[i],
                    "avx.sub_pd" => a[i] - b[i],
                    "avx.mul_pd" => a[i] * b[i],
                    _ => a[i] / b[i],
                };
            }
            Ok(Value::Vec4d(out))
        }
        "avx.min_pd" | "avx.max_pd" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4d(a)?, get4d(b)?);
            let mut out = [0f64; 4];
            for i in 0..4 {
                out[i] = if op == "avx.min_pd" {
                    if a[i] < b[i] { a[i] } else { b[i] }
                } else if a[i] > b[i] {
                    a[i]
                } else {
                    b[i]
                };
            }
            Ok(Value::Vec4d(out))
        }
        "avx.sqrt_pd" => {
            let a = get4d(need1(args)?)?;
            let mut out = [0f64; 4];
            for i in 0..4 {
                out[i] = a[i].sqrt();
            }
            Ok(Value::Vec4d(out))
        }
        "avx.and_pd" | "avx.or_pd" | "avx.xor_pd" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4d(a)?, get4d(b)?);
            let mut out = [0f64; 4];
            for i in 0..4 {
                let (x, y) = (a[i].to_bits(), b[i].to_bits());
                let r = match op {
                    "avx.and_pd" => x & y,
                    "avx.or_pd" => x | y,
                    _ => x ^ y,
                };
                out[i] = f64::from_bits(r);
            }
            Ok(Value::Vec4d(out))
        }
        "avx.cmp_eq_pd" | "avx.cmp_ne_pd" | "avx.cmp_lt_pd" | "avx.cmp_le_pd" | "avx.cmp_gt_pd"
        | "avx.cmp_ge_pd" => {
            let (a, b) = need2(args)?;
            let (a, b) = (get4d(a)?, get4d(b)?);
            let mut out = [0f64; 4];
            for i in 0..4 {
                let cond = match op {
                    "avx.cmp_eq_pd" => a[i] == b[i],
                    "avx.cmp_ne_pd" => a[i] != b[i],
                    "avx.cmp_lt_pd" => a[i] < b[i],
                    "avx.cmp_le_pd" => a[i] <= b[i],
                    "avx.cmp_gt_pd" => a[i] > b[i],
                    _ => a[i] >= b[i],
                };
                out[i] = f64::from_bits(if cond { 0xFFFF_FFFF_FFFF_FFFF } else { 0 });
            }
            Ok(Value::Vec4d(out))
        }

        // ------------------------- AES / CRC32C -------------------------
        "aes.enc" | "aes.enc_last" | "aes.dec" | "aes.dec_last" => {
            let (a, b) = need2(args)?;
            let state = i32_lanes_to_bytes(get4i(a)?);
            let key = i32_lanes_to_bytes(get4i(b)?);
            let out = match op {
                "aes.enc" => {
                    let mut s = state;
                    sub_bytes(&mut s);
                    let s = shift_rows(&s);
                    let s = mix_columns(&s);
                    xor16(&s, &key)
                }
                "aes.enc_last" => {
                    let mut s = state;
                    sub_bytes(&mut s);
                    let s = shift_rows(&s);
                    xor16(&s, &key)
                }
                // AESDEC на Sandy Bridge: InvShiftRows → InvSubBytes →
                // InvMixColumns → AddRoundKey (проверено сравнением с CPU;
                // порядок отличается от текста FIPS 197 InvCipher тем, что
                // InvMixColumns идёт ДО AddRoundKey).
                "aes.dec" => {
                    let s = inv_shift_rows(&state);
                    let mut s = s;
                    inv_sub_bytes(&mut s);
                    let s = inv_mix_columns(&s);
                    xor16(&s, &key)
                }
                _ => {
                    let s = inv_shift_rows(&state);
                    let mut s = s;
                    inv_sub_bytes(&mut s);
                    xor16(&s, &key)
                }
            };
            Ok(Value::Vec4i(bytes_to_i32_lanes(out)))
        }
        "aes.imc" => {
            let state = i32_lanes_to_bytes(get4i(need1(args)?)?);
            Ok(Value::Vec4i(bytes_to_i32_lanes(inv_mix_columns(&state))))
        }
        "sse4.crc32_u64" => {
            let (a, b) = need2(args)?;
            Ok(Value::I64(crc32c_u64(get_i64(a)?, get_i64(b)?)))
        }
        other => Err(SimdError::Unsupported(format!(
            "SIMD-операция `{other}` не моделируется"
        ))),
    }
}
