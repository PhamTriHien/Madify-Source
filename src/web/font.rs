use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Gdi::{AddFontMemResourceEx, RemoveFontMemResourceEx};

const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
const LF_FACESIZE_MAX: usize = 31;
const MAX_SFNT_TABLES: usize = 1024;

static NEXT_FONT_SEQ: AtomicU64 = AtomicU64::new(1);

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, buf: 0, bits: 0 }
    }

    fn ensure(&mut self, n: u32) -> Result<(), String> {
        while self.bits < n {
            if self.pos >= self.data.len() {
                return Err("unexpected end of deflate stream".into());
            }
            self.buf |= (self.data[self.pos] as u64) << self.bits;
            self.pos += 1;
            self.bits += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let val = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.bits -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop = self.bits & 7;
        self.buf >>= drop;
        self.bits -= drop;
    }

    fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>, String> {
        self.align_byte();
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            if self.bits >= 8 {
                out.push((self.buf & 0xFF) as u8);
                self.buf >>= 8;
                self.bits -= 8;
            } else {
                if self.pos >= self.data.len() {
                    return Err("unexpected end of uncompressed block".into());
                }
                out.push(self.data[self.pos]);
                self.pos += 1;
            }
        }
        Ok(out)
    }
}

struct HuffTable {
    max_bits: u32,
    counts: [u32; 16],
    symbols: Vec<u16>,
}

