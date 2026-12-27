//! Cross-platform safe read-only memory inspection, PE64 bounds parsing, and wildcard AOB scanning.

use crate::host::RuntimeHost;
use core::cell::RefCell;
use core::mem::size_of;
use std::time::Instant;

const MRU_REGION_SLOTS: usize = 64;
const REGION_CACHE_SLOTS: usize = 2048;
const REGION_CACHE_MASK: usize = REGION_CACHE_SLOTS - 1;
const NEG_CACHE_SLOTS: usize = 64;
const NEG_CACHE_MASK: usize = NEG_CACHE_SLOTS - 1;
const LARGE_REGION_BYTES: usize = 256 * 1024;
const LARGE_REGION_TTL_MS: u64 = 300_000;
const SMALL_REGION_TTL_MS: u64 = 30_000;
const NEG_CACHE_TTL_MS: u64 = 2_000;
const CLOCK_REFRESH_OPS: u32 = 1024;
pub const MIN_USER_ADDR: usize = 0x1_0000;
pub const MAX_USER_ADDR: usize = 0x7FFF_FFFF_0000;
const MAX_NEG_SCAN_PAGES: usize = 64;
const TEXT_READ_CHUNK: usize = 1024 * 1024;
const MAX_TEXT_SECTION_BYTES: usize = 512 * 1024 * 1024;

#[inline]
pub const fn is_valid_user_ptr(addr: usize) -> bool {
    addr >= MIN_USER_ADDR && addr < MAX_USER_ADDR
}

#[derive(Clone, Copy, Default)]
struct CachedRegion {
    base: usize,
    limit: usize,
    expires_ms: u64,
}

#[derive(Clone, Copy, Default)]
struct NegPage {
    page: usize,
    expires_ms: u64,
}

/// 2048-slot 4-way set-associative readable-region cache with 64-entry MRU and negative page cache.
pub struct ReadableRegionCache {
    epoch: Instant,
    now_ms: u64,
    ops_since_clock: u32,
    mru: [CachedRegion; MRU_REGION_SLOTS],
    mru_next: usize,
    entries: [CachedRegion; REGION_CACHE_SLOTS],
    neg_pages: [NegPage; NEG_CACHE_SLOTS],
    vq_calls: u64,
    vq_total_us: u64,
    vq_max_us: u64,
}

