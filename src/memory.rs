//! Модель памяти эталонного интерпретатора (этап 39, уровень L3).
//!
//! Байтовое адресное пространство из непересекающихся регионов:
//! * `alloc_aligned` — статический буфер (`.bss`), нулевой при создании,
//!   привязан к МЕСТУ вызова в AST (повторное исполнение того же
//!   `alloc_aligned` возвращает тот же адрес и НЕ обнуляет буфер — как
//!   статическая память нативного кода);
//! * строковые литералы — read-only региона (`.rodata`) с завершающим NUL,
//!   интернируются по тексту.
//!
//! Доступ обязан целиком попадать в один регион: выход за границы —
//! `MemError::OutOfBounds` (без `--bounds-check` нативный код читал бы
//! соседнюю память; модель такие программы не определяет). Запись в
//! строковый литерал — `MemError::ReadOnly` (натив — SIGSEGV).

use std::collections::BTreeMap;

/// Ошибка модели памяти.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemError {
    OutOfBounds,
    ReadOnly,
    BadAlloc,
}

struct Region {
    base: u64,
    bytes: Vec<u8>,
    read_only: bool,
}

/// Байтовая память модели.
pub struct Memory {
    regions: Vec<Region>,
    next_addr: u64,
    /// Адрес статического буфера по месту вызова `alloc_aligned` (ключ —
    /// адрес узла AST).
    alloc_by_site: BTreeMap<usize, u64>,
    /// Адрес строкового литерала (ключ — текст).
    strings: BTreeMap<String, u64>,
}

/// Максимальный объём моделируемой памяти (защита от огромных литералов).
const MAX_MEMORY: u64 = 256 * 1024 * 1024;
/// Начальный адрес (не 0, чтобы NULL-указатель не попадал в регион).
const BASE_ADDR: u64 = 0x1000_0000;

fn align_up(addr: u64, align: u64) -> Option<u64> {
    if align <= 1 {
        return Some(addr);
    }
    if !align.is_power_of_two() {
        return None;
    }
    let rem = addr % align;
    if rem == 0 {
        Some(addr)
    } else {
        addr.checked_add(align - rem)
    }
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            regions: Vec::new(),
            next_addr: BASE_ADDR,
            alloc_by_site: BTreeMap::new(),
            strings: BTreeMap::new(),
        }
    }
}

impl Memory {
    pub fn new() -> Self {
        Self::default()
    }

    fn place(&mut self, size: u64, align: u64, read_only: bool) -> Result<u64, MemError> {
        if size == 0 || align == 0 || size > MAX_MEMORY {
            return Err(MemError::BadAlloc);
        }
        let base = align_up(self.next_addr, align).ok_or(MemError::BadAlloc)?;
        let end = base.checked_add(size).ok_or(MemError::BadAlloc)?;
        if end > BASE_ADDR + MAX_MEMORY {
            return Err(MemError::BadAlloc);
        }
        self.regions.push(Region {
            base,
            bytes: vec![0u8; size as usize],
            read_only,
        });
        self.next_addr = end;
        Ok(base)
    }

    /// Выделить статический буфер `alloc_aligned` для данного места вызова.
    /// Повторный вызов с тем же `site` возвращает тот же адрес.
    pub fn alloc_aligned(&mut self, site: usize, size: u64, align: u64) -> Result<u64, MemError> {
        if let Some(&base) = self.alloc_by_site.get(&site) {
            return Ok(base);
        }
        let base = self.place(size, align, false)?;
        self.alloc_by_site.insert(site, base);
        Ok(base)
    }

    /// Интернировать строковый литерал (`.rodata` + завершающий NUL).
    pub fn intern_string(&mut self, text: &str) -> Result<u64, MemError> {
        if let Some(&base) = self.strings.get(text) {
            return Ok(base);
        }
        let base = self.place(text.len() as u64 + 1, 1, true)?;
        let region = self
            .regions
            .iter_mut()
            .find(|r| r.base == base)
            .ok_or(MemError::BadAlloc)?;
        region.bytes[..text.len()].copy_from_slice(text.as_bytes());
        self.strings.insert(text.to_string(), base);
        Ok(base)
    }

    fn region_of(&self, addr: u64, len: usize) -> Option<&Region> {
        let end = addr.checked_add(len as u64)?;
        self.regions
            .iter()
            .find(|r| addr >= r.base && end <= r.base + r.bytes.len() as u64)
    }

    fn region_of_mut(&mut self, addr: u64, len: usize) -> Option<&mut Region> {
        let end = addr.checked_add(len as u64)?;
        self.regions
            .iter_mut()
            .find(|r| addr >= r.base && end <= r.base + r.bytes.len() as u64)
    }

    /// Прочитать `len` байт по адресу `addr`.
    pub fn read(&self, addr: u64, len: usize) -> Result<Vec<u8>, MemError> {
        let region = self.region_of(addr, len).ok_or(MemError::OutOfBounds)?;
        let off = (addr - region.base) as usize;
        Ok(region.bytes[off..off + len].to_vec())
    }

    /// Записать байты по адресу `addr`.
    pub fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), MemError> {
        let len = data.len();
        let read_only = self
            .region_of(addr, len)
            .ok_or(MemError::OutOfBounds)?
            .read_only;
        if read_only {
            return Err(MemError::ReadOnly);
        }
        let region = self.region_of_mut(addr, len).ok_or(MemError::OutOfBounds)?;
        let off = (addr - region.base) as usize;
        region.bytes[off..off + len].copy_from_slice(data);
        Ok(())
    }

    /// Сколько регионов выделено (для диагностики/тестов).
    pub fn region_count(&self) -> usize {
        self.regions.len()
    }
}