impl HuffTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u32; 16];
        let mut max_bits = 0u32;
        for &len in lengths {
            if len > 15 {
                return Err("huffman code length > 15".into());
            }
            if len > 0 {
                counts[len as usize] += 1;
                if (len as u32) > max_bits {
                    max_bits = len as u32;
                }
            }
        }
        if max_bits == 0 {
            return Ok(Self { max_bits: 0, counts, symbols: Vec::new() });
        }
        let mut left = 1i32;
        for c in &counts[1..=15] {
            left = (left << 1) - (*c as i32);
            if left < 0 {
                return Err("oversubscribed huffman tree".into());
            }
        }
        let mut offsets = [0usize; 16];
        for i in 1..15 {
            offsets[i + 1] = offsets[i] + counts[i] as usize;
        }
        let total: usize = counts[1..=15].iter().map(|&c| c as usize).sum();
        let mut symbols = vec![0u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let l = len as usize;
                symbols[offsets[l]] = sym as u16;
                offsets[l] += 1;
            }
        }
        Ok(Self { max_bits, counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, String> {
        if self.max_bits == 0 {
            return Err("empty huffman tree".into());
        }
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0usize;
        for len in 1..=15 {
            code |= br.read_bits(1)?;
            let count = self.counts[len];
            if code < first + count {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("invalid huffman symbol".into())
    }
}

fn fixed_lit_table() -> HuffTable {
    let mut lens = [0u8; 288];
    for l in &mut lens[0..=143] {
        *l = 8;
    }
    for l in &mut lens[144..=255] {
        *l = 9;
    }
    for l in &mut lens[256..=279] {
        *l = 7;
    }
    for l in &mut lens[280..=287] {
        *l = 8;
    }
    HuffTable::from_lengths(&lens).unwrap()
}

fn fixed_dist_table() -> HuffTable {
    let lens = [5u8; 32];
    HuffTable::from_lengths(&lens).unwrap()
}

const LEN_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn decode_dynamic_tables(br: &mut BitReader<'_>) -> Result<(HuffTable, HuffTable), String> {
    let hlit = br.read_bits(5)? as usize + 257;
    let hdist = br.read_bits(5)? as usize + 1;
    let hclen = br.read_bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err("invalid dynamic huffman header".into());
    }
    let mut cl_lens = [0u8; 19];
    for &idx in CL_ORDER.iter().take(hclen) {
        cl_lens[idx] = br.read_bits(3)? as u8;
    }
    let cl_table = HuffTable::from_lengths(&cl_lens)?;
    let total = hlit + hdist;
    let mut lens = vec![0u8; total];
    let mut i = 0usize;
    while i < total {
        let sym = cl_table.decode(br)? as usize;
        match sym {
            0..=15 => {
                lens[i] = sym as u8;
                i += 1;
            }
            16 => {
                if i == 0 {
                    return Err("repeat code at start of lengths".into());
                }
                let prev = lens[i - 1];
                let rep = br.read_bits(2)? as usize + 3;
                if i + rep > total {
                    return Err("repeat code overflows lengths".into());
                }
                for _ in 0..rep {
                    lens[i] = prev;
                    i += 1;
                }
            }
            17 => {
                let rep = br.read_bits(3)? as usize + 3;
                if i + rep > total {
                    return Err("zero repeat overflows lengths".into());
                }
                i += rep;
            }
            18 => {
                let rep = br.read_bits(7)? as usize + 11;
                if i + rep > total {
                    return Err("zero repeat overflows lengths".into());
                }
                i += rep;
            }
            _ => return Err("invalid code length symbol".into()),
        }
    }
    Ok((
        HuffTable::from_lengths(&lens[..hlit])?,
        HuffTable::from_lengths(&lens[hlit..])?,
    ))
}

pub fn inflate_deflate(data: &[u8]) -> Result<(Vec<u8>, usize), String> {
    let mut br = BitReader::new(data);
    let mut out = Vec::new();
    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let hdr = br.read_bytes(4)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if len as u16 != !nlen {
                    return Err("invalid uncompressed block length".into());
                }
                if out.len() + len > MAX_FONT_BYTES {
                    return Err("font exceeds max decompressed size".into());
                }
                let chunk = br.read_bytes(len)?;
                out.extend_from_slice(&chunk);
            }
            1 | 2 => {
                let (lit_tab, dist_tab) = if btype == 1 {
                    (fixed_lit_table(), fixed_dist_table())
                } else {
                    decode_dynamic_tables(&mut br)?
                };
                loop {
                    let sym = lit_tab.decode(&mut br)? as usize;
                    if sym < 256 {
                        if out.len() >= MAX_FONT_BYTES {
                            return Err("font exceeds max decompressed size".into());
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else if sym <= 285 {
                        let li = sym - 257;
                        let length = LEN_BASE[li] + br.read_bits(LEN_EXTRA[li])? as usize;
                        let di = dist_tab.decode(&mut br)? as usize;
                        if di >= 30 {
                            return Err("invalid distance code".into());
                        }
                        let dist = DIST_BASE[di] + br.read_bits(DIST_EXTRA[di])? as usize;
                        if dist == 0 || dist > out.len() {
                            return Err("invalid back-reference distance".into());
                        }
                        if out.len() + length > MAX_FONT_BYTES {
                            return Err("font exceeds max decompressed size".into());
                        }
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    } else {
                        return Err("invalid literal/length code".into());
                    }
                }
            }
            _ => return Err("reserved deflate block type".into()),
        }
        if bfinal == 1 {
            break;
        }
    }
    br.align_byte();
    let consumed = br.pos - (br.bits as usize / 8);
    Ok((out, consumed))
}

fn adler32(bytes: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in bytes {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

pub fn inflate_zlib(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("zlib stream too short".into());
    }
    let cmf = data[0];
    let flg = data[1];
    if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 {
        return Err("invalid zlib compression method".into());
    }
    if (((cmf as u16) << 8) | flg as u16) % 31 != 0 {
        return Err("invalid zlib header checksum".into());
    }
    if (flg & 0x20) != 0 {
        return Err("zlib preset dictionary unsupported".into());
    }
    let (out, consumed) = inflate_deflate(&data[2..])?;
    let trailer = 2 + consumed;
    if trailer + 4 <= data.len() {
        let expected = u32::from_be_bytes([
            data[trailer],
            data[trailer + 1],
            data[trailer + 2],
            data[trailer + 3],
        ]);
        if expected != adler32(&out) {
            return Err("zlib adler32 mismatch".into());
        }
    }
    Ok(out)
}

fn read_u16_be(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn read_u32_be(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn sfnt_search_params(num_tables: usize) -> (u16, u16, u16) {
    let mut entry_selector = 0usize;
    let mut pow2 = 1usize;
    while pow2.saturating_mul(2) <= num_tables {
        pow2 *= 2;
        entry_selector += 1;
    }
    let search_range = pow2.saturating_mul(16);
    let range_shift = num_tables.saturating_mul(16).saturating_sub(search_range);
    (
        search_range.min(u16::MAX as usize) as u16,
        entry_selector.min(u16::MAX as usize) as u16,
        range_shift.min(u16::MAX as usize) as u16,
    )
}

fn validate_sfnt(sfnt: &[u8]) -> Result<(), String> {
    if sfnt.len() < 12 {
        return Err("SFNT too short".into());
    }
    let max_sfnt = MAX_FONT_BYTES.min(u32::MAX as usize);
    if sfnt.len() > max_sfnt {
        return Err("SFNT exceeds maximum font size".into());
    }
    let num_tables = read_u16_be(sfnt, 4).unwrap() as usize;
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return Err("SFNT invalid table count".into());
    }
    let dir_end = 12usize
        .checked_add(num_tables.checked_mul(16).ok_or("SFNT overflow")?)
        .ok_or("SFNT overflow")?;
    if dir_end > sfnt.len() {
        return Err("SFNT directory truncated".into());
    }
    let mut cumulative = dir_end;
    if cumulative > max_sfnt {
        return Err("SFNT cumulative table size exceeds limit".into());
    }
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let off = read_u32_be(sfnt, rec + 8).unwrap() as usize;
        let len = read_u32_be(sfnt, rec + 12).unwrap() as usize;
        let end = off.checked_add(len).ok_or("SFNT table overflow")?;
        if end > sfnt.len() {
            return Err("SFNT table out of bounds".into());
        }
        let padded = len
            .checked_add(3)
            .map(|v| v & !3)
            .ok_or("SFNT table size overflow")?;
        cumulative = cumulative
            .checked_add(padded)
            .filter(|&n| n <= max_sfnt)
            .ok_or("SFNT cumulative table size exceeds limit")?;
    }
    Ok(())
}

fn decode_woff_via_dwrite(raw: &[u8]) -> Result<Vec<u8>, String> {
    let sfnt = crate::web::os_d2d::unpack_woff_to_sfnt(raw)?;
    if sfnt.len() > MAX_FONT_BYTES {
        return Err("unpacked SFNT exceeds limit".into());
    }
    if sfnt.len() < 4 || !matches!(&sfnt[..4], [0, 1, 0, 0] | b"OTTO" | b"true" | b"typ1") {
        return Err("unpacked SFNT has invalid signature".into());
    }
    validate_sfnt(&sfnt)?;
    Ok(sfnt)
}

pub fn decode_to_sfnt(raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.len() < 4 {
        return Err("font data too short".into());
    }
    let sig = &raw[..4];
    if sig == [0, 1, 0, 0] || sig == b"OTTO" || sig == b"true" {
        validate_sfnt(raw)?;
        return Ok(raw.to_vec());
    }
    if sig == b"wOF2" {
        return decode_woff_via_dwrite(raw);
    }
    if sig != b"wOFF" {
        return Err("unrecognized font format".into());
    }
    if raw.len() < 44 {
        return Err("WOFF header truncated".into());
    }
    let flavor = read_u32_be(raw, 4).unwrap();
    let num_tables = read_u16_be(raw, 12).unwrap() as usize;
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return Err("WOFF invalid table count".into());
    }
    let total_sfnt = read_u32_be(raw, 16).unwrap() as usize;
    if total_sfnt > MAX_FONT_BYTES {
        return Err("WOFF declares excessive SFNT size".into());
    }
    let dir_end = 44usize.checked_add(num_tables.saturating_mul(20)).ok_or("WOFF overflow")?;
    if dir_end > raw.len() {
        return Err("WOFF directory truncated".into());
    }

    let data_start = 12usize.saturating_add(num_tables.saturating_mul(16));
    let mut total_out_bytes = data_start;
    if total_out_bytes > MAX_FONT_BYTES {
        return Err("WOFF cumulative SFNT size exceeds limit".into());
    }
    let mut entries: Vec<([u8; 4], usize, usize, usize, u32)> = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let rec = 44 + i * 20;
        let tag = [raw[rec], raw[rec + 1], raw[rec + 2], raw[rec + 3]];
        let off = read_u32_be(raw, rec + 4).unwrap() as usize;
        let comp_len = read_u32_be(raw, rec + 8).unwrap() as usize;
        let orig_len = read_u32_be(raw, rec + 12).unwrap() as usize;
        let orig_checksum = read_u32_be(raw, rec + 16).unwrap();
        let comp_end = off.checked_add(comp_len).ok_or("WOFF table overflow")?;
        if comp_end > raw.len() || orig_len > MAX_FONT_BYTES {
            return Err("WOFF table out of bounds".into());
        }
        let padded = orig_len
            .checked_add(3)
            .map(|v| v & !3)
            .ok_or("WOFF table size overflow")?;
        total_out_bytes = total_out_bytes
            .checked_add(padded)
            .filter(|&n| n <= MAX_FONT_BYTES)
            .ok_or("WOFF cumulative SFNT size exceeds limit")?;
        entries.push((tag, off, comp_len, orig_len, orig_checksum));
    }

    let mut tables: Vec<([u8; 4], u32, Vec<u8>)> = Vec::with_capacity(num_tables);
    for (tag, off, comp_len, orig_len, orig_checksum) in entries {
        let slice = &raw[off..off + comp_len];
        let payload = if comp_len < orig_len {
            let dec = match inflate_zlib(slice) {
                Ok(dec) => dec,
                Err(e) if e.contains("max decompressed size") => return Err(e),
                Err(_) => return decode_woff_via_dwrite(raw),
            };
            if dec.len() != orig_len {
                return Err("WOFF table length mismatch".into());
            }
            dec
        } else {
            if comp_len != orig_len {
                return Err("WOFF uncompressed table size mismatch".into());
            }
            slice.to_vec()
        };
        tables.push((tag, orig_checksum, payload));
    }

    let (search_range, entry_selector, range_shift) = sfnt_search_params(num_tables);

    let mut out = Vec::with_capacity(total_out_bytes);
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(num_tables as u16).to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut cur_off = data_start;
    let mut record_offsets = Vec::with_capacity(num_tables);
    for (tag, checksum, payload) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&(cur_off as u32).to_be_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        let pad = (4 - (payload.len() % 4)) % 4;
        record_offsets.push(pad);
        cur_off += payload.len() + pad;
    }
    for ((_, _, payload), pad) in tables.into_iter().zip(record_offsets) {
        out.extend_from_slice(&payload);
        out.resize(out.len() + pad, 0);
    }
    validate_sfnt(&out)?;
    Ok(out)
}