impl Default for ReadableRegionCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadableRegionCache {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            now_ms: 0,
            ops_since_clock: 0,
            mru: [CachedRegion::default(); MRU_REGION_SLOTS],
            mru_next: 0,
            entries: [CachedRegion::default(); REGION_CACHE_SLOTS],
            neg_pages: [NegPage::default(); NEG_CACHE_SLOTS],
            vq_calls: 0,
            vq_total_us: 0,
            vq_max_us: 0,
        }
    }

    #[inline]
    pub fn refresh_clock(&mut self) -> u64 {
        self.now_ms = self.epoch.elapsed().as_millis() as u64;
        self.ops_since_clock = 0;
        self.now_ms
    }

    #[inline]
    fn current_ms(&mut self) -> u64 {
        self.ops_since_clock = self.ops_since_clock.wrapping_add(1);
        if self.ops_since_clock >= CLOCK_REFRESH_OPS {
            self.refresh_clock()
        } else {
            self.now_ms
        }
    }

    #[inline]
    fn slot_idx(addr: usize) -> usize {
        ((addr >> 16) ^ (addr >> 24) ^ (addr >> 32)) & REGION_CACHE_MASK
    }

    #[inline]
    fn neg_idx(page: usize) -> usize {
        ((page >> 12) ^ (page >> 20)) & NEG_CACHE_MASK
    }

    #[inline]
    fn lookup(&mut self, addr: usize, end: usize) -> Option<bool> {
        let now = self.current_ms();
        for entry in &self.mru {
            if entry.base != 0 && addr >= entry.base && end <= entry.limit && now < entry.expires_ms
            {
                return Some(true);
            }
        }
        let idx = Self::slot_idx(addr);
        for probe in 0..4 {
            let entry = self.entries[(idx + probe) & REGION_CACHE_MASK];
            if entry.base != 0 && addr >= entry.base && end <= entry.limit && now < entry.expires_ms
            {
                return Some(true);
            }
        }
        let first_page = addr & !0xFFF;
        let last_page = (end - 1) & !0xFFF;
        let page_count = ((last_page - first_page) >> 12) + 1;
        if page_count <= MAX_NEG_SCAN_PAGES {
            let mut page = first_page;
            loop {
                let neg = self.neg_pages[Self::neg_idx(page)];
                if neg.page == page && now < neg.expires_ms {
                    return Some(false);
                }
                if page == last_page {
                    break;
                }
                page += 0x1000;
            }
        } else {
            let neg = self.neg_pages[Self::neg_idx(first_page)];
            if neg.page == first_page && now < neg.expires_ms {
                return Some(false);
            }
        }
        None
    }

    #[inline]
    fn insert_positive(&mut self, addr: usize, base: usize, limit: usize) {
        if base == 0 || limit <= base {
            return;
        }
        let now = self.refresh_clock();
        let ttl = if limit - base >= LARGE_REGION_BYTES {
            LARGE_REGION_TTL_MS
        } else {
            SMALL_REGION_TTL_MS
        };
        let rec = CachedRegion {
            base,
            limit,
            expires_ms: now.saturating_add(ttl),
        };
        let idx = Self::slot_idx(addr);
        let mut target = idx;
        for probe in 0..4 {
            let slot = (idx + probe) & REGION_CACHE_MASK;
            let cur = self.entries[slot];
            if cur.base == 0 || cur.base == base || now >= cur.expires_ms {
                target = slot;
                break;
            }
        }
        self.entries[target] = rec;
        for entry in &mut self.mru {
            if entry.base == base && entry.limit == limit {
                entry.expires_ms = rec.expires_ms;
                return;
            }
        }
        self.mru[self.mru_next] = rec;
        self.mru_next = (self.mru_next + 1) % MRU_REGION_SLOTS;
    }

    #[inline]
    fn insert_negative(&mut self, addr: usize) {
        let now = self.refresh_clock();
        let page = addr & !0xFFF;
        self.neg_pages[Self::neg_idx(page)] = NegPage {
            page,
            expires_ms: now.saturating_add(NEG_CACHE_TTL_MS),
        };
    }

    #[inline]
    fn record_vq(&mut self, elapsed_us: u64) {
        self.vq_calls += 1;
        self.vq_total_us += elapsed_us;
        if elapsed_us > self.vq_max_us {
            self.vq_max_us = elapsed_us;
        }
    }

    pub fn take_stats(&mut self) -> (u64, u64, u64) {
        let stats = (self.vq_calls, self.vq_total_us, self.vq_max_us);
        self.vq_calls = 0;
        self.vq_total_us = 0;
        self.vq_max_us = 0;
        stats
    }

    pub fn clear(&mut self) {
        self.mru = [CachedRegion::default(); MRU_REGION_SLOTS];
        self.mru_next = 0;
        self.entries = [CachedRegion::default(); REGION_CACHE_SLOTS];
        self.neg_pages = [NegPage::default(); NEG_CACHE_SLOTS];
    }

    pub fn invalidate(&mut self, addr: usize, len: usize) {
        let Some(end) = addr.checked_add(len.max(1)) else {
            return;
        };
        for entry in &mut self.mru {
            if entry.base != 0 && entry.base < end && addr < entry.limit {
                *entry = CachedRegion::default();
            }
        }
        let first_chunk = addr >> 16;
        let last_chunk = (end - 1) >> 16;
        let chunk_count = (last_chunk - first_chunk) + 1;
        if chunk_count >= REGION_CACHE_SLOTS {
            self.entries = [CachedRegion::default(); REGION_CACHE_SLOTS];
            return;
        }
        for chunk in first_chunk..=last_chunk {
            let idx = Self::slot_idx(chunk << 16);
            for probe in 0..4 {
                let slot = (idx + probe) & REGION_CACHE_MASK;
                let entry = &mut self.entries[slot];
                if entry.base != 0 && entry.base < end && addr < entry.limit {
                    *entry = CachedRegion::default();
                }
            }
        }
    }

    pub fn is_readable(&mut self, host: &dyn RuntimeHost, addr: usize, len: usize) -> bool {
        if !(MIN_USER_ADDR..MAX_USER_ADDR).contains(&addr) || len == 0 {
            return false;
        }
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        if end > MAX_USER_ADDR {
            return false;
        }

        if let Some(hit) = self.lookup(addr, end) {
            return hit;
        }

        let mut cur = addr;
        while cur < end {
            let t0 = Instant::now();
            let region = host.query_readable_region(cur);
            let elapsed_us = t0.elapsed().as_micros() as u64;
            self.record_vq(elapsed_us);

            let Some((region_base, region_end)) = region else {
                self.insert_negative(cur);
                return false;
            };
            if region_end <= cur || region_base > cur {
                self.insert_negative(cur);
                return false;
            }
            self.insert_positive(cur, region_base, region_end);
            cur = region_end;
        }
        true
    }
}