pub fn parse_sfnt_family(sfnt: &[u8]) -> Option<String> {
    if sfnt.len() < 12 {
        return None;
    }
    let num_tables = read_u16_be(sfnt, 4)? as usize;
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return None;
    }
    let mut name_off = None;
    let mut name_len = 0usize;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if rec + 16 > sfnt.len() {
            return None;
        }
        if &sfnt[rec..rec + 4] == b"name" {
            name_off = Some(read_u32_be(sfnt, rec + 8)? as usize);
            name_len = read_u32_be(sfnt, rec + 12)? as usize;
            break;
        }
    }
    let start = name_off?;
    let end = start.checked_add(name_len)?;
    let tbl = sfnt.get(start..end)?;
    if tbl.len() < 6 {
        return None;
    }
    let count = read_u16_be(tbl, 2)? as usize;
    let str_base = read_u16_be(tbl, 4)? as usize;
    let mut best: Option<(u8, String)> = None;
    for i in 0..count {
        let rec = 6 + i * 12;
        if rec + 12 > tbl.len() {
            break;
        }
        let platform = read_u16_be(tbl, rec)?;
        let encoding = read_u16_be(tbl, rec + 2)?;
        let lang_id = read_u16_be(tbl, rec + 4)?;
        let name_id = read_u16_be(tbl, rec + 6)?;
        if name_id != 1 {
            continue;
        }
        let score = if platform == 3 && (encoding == 1 || encoding == 10) && lang_id == 0x0409 {
            4u8
        } else if platform == 0 {
            3u8
        } else if platform == 3 && (encoding == 1 || encoding == 10) {
            2u8
        } else if platform == 1 && encoding == 0 && lang_id == 0 {
            1u8
        } else {
            continue;
        };
        if best.as_ref().is_some_and(|(bs, _)| *bs >= score) {
            continue;
        }
        let len = read_u16_be(tbl, rec + 8)? as usize;
        let off = read_u16_be(tbl, rec + 10)? as usize;
        let s_start = str_base.checked_add(off)?;
        let s_end = s_start.checked_add(len)?;
        let bytes = tbl.get(s_start..s_end)?;
        let s = if platform == 1 {
            bytes
                .iter()
                .take(LF_FACESIZE_MAX)
                .map(|&b| b as char)
                .collect::<String>()
                .trim()
                .to_string()
        } else if bytes.len() >= 2 {
            let mut u16s = Vec::with_capacity(bytes.len() / 2);
            for chunk in bytes.chunks_exact(2) {
                u16s.push(u16::from_be_bytes([chunk[0], chunk[1]]));
            }
            if u16s.len() > LF_FACESIZE_MAX {
                u16s.truncate(LF_FACESIZE_MAX);
            }
            String::from_utf16_lossy(&u16s).trim().to_string()
        } else {
            String::new()
        };
        if !s.is_empty() {
            best = Some((score, s));
        }
    }
    best.map(|(_, s)| s)
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut chunks = data.chunks_exact(4);
    for c in &mut chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 4];
        tail[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(tail));
    }
    sum
}

fn build_windows_name_table(new_family: &str) -> Vec<u8> {
    let fam_bytes: Vec<u8> = new_family
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .collect();
    let reg_bytes: Vec<u8> = "Regular"
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .collect();
    let ver_bytes: Vec<u8> = "Version 1.0"
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .collect();
    let entries: [(u16, &[u8]); 6] = [
        (1, &fam_bytes),
        (2, &reg_bytes),
        (3, &fam_bytes),
        (4, &fam_bytes),
        (5, &ver_bytes),
        (6, &fam_bytes),
    ];
    let str_base = (6 + entries.len() * 12) as u16;
    let mut tbl = Vec::new();
    let mut strings = Vec::new();
    tbl.extend_from_slice(&0u16.to_be_bytes());
    tbl.extend_from_slice(&(entries.len() as u16).to_be_bytes());
    tbl.extend_from_slice(&str_base.to_be_bytes());
    for (name_id, data) in entries {
        tbl.extend_from_slice(&3u16.to_be_bytes());
        tbl.extend_from_slice(&1u16.to_be_bytes());
        tbl.extend_from_slice(&0x0409u16.to_be_bytes());
        tbl.extend_from_slice(&name_id.to_be_bytes());
        tbl.extend_from_slice(&(data.len() as u16).to_be_bytes());
        tbl.extend_from_slice(&(strings.len() as u16).to_be_bytes());
        strings.extend_from_slice(data);
    }
    tbl.extend_from_slice(&strings);
    tbl
}

fn rewrite_sfnt_family_name(sfnt: &[u8], new_family: &str) -> Option<Vec<u8>> {
    if new_family.is_empty() || new_family.encode_utf16().count() > LF_FACESIZE_MAX {
        return None;
    }
    let max_sfnt = MAX_FONT_BYTES.min(u32::MAX as usize);
    if sfnt.len() < 12 || sfnt.len() > max_sfnt {
        return None;
    }
    let sig = &sfnt[..4];
    if !matches!(sig, [0, 1, 0, 0] | b"OTTO" | b"true" | b"typ1") {
        return None;
    }
    let num_tables = read_u16_be(sfnt, 4)? as usize;
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return None;
    }
    let dir_end = 12usize.checked_add(num_tables.checked_mul(16)?)?;
    if dir_end > sfnt.len() {
        return None;
    }

    let new_name = build_windows_name_table(new_family);
    let new_name_padded = new_name.len().checked_add(3).map(|v| v & !3)?;
    let mut cumulative_in = dir_end;
    let mut cumulative_out = dir_end;
    if cumulative_in > max_sfnt || cumulative_out > max_sfnt {
        return None;
    }
    let mut has_name = false;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag: [u8; 4] = sfnt[rec..rec + 4].try_into().ok()?;
        let off = read_u32_be(sfnt, rec + 8)? as usize;
        let len = read_u32_be(sfnt, rec + 12)? as usize;
        let end = off.checked_add(len)?;
        if end > sfnt.len() {
            return None;
        }
        let in_padded = len.checked_add(3).map(|v| v & !3)?;
        cumulative_in = cumulative_in.checked_add(in_padded)?;
        if cumulative_in > max_sfnt {
            return None;
        }
        let out_padded = if &tag == b"name" {
            has_name = true;
            new_name_padded
        } else {
            in_padded
        };
        cumulative_out = cumulative_out.checked_add(out_padded)?;
        if cumulative_out > max_sfnt {
            return None;
        }
    }
    if !has_name {
        return None;
    }

    let mut tables: Vec<([u8; 4], u32, Vec<u8>)> = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag: [u8; 4] = sfnt[rec..rec + 4].try_into().ok()?;
        let orig_checksum = read_u32_be(sfnt, rec + 4)?;
        let off = read_u32_be(sfnt, rec + 8)? as usize;
        let len = read_u32_be(sfnt, rec + 12)? as usize;
        let end = off.checked_add(len)?;
        let payload = sfnt.get(off..end)?;
        if &tag == b"name" {
            let cs = sfnt_checksum(&new_name);
            tables.push((tag, cs, new_name.clone()));
        } else if &tag == b"head" && payload.len() >= 12 {
            let mut head = payload.to_vec();
            head[8..12].fill(0);
            let cs = sfnt_checksum(&head);
            tables.push((tag, cs, head));
        } else {
            tables.push((tag, orig_checksum, payload.to_vec()));
        }
    }
    tables.sort_by_key(|(tag, _, _)| *tag);

    let (search_range, entry_selector, range_shift) = sfnt_search_params(num_tables);

    let data_start = dir_end;
    let mut cur_off = data_start;
    let mut pads = Vec::with_capacity(num_tables);
    let mut head_off = None;
    for (tag, _, payload) in &tables {
        if tag == b"head" && payload.len() >= 12 {
            head_off = Some(cur_off);
        }
        let pad = (4 - (payload.len() % 4)) % 4;
        pads.push(pad);
        cur_off = cur_off.checked_add(payload.len())?.checked_add(pad)?;
    }
    if cur_off > max_sfnt {
        return None;
    }

    let mut out = Vec::with_capacity(cur_off);
    out.extend_from_slice(sig);
    out.extend_from_slice(&(num_tables as u16).to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut write_off = data_start;
    for ((tag, cs, payload), &pad) in tables.iter().zip(pads.iter()) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&cs.to_be_bytes());
        out.extend_from_slice(&(write_off as u32).to_be_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        write_off += payload.len() + pad;
    }
    for ((_, _, payload), pad) in tables.into_iter().zip(pads) {
        out.extend_from_slice(&payload);
        out.resize(out.len() + pad, 0);
    }
    if let Some(ho) = head_off {
        let whole_checksum = sfnt_checksum(&out);
        let adj = 0xB1B0_AFBAu32.wrapping_sub(whole_checksum);
        out[ho + 8..ho + 12].copy_from_slice(&adj.to_be_bytes());
    }
    validate_sfnt(&out).ok()?;
    Some(out)
}

struct RegisteredFace {
    weight: u16,
    italic: bool,
    unicode_range: Option<Vec<(u32, u32)>>,
    gdi_face: String,
}

fn parse_unicode_range(spec: &str) -> Option<Vec<(u32, u32)>> {
    let mut ranges = Vec::new();
    for tok in spec.split(',') {
        let t = tok.trim();
        let rest = t
            .strip_prefix("U+")
            .or_else(|| t.strip_prefix("u+"))
            .unwrap_or("");
        if rest.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = rest.split_once('-') {
            let end_clean = end_s
                .trim()
                .strip_prefix("U+")
                .or_else(|| end_s.trim().strip_prefix("u+"))
                .unwrap_or(end_s.trim());
            let Ok(lo) = u32::from_str_radix(start_s.trim(), 16) else {
                continue;
            };
            let Ok(hi) = u32::from_str_radix(end_clean, 16) else {
                continue;
            };
            if lo <= hi && lo <= 0x10_FFFF {
                ranges.push((lo, hi.min(0x10_FFFF)));
            }
        } else if rest.contains('?') {
            if rest.len() > 6 || !rest.bytes().all(|b| b.is_ascii_hexdigit() || b == b'?') {
                continue;
            }
            let lo_s = rest.replace('?', "0");
            let hi_s = rest.replace('?', "F");
            if let (Ok(lo), Ok(hi)) = (u32::from_str_radix(&lo_s, 16), u32::from_str_radix(&hi_s, 16)) {
                if lo <= hi && lo <= 0x10_FFFF {
                    ranges.push((lo, hi.min(0x10_FFFF)));
                }
            }
        } else if let Ok(cp) = u32::from_str_radix(rest, 16) {
            if cp <= 0x10_FFFF {
                ranges.push((cp, cp));
            }
        }
    }
    (!ranges.is_empty()).then_some(ranges)
}

fn range_contains(ranges: &[(u32, u32)], cp: u32) -> bool {
    ranges.iter().any(|&(lo, hi)| cp >= lo && cp <= hi)
}

fn sample_probe_chars(sample_text: &str) -> Vec<u32> {
    let mut non_ascii_alpha: Vec<u32> = sample_text
        .chars()
        .filter(|c| !c.is_ascii() && c.is_alphabetic())
        .map(|c| c as u32)
        .take(32)
        .collect();
    if !non_ascii_alpha.is_empty() {
        non_ascii_alpha.sort_unstable();
        non_ascii_alpha.dedup();
        return non_ascii_alpha;
    }
    let mut non_ascii: Vec<u32> = sample_text
        .chars()
        .filter(|c| !c.is_ascii())
        .map(|c| c as u32)
        .take(32)
        .collect();
    if !non_ascii.is_empty() {
        non_ascii.sort_unstable();
        non_ascii.dedup();
        return non_ascii;
    }
    if let Some(c) = sample_text.chars().find(|c| !c.is_whitespace()).or_else(|| sample_text.chars().next()) {
        return vec![c as u32];
    }
    Vec::new()
}

#[derive(Default)]
pub struct WebFontRegistry {
    handles: Vec<HANDLE>,
    faces: HashMap<String, Vec<RegisteredFace>>,
    #[allow(dead_code)]
    sfnt_blobs: Vec<Arc<[u8]>>,
    #[allow(dead_code)]
    generation: u64,
}

impl WebFontRegistry {
    fn insert_face(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        unicode_range: Option<&str>,
        gdi_face: String,
    ) {
        let key = family.trim().to_ascii_lowercase();
        let clamped_weight = weight.clamp(100, 900);
        let parsed_range = unicode_range.and_then(parse_unicode_range);
        let list = self.faces.entry(key).or_default();
        if let Some(existing) = list.iter_mut().find(|f| {
            f.weight == clamped_weight && f.italic == italic && f.unicode_range == parsed_range
        }) {
            existing.gdi_face = gdi_face;
        } else {
            list.push(RegisteredFace {
                weight: clamped_weight,
                italic,
                unicode_range: parsed_range,
                gdi_face,
            });
        }
    }