thread_local! {
    static REGION_CACHE: RefCell<ReadableRegionCache> = RefCell::new(ReadableRegionCache::new());
}

/// Update the thread-local cache timestamp once per frame so hot `is_readable` calls avoid `Instant::now()`.
pub fn begin_frame() {
    REGION_CACHE.with(|c| {
        c.borrow_mut().refresh_clock();
    });
}

/// Clear the thread-local region cache (useful in tests switching between mock hosts).
pub fn clear_region_cache() {
    REGION_CACHE.with(|c| {
        c.borrow_mut().clear();
    });
}

/// Read and reset the thread-local region-query counter for profiling.
pub fn take_virtual_query_count() -> u64 {
    take_virtual_query_stats().0
}

/// Read and reset `(calls, total_us, max_us)` for region queries on this thread.
pub fn take_virtual_query_stats() -> (u64, u64, u64) {
    REGION_CACHE.with(|c| c.borrow_mut().take_stats())
}

/// Check whether `[addr, addr + len)` is committed and readable according to `host`,
/// accelerated by the thread-local 2048-slot 4-way region cache.
pub fn is_readable(host: &dyn RuntimeHost, addr: usize, len: usize) -> bool {
    REGION_CACHE.with(|c| c.borrow_mut().is_readable(host, addr, len))
}

/// Invalidate cached readable regions overlapping `[addr, addr + len)` after a failed read.
pub fn invalidate_region(addr: usize, len: usize) {
    REGION_CACHE.with(|c| {
        c.borrow_mut().invalidate(addr, len);
    });
}

/// Safely copy a `Copy` value from `addr` after region validation.
pub fn read_copy<T: Copy>(host: &dyn RuntimeHost, addr: usize) -> Option<T> {
    let len = size_of::<T>();
    if !is_readable(host, addr, len) {
        return None;
    }
    let mut val = core::mem::MaybeUninit::<T>::uninit();
    let dst = unsafe { core::slice::from_raw_parts_mut(val.as_mut_ptr().cast::<u8>(), len) };
    if unsafe { host.read_bytes_raw(addr, dst) } {
        Some(unsafe { val.assume_init() })
    } else {
        invalidate_region(addr, len);
        None
    }
}

/// Safely read a pointer-sized integer from `addr`.
#[inline]
pub fn read_ptr(host: &dyn RuntimeHost, addr: usize) -> Option<usize> {
    read_copy::<usize>(host, addr)
}

/// Safely copy bytes from `addr` into `buf`.
pub fn read_bytes(host: &dyn RuntimeHost, addr: usize, buf: &mut [u8]) -> bool {
    if buf.is_empty() {
        return true;
    }
    if !is_readable(host, addr, buf.len()) {
        return false;
    }
    if unsafe { host.read_bytes_raw(addr, buf) } {
        true
    } else {
        invalidate_region(addr, buf.len());
        false
    }
}