    pub fn register_ext(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        unicode_range: Option<&str>,
        raw: &[u8],
    ) -> Result<String, String> {
        let sfnt = decode_to_sfnt(raw)?;
        let orig_face = parse_sfnt_family(&sfnt)
            .ok_or_else(|| "font missing SFNT name table family".to_string())?;
        let seq = NEXT_FONT_SEQ.fetch_add(1, Ordering::Relaxed);
        let unique_face = format!("MDF_{:08X}", seq);
        let (font_bytes, gdi_face) = match rewrite_sfnt_family_name(&sfnt, &unique_face) {
            Some(rewritten) => (rewritten, unique_face),
            None => (sfnt, orig_face),
        };
        let mut num_fonts = 0u32;
        let handle = unsafe {
            AddFontMemResourceEx(
                font_bytes.as_ptr() as *const c_void,
                font_bytes.len() as u32,
                None,
                &mut num_fonts,
            )
        };
        if handle.is_invalid() || num_fonts == 0 {
            return Err("AddFontMemResourceEx rejected font data".into());
        }
        self.handles.push(handle);
        self.sfnt_blobs.push(Arc::<[u8]>::from(font_bytes.into_boxed_slice()));
        self.generation = self.generation.wrapping_add(1);
        self.insert_face(family, weight, italic, unicode_range, gdi_face.clone());
        Ok(gdi_face)
    }

    #[allow(dead_code)]
    pub fn sfnt_blobs(&self) -> (u64, &[Arc<[u8]>]) {
        (self.generation, &self.sfnt_blobs)
    }

    pub fn resolve_ext(
        &self,
        family: &str,
        weight: u16,
        italic: bool,
        sample_text: &str,
    ) -> Option<&str> {
        let key = family.trim().to_ascii_lowercase();
        let list = self.faces.get(&key)?;
        if list.is_empty() {
            return None;
        }
        let target_weight = weight.clamp(100, 900);
        let probes = sample_probe_chars(sample_text);
        list.iter()
            .min_by_key(|f| {
                let (range_tier, missed) = if probes.is_empty() {
                    (if f.unicode_range.is_none() { 0u8 } else { 1u8 }, 0usize)
                } else {
                    match &f.unicode_range {
                        Some(r) => {
                            let matched = probes.iter().filter(|&&cp| range_contains(r, cp)).count();
                            if matched > 0 {
                                (0u8, probes.len() - matched)
                            } else {
                                (2u8, probes.len())
                            }
                        }
                        None => (1u8, 0usize),
                    }
                };
                let italic_mismatch = u8::from(f.italic != italic);
                let weight_diff = f.weight.abs_diff(target_weight);
                (range_tier, missed, italic_mismatch, weight_diff)
            })
            .map(|f| f.gdi_face.as_str())
    }

    #[cfg(test)]
    pub fn resolve(&self, css_family: &str, bold: bool, italic: bool) -> Option<&str> {
        let weight = if bold { 700 } else { 400 };
        self.resolve_ext(css_family, weight, italic, "")
    }

    pub fn clear(&mut self) {
        for h in self.handles.drain(..) {
            unsafe {
                let _ = RemoveFontMemResourceEx(h);
            }
        }
        self.faces.clear();
        if !self.sfnt_blobs.is_empty() {
            self.sfnt_blobs.clear();
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

impl Drop for WebFontRegistry {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        out.push(0x01);
        let len = data.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(data);
        out.extend_from_slice(&adler32(data).to_be_bytes());
        out
    }

    fn build_name_table(family: &str) -> Vec<u8> {
        let utf16: Vec<u8> = family.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        let mut tbl = Vec::new();
        tbl.extend_from_slice(&0u16.to_be_bytes());
        tbl.extend_from_slice(&1u16.to_be_bytes());
        tbl.extend_from_slice(&18u16.to_be_bytes());
        tbl.extend_from_slice(&3u16.to_be_bytes());
        tbl.extend_from_slice(&1u16.to_be_bytes());
        tbl.extend_from_slice(&0x0409u16.to_be_bytes());
        tbl.extend_from_slice(&1u16.to_be_bytes());
        tbl.extend_from_slice(&(utf16.len() as u16).to_be_bytes());
        tbl.extend_from_slice(&0u16.to_be_bytes());
        tbl.extend_from_slice(&utf16);
        tbl
    }

    fn build_woff_from_table(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let comp = zlib_stored(payload);
        let use_comp = comp.len() < payload.len();
        let data = if use_comp { comp.as_slice() } else { payload };
        let mut woff = Vec::new();
        let sfnt_size = 12 + 16 + ((payload.len() + 3) & !3);
        woff.extend_from_slice(b"wOFF");
        woff.extend_from_slice(&[0, 1, 0, 0]);
        woff.extend_from_slice(&((44 + 20 + data.len()) as u32).to_be_bytes());
        woff.extend_from_slice(&1u16.to_be_bytes());
        woff.extend_from_slice(&0u16.to_be_bytes());
        woff.extend_from_slice(&(sfnt_size as u32).to_be_bytes());
        woff.extend_from_slice(&1u16.to_be_bytes());
        woff.extend_from_slice(&0u16.to_be_bytes());
        woff.extend_from_slice(&0u32.to_be_bytes());
        woff.extend_from_slice(&0u32.to_be_bytes());
        woff.extend_from_slice(&0u32.to_be_bytes());
        woff.extend_from_slice(&0u32.to_be_bytes());
        woff.extend_from_slice(&0u32.to_be_bytes());
        woff.extend_from_slice(tag);
        woff.extend_from_slice(&64u32.to_be_bytes());
        woff.extend_from_slice(&(data.len() as u32).to_be_bytes());
        woff.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        woff.extend_from_slice(&0u32.to_be_bytes());
        woff.extend_from_slice(data);
        woff
    }

    #[test]
    fn inflate_fixed_and_stored_deflate() {
        let fixed_hello: &[u8] = &[
            0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0x28, 0xcf, 0x2f, 0xca, 0x49, 0x01, 0x00,
        ];
        let (out, _) = inflate_deflate(fixed_hello).unwrap();
        assert_eq!(out, b"Hello world");

        let repeated = b"ABCDABCDABCDABCDABCDABCD";
        let z = zlib_stored(repeated);
        assert_eq!(inflate_zlib(&z).unwrap(), repeated);
    }

    #[test]
    fn inflate_dynamic_huffman() {
        let mut bits = 0u64;
        let mut nb = 0u32;
        let mut buf = Vec::new();
        let mut push = |val: u32, len: u32| {
            bits |= (val as u64) << nb;
            nb += len;
            while nb >= 8 {
                buf.push((bits & 0xff) as u8);
                bits >>= 8;
                nb -= 8;
            }
        };
        push(1, 1);
        push(2, 2);
        push(0, 5);
        push(0, 5);
        push(15, 4);
        let mut cl = [0u32; 19];
        cl[1] = 2;
        cl[2] = 2;
        cl[3] = 2;
        cl[17] = 2;
        for &c in &cl {
            push(c, 3);
        }
        let rev2 = |x: u32| ((x & 1) << 1) | ((x >> 1) & 1);
        push(rev2(3), 2);
        push(86, 7);
        push(rev2(1), 2);
        push(rev2(3), 2);
        push(127, 7);
        push(rev2(3), 2);
        push(9, 7);
        push(rev2(1), 2);
        push(rev2(0), 2);
        push(0, 1);
        push(0, 1);
        push(0, 1);
        push(1, 1);
        if nb > 0 {
            buf.push((bits & 0xff) as u8);
        }
        let (out, _) = inflate_deflate(&buf).unwrap();
        assert_eq!(out, b"aaa");
    }

    #[test]
    fn woff_to_sfnt_and_name_table_extraction() {
        let name_tbl = build_name_table("MadifyTestFont");
        let woff = build_woff_from_table(b"name", &name_tbl);
        let sfnt = decode_to_sfnt(&woff).unwrap();
        assert_eq!(&sfnt[..4], &[0, 1, 0, 0]);
        assert_eq!(parse_sfnt_family(&sfnt).as_deref(), Some("MadifyTestFont"));
        assert!(decode_to_sfnt(b"wOF21234").is_err());
    }

    #[test]
    fn name_table_prefers_windows_en_us_0409() {
        let records: &[(u16, u16, u16, Vec<u8>)] = &[
            (1, 0, 0, b"MacFace".to_vec()),
            (3, 1, 0x0411, "JpFace".encode_utf16().flat_map(|u| u.to_be_bytes()).collect()),
            (0, 3, 0, "UniFace".encode_utf16().flat_map(|u| u.to_be_bytes()).collect()),
            (3, 1, 0x0409, "EnUsFace".encode_utf16().flat_map(|u| u.to_be_bytes()).collect()),
        ];
        let build_sfnt = |recs: &[(u16, u16, u16, Vec<u8>)]| {
            let str_base = 6 + recs.len() * 12;
            let mut tbl = Vec::new();
            let mut strings = Vec::new();
            tbl.extend_from_slice(&0u16.to_be_bytes());
            tbl.extend_from_slice(&(recs.len() as u16).to_be_bytes());
            tbl.extend_from_slice(&(str_base as u16).to_be_bytes());
            for (plat, enc, lang, data) in recs {
                tbl.extend_from_slice(&plat.to_be_bytes());
                tbl.extend_from_slice(&enc.to_be_bytes());
                tbl.extend_from_slice(&lang.to_be_bytes());
                tbl.extend_from_slice(&1u16.to_be_bytes());
                tbl.extend_from_slice(&(data.len() as u16).to_be_bytes());
                tbl.extend_from_slice(&(strings.len() as u16).to_be_bytes());
                strings.extend_from_slice(data);
            }
            tbl.extend_from_slice(&strings);
            let mut sfnt = vec![0, 1, 0, 0, 0, 1, 0, 16, 0, 0, 0, 0];
            sfnt.extend_from_slice(b"name");
            sfnt.extend_from_slice(&0u32.to_be_bytes());
            sfnt.extend_from_slice(&28u32.to_be_bytes());
            sfnt.extend_from_slice(&(tbl.len() as u32).to_be_bytes());
            sfnt.extend_from_slice(&tbl);
            sfnt
        };
        assert_eq!(parse_sfnt_family(&build_sfnt(records)).as_deref(), Some("EnUsFace"));
        assert_eq!(parse_sfnt_family(&build_sfnt(&records[..3])).as_deref(), Some("UniFace"));
        assert_eq!(parse_sfnt_family(&build_sfnt(&records[..2])).as_deref(), Some("JpFace"));
        assert_eq!(parse_sfnt_family(&build_sfnt(&records[..1])).as_deref(), Some("MacFace"));
    }

    #[test]
    fn unicode_range_subsets_and_numeric_weights_do_not_overwrite() {
        assert_eq!(
            parse_unicode_range("U+0102-0103, U+1EA0-1EF9, U+20AB, U+04??"),
            Some(vec![(0x0102, 0x0103), (0x1EA0, 0x1EF9), (0x20AB, 0x20AB), (0x0400, 0x04FF)])
        );
        let mut reg = WebFontRegistry::default();
        let latin = Some("U+0000-00FF, U+2000-206F");
        let viet = Some("U+0102-0103, U+0110-0111, U+1EA0-1EF9");
        let cyr = Some("U+0400-04FF");
        reg.insert_face("Inter", 300, false, latin, "Inter Light Latin".into());
        reg.insert_face("Inter", 400, false, latin, "Inter Regular Latin".into());
        reg.insert_face("Inter", 500, false, latin, "Inter Medium Latin".into());
        reg.insert_face("Inter", 700, false, latin, "Inter Bold Latin".into());
        reg.insert_face("Inter", 400, true, latin, "Inter Italic Latin".into());
        reg.insert_face("Inter", 400, false, viet, "Inter Regular Viet".into());
        reg.insert_face("Inter", 700, false, viet, "Inter Bold Viet".into());
        reg.insert_face("Inter", 400, false, cyr, "Inter Regular Cyr".into());

        assert_eq!(reg.faces.get("inter").map(Vec::len), Some(8));
        assert_eq!(reg.resolve_ext("Inter", 300, false, "Hello"), Some("Inter Light Latin"));
        assert_eq!(reg.resolve_ext("Inter", 400, false, "Hello"), Some("Inter Regular Latin"));
        assert_eq!(reg.resolve_ext("Inter", 500, false, "Hello"), Some("Inter Medium Latin"));
        assert_eq!(reg.resolve_ext("Inter", 700, false, "Hello"), Some("Inter Bold Latin"));
        assert_eq!(reg.resolve_ext("Inter", 600, false, "Hello"), Some("Inter Medium Latin"));
        assert_eq!(reg.resolve_ext("Inter", 400, true, "Hello"), Some("Inter Italic Latin"));
        assert_eq!(reg.resolve_ext("Inter", 400, false, "Tiếng Việt"), Some("Inter Regular Viet"));
        assert_eq!(reg.resolve_ext("Inter", 400, false, "Hello — Tiếng Việt"), Some("Inter Regular Viet"));
        assert_eq!(reg.resolve_ext("Inter", 700, false, "Tiếng Việt"), Some("Inter Bold Viet"));
        assert_eq!(reg.resolve_ext("Inter", 400, false, "Привет"), Some("Inter Regular Cyr"));
        assert_eq!(reg.resolve("Inter", true, false), Some("Inter Bold Latin"));

        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let fonts_dir = std::path::Path::new(&root).join("Fonts");
        if let (Ok(a), Ok(b)) = (
            std::fs::read(fonts_dir.join("arial.ttf")),
            std::fs::read(fonts_dir.join("tahoma.ttf")),
        ) {
            let mut live = WebFontRegistry::default();
            let fa = live.register_ext("TestDual", 400, false, latin, &a).unwrap();
            let fb = live.register_ext("TestDual", 400, false, viet, &b).unwrap();
            assert_eq!(live.resolve_ext("TestDual", 400, false, "Hello"), Some(fa.as_str()));
            assert_eq!(live.resolve_ext("TestDual", 400, false, "Tiếng Việt"), Some(fb.as_str()));
        }
    }

    #[test]
    fn rewrite_sfnt_family_name_produces_unique_gdi_faces_and_valid_checksums() {
        let head_tbl = vec![0u8; 54];
        let name_tbl = build_name_table("Roboto");
        let extra_tbl = b"EXTRA_TABLE_DATA_123".to_vec();
        let mut sfnt = vec![0, 1, 0, 0, 0, 3, 0, 32, 0, 1, 0, 16];
        let data_start = 12 + 3 * 16;
        let head_pad = (4 - (head_tbl.len() % 4)) % 4;
        let name_pad = (4 - (name_tbl.len() % 4)) % 4;
        let head_off = data_start;
        let name_off = head_off + head_tbl.len() + head_pad;
        let extra_off = name_off + name_tbl.len() + name_pad;
        for (tag, cs, off, len) in [
            (b"head", sfnt_checksum(&head_tbl), head_off, head_tbl.len()),
            (b"name", sfnt_checksum(&name_tbl), name_off, name_tbl.len()),
            (b"post", sfnt_checksum(&extra_tbl), extra_off, extra_tbl.len()),
        ] {
            sfnt.extend_from_slice(tag);
            sfnt.extend_from_slice(&cs.to_be_bytes());
            sfnt.extend_from_slice(&(off as u32).to_be_bytes());
            sfnt.extend_from_slice(&(len as u32).to_be_bytes());
        }
        sfnt.extend_from_slice(&head_tbl);
        sfnt.resize(sfnt.len() + head_pad, 0);
        sfnt.extend_from_slice(&name_tbl);
        sfnt.resize(sfnt.len() + name_pad, 0);
        sfnt.extend_from_slice(&extra_tbl);

        let copy_a = rewrite_sfnt_family_name(&sfnt, "MDF_000000A1").expect("rewrite A");
        let copy_b = rewrite_sfnt_family_name(&sfnt, "MDF_000000B2").expect("rewrite B");
        assert_eq!(parse_sfnt_family(&copy_a).as_deref(), Some("MDF_000000A1"));
        assert_eq!(parse_sfnt_family(&copy_b).as_deref(), Some("MDF_000000B2"));
        assert_ne!(parse_sfnt_family(&copy_a), parse_sfnt_family(&copy_b));
        assert_eq!(sfnt_checksum(&copy_a), 0xB1B0_AFBA);
        assert_eq!(sfnt_checksum(&copy_b), 0xB1B0_AFBA);

        let num_tables = read_u16_be(&copy_a, 4).unwrap() as usize;
        let mut saw_post = false;
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            let tag = &copy_a[rec..rec + 4];
            let cs = read_u32_be(&copy_a, rec + 4).unwrap();
            let off = read_u32_be(&copy_a, rec + 8).unwrap() as usize;
            let len = read_u32_be(&copy_a, rec + 12).unwrap() as usize;
            if tag == b"name" {
                assert_eq!(cs, sfnt_checksum(&copy_a[off..off + len]));
            } else if tag == b"post" {
                assert_eq!(&copy_a[off..off + len], extra_tbl.as_slice());
                saw_post = true;
            }
        }
        assert!(saw_post);

        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let arial_path = std::path::Path::new(&root).join("Fonts").join("arial.ttf");
        if let Ok(arial) = std::fs::read(&arial_path) {
            let mut reg = WebFontRegistry::default();
            let f_latin = reg
                .register_ext("Roboto", 400, false, Some("U+0000-00FF"), &arial)
                .expect("register latin subset");
            let f_viet = reg
                .register_ext("Roboto", 400, false, Some("U+1EA0-1EF9"), &arial)
                .expect("register viet subset");
            assert!(f_latin.starts_with("MDF_"));
            assert!(f_viet.starts_with("MDF_"));
            assert_ne!(f_latin, f_viet);
            assert_eq!(reg.resolve_ext("Roboto", 400, false, "Hello"), Some(f_latin.as_str()));
            assert_eq!(reg.resolve_ext("Roboto", 400, false, "Tiếng Việt"), Some(f_viet.as_str()));
        }
    }

    #[test]
    fn rejects_malformed_sfnt_excessive_num_tables() {
        let name_tbl = build_name_table("Malformed");
        for num_tables in [0u16, 4096u16, 32768u16] {
            let dir_end = 12 + (num_tables as usize) * 16;
            let mut sfnt = vec![0u8; dir_end + name_tbl.len()];
            sfnt[0..4].copy_from_slice(&[0, 1, 0, 0]);
            sfnt[4..6].copy_from_slice(&num_tables.to_be_bytes());
            if num_tables > 0 {
                sfnt[12..16].copy_from_slice(b"name");
                sfnt[20..24].copy_from_slice(&(dir_end as u32).to_be_bytes());
                sfnt[24..28].copy_from_slice(&(name_tbl.len() as u32).to_be_bytes());
                sfnt[dir_end..dir_end + name_tbl.len()].copy_from_slice(&name_tbl);
            }
            assert!(validate_sfnt(&sfnt).is_err());
            assert!(decode_to_sfnt(&sfnt).is_err());
            assert!(rewrite_sfnt_family_name(&sfnt, "MDF_TEST").is_none());
            assert!(parse_sfnt_family(&sfnt).is_none());

            let mut woff = vec![0u8; 44];
            woff[0..4].copy_from_slice(b"wOFF");
            woff[4..8].copy_from_slice(&[0, 1, 0, 0]);
            woff[12..14].copy_from_slice(&num_tables.to_be_bytes());
            assert!(decode_to_sfnt(&woff).is_err());
        }
        assert_eq!(sfnt_search_params(1), (16, 0, 0));
        assert_eq!(sfnt_search_params(3), (32, 1, 16));
        assert_eq!(sfnt_search_params(1024), (16384, 10, 0));
        assert_eq!(sfnt_search_params(4096), (u16::MAX, 12, 0));
        assert_eq!(sfnt_search_params(32768), (u16::MAX, 15, 0));
    }

    #[test]
    fn rejects_woff_cumulative_decompression_bomb() {
        let comp = zlib_stored(b"bomb");
        let num_tables = 5u16;
        let per_table_orig = (4 * 1024 * 1024) as u32;
        let data_off = (44 + (num_tables as usize) * 20) as u32;
        let total_len = data_off + comp.len() as u32;
        let mut woff = Vec::with_capacity(total_len as usize);
        woff.extend_from_slice(b"wOFF");
        woff.extend_from_slice(&[0, 1, 0, 0]);
        woff.extend_from_slice(&total_len.to_be_bytes());
        woff.extend_from_slice(&num_tables.to_be_bytes());
        woff.extend_from_slice(&0u16.to_be_bytes());
        woff.extend_from_slice(&1024u32.to_be_bytes());
        woff.extend_from_slice(&1u16.to_be_bytes());
        woff.extend_from_slice(&0u16.to_be_bytes());
        woff.extend_from_slice(&[0u8; 20]);
        for i in 0..num_tables {
            woff.extend_from_slice(&[b't', b'b', b'l', b'0' + i as u8]);
            woff.extend_from_slice(&data_off.to_be_bytes());
            woff.extend_from_slice(&(comp.len() as u32).to_be_bytes());
            woff.extend_from_slice(&per_table_orig.to_be_bytes());
            woff.extend_from_slice(&0u32.to_be_bytes());
        }
        woff.extend_from_slice(&comp);
        let err = decode_to_sfnt(&woff).unwrap_err();
        assert!(err.contains("cumulative"), "unexpected error: {err}");

        let mut mismatch = Vec::new();
        let single_off = (44 + 20) as u32;
        mismatch.extend_from_slice(b"wOFF");
        mismatch.extend_from_slice(&[0, 1, 0, 0]);
        mismatch.extend_from_slice(&(single_off + comp.len() as u32).to_be_bytes());
        mismatch.extend_from_slice(&1u16.to_be_bytes());
        mismatch.extend_from_slice(&0u16.to_be_bytes());
        mismatch.extend_from_slice(&1024u32.to_be_bytes());
        mismatch.extend_from_slice(&1u16.to_be_bytes());
        mismatch.extend_from_slice(&0u16.to_be_bytes());
        mismatch.extend_from_slice(&[0u8; 20]);
        mismatch.extend_from_slice(b"name");
        mismatch.extend_from_slice(&single_off.to_be_bytes());
        mismatch.extend_from_slice(&(comp.len() as u32).to_be_bytes());
        mismatch.extend_from_slice(&((comp.len() + 64) as u32).to_be_bytes());
        mismatch.extend_from_slice(&0u32.to_be_bytes());
        mismatch.extend_from_slice(&comp);
        let err2 = decode_to_sfnt(&mismatch).unwrap_err();
        assert!(err2.contains("length mismatch"), "unexpected error: {err2}");
    }

    #[test]
    fn pass7_rejects_overlapping_sfnt_table_bomb_and_oversized_sfnt() {
        let name_tbl = build_name_table("OverlapBomb");
        let name_pad = (4 - (name_tbl.len() % 4)) % 4;
        let overlap_tables = 24usize;
        let num_tables = overlap_tables + 1;
        let dir_end = 12 + num_tables * 16;
        let name_off = dir_end;
        let blob_off = name_off + name_tbl.len() + name_pad;
        let blob_len = 1024 * 1024;
        let mut sfnt = Vec::with_capacity(blob_off + blob_len);
        sfnt.extend_from_slice(&[0, 1, 0, 0]);
        sfnt.extend_from_slice(&(num_tables as u16).to_be_bytes());
        sfnt.extend_from_slice(&[0u8; 6]);
        sfnt.extend_from_slice(b"name");
        sfnt.extend_from_slice(&sfnt_checksum(&name_tbl).to_be_bytes());
        sfnt.extend_from_slice(&(name_off as u32).to_be_bytes());
        sfnt.extend_from_slice(&(name_tbl.len() as u32).to_be_bytes());
        for i in 0..overlap_tables {
            let tag = [b'x', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8, b'a'];
            sfnt.extend_from_slice(&tag);
            sfnt.extend_from_slice(&0u32.to_be_bytes());
            sfnt.extend_from_slice(&(blob_off as u32).to_be_bytes());
            sfnt.extend_from_slice(&(blob_len as u32).to_be_bytes());
        }
        sfnt.extend_from_slice(&name_tbl);
        sfnt.resize(blob_off + blob_len, 0x55);

        assert!(validate_sfnt(&sfnt).is_err());
        assert!(decode_to_sfnt(&sfnt).is_err());
        assert!(rewrite_sfnt_family_name(&sfnt, "MDF_BOMB").is_none());

        let mut oversized = vec![0u8; MAX_FONT_BYTES + 16];
        oversized[0..4].copy_from_slice(&[0, 1, 0, 0]);
        oversized[4..6].copy_from_slice(&1u16.to_be_bytes());
        oversized[12..16].copy_from_slice(b"name");
        oversized[20..24].copy_from_slice(&28u32.to_be_bytes());
        oversized[24..28].copy_from_slice(&(name_tbl.len() as u32).to_be_bytes());
        oversized[28..28 + name_tbl.len()].copy_from_slice(&name_tbl);
        assert!(validate_sfnt(&oversized).is_err());
        assert!(decode_to_sfnt(&oversized).is_err());
        assert!(rewrite_sfnt_family_name(&oversized, "MDF_BIG").is_none());
    }

    #[test]
    fn sfnt_blobs_tracks_generation_and_retains_registered_bytes() {
        let mut reg = WebFontRegistry::default();
        assert_eq!(reg.sfnt_blobs().0, 0);
        assert!(reg.sfnt_blobs().1.is_empty());
        reg.clear();
        assert_eq!(reg.sfnt_blobs().0, 0);
        assert!(reg.sfnt_blobs().1.is_empty());

        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let fonts_dir = std::path::Path::new(&root).join("Fonts");
        let font_data = ["arial.ttf", "segoeui.ttf", "tahoma.ttf", "consola.ttf"]
            .iter()
            .find_map(|name| std::fs::read(fonts_dir.join(name)).ok());
        if let Some(ttf) = font_data {
            let f1 = reg
                .register_ext("TestGpuFont", 400, false, Some("U+0000-00FF"), &ttf)
                .expect("register first face");
            let (gen1, blobs1) = reg.sfnt_blobs();
            assert_eq!(gen1, 1);
            assert_eq!(blobs1.len(), 1);
            assert_eq!(parse_sfnt_family(&blobs1[0]).as_deref(), Some(f1.as_str()));
            assert!(validate_sfnt(&blobs1[0]).is_ok());

            let f2 = reg
                .register_ext("TestGpuFont", 700, false, Some("U+0100-024F"), &ttf)
                .expect("register second face");
            assert_ne!(f1, f2);
            let (gen2, blobs2) = reg.sfnt_blobs();
            assert_eq!(gen2, 2);
            assert_eq!(blobs2.len(), 2);
            assert_eq!(parse_sfnt_family(&blobs2[1]).as_deref(), Some(f2.as_str()));

            assert!(reg.register_ext("BadFont", 400, false, None, b"invalid").is_err());
            assert_eq!(reg.sfnt_blobs().0, 2);
            assert_eq!(reg.sfnt_blobs().1.len(), 2);

            reg.clear();
            let (gen3, blobs3) = reg.sfnt_blobs();
            assert_eq!(gen3, 3);
            assert!(blobs3.is_empty());

            reg.clear();
            assert_eq!(reg.sfnt_blobs().0, 3);
        }
    }
}