/// Safely read a NUL-terminated C string up to `max_len` bytes using page-safe chunked reads.
pub fn read_cstr(host: &dyn RuntimeHost, addr: usize, max_len: usize) -> Option<String> {
    if !is_valid_user_ptr(addr) || max_len == 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(max_len.min(256));
    let mut chunk = [0u8; 64];
    let mut offset = 0usize;
    while offset < max_len {
        let cur = addr.checked_add(offset)?;
        let page_rem = 0x1000 - (cur & 0xFFF);
        let to_read = (max_len - offset).min(chunk.len()).min(page_rem);
        if !read_bytes(host, cur, &mut chunk[..to_read]) {
            return None;
        }
        if let Some(nul) = chunk[..to_read].iter().position(|&b| b == 0) {
            bytes.extend_from_slice(&chunk[..nul]);
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        bytes.extend_from_slice(&chunk[..to_read]);
        offset += to_read;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Parsed PE64 image and `.text` section bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeImageBounds {
    pub image_base: usize,
    pub image_size: usize,
    pub text_start: usize,
    pub text_size: usize,
}

impl PeImageBounds {
    /// Parse PE32+ headers from a mapped module base address via `host`.
    pub fn from_base(host: &dyn RuntimeHost, base: usize) -> Option<Self> {
        let dos_magic = read_copy::<u16>(host, base)?;
        if dos_magic != 0x5A4D {
            return None;
        }
        let e_lfanew = read_copy::<i32>(host, base.checked_add(0x3C)?)?;
        if e_lfanew <= 0 {
            return None;
        }
        let nt = base.checked_add(e_lfanew as usize)?;
        let nt_sig = read_copy::<u32>(host, nt)?;
        if nt_sig != 0x0000_4550 {
            return None;
        }

        let num_sections = read_copy::<u16>(host, nt.checked_add(6)?)? as usize;
        let opt_size = read_copy::<u16>(host, nt.checked_add(20)?)? as usize;
        let opt_header = nt.checked_add(24)?;
        let opt_magic = read_copy::<u16>(host, opt_header)?;
        if opt_magic != 0x020B {
            return None;
        }
        let image_size = read_copy::<u32>(host, opt_header.checked_add(56)?)? as usize;
        let sec_table = opt_header.checked_add(opt_size)?;

        let mut text_section = None;
        for i in 0..num_sections {
            let sec = sec_table.checked_add(i.checked_mul(40)?)?;
            let mut name = [0u8; 8];
            if !read_bytes(host, sec, &mut name) {
                break;
            }
            if name == *b".text\0\0\0" {
                let vsize = read_copy::<u32>(host, sec.checked_add(8)?)? as usize;
                let rva = read_copy::<u32>(host, sec.checked_add(12)?)? as usize;
                if vsize == 0 || rva.checked_add(vsize).is_none_or(|end| end > image_size) {
                    return None;
                }
                text_section = Some((base.checked_add(rva)?, vsize));
                break;
            }
        }
        let (text_start, text_size) = text_section?;

        Some(Self {
            image_base: base,
            image_size,
            text_start,
            text_size,
        })
    }

    /// Read the `.text` section into a buffer in bounded chunks through `host`.
    pub fn read_text(&self, host: &dyn RuntimeHost) -> Option<Vec<u8>> {
        if self.text_size == 0 || self.text_size > MAX_TEXT_SECTION_BYTES {
            return None;
        }
        let mut buf = Vec::new();
        buf.try_reserve_exact(self.text_size).ok()?;
        buf.resize(self.text_size, 0);
        let mut offset = 0usize;
        while offset < self.text_size {
            let len = (self.text_size - offset).min(TEXT_READ_CHUNK);
            let addr = self.text_start.checked_add(offset)?;
            if !read_bytes(host, addr, &mut buf[offset..offset + len]) {
                return None;
            }
            offset += len;
        }
        Some(buf)
    }

    /// Return a byte slice over `.text` if the entire section is readable in the current address space.
    ///
    /// # Safety
    /// Caller must ensure the target module remains mapped for `'a`.
    pub unsafe fn text_slice<'a>(&self, host: &dyn RuntimeHost) -> Option<&'a [u8]> {
        if !is_readable(host, self.text_start, self.text_size) {
            return None;
        }
        Some(core::slice::from_raw_parts(
            self.text_start as *const u8,
            self.text_size,
        ))
    }
}

/// Parse an IDA-style wildcard pattern like `"48 8B 05 ? ? ? ?"`.
pub fn parse_pattern(pattern: &str) -> Option<Vec<Option<u8>>> {
    let mut out = Vec::new();
    for tok in pattern.split_whitespace() {
        if tok == "?" || tok == "??" {
            out.push(None);
        } else {
            let byte = u8::from_str_radix(tok, 16).ok()?;
            out.push(Some(byte));
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Find the first offset in `haystack` matching `pattern` (e.g. `"48 8B 05 ? ? ? ?"`).
pub fn find_pattern(haystack: &[u8], pattern: &str) -> Option<usize> {
    let pat = parse_pattern(pattern)?;
    if pat.len() > haystack.len() {
        return None;
    }
    haystack.windows(pat.len()).position(|w| {
        w.iter()
            .zip(pat.iter())
            .all(|(&b, &p)| p.is_none_or(|v| b == v))
    })
}

/// Resolve an x86-64 RIP-relative `rel32` displacement.
///
/// `target = instr_addr + instr_len + *(i32*)(instr_addr + disp_offset)`
#[inline]
pub fn resolve_rip_rel32(
    host: &dyn RuntimeHost,
    instr_addr: usize,
    disp_offset: usize,
    instr_len: usize,
) -> Option<usize> {
    let disp = read_copy::<i32>(host, instr_addr.checked_add(disp_offset)?)?;
    let next_ip = instr_addr.checked_add(instr_len)?;
    next_ip.checked_add_signed(disp as isize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::mock::LocalTestHost;

    #[test]
    fn null_and_invalid_memory_never_crash() {
        let host = LocalTestHost::default();
        assert!(!is_readable(&host, 0, 4));
        assert!(!is_readable(&host, 0x1000, 4));
        assert!(!is_readable(&host, 0xFFFF_8000_0000_0000, 8));
        assert!(!is_readable(&host, MAX_USER_ADDR - 4, 8));
        assert!(read_copy::<u64>(&host, 0).is_none());
        assert!(read_ptr(&host, 0).is_none());
        assert!(read_cstr(&host, 0, 32).is_none());
    }

    #[test]
    fn local_memory_and_cstr_read() {
        let host = LocalTestHost::default();
        let val: u64 = 0xDEAD_BEEF_CAFE_BABE;
        let addr = &val as *const u64 as usize;
        assert!(is_readable(&host, addr, size_of::<u64>()));
        assert_eq!(read_copy::<u64>(&host, addr), Some(val));

        let s = b"LeonidaSub\0";
        assert_eq!(
            read_cstr(&host, s.as_ptr() as usize, 32).as_deref(),
            Some("LeonidaSub")
        );
    }

    #[test]
    fn pattern_matching_and_rip_rel32() {
        let host = LocalTestHost::default();
        let buf = [0x90u8, 0x48, 0x8B, 0x05, 0x10, 0x00, 0x00, 0x00, 0xC3];
        let off = find_pattern(&buf, "48 8B 05 ? ? ? ?").expect("pattern match");
        assert_eq!(off, 1);

        let instr_addr = buf.as_ptr() as usize + off;
        let resolved = resolve_rip_rel32(&host, instr_addr, 3, 7).expect("rip rel32");
        assert_eq!(resolved, instr_addr + 7 + 0x10);
    }

    #[test]
    fn region_cache_eliminates_repeated_queries() {
        let host = LocalTestHost::default();
        let val: u64 = 0x1234_5678_9ABC_DEF0;
        let addr = &val as *const u64 as usize;
        clear_region_cache();
        begin_frame();
        let _ = take_virtual_query_stats();

        assert!(is_readable(&host, addr, size_of::<u64>()));
        let (first_calls, _, _) = take_virtual_query_stats();
        assert_eq!(first_calls, 1);

        for _ in 0..100 {
            assert!(is_readable(&host, addr, size_of::<u64>()));
        }
        let (cached_calls, _, _) = take_virtual_query_stats();
        assert_eq!(cached_calls, 0);
    }

    #[test]
    fn pe_bounds_matches_exact_text_section_and_rejects_missing_text() {
        let host = LocalTestHost::default();
        let mut img = vec![0u8; 0x400];
        img[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes());
        img[0x3C..0x40].copy_from_slice(&0x80i32.to_le_bytes());
        let nt = 0x80;
        img[nt..nt + 4].copy_from_slice(&0x0000_4550u32.to_le_bytes());
        img[nt + 6..nt + 8].copy_from_slice(&2u16.to_le_bytes()); // 2 sections
        img[nt + 20..nt + 22].copy_from_slice(&0xF0u16.to_le_bytes());
        img[nt + 24..nt + 26].copy_from_slice(&0x020Bu16.to_le_bytes());
        img[nt + 24 + 56..nt + 24 + 60].copy_from_slice(&0x400u32.to_le_bytes());

        let sec0 = nt + 24 + 0xF0;
        img[sec0..sec0 + 8].copy_from_slice(b".textbss");
        img[sec0 + 8..sec0 + 12].copy_from_slice(&0x40u32.to_le_bytes());
        img[sec0 + 12..sec0 + 16].copy_from_slice(&0x200u32.to_le_bytes());

        let sec1 = sec0 + 40;
        img[sec1..sec1 + 8].copy_from_slice(b".data\0\0\0");
        img[sec1 + 8..sec1 + 12].copy_from_slice(&0x40u32.to_le_bytes());
        img[sec1 + 12..sec1 + 16].copy_from_slice(&0x280u32.to_le_bytes());

        let base = img.as_ptr() as usize;
        // Must NOT match `.textbss` or fall back to whole image.
        assert!(PeImageBounds::from_base(&host, base).is_none());

        // Rename sec1 to exact `.text\0\0\0`.
        img[sec1..sec1 + 8].copy_from_slice(b".text\0\0\0");
        let bounds = PeImageBounds::from_base(&host, base).expect("exact .text");
        assert_eq!(bounds.text_start, base + 0x280);
        assert_eq!(bounds.text_size, 0x40);
        assert_eq!(bounds.read_text(&host).unwrap().len(), 0x40);
    }

    #[test]
    fn cross_page_negative_cache_and_read_failure_invalidation() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct ControlledHost {
            page0: usize,
            page1_readable: AtomicBool,
            read_ok: AtomicBool,
            queries: AtomicUsize,
        }

        impl RuntimeHost for ControlledHost {
            fn game_base(&self) -> usize {
                0
            }
            fn game_version(&self) -> u32 {
                0
            }
            fn query_readable_region(&self, addr: usize) -> Option<(usize, usize)> {
                self.queries.fetch_add(1, Ordering::Relaxed);
                let page = addr & !0xFFF;
                if page == self.page0
                    || (page == self.page0 + 0x1000 && self.page1_readable.load(Ordering::Relaxed))
                {
                    Some((page, page + 0x1000))
                } else {
                    None
                }
            }
            unsafe fn read_bytes_raw(&self, _addr: usize, dst: &mut [u8]) -> bool {
                if !self.read_ok.load(Ordering::Relaxed) {
                    return false;
                }
                dst.fill(0xAA);
                true
            }
            unsafe fn invoke_native(&self, _: u64, _: &[u64], _: &mut [u64]) -> usize {
                0
            }
            unsafe fn call_win64(&self, _: usize, _: &[u64]) -> Option<u64> {
                None
            }
        }

        let host = ControlledHost {
            page0: 0x0020_0000,
            page1_readable: AtomicBool::new(false),
            read_ok: AtomicBool::new(true),
            queries: AtomicUsize::new(0),
        };
        clear_region_cache();
        begin_frame();

        // Cross-page read fails on page 1 and caches page 1 negatively.
        assert!(!is_readable(&host, host.page0 + 0xFF0, 0x20));
        let q1 = host.queries.load(Ordering::Relaxed);
        assert!(!is_readable(&host, host.page0 + 0xFF0, 0x20));
        assert_eq!(host.queries.load(Ordering::Relaxed), q1);

        // Read failure invalidates positive cache for page 0 without poisoning it.
        assert!(is_readable(&host, host.page0, 8));
        let q_before = host.queries.load(Ordering::Relaxed);
        host.read_ok.store(false, Ordering::Relaxed);
        assert!(read_copy::<u64>(&host, host.page0).is_none());
        assert!(is_readable(&host, host.page0, 8));
        assert!(host.queries.load(Ordering::Relaxed) > q_before);
    }

    #[test]
    fn cross_page_invalidate_does_not_poison_readable_first_page() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct TwoPageHost {
            page1: usize,
            page2_readable: AtomicBool,
        }

        impl RuntimeHost for TwoPageHost {
            fn game_base(&self) -> usize {
                0
            }
            fn game_version(&self) -> u32 {
                0
            }
            fn query_readable_region(&self, addr: usize) -> Option<(usize, usize)> {
                let page = addr & !0xFFF;
                if page == self.page1
                    || (page == self.page1 + 0x1000 && self.page2_readable.load(Ordering::Relaxed))
                {
                    Some((page, page + 0x1000))
                } else {
                    None
                }
            }
            unsafe fn read_bytes_raw(&self, addr: usize, dst: &mut [u8]) -> bool {
                let end = addr + dst.len();
                let page2 = self.page1 + 0x1000;
                if end > page2 && !self.page2_readable.load(Ordering::Relaxed) {
                    return false;
                }
                dst.fill(0x55);
                true
            }
            unsafe fn invoke_native(&self, _: u64, _: &[u64], _: &mut [u64]) -> usize {
                0
            }
            unsafe fn call_win64(&self, _: usize, _: &[u64]) -> Option<u64> {
                None
            }
        }

        let host = TwoPageHost {
            page1: 0x0040_0000,
            page2_readable: AtomicBool::new(true),
        };
        clear_region_cache();
        begin_frame();

        // Warm positive cache for both pages, then unmap page 2.
        assert!(is_readable(&host, host.page1 + 0xFF0, 0x20));
        host.page2_readable.store(false, Ordering::Relaxed);

        // Cross-page read fails and calls invalidate on [page1 + 0xFF0, page1 + 0x1010).
        let mut buf = [0u8; 0x20];
        assert!(!read_bytes(&host, host.page1 + 0xFF0, &mut buf));

        // Reading page 1 alone must succeed immediately without a 2s negative-cache poison.
        assert!(is_readable(&host, host.page1, 8));
        assert_eq!(
            read_copy::<u64>(&host, host.page1),
            Some(0x5555_5555_5555_5555)
        );
        assert!(!is_readable(&host, host.page1 + 0xFF0, 0x20));
    }

    #[test]
    fn invalidate_clears_all_intermediate_64k_slots_and_huge_spans() {
        let mut cache = ReadableRegionCache::new();
        let base = 0x1000_0000usize;
        let span = 1024 * 1024; // 1 MiB = 16 x 64 KiB chunks

        for i in 0..16 {
            let chunk_base = base + i * 0x1_0000;
            cache.insert_positive(chunk_base, chunk_base, chunk_base + 0x1_0000);
        }
        // Verify middle chunk hits before invalidation.
        let mid = base + 8 * 0x1_0000;
        assert_eq!(cache.lookup(mid, mid + 0x100), Some(true));

        cache.invalidate(base, span);
        for i in 0..16 {
            let chunk_base = base + i * 0x1_0000;
            assert_eq!(cache.lookup(chunk_base, chunk_base + 0x100), None);
        }

        // Huge span exceeding REGION_CACHE_SLOTS clears the entire table.
        let other = 0x4000_0000usize;
        cache.insert_positive(other, other, other + 0x1_0000);
        cache.invalidate(base, REGION_CACHE_SLOTS * 0x1_0000);
        assert!(cache.entries.iter().all(|e| e.base == 0));
    }

    #[test]
    fn pe_bounds_rejects_oversized_text_vsize_without_oom() {
        let host = LocalTestHost::default();
        let mut img = vec![0u8; 0x400];
        img[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes());
        img[0x3C..0x40].copy_from_slice(&0x80i32.to_le_bytes());
        let nt = 0x80;
        img[nt..nt + 4].copy_from_slice(&0x0000_4550u32.to_le_bytes());
        img[nt + 6..nt + 8].copy_from_slice(&1u16.to_le_bytes());
        img[nt + 20..nt + 22].copy_from_slice(&0xF0u16.to_le_bytes());
        img[nt + 24..nt + 26].copy_from_slice(&0x020Bu16.to_le_bytes());

        // Malformed PE header claiming a 3 GiB image and 2 GiB .text virtual size.
        let huge_image_size = 0xC000_0000u32;
        let huge_vsize = 0x8000_0000u32;
        img[nt + 24 + 56..nt + 24 + 60].copy_from_slice(&huge_image_size.to_le_bytes());

        let sec0 = nt + 24 + 0xF0;
        img[sec0..sec0 + 8].copy_from_slice(b".text\0\0\0");
        img[sec0 + 8..sec0 + 12].copy_from_slice(&huge_vsize.to_le_bytes());
        img[sec0 + 12..sec0 + 16].copy_from_slice(&0x1000u32.to_le_bytes());

        let base = img.as_ptr() as usize;
        let bounds = PeImageBounds::from_base(&host, base).expect("header parses");
        assert_eq!(bounds.text_size, huge_vsize as usize);
        assert!(bounds.read_text(&host).is_none());
    }
}
