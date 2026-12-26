//! Pure-Rust RFC 8878 (Zstandard) and RFC 7932 (Brotli) HTTP Content-Encoding decoders.

const MAX_ZSTD_WINDOW: u64 = 64 * 1024 * 1024;
const MAX_ZSTD_BLOCK_SIZE: usize = 128 * 1024;

pub fn is_supported_in_process_encoding(token: &str) -> bool {
    let t = token.trim();
    t.eq_ignore_ascii_case("zstd") || t.eq_ignore_ascii_case("br")
}

pub fn decompress_content_encoding(
    encoding: &str,
    data: &[u8],
    max_out: usize,
) -> Result<Vec<u8>, String> {
    let tokens: Vec<&str> = encoding
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        if data.len() > max_out {
            return Err(format!(
                "decompressed output exceeds max_out limit ({max_out} bytes)"
            ));
        }
        return Ok(data.to_vec());
    }

    let mut current: Option<Vec<u8>> = None;
    for token in tokens.into_iter().rev() {
        let src: &[u8] = current.as_deref().unwrap_or(data);
        if token.eq_ignore_ascii_case("identity") {
            if src.len() > max_out {
                return Err(format!(
                    "decompressed output exceeds max_out limit ({max_out} bytes)"
                ));
            }
            if current.is_none() {
                current = Some(data.to_vec());
            }
        } else if token.eq_ignore_ascii_case("zstd") {
            current = Some(decompress_zstd(src, max_out)?);
        } else if token.eq_ignore_ascii_case("br") {
            current = Some(decompress_brotli(src, max_out)?);
        } else {
            return Err(format!("unsupported Content-Encoding token: '{token}'"));
        }
    }

    Ok(current.unwrap_or_else(|| data.to_vec()))
}

pub fn decompress_zstd(input: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    zstd::decompress(input, max_out)
}

pub fn decompress_brotli(input: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    brotli::decompress(input, max_out)
}

#[inline]
fn copy_overlap(out: &mut Vec<u8>, distance: usize, len: usize) {
    let mut remaining = len;
    while remaining > 0 {
        let chunk = remaining.min(distance);
        let start = out.len() - distance;
        out.extend_from_within(start..start + chunk);
        remaining -= chunk;
    }
}

#[inline]
fn read_u16_le(data: &[u8], pos: usize) -> Result<u16, String> {
    let end = pos
        .checked_add(2)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| "unexpected end of compressed stream".to_string())?;
    Ok(u16::from_le_bytes([data[pos], data[end - 1]]))
}

#[inline]
fn read_u32_le(data: &[u8], pos: usize) -> Result<u32, String> {
    let end = pos
        .checked_add(4)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| "unexpected end of compressed stream".to_string())?;
    let s = &data[pos..end];
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn read_u64_le(data: &[u8], pos: usize) -> Result<u64, String> {
    let end = pos
        .checked_add(8)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| "unexpected end of compressed stream".to_string())?;
    let s = &data[pos..end];
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

mod zstd {
    use super::{
        copy_overlap, read_u16_le, read_u32_le, read_u64_le, MAX_ZSTD_BLOCK_SIZE, MAX_ZSTD_WINDOW,
    };

    const ZSTD_MAGIC: u32 = 0xFD2F_B528;
    const SKIPPABLE_MAGIC_MASK: u32 = 0xFFFF_FFF0;
    const SKIPPABLE_MAGIC_BASE: u32 = 0x184D_2A50;

    const DEFAULT_LL_DIST: [i16; 36] = [
        4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1,
        1, 1, -1, -1, -1, -1,
    ];

    const DEFAULT_ML_DIST: [i16; 53] = [
        1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
        1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
    ];

    const DEFAULT_OF_DIST: [i16; 29] = [
        1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
    ];

    const LL_BASE: [u32; 36] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48,
        64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
    ];

    const LL_EXTRA_BITS: [u8; 36] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10,
        11, 12, 13, 14, 15, 16,
    ];

    const ML_BASE: [u32; 53] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
        27, 28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515,
        1027, 2051, 4099, 8195, 16387, 32771, 65539,
    ];

    const ML_EXTRA_BITS: [u8; 53] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
    ];

    pub(super) fn xxh64(data: &[u8], seed: u64) -> u64 {
        const P1: u64 = 0x9E37_79B1_85EB_CA87;
        const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
        const P3: u64 = 0x1656_67B1_9E37_79F9;
        const P4: u64 = 0x85EB_CA77_C2B2_AE63;
        const P5: u64 = 0x27D4_EB2F_1656_67C5;

        #[inline]
        fn round(acc: u64, lane: u64) -> u64 {
            acc.wrapping_add(lane.wrapping_mul(P2))
                .rotate_left(31)
                .wrapping_mul(P1)
        }

        #[inline]
        fn merge_round(acc: u64, val: u64) -> u64 {
            let val = round(0, val);
            (acc ^ val).wrapping_mul(P1).wrapping_add(P4)
        }

        #[inline]
        fn lane64(b: &[u8], i: usize) -> u64 {
            u64::from_le_bytes([
                b[i],
                b[i + 1],
                b[i + 2],
                b[i + 3],
                b[i + 4],
                b[i + 5],
                b[i + 6],
                b[i + 7],
            ])
        }

        let len = data.len();
        let mut i = 0usize;
        let mut h64: u64;

        if len >= 32 {
            let mut v1 = seed.wrapping_add(P1).wrapping_add(P2);
            let mut v2 = seed.wrapping_add(P2);
            let mut v3 = seed;
            let mut v4 = seed.wrapping_sub(P1);

            while i + 32 <= len {
                v1 = round(v1, lane64(data, i));
                v2 = round(v2, lane64(data, i + 8));
                v3 = round(v3, lane64(data, i + 16));
                v4 = round(v4, lane64(data, i + 24));
                i += 32;
            }

            h64 = v1
                .rotate_left(1)
                .wrapping_add(v2.rotate_left(7))
                .wrapping_add(v3.rotate_left(12))
                .wrapping_add(v4.rotate_left(18));
            h64 = merge_round(h64, v1);
            h64 = merge_round(h64, v2);
            h64 = merge_round(h64, v3);
            h64 = merge_round(h64, v4);
        } else {
            h64 = seed.wrapping_add(P5);
        }

        h64 = h64.wrapping_add(len as u64);

        while i + 8 <= len {
            let k1 = round(0, lane64(data, i));
            h64 ^= k1;
            h64 = h64.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
            i += 8;
        }

        if i + 4 <= len {
            let k = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as u64;
            h64 ^= k.wrapping_mul(P1);
            h64 = h64.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
            i += 4;
        }

        while i < len {
            h64 ^= (data[i] as u64).wrapping_mul(P5);
            h64 = h64.rotate_left(11).wrapping_mul(P1);
            i += 1;
        }

        h64 ^= h64 >> 33;
        h64 = h64.wrapping_mul(P2);
        h64 ^= h64 >> 29;
        h64 = h64.wrapping_mul(P3);
        h64 ^= h64 >> 32;
        h64
    }

    struct FwdBitReader<'a> {
        data: &'a [u8],
        bit_pos: usize,
        total_bits: usize,
    }

    impl<'a> FwdBitReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self {
                data,
                bit_pos: 0,
                total_bits: data.len().saturating_mul(8),
            }
        }

        #[inline]
        fn peek_bits(&self, n: usize) -> u32 {
            if n == 0 || self.bit_pos >= self.total_bits {
                return 0;
            }
            let byte_idx = self.bit_pos >> 3;
            let bit_off = self.bit_pos & 7;
            let end = (byte_idx + 4).min(self.data.len());
            let mut acc = 0u64;
            for (k, &b) in self.data[byte_idx..end].iter().enumerate() {
                acc |= (b as u64) << (k * 8);
            }
            ((acc >> bit_off) & ((1u64 << n) - 1)) as u32
        }

        #[inline]
        fn consume(&mut self, n: usize) -> Result<(), String> {
            let next = self
                .bit_pos
                .checked_add(n)
                .filter(|&p| p <= self.total_bits)
                .ok_or_else(|| "zstd: truncated FSE table header".to_string())?;
            self.bit_pos = next;
            Ok(())
        }

        #[inline]
        fn read_bits(&mut self, n: usize) -> Result<u32, String> {
            let v = self.peek_bits(n);
            self.consume(n)?;
            Ok(v)
        }

        #[inline]
        fn bytes_consumed(&self) -> usize {
            (self.bit_pos + 7) >> 3
        }
    }

    struct RevBitReader<'a> {
        data: &'a [u8],
        bit_pos: usize,
    }

    impl<'a> RevBitReader<'a> {
        fn new(data: &'a [u8]) -> Result<Self, String> {
            let &last = data
                .last()
                .ok_or_else(|| "zstd: empty reverse bitstream".to_string())?;
            if last == 0 {
                return Err("zstd: invalid reverse bitstream (missing sentinel bit)".into());
            }
            let pad = last.leading_zeros() as usize + 1;
            let bit_pos = data.len() * 8 - pad;
            Ok(Self { data, bit_pos })
        }

        #[inline]
        fn remaining_bits(&self) -> usize {
            self.bit_pos
        }

        #[inline]
        fn read_bits(&mut self, n: usize) -> Result<u64, String> {
            if n == 0 {
                return Ok(0);
            }
            if n > 56 || n > self.bit_pos {
                return Err("zstd: unexpected end of reverse bitstream".into());
            }
            let low = self.bit_pos - n;
            let byte_idx = low >> 3;
            let bit_off = low & 7;
            let end_byte = ((self.bit_pos + 7) >> 3).min(self.data.len());
            let mut acc = 0u64;
            for (k, &b) in self.data[byte_idx..end_byte].iter().enumerate() {
                acc |= (b as u64) << (k * 8);
            }
            self.bit_pos = low;
            Ok((acc >> bit_off) & ((1u64 << n) - 1))
        }

        #[inline]
        fn peek_bits_padded(&self, n: usize) -> u32 {
            if n == 0 || self.bit_pos == 0 {
                return 0;
            }
            let avail = n.min(self.bit_pos);
            let low = self.bit_pos - avail;
            let byte_idx = low >> 3;
            let bit_off = low & 7;
            let end_byte = ((self.bit_pos + 7) >> 3).min(self.data.len());
            let mut acc = 0u32;
            for (k, &b) in self.data[byte_idx..end_byte].iter().enumerate() {
                acc |= (b as u32) << (k * 8);
            }
            let bits = (acc >> bit_off) & ((1u32 << avail) - 1);
            bits << (n - avail)
        }

        #[inline]
        fn consume(&mut self, n: usize) -> Result<(), String> {
            if n > self.bit_pos {
                return Err("zstd: unexpected end of reverse bitstream".into());
            }
            self.bit_pos -= n;
            Ok(())
        }
    }

    #[derive(Clone, Copy)]
    pub(super) struct FseEntry {
        pub(super) symbol: u8,
        pub(super) num_bits: u8,
        pub(super) baseline: u16,
    }

    #[derive(Clone)]
    pub(super) struct FseTable {
        pub(super) accuracy_log: u8,
        pub(super) entries: Vec<FseEntry>,
    }

    impl FseTable {
        pub(super) fn from_distribution(
            counts: &[i16],
            accuracy_log: u8,
        ) -> Result<Self, String> {
            if accuracy_log > 9 {
                return Err("zstd: FSE accuracy log out of range".into());
            }
            let table_size = 1usize << accuracy_log;
            let table_mask = table_size - 1;
            let step = (table_size >> 1) + (table_size >> 3) + 3;
            let mut high_threshold = table_size;
            let mut symbols = vec![0u8; table_size];
            let mut symbol_next = vec![0usize; counts.len()];

            for (s, &c) in counts.iter().enumerate() {
                if c == -1 {
                    if high_threshold == 0 {
                        return Err("zstd: FSE probability sum overflow".into());
                    }
                    high_threshold -= 1;
                    symbols[high_threshold] = s as u8;
                    symbol_next[s] = 1;
                } else if c > 0 {
                    symbol_next[s] = c as usize;
                } else if c < -1 {
                    return Err("zstd: invalid negative FSE probability".into());
                }
            }

            let mut pos = 0usize;
            for (s, &c) in counts.iter().enumerate() {
                if c <= 0 {
                    continue;
                }
                for _ in 0..(c as usize) {
                    if high_threshold == 0 {
                        return Err("zstd: FSE probability sum overflow".into());
                    }
                    symbols[pos] = s as u8;
                    pos = (pos + step) & table_mask;
                    while pos >= high_threshold {
                        pos = (pos + step) & table_mask;
                    }
                }
            }
            if pos != 0 {
                return Err("zstd: FSE probability distribution sum mismatch".into());
            }

            let mut entries = Vec::with_capacity(table_size);
            for &s in &symbols {
                let next_state = symbol_next[s as usize];
                if next_state == 0 {
                    return Err("zstd: corrupted FSE symbol state".into());
                }
                symbol_next[s as usize] = next_state + 1;
                let high_bit = (usize::BITS - 1 - next_state.leading_zeros()) as u8;
                if high_bit > accuracy_log {
                    return Err("zstd: FSE state bit width overflow".into());
                }
                let num_bits = accuracy_log - high_bit;
                let shifted = next_state << num_bits;
                if shifted < table_size {
                    return Err("zstd: FSE state baseline underflow".into());
                }
                entries.push(FseEntry {
                    symbol: s,
                    num_bits,
                    baseline: (shifted - table_size) as u16,
                });
            }

            Ok(Self {
                accuracy_log,
                entries,
            })
        }

        fn read_header(
            src: &[u8],
            max_symbol: usize,
            max_accuracy_log: u8,
        ) -> Result<(Self, usize), String> {
            let mut br = FwdBitReader::new(src);
            let accuracy_log = (br.read_bits(4)? + 5) as u8;
            if accuracy_log > max_accuracy_log {
                return Err(format!(
                    "zstd: FSE accuracy log {accuracy_log} exceeds maximum {max_accuracy_log}"
                ));
            }

            let mut remaining = (1i32 << accuracy_log) + 1;
            let mut threshold = 1i32 << accuracy_log;
            let mut nb_bits = accuracy_log + 1;
            let mut counts = vec![0i16; max_symbol + 1];
            let mut charnum = 0usize;
            let mut prev_is_zero = false;

            while remaining > 1 && charnum <= max_symbol {
                if prev_is_zero {
                    loop {
                        let repeat = br.read_bits(2)? as usize;
                        charnum += repeat;
                        if charnum > max_symbol {
                            return Err("zstd: FSE table symbol index overflow".into());
                        }
                        if repeat < 3 {
                            break;
                        }
                    }
                }

                let max = 2 * threshold - 1 - remaining;
                let low_bits = (nb_bits - 1) as usize;
                let small = br.peek_bits(low_bits) as i32;
                let count = if small < max {
                    br.consume(low_bits)?;
                    small
                } else {
                    let mut val = br.peek_bits(nb_bits as usize) as i32;
                    br.consume(nb_bits as usize)?;
                    if val >= threshold {
                        val -= max;
                    }
                    val
                };

                let prob = (count - 1) as i16;
                remaining -= prob.unsigned_abs() as i32;
                counts[charnum] = prob;
                charnum += 1;
                prev_is_zero = count == 1;

                if remaining < threshold {
                    if remaining <= 1 {
                        break;
                    }
                    nb_bits = (32 - (remaining as u32).leading_zeros()) as u8;
                    threshold = 1i32 << (nb_bits - 1);
                }
            }

            if remaining != 1 {
                return Err("zstd: invalid FSE table probability sum".into());
            }
            let consumed = br.bytes_consumed();
            if consumed > src.len() {
                return Err("zstd: truncated FSE table header".into());
            }
            let table = Self::from_distribution(&counts[..charnum], accuracy_log)?;
            Ok((table, consumed))
        }
    }

    #[derive(Clone)]
    enum SeqTable {
        Fse(FseTable),
        Rle(u8),
    }

    impl SeqTable {
        fn init_state(&self, br: &mut RevBitReader<'_>) -> Result<usize, String> {
            match self {
                SeqTable::Rle(_) => Ok(0),
                SeqTable::Fse(t) => Ok(br.read_bits(t.accuracy_log as usize)? as usize),
            }
        }

        #[inline]
        fn symbol(&self, state: usize) -> u8 {
            match self {
                SeqTable::Rle(sym) => *sym,
                SeqTable::Fse(t) => t.entries[state].symbol,
            }
        }

        #[inline]
        fn update_state(&self, state: usize, br: &mut RevBitReader<'_>) -> Result<usize, String> {
            match self {
                SeqTable::Rle(_) => Ok(0),
                SeqTable::Fse(t) => {
                    let e = t.entries[state];
                    let bits = br.read_bits(e.num_bits as usize)? as usize;
                    let next = e.baseline as usize + bits;
                    if next >= t.entries.len() {
                        return Err("zstd: FSE state transition out of bounds".into());
                    }
                    Ok(next)
                }
            }
        }
    }

    #[derive(Clone, Copy, Default)]
    struct HuffEntry {
        symbol: u8,
        num_bits: u8,
    }

    struct ZstdHuffTable {
        max_bits: u8,
        entries: Vec<HuffEntry>,
    }

    impl ZstdHuffTable {
        fn read_description(payload: &[u8]) -> Result<(Self, usize), String> {
            let &header = payload
                .first()
                .ok_or_else(|| "zstd: missing Huffman tree header".to_string())?;
            let (weights, consumed) = if header >= 128 {
                let num_symbols = (header - 127) as usize;
                let weight_bytes = num_symbols.div_ceil(2);
                let end = 1 + weight_bytes;
                if end > payload.len() {
                    return Err("zstd: truncated direct Huffman weights".into());
                }
                let mut w = Vec::with_capacity(num_symbols + 1);
                for i in 0..num_symbols {
                    let byte = payload[1 + (i >> 1)];
                    let weight = if (i & 1) == 0 { byte >> 4 } else { byte & 0x0F };
                    w.push(weight);
                }
                (w, end)
            } else {
                let comp_size = header as usize;
                if comp_size == 0 || 1 + comp_size > payload.len() {
                    return Err("zstd: truncated FSE-compressed Huffman weights".into());
                }
                let slice = &payload[1..1 + comp_size];
                let (fse_table, hdr_bytes) = FseTable::read_header(slice, 12, 6)?;
                if hdr_bytes >= slice.len() {
                    return Err("zstd: missing FSE Huffman weights bitstream".into());
                }
                let mut br = RevBitReader::new(&slice[hdr_bytes..])?;
                let mut state1 = br.read_bits(fse_table.accuracy_log as usize)? as usize;
                let mut state2 = br.read_bits(fse_table.accuracy_log as usize)? as usize;
                let mut w = Vec::with_capacity(64);
                loop {
                    if w.len() >= 255 {
                        return Err("zstd: too many Huffman weights".into());
                    }
                    let e1 = fse_table.entries[state1];
                    w.push(e1.symbol);
                    let nb1 = e1.num_bits as usize;
                    if nb1 > br.remaining_bits() {
                        if w.len() >= 255 {
                            return Err("zstd: too many Huffman weights".into());
                        }
                        w.push(fse_table.entries[state2].symbol);
                        break;
                    }
                    state1 = e1.baseline as usize + br.read_bits(nb1)? as usize;

                    if w.len() >= 255 {
                        return Err("zstd: too many Huffman weights".into());
                    }
                    let e2 = fse_table.entries[state2];
                    w.push(e2.symbol);
                    let nb2 = e2.num_bits as usize;
                    if nb2 > br.remaining_bits() {
                        if w.len() >= 255 {
                            return Err("zstd: too many Huffman weights".into());
                        }
                        w.push(fse_table.entries[state1].symbol);
                        break;
                    }
                    state2 = e2.baseline as usize + br.read_bits(nb2)? as usize;
                }
                (w, 1 + comp_size)
            };

            let table = Self::from_weights(weights)?;
            Ok((table, consumed))
        }

        fn from_weights(mut weights: Vec<u8>) -> Result<Self, String> {
            if weights.is_empty() || weights.len() > 255 {
                return Err("zstd: invalid Huffman weight count".into());
            }
            let mut weight_sum = 0u32;
            for &w in &weights {
                if w > 11 {
                    return Err("zstd: Huffman weight exceeds 11".into());
                }
                if w > 0 {
                    weight_sum = weight_sum
                        .checked_add(1u32 << (w - 1))
                        .ok_or_else(|| "zstd: Huffman weight sum overflow".to_string())?;
                }
            }
            if weight_sum == 0 {
                return Err("zstd: empty Huffman weight distribution".into());
            }

            let max_bits = (32 - weight_sum.leading_zeros()) as u8;
            if max_bits == 0 || max_bits > 11 {
                return Err("zstd: Huffman max bits out of range".into());
            }
            let total_weight = 1u32 << max_bits;
            let left_over = total_weight - weight_sum;
            if left_over == 0 || !left_over.is_power_of_two() {
                return Err("zstd: invalid Huffman leftover weight".into());
            }
            let last_weight = (left_over.trailing_zeros() + 1) as u8;
            if last_weight > max_bits {
                return Err("zstd: invalid Huffman last symbol weight".into());
            }
            weights.push(last_weight);

            let mut rank_count = [0usize; 12];
            for &w in &weights {
                if w > 0 {
                    rank_count[w as usize] += 1;
                }
            }

            let mut rank_start = [0usize; 13];
            let mut cur = 0usize;
            for w in 1..=(max_bits as usize) {
                rank_start[w] = cur;
                cur += rank_count[w] << (w - 1);
            }
            let table_size = 1usize << max_bits;
            if cur != table_size {
                return Err("zstd: Huffman table Kraft sum mismatch".into());
            }

            let mut entries = vec![HuffEntry::default(); table_size];
            for (sym, &w) in weights.iter().enumerate() {
                if w == 0 {
                    continue;
                }
                let num_bits = max_bits + 1 - w;
                let span = 1usize << (w - 1);
                let start = rank_start[w as usize];
                rank_start[w as usize] = start + span;
                for slot in &mut entries[start..start + span] {
                    *slot = HuffEntry {
                        symbol: sym as u8,
                        num_bits,
                    };
                }
            }

            Ok(Self { max_bits, entries })
        }

        fn decode_stream(
            &self,
            stream: &[u8],
            out: &mut Vec<u8>,
            target_len: usize,
        ) -> Result<(), String> {
            if target_len == 0 {
                return Ok(());
            }
            let mut br = RevBitReader::new(stream)?;
            let max_bits = self.max_bits as usize;
            for _ in 0..target_len {
                let idx = br.peek_bits_padded(max_bits) as usize;
                let entry = self.entries[idx];
                if entry.num_bits == 0 {
                    return Err("zstd: invalid Huffman symbol".into());
                }
                br.consume(entry.num_bits as usize)?;
                out.push(entry.symbol);
            }
            if br.remaining_bits() != 0 {
                return Err("zstd: trailing bits in Huffman literals stream".into());
            }
            Ok(())
        }
    }

    struct FrameState {
        rep: [usize; 3],
        huff_table: Option<ZstdHuffTable>,
        ll_table: Option<SeqTable>,
        of_table: Option<SeqTable>,
        ml_table: Option<SeqTable>,
    }

    impl FrameState {
        fn new() -> Self {
            Self {
                rep: [1, 4, 8],
                huff_table: None,
                ll_table: None,
                of_table: None,
                ml_table: None,
            }
        }
    }

    pub(super) fn decompress(input: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
        if input.is_empty() {
            return Err("zstd: empty input".into());
        }
        let mut pos = 0usize;
        let mut output = Vec::new();
        while pos < input.len() {
            let magic = read_u32_le(input, pos)?;
            pos += 4;
            if magic == ZSTD_MAGIC {
                pos = decode_frame(input, pos, &mut output, max_out)?;
            } else if (magic & SKIPPABLE_MAGIC_MASK) == SKIPPABLE_MAGIC_BASE {
                let skip_size = read_u32_le(input, pos)? as usize;
                pos += 4;
                pos = pos
                    .checked_add(skip_size)
                    .filter(|&e| e <= input.len())
                    .ok_or_else(|| "zstd: truncated skippable frame".to_string())?;
            } else {
                return Err(format!("zstd: invalid frame magic 0x{magic:08x}"));
            }
        }
        Ok(output)
    }

    fn decode_frame(
        input: &[u8],
        mut pos: usize,
        output: &mut Vec<u8>,
        max_out: usize,
    ) -> Result<usize, String> {
        let fhd = *input
            .get(pos)
            .ok_or_else(|| "zstd: truncated frame header descriptor".to_string())?;
        pos += 1;

        if (fhd & 0x08) != 0 {
            return Err("zstd: reserved bit set in frame header".into());
        }
        let fcs_flag = (fhd >> 6) & 3;
        let single_segment = ((fhd >> 5) & 1) != 0;
        let has_checksum = (fhd & 0x04) != 0;
        let dict_id_flag = fhd & 0x03;

        let mut window_size = if !single_segment {
            let wd = *input
                .get(pos)
                .ok_or_else(|| "zstd: truncated window descriptor".to_string())?;
            pos += 1;
            let exponent = (wd >> 3) as u32;
            let mantissa = (wd & 0x07) as u64;
            let window_log = 10 + exponent;
            let base = 1u64 << window_log;
            let add = (base >> 3) * mantissa;
            base + add
        } else {
            0
        };

        let dict_id: u32 = match dict_id_flag {
            0 => 0,
            1 => {
                let b = *input
                    .get(pos)
                    .ok_or_else(|| "zstd: truncated dictionary ID".to_string())?;
                pos += 1;
                b as u32
            }
            2 => {
                let v = read_u16_le(input, pos)? as u32;
                pos += 2;
                v
            }
            _ => {
                let v = read_u32_le(input, pos)?;
                pos += 4;
                v
            }
        };
        if dict_id != 0 {
            return Err(format!(
                "zstd: external dictionary required (dict_id={dict_id})"
            ));
        }

        let fcs: Option<u64> = match fcs_flag {
            0 => {
                if single_segment {
                    let b = *input
                        .get(pos)
                        .ok_or_else(|| "zstd: truncated frame content size".to_string())?;
                    pos += 1;
                    Some(b as u64)
                } else {
                    None
                }
            }
            1 => {
                let v = read_u16_le(input, pos)? as u64 + 256;
                pos += 2;
                Some(v)
            }
            2 => {
                let v = read_u32_le(input, pos)? as u64;
                pos += 4;
                Some(v)
            }
            _ => {
                let v = read_u64_le(input, pos)?;
                pos += 8;
                Some(v)
            }
        };

        if let Some(expected) = fcs {
            let remaining_cap = max_out.saturating_sub(output.len()) as u64;
            if expected > remaining_cap {
                return Err(format!(
                    "zstd: frame content size ({expected}) exceeds max_out limit ({max_out})"
                ));
            }
            if single_segment {
                window_size = expected;
            }
            output.reserve((expected as usize).min(64 * 1024));
        }

        let window_cap = MAX_ZSTD_WINDOW.max(max_out as u64);
        if window_size > window_cap {
            return Err(format!(
                "zstd: window size ({window_size}) exceeds safe cap ({window_cap})"
            ));
        }
        let max_block_size = window_size.min(MAX_ZSTD_BLOCK_SIZE as u64) as usize;
        let frame_start = output.len();
        let mut state = FrameState::new();

        loop {
            if pos + 3 > input.len() {
                return Err("zstd: truncated block header".into());
            }
            let header = (input[pos] as u32)
                | ((input[pos + 1] as u32) << 8)
                | ((input[pos + 2] as u32) << 16);
            pos += 3;

            let last_block = (header & 1) != 0;
            let block_type = (header >> 1) & 3;
            let block_size = (header >> 3) as usize;

            match block_type {
                0 => {
                    if block_size > max_block_size {
                        return Err("zstd: raw block exceeds maximum block size".into());
                    }
                    let end = pos
                        .checked_add(block_size)
                        .filter(|&e| e <= input.len())
                        .ok_or_else(|| "zstd: truncated raw block".to_string())?;
                    if output.len().checked_add(block_size).map_or(true, |n| n > max_out) {
                        return Err(format!("zstd: output exceeds max_out limit ({max_out})"));
                    }
                    output.extend_from_slice(&input[pos..end]);
                    pos = end;
                }
                1 => {
                    if block_size > max_block_size {
                        return Err("zstd: RLE block exceeds maximum block size".into());
                    }
                    let byte = *input
                        .get(pos)
                        .ok_or_else(|| "zstd: truncated RLE block".to_string())?;
                    pos += 1;
                    if output.len().checked_add(block_size).map_or(true, |n| n > max_out) {
                        return Err(format!("zstd: output exceeds max_out limit ({max_out})"));
                    }
                    output.resize(output.len() + block_size, byte);
                }
                2 => {
                    if block_size > MAX_ZSTD_BLOCK_SIZE {
                        return Err("zstd: compressed block exceeds 128 KiB limit".into());
                    }
                    let end = pos
                        .checked_add(block_size)
                        .filter(|&e| e <= input.len())
                        .ok_or_else(|| "zstd: truncated compressed block".to_string())?;
                    decode_compressed_block(
                        &input[pos..end],
                        &mut state,
                        output,
                        frame_start,
                        window_size,
                        max_block_size,
                        max_out,
                    )?;
                    pos = end;
                }
                _ => return Err("zstd: reserved block type 3".into()),
            }

            if last_block {
                break;
            }
        }

        let frame_slice = &output[frame_start..];
        if let Some(expected) = fcs {
            if frame_slice.len() as u64 != expected {
                return Err(format!(
                    "zstd: decoded frame size ({}) does not match header ({expected})",
                    frame_slice.len()
                ));
            }
        }

        if has_checksum {
            let expected_sum = read_u32_le(input, pos)?;
            pos += 4;
            let actual_sum = xxh64(frame_slice, 0) as u32;
            if actual_sum != expected_sum {
                return Err(format!(
                    "zstd: content checksum mismatch (expected 0x{expected_sum:08x}, got 0x{actual_sum:08x})"
                ));
            }
        }

        Ok(pos)
    }

    fn decode_compressed_block(
        block: &[u8],
        state: &mut FrameState,
        output: &mut Vec<u8>,
        frame_start: usize,
        window_size: u64,
        max_block_size: usize,
        max_out: usize,
    ) -> Result<(), String> {
        let block_out_start = output.len();
        let (literals, lit_consumed) = decode_literals(block, state)?;
        if lit_consumed > block.len() {
            return Err("zstd: literals section overflows compressed block".into());
        }
        let seq_section = &block[lit_consumed..];
        if seq_section.is_empty() {
            return Err("zstd: missing sequences section header".into());
        }

        let b0 = seq_section[0];
        let (nb_sequences, mut pos) = if b0 == 0 {
            (0usize, 1usize)
        } else if b0 < 128 {
            (b0 as usize, 1usize)
        } else if b0 < 255 {
            if seq_section.len() < 2 {
                return Err("zstd: truncated 2-byte sequence count".into());
            }
            ((((b0 as usize) - 128) << 8) + (seq_section[1] as usize), 2usize)
        } else {
            if seq_section.len() < 3 {
                return Err("zstd: truncated 3-byte sequence count".into());
            }
            (
                (seq_section[1] as usize) + ((seq_section[2] as usize) << 8) + 0x7F00,
                3usize,
            )
        };

        if nb_sequences == 0 {
            if literals.len() > max_block_size {
                return Err("zstd: decoded block exceeds maximum block size".into());
            }
            if output.len().checked_add(literals.len()).map_or(true, |n| n > max_out) {
                return Err(format!("zstd: output exceeds max_out limit ({max_out})"));
            }
            output.extend_from_slice(&literals);
            return Ok(());
        }

        let modes = *seq_section
            .get(pos)
            .ok_or_else(|| "zstd: missing sequence compression modes byte".to_string())?;
        pos += 1;
        if (modes & 0x03) != 0 {
            return Err("zstd: reserved bits set in sequences compression modes".into());
        }

        let ll_mode = (modes >> 6) & 3;
        let of_mode = (modes >> 4) & 3;
        let ml_mode = (modes >> 2) & 3;

        let (ll_table, c_ll) = resolve_seq_table(
            ll_mode,
            &seq_section[pos..],
            &DEFAULT_LL_DIST,
            6,
            35,
            9,
            &state.ll_table,
        )?;
        pos += c_ll;
        let (of_table, c_of) = resolve_seq_table(
            of_mode,
            &seq_section[pos..],
            &DEFAULT_OF_DIST,
            5,
            31,
            8,
            &state.of_table,
        )?;
        pos += c_of;
        let (ml_table, c_ml) = resolve_seq_table(
            ml_mode,
            &seq_section[pos..],
            &DEFAULT_ML_DIST,
            6,
            52,
            9,
            &state.ml_table,
        )?;
        pos += c_ml;

        state.ll_table = Some(ll_table);
        state.of_table = Some(of_table);
        state.ml_table = Some(ml_table);

        let ll_tbl = state
            .ll_table
            .as_ref()
            .ok_or_else(|| "zstd: missing LL table".to_string())?;
        let of_tbl = state
            .of_table
            .as_ref()
            .ok_or_else(|| "zstd: missing OF table".to_string())?;
        let ml_tbl = state
            .ml_table
            .as_ref()
            .ok_or_else(|| "zstd: missing ML table".to_string())?;

        let mut br = RevBitReader::new(&seq_section[pos..])?;
        let mut ll_state = ll_tbl.init_state(&mut br)?;
        let mut of_state = of_tbl.init_state(&mut br)?;
        let mut ml_state = ml_tbl.init_state(&mut br)?;

        let mut lit_pos = 0usize;
        for seq_idx in 0..nb_sequences {
            let ll_code = ll_tbl.symbol(ll_state) as usize;
            let of_code = of_tbl.symbol(of_state) as usize;
            let ml_code = ml_tbl.symbol(ml_state) as usize;

            if ll_code >= LL_BASE.len() {
                return Err(format!("zstd: invalid literal length code {ll_code}"));
            }
            if of_code > 31 {
                return Err(format!("zstd: invalid offset code {of_code}"));
            }
            if ml_code >= ML_BASE.len() {
                return Err(format!("zstd: invalid match length code {ml_code}"));
            }

            // RFC 8878 §3.1.1.3.2.1.2: extra bits order is Offset, Match Length, Literal Length.
            let of_extra = br.read_bits(of_code)?;
            let offset_value = (1u64 << of_code) + of_extra;

            let ml_extra = br.read_bits(ML_EXTRA_BITS[ml_code] as usize)? as usize;
            let match_length = ML_BASE[ml_code] as usize + ml_extra;

            let ll_extra = br.read_bits(LL_EXTRA_BITS[ll_code] as usize)? as usize;
            let literal_length = LL_BASE[ll_code] as usize + ll_extra;

            // RFC 8878 §3.1.1.3.2.1.2: state update order is LL, ML, OF.
            if seq_idx + 1 < nb_sequences {
                ll_state = ll_tbl.update_state(ll_state, &mut br)?;
                ml_state = ml_tbl.update_state(ml_state, &mut br)?;
                of_state = of_tbl.update_state(of_state, &mut br)?;
            }

            let lit_end = lit_pos
                .checked_add(literal_length)
                .filter(|&e| e <= literals.len())
                .ok_or_else(|| "zstd: sequence literal length exceeds literals buffer".to_string())?;

            let added = literal_length
                .checked_add(match_length)
                .ok_or_else(|| "zstd: sequence length overflow".to_string())?;
            if (output.len() - block_out_start) + added > max_block_size {
                return Err("zstd: decoded block exceeds maximum block size".into());
            }
            if output.len().checked_add(added).map_or(true, |n| n > max_out) {
                return Err(format!("zstd: output exceeds max_out limit ({max_out})"));
            }

            output.extend_from_slice(&literals[lit_pos..lit_end]);
            lit_pos = lit_end;

            let offset = resolve_offset(offset_value, literal_length, &mut state.rep)?;
            let frame_avail = output.len() - frame_start;
            if offset == 0 || offset > frame_avail || (offset as u64) > window_size {
                return Err(format!(
                    "zstd: match offset {offset} out of bounds (available {frame_avail}, window {window_size})"
                ));
            }
            copy_overlap(output, offset, match_length);
        }

        if br.remaining_bits() != 0 {
            return Err("zstd: trailing bits in sequences bitstream".into());
        }

        let trailing = literals.len() - lit_pos;
        if trailing > 0 {
            if (output.len() - block_out_start) + trailing > max_block_size {
                return Err("zstd: trailing literals exceed maximum block size".into());
            }
            if output.len().checked_add(trailing).map_or(true, |n| n > max_out) {
                return Err(format!("zstd: output exceeds max_out limit ({max_out})"));
            }
            output.extend_from_slice(&literals[lit_pos..]);
        }

        Ok(())
    }

    fn resolve_seq_table(
        mode: u8,
        src: &[u8],
        default_dist: &[i16],
        default_log: u8,
        max_symbol: usize,
        max_accuracy_log: u8,
        prev: &Option<SeqTable>,
    ) -> Result<(SeqTable, usize), String> {
        match mode {
            0 => Ok((
                SeqTable::Fse(FseTable::from_distribution(default_dist, default_log)?),
                0,
            )),
            1 => {
                let sym = *src
                    .first()
                    .ok_or_else(|| "zstd: truncated RLE sequence symbol".to_string())?;
                if (sym as usize) > max_symbol {
                    return Err(format!("zstd: RLE sequence symbol {sym} exceeds maximum {max_symbol}"));
                }
                Ok((SeqTable::Rle(sym), 1))
            }
            2 => {
                let (tbl, consumed) = FseTable::read_header(src, max_symbol, max_accuracy_log)?;
                Ok((SeqTable::Fse(tbl), consumed))
            }
            _ => {
                let reused = prev
                    .clone()
                    .ok_or_else(|| "zstd: Repeat_Mode without previous sequence table".to_string())?;
                Ok((reused, 0))
            }
        }
    }

    fn resolve_offset(
        offset_value: u64,
        literal_length: usize,
        rep: &mut [usize; 3],
    ) -> Result<usize, String> {
        if offset_value > 3 {
            let offset = usize::try_from(offset_value - 3)
                .map_err(|_| "zstd: offset exceeds addressable range".to_string())?;
            rep[2] = rep[1];
            rep[1] = rep[0];
            rep[0] = offset;
            return Ok(offset);
        }

        if literal_length > 0 {
            match offset_value {
                1 => Ok(rep[0]),
                2 => {
                    let offset = rep[1];
                    rep[1] = rep[0];
                    rep[0] = offset;
                    Ok(offset)
                }
                3 => {
                    let offset = rep[2];
                    rep[2] = rep[1];
                    rep[1] = rep[0];
                    rep[0] = offset;
                    Ok(offset)
                }
                _ => Err("zstd: invalid zero offset value".into()),
            }
        } else {
            match offset_value {
                1 => {
                    let offset = rep[1];
                    rep[1] = rep[0];
                    rep[0] = offset;
                    Ok(offset)
                }
                2 => {
                    let offset = rep[2];
                    rep[2] = rep[1];
                    rep[1] = rep[0];
                    rep[0] = offset;
                    Ok(offset)
                }
                3 => {
                    let offset = rep[0]
                        .checked_sub(1)
                        .filter(|&o| o > 0)
                        .ok_or_else(|| "zstd: invalid repeat offset (rep1 - 1 == 0)".to_string())?;
                    rep[2] = rep[1];
                    rep[1] = rep[0];
                    rep[0] = offset;
                    Ok(offset)
                }
                _ => Err("zstd: invalid zero offset value".into()),
            }
        }
    }

    fn decode_literals(
        block: &[u8],
        state: &mut FrameState,
    ) -> Result<(Vec<u8>, usize), String> {
        let b0 = *block
            .first()
            .ok_or_else(|| "zstd: empty compressed block".to_string())?;
        let lit_type = b0 & 3;
        let size_format = (b0 >> 2) & 3;

        match lit_type {
            0 | 1 => {
                let (regen_size, hdr_size) = match size_format {
                    0 | 2 => ((b0 >> 3) as usize, 1usize),
                    1 => {
                        if block.len() < 2 {
                            return Err("zstd: truncated 2-byte literals header".into());
                        }
                        (((b0 as usize) >> 4) | ((block[1] as usize) << 4), 2usize)
                    }
                    _ => {
                        if block.len() < 3 {
                            return Err("zstd: truncated 3-byte literals header".into());
                        }
                        (
                            ((b0 as usize) >> 4)
                                | ((block[1] as usize) << 4)
                                | ((block[2] as usize) << 12),
                            3usize,
                        )
                    }
                };
                if regen_size > MAX_ZSTD_BLOCK_SIZE {
                    return Err("zstd: literals size exceeds maximum block size".into());
                }
                if lit_type == 0 {
                    let end = hdr_size
                        .checked_add(regen_size)
                        .filter(|&e| e <= block.len())
                        .ok_or_else(|| "zstd: truncated raw literals".to_string())?;
                    Ok((block[hdr_size..end].to_vec(), end))
                } else {
                    let byte = *block
                        .get(hdr_size)
                        .ok_or_else(|| "zstd: truncated RLE literal byte".to_string())?;
                    Ok((vec![byte; regen_size], hdr_size + 1))
                }
            }
            2 | 3 => {
                let (num_streams, regen_size, comp_size, hdr_size) = match size_format {
                    0 | 1 => {
                        if block.len() < 3 {
                            return Err("zstd: truncated compressed literals header".into());
                        }
                        let v = (b0 as usize)
                            | ((block[1] as usize) << 8)
                            | ((block[2] as usize) << 16);
                        (
                            if size_format == 0 { 1usize } else { 4usize },
                            (v >> 4) & 0x3FF,
                            (v >> 14) & 0x3FF,
                            3usize,
                        )
                    }
                    2 => {
                        if block.len() < 4 {
                            return Err("zstd: truncated 4-byte compressed literals header".into());
                        }
                        let v = read_u32_le(block, 0)?;
                        (
                            4usize,
                            ((v >> 4) & 0x3FFF) as usize,
                            ((v >> 18) & 0x3FFF) as usize,
                            4usize,
                        )
                    }
                    _ => {
                        if block.len() < 5 {
                            return Err("zstd: truncated 5-byte compressed literals header".into());
                        }
                        let v = (b0 as u64)
                            | ((block[1] as u64) << 8)
                            | ((block[2] as u64) << 16)
                            | ((block[3] as u64) << 24)
                            | ((block[4] as u64) << 32);
                        (
                            4usize,
                            ((v >> 4) & 0x3FFFF) as usize,
                            ((v >> 22) & 0x3FFFF) as usize,
                            5usize,
                        )
                    }
                };

                if regen_size > MAX_ZSTD_BLOCK_SIZE {
                    return Err("zstd: compressed literals size exceeds maximum block size".into());
                }
                let end = hdr_size
                    .checked_add(comp_size)
                    .filter(|&e| e <= block.len())
                    .ok_or_else(|| "zstd: truncated compressed literals payload".to_string())?;
                let payload = &block[hdr_size..end];

                let streams = if lit_type == 2 {
                    let (table, tree_bytes) = ZstdHuffTable::read_description(payload)?;
                    state.huff_table = Some(table);
                    &payload[tree_bytes..]
                } else {
                    if state.huff_table.is_none() {
                        return Err(
                            "zstd: Treeless_Literals_Block without prior Huffman table".into(),
                        );
                    }
                    payload
                };

                let table = state
                    .huff_table
                    .as_ref()
                    .ok_or_else(|| "zstd: missing Huffman table".to_string())?;

                let mut literals = Vec::with_capacity(regen_size);
                if num_streams == 1 {
                    table.decode_stream(streams, &mut literals, regen_size)?;
                } else {
                    if regen_size < 6 {
                        return Err("zstd: 4-stream literals require at least 6 bytes".into());
                    }
                    if streams.len() < 6 {
                        return Err("zstd: truncated 4-stream Huffman jump table".into());
                    }
                    let s1 = read_u16_le(streams, 0)? as usize;
                    let s2 = read_u16_le(streams, 2)? as usize;
                    let s3 = read_u16_le(streams, 4)? as usize;
                    let off1 = 6usize;
                    let off2 = off1
                        .checked_add(s1)
                        .ok_or_else(|| "zstd: 4-stream offset overflow".to_string())?;
                    let off3 = off2
                        .checked_add(s2)
                        .ok_or_else(|| "zstd: 4-stream offset overflow".to_string())?;
                    let off4 = off3
                        .checked_add(s3)
                        .ok_or_else(|| "zstd: 4-stream offset overflow".to_string())?;
                    if off4 > streams.len() {
                        return Err("zstd: 4-stream jump table exceeds literals payload".into());
                    }

                    let seg = regen_size.div_ceil(4);
                    if seg * 3 > regen_size {
                        return Err("zstd: invalid 4-stream literals regenerated size".into());
                    }
                    let seg4 = regen_size - seg * 3;
                    table.decode_stream(&streams[off1..off2], &mut literals, seg)?;
                    table.decode_stream(&streams[off2..off3], &mut literals, seg)?;
                    table.decode_stream(&streams[off3..off4], &mut literals, seg)?;
                    table.decode_stream(&streams[off4..], &mut literals, seg4)?;
                }

                Ok((literals, end))
            }
            _ => unreachable!(),
        }
    }

    #[cfg(test)]
    pub(super) fn default_ll_table() -> FseTable {
        FseTable::from_distribution(&DEFAULT_LL_DIST, 6).expect("default LL table")
    }

    #[cfg(test)]
    pub(super) fn default_of_table() -> FseTable {
        FseTable::from_distribution(&DEFAULT_OF_DIST, 5).expect("default OF table")
    }

    #[cfg(test)]
    pub(super) fn default_ml_table() -> FseTable {
        FseTable::from_distribution(&DEFAULT_ML_DIST, 6).expect("default ML table")
    }
}

mod brotli {
    use super::copy_overlap;

    const CL_CODE_ORDER: [usize; 18] = [
        1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    ];

    // RFC 7932 §3.5 fixed LSB-first prefix code for code-length code lengths: (value, bit_len).
    const CL_CODE_LEN_MAP: [(u8, u8); 16] = [
        (0, 2),
        (4, 2),
        (3, 2),
        (2, 3),
        (0, 2),
        (4, 2),
        (3, 2),
        (1, 4),
        (0, 2),
        (4, 2),
        (3, 2),
        (2, 3),
        (0, 2),
        (4, 2),
        (3, 2),
        (5, 4),
    ];

    const BLOCK_LEN_BASE: [u32; 26] = [
        1, 5, 9, 13, 17, 25, 33, 41, 49, 65, 81, 97, 113, 145, 177, 209, 241, 305, 369, 497, 753,
        1265, 2289, 4337, 8433, 16625,
    ];

    const BLOCK_LEN_NBITS: [u8; 26] = [
        2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 8, 9, 10, 11, 12, 13, 24,
    ];

    const INSERT_LEN_BASE: [u32; 24] = [
        0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130, 194, 322, 578, 1090, 2114,
        6210, 22594,
    ];

    const INSERT_LEN_NBITS: [u8; 24] = [
        0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
    ];

    const COPY_LEN_BASE: [u32; 24] = [
        2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70, 102, 134, 198, 326, 582, 1094,
        2118,
    ];

    const COPY_LEN_NBITS: [u8; 24] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
    ];

    const CMD_RANGE_INSERT_OFF: [usize; 11] = [0, 0, 0, 0, 8, 8, 0, 16, 8, 16, 16];
    const CMD_RANGE_COPY_OFF: [usize; 11] = [0, 8, 0, 8, 0, 8, 16, 0, 16, 8, 16];

    const DIST_SHORT_INDEX_OFFSET: [usize; 16] =
        [3, 2, 1, 0, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2];
    const DIST_SHORT_VALUE_OFFSET: [i32; 16] =
        [0, 0, 0, 0, -1, 1, -2, 2, -3, 3, -1, 1, -2, 2, -3, 3];

    #[inline]
    pub(super) fn utf8_lut0(b: u8) -> u8 {
        match b {
            0..=8 | 11..=12 | 14..=31 | 127 => 0,
            9 | 10 | 13 => 4,
            32 => 8,
            34 | 39 => 16,
            37 => 20,
            40 | 60 | 91 | 123 => 24,
            41 | 62 | 93 | 125 => 28,
            44 | 58 | 59 => 32,
            46 => 36,
            61 => 40,
            48..=57 => 44,
            65 | 69 | 73 | 79 | 85 => 48,
            66..=90 => 52,
            97 | 101 | 105 | 111 | 117 => 56,
            98..=122 => 60,
            33..=126 => 12,
            128..=191 => b & 1,
            192..=255 => 2 | (b & 1),
        }
    }

    #[inline]
    pub(super) fn utf8_lut1(b: u8) -> u8 {
        match b {
            0..=32 | 127..=223 => 0,
            48..=57 | 65..=90 | 224..=255 => 2,
            97..=122 => 3,
            _ => 1,
        }
    }

    #[inline]
    pub(super) fn signed_lut2(b: u8) -> u8 {
        match b {
            0 => 0,
            1..=15 => 1,
            16..=63 => 2,
            64..=127 => 3,
            128..=191 => 4,
            192..=239 => 5,
            240..=254 => 6,
            255 => 7,
        }
    }

    #[inline]
    fn literal_context_id(mode: u8, p1: u8, p2: u8) -> usize {
        match mode {
            0 => (p1 & 0x3F) as usize,
            1 => (p1 >> 2) as usize,
            2 => (utf8_lut0(p1) | utf8_lut1(p2)) as usize,
            _ => (((signed_lut2(p1)) << 3) | signed_lut2(p2)) as usize,
        }
    }

    struct BrBitReader<'a> {
        data: &'a [u8],
        bit_pos: usize,
        total_bits: usize,
    }

    impl<'a> BrBitReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self {
                data,
                bit_pos: 0,
                total_bits: data.len().saturating_mul(8),
            }
        }

        #[inline]
        fn peek_bits(&self, n: usize) -> u32 {
            if n == 0 || self.bit_pos >= self.total_bits {
                return 0;
            }
            let byte_idx = self.bit_pos >> 3;
            let bit_off = self.bit_pos & 7;
            let end = (byte_idx + 5).min(self.data.len());
            let mut acc = 0u64;
            for (k, &b) in self.data[byte_idx..end].iter().enumerate() {
                acc |= (b as u64) << (k * 8);
            }
            ((acc >> bit_off) & ((1u64 << n) - 1)) as u32
        }

        #[inline]
        fn consume(&mut self, n: usize) -> Result<(), String> {
            let next = self
                .bit_pos
                .checked_add(n)
                .filter(|&p| p <= self.total_bits)
                .ok_or_else(|| "brotli: unexpected end of bitstream".to_string())?;
            self.bit_pos = next;
            Ok(())
        }

        #[inline]
        fn read_bits(&mut self, n: usize) -> Result<u32, String> {
            if n == 0 {
                return Ok(0);
            }
            let v = self.peek_bits(n);
            self.consume(n)?;
            Ok(v)
        }

        fn align_to_byte(&mut self) -> Result<(), String> {
            let rem = self.bit_pos & 7;
            if rem != 0 {
                let pad = self.read_bits(8 - rem)?;
                if pad != 0 {
                    return Err("brotli: non-zero padding bits".into());
                }
            }
            Ok(())
        }

        fn read_aligned_slice(&mut self, len: usize) -> Result<&'a [u8], String> {
            self.align_to_byte()?;
            let start = self.bit_pos >> 3;
            let end = start
                .checked_add(len)
                .filter(|&e| e <= self.data.len())
                .ok_or_else(|| "brotli: unexpected end of aligned payload".to_string())?;
            self.bit_pos = end * 8;
            Ok(&self.data[start..end])
        }

        fn is_at_end(&self) -> bool {
            (self.bit_pos >> 3) == self.data.len()
        }
    }

    #[derive(Clone, Copy, Default)]
    struct BrHuffEntry {
        bits: u8,
        val: u16,
    }

    struct BrHuffTable {
        single: bool,
        root: [BrHuffEntry; 256],
        sub: Vec<BrHuffEntry>,
    }

    impl BrHuffTable {
        fn single_symbol(sym: u16) -> Self {
            let mut root = [BrHuffEntry::default(); 256];
            root[0] = BrHuffEntry { bits: 0, val: sym };
            Self {
                single: true,
                root,
                sub: Vec::new(),
            }
        }

        fn build_canonical(code_lengths: &[u8]) -> Result<Self, String> {
            let mut bl_count = [0u32; 16];
            let mut max_len = 0u8;
            let mut non_zero = 0usize;
            let mut last_sym = 0u16;

            for (sym, &len) in code_lengths.iter().enumerate() {
                if len > 15 {
                    return Err("brotli: Huffman code length exceeds 15".into());
                }
                if len > 0 {
                    bl_count[len as usize] += 1;
                    if len > max_len {
                        max_len = len;
                    }
                    non_zero += 1;
                    last_sym = sym as u16;
                }
            }

            if non_zero == 0 {
                return Err("brotli: empty Huffman prefix code".into());
            }
            if non_zero == 1 {
                return Ok(Self::single_symbol(last_sym));
            }

            let mut kraft = 0u32;
            for bits in 1..=15 {
                kraft += bl_count[bits] * (32768u32 >> bits);
            }
            if kraft != 32768 {
                return Err("brotli: incomplete or oversubscribed Huffman prefix code".into());
            }

            let mut next_code = [0u32; 16];
            let mut code = 0u32;
            for bits in 1..=15 {
                code = (code + bl_count[bits - 1]) << 1;
                next_code[bits] = code;
            }

            let mut root = [BrHuffEntry::default(); 256];
            let mut sub_max_len = [0u8; 256];
            let mut lsb_codes = Vec::with_capacity(non_zero);

            for (sym, &len) in code_lengths.iter().enumerate() {
                if len == 0 {
                    continue;
                }
                let msb = next_code[len as usize];
                next_code[len as usize] = msb + 1;
                let lsb = msb.reverse_bits() >> (32 - len as u32);
                if len <= 8 {
                    let step = 1usize << len;
                    let mut idx = lsb as usize;
                    while idx < 256 {
                        root[idx] = BrHuffEntry {
                            bits: len,
                            val: sym as u16,
                        };
                        idx += step;
                    }
                } else {
                    let p = (lsb & 0xFF) as usize;
                    if len > sub_max_len[p] {
                        sub_max_len[p] = len;
                    }
                    lsb_codes.push((sym as u16, len, lsb));
                }
            }

            let mut sub = Vec::new();
            if max_len > 8 {
                for p in 0..256 {
                    if sub_max_len[p] > 8 {
                        let sub_bits = sub_max_len[p] - 8;
                        let offset = sub.len();
                        sub.resize(offset + (1usize << sub_bits), BrHuffEntry::default());
                        root[p] = BrHuffEntry {
                            bits: 8 + sub_bits,
                            val: offset as u16,
                        };
                    }
                }
                for (sym, len, lsb) in lsb_codes {
                    let p = (lsb & 0xFF) as usize;
                    let base = root[p].val as usize;
                    let sub_bits = (root[p].bits - 8) as usize;
                    let sub_size = 1usize << sub_bits;
                    let sub_len = len - 8;
                    let step = 1usize << sub_len;
                    let mut idx = (lsb >> 8) as usize;
                    while idx < sub_size {
                        sub[base + idx] = BrHuffEntry {
                            bits: sub_len,
                            val: sym,
                        };
                        idx += step;
                    }
                }
            }

            Ok(Self {
                single: false,
                root,
                sub,
            })
        }

        fn read(br: &mut BrBitReader<'_>, alphabet_size: usize) -> Result<Self, String> {
            let hskip = br.read_bits(2)?;
            if hskip == 1 {
                Self::read_simple(br, alphabet_size)
            } else {
                Self::read_complex(br, hskip as usize, alphabet_size)
            }
        }

        fn read_simple(br: &mut BrBitReader<'_>, alphabet_size: usize) -> Result<Self, String> {
            let nsym = br.read_bits(2)? as usize + 1;
            let alphabet_bits = if alphabet_size <= 1 {
                0
            } else {
                (usize::BITS - (alphabet_size - 1).leading_zeros()) as usize
            };

            let mut syms = [0usize; 4];
            for i in 0..nsym {
                let s = br.read_bits(alphabet_bits)? as usize;
                if s >= alphabet_size {
                    return Err("brotli: simple prefix code symbol out of range".into());
                }
                if syms[..i].contains(&s) {
                    return Err("brotli: duplicate symbol in simple prefix code".into());
                }
                syms[i] = s;
            }

            if nsym == 1 {
                return Ok(Self::single_symbol(syms[0] as u16));
            }

            let mut lens = vec![0u8; alphabet_size];
            match nsym {
                2 => {
                    lens[syms[0]] = 1;
                    lens[syms[1]] = 1;
                }
                3 => {
                    lens[syms[0]] = 1;
                    lens[syms[1]] = 2;
                    lens[syms[2]] = 2;
                }
                _ => {
                    let tree_select = br.read_bits(1)?;
                    if tree_select == 0 {
                        lens[syms[0]] = 2;
                        lens[syms[1]] = 2;
                        lens[syms[2]] = 2;
                        lens[syms[3]] = 2;
                    } else {
                        lens[syms[0]] = 1;
                        lens[syms[1]] = 2;
                        lens[syms[2]] = 3;
                        lens[syms[3]] = 3;
                    }
                }
            }
            Self::build_canonical(&lens)
        }

        fn read_complex(
            br: &mut BrBitReader<'_>,
            hskip: usize,
            alphabet_size: usize,
        ) -> Result<Self, String> {
            let mut cl_lens = [0u8; 18];
            let mut space = 32i32;
            let mut num_codes = 0usize;

            for &sym in &CL_CODE_ORDER[hskip..] {
                if space <= 0 {
                    break;
                }
                let peek = br.peek_bits(4) as usize;
                let (val, bits) = CL_CODE_LEN_MAP[peek];
                br.consume(bits as usize)?;
                cl_lens[sym] = val;
                if val != 0 {
                    space -= 32 >> val;
                    num_codes += 1;
                }
            }
            if num_codes == 0 || (num_codes != 1 && space != 0) {
                return Err("brotli: invalid code-length prefix code".into());
            }
            let cl_tree = Self::build_canonical(&cl_lens)?;

            let mut code_lengths = vec![0u8; alphabet_size];
            let mut symbol = 0usize;
            let mut prev_code_len = 8u8;
            let mut repeat = 0usize;
            let mut repeat_code_len = 0u8;
            let mut sym_space = 32768i32;

            while symbol < alphabet_size && sym_space > 0 {
                let cl = cl_tree.read_symbol(br)? as u8;
                if cl < 16 {
                    repeat = 0;
                    code_lengths[symbol] = cl;
                    symbol += 1;
                    if cl != 0 {
                        prev_code_len = cl;
                        sym_space -= 32768 >> cl;
                    }
                } else {
                    let extra_bits = (cl - 14) as usize;
                    let new_len = if cl == 16 { prev_code_len } else { 0 };
                    if repeat_code_len != new_len {
                        repeat = 0;
                        repeat_code_len = new_len;
                    }
                    let old_repeat = repeat;
                    let shifted = if repeat > 0 {
                        (repeat - 2)
                            .checked_shl(extra_bits as u32)
                            .ok_or_else(|| "brotli: code length repeat overflow".to_string())?
                    } else {
                        0
                    };
                    repeat = shifted
                        .checked_add(br.read_bits(extra_bits)? as usize + 3)
                        .ok_or_else(|| "brotli: code length repeat overflow".to_string())?;
                    let delta = repeat
                        .checked_sub(old_repeat)
                        .ok_or_else(|| "brotli: code length repeat underflow".to_string())?;
                    if symbol.checked_add(delta).map_or(true, |n| n > alphabet_size) {
                        return Err("brotli: code length repeat overflows alphabet".into());
                    }
                    if repeat_code_len != 0 {
                        for slot in &mut code_lengths[symbol..symbol + delta] {
                            *slot = repeat_code_len;
                        }
                        sym_space -= (delta as i32) * (32768 >> repeat_code_len);
                    }
                    symbol += delta;
                }
            }

            if sym_space != 0 {
                return Err("brotli: complex prefix code Kraft sum mismatch".into());
            }
            Self::build_canonical(&code_lengths)
        }

        #[inline]
        fn read_symbol(&self, br: &mut BrBitReader<'_>) -> Result<u16, String> {
            if self.single {
                return Ok(self.root[0].val);
            }
            let entry = self.root[br.peek_bits(8) as usize];
            if entry.bits == 0 {
                return Err("brotli: invalid Huffman code".into());
            }
            if entry.bits <= 8 {
                br.consume(entry.bits as usize)?;
                Ok(entry.val)
            } else {
                br.consume(8)?;
                let sub_bits = (entry.bits - 8) as usize;
                let sub_idx = entry.val as usize + br.peek_bits(sub_bits) as usize;
                let sub = self.sub[sub_idx];
                if sub.bits == 0 {
                    return Err("brotli: invalid Huffman sub-code".into());
                }
                br.consume(sub.bits as usize)?;
                Ok(sub.val)
            }
        }
    }

    struct BlockState {
        nbltypes: usize,
        btype: usize,
        prev_btype: usize,
        blen: u32,
        btype_tree: Option<BrHuffTable>,
        blen_tree: Option<BrHuffTable>,
    }

    impl BlockState {
        fn read(br: &mut BrBitReader<'_>) -> Result<Self, String> {
            let nbltypes = read_var_1_to_256(br)?;
            if nbltypes >= 2 {
                let btype_tree = BrHuffTable::read(br, nbltypes + 2)?;
                let blen_tree = BrHuffTable::read(br, 26)?;
                let blen = read_block_len(br, &blen_tree)?;
                Ok(Self {
                    nbltypes,
                    btype: 0,
                    prev_btype: 1,
                    blen,
                    btype_tree: Some(btype_tree),
                    blen_tree: Some(blen_tree),
                })
            } else {
                Ok(Self {
                    nbltypes: 1,
                    btype: 0,
                    prev_btype: 1,
                    blen: 1 << 24,
                    btype_tree: None,
                    blen_tree: None,
                })
            }
        }

        #[inline]
        fn step(&mut self, br: &mut BrBitReader<'_>) -> Result<usize, String> {
            if self.blen == 0 {
                if let (Some(bt), Some(bl)) = (&self.btype_tree, &self.blen_tree) {
                    let sym = bt.read_symbol(br)? as usize;
                    let next = match sym {
                        0 => self.prev_btype,
                        1 => {
                            if self.btype + 1 == self.nbltypes {
                                0
                            } else {
                                self.btype + 1
                            }
                        }
                        s => s - 2,
                    };
                    if next >= self.nbltypes {
                        return Err("brotli: block type out of range".into());
                    }
                    self.prev_btype = self.btype;
                    self.btype = next;
                    self.blen = read_block_len(br, bl)?;
                } else {
                    self.blen = 1 << 24;
                }
            }
            self.blen -= 1;
            Ok(self.btype)
        }
    }

    fn read_wbits(br: &mut BrBitReader<'_>) -> Result<u32, String> {
        if br.read_bits(1)? == 0 {
            return Ok(16);
        }
        let n = br.read_bits(3)?;
        if n != 0 {
            return Ok(17 + n);
        }
        let m = br.read_bits(3)?;
        match m {
            0 => Ok(17),
            1 => Err("brotli: reserved WBITS header value".into()),
            _ => Ok(8 + m),
        }
    }

    fn read_var_1_to_256(br: &mut BrBitReader<'_>) -> Result<usize, String> {
        if br.read_bits(1)? == 0 {
            return Ok(1);
        }
        let nbits = br.read_bits(3)? as usize;
        if nbits == 0 {
            return Ok(2);
        }
        Ok((1usize << nbits) + 1 + br.read_bits(nbits)? as usize)
    }

    fn read_block_len(br: &mut BrBitReader<'_>, tree: &BrHuffTable) -> Result<u32, String> {
        let code = tree.read_symbol(br)? as usize;
        if code >= BLOCK_LEN_BASE.len() {
            return Err("brotli: block length code out of range".into());
        }
        Ok(BLOCK_LEN_BASE[code] + br.read_bits(BLOCK_LEN_NBITS[code] as usize)?)
    }

    fn read_context_map(
        br: &mut BrBitReader<'_>,
        map_size: usize,
        num_trees: usize,
    ) -> Result<Vec<u8>, String> {
        if num_trees < 2 {
            return Ok(vec![0u8; map_size]);
        }
        let use_rle = br.read_bits(1)? != 0;
        let rlemax = if use_rle {
            br.read_bits(4)? as usize + 1
        } else {
            0
        };
        let tree = BrHuffTable::read(br, num_trees + rlemax)?;
        let mut map = Vec::with_capacity(map_size);
        while map.len() < map_size {
            let code = tree.read_symbol(br)? as usize;
            if code == 0 {
                map.push(0);
            } else if code <= rlemax {
                let reps = (1usize << code) + br.read_bits(code)? as usize;
                if map.len() + reps > map_size {
                    return Err("brotli: context map RLE overflow".into());
                }
                map.resize(map.len() + reps, 0);
            } else {
                map.push((code - rlemax) as u8);
            }
        }

        if br.read_bits(1)? != 0 {
            let mut mtf: [u8; 256] = core::array::from_fn(|i| i as u8);
            for slot in &mut map {
                let idx = *slot as usize;
                let val = mtf[idx];
                *slot = val;
                if idx > 0 {
                    mtf.copy_within(0..idx, 1);
                    mtf[0] = val;
                }
            }
        }

        for &v in &map {
            if (v as usize) >= num_trees {
                return Err("brotli: context map index exceeds tree count".into());
            }
        }
        Ok(map)
    }

    pub(super) fn decompress(input: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
        let mut br = BrBitReader::new(input);
        let wbits = read_wbits(&mut br)?;
        let max_backward_distance = (1usize << wbits) - 16;

        let mut output = Vec::new();
        let mut dist_rb = [16usize, 15, 11, 4];
        let mut dist_rb_idx = 0usize;

        loop {
            let is_last = br.read_bits(1)? != 0;
            if is_last && br.read_bits(1)? != 0 {
                br.align_to_byte()?;
                break;
            }

            let mnibbles_code = br.read_bits(2)?;
            if mnibbles_code == 3 {
                if br.read_bits(1)? != 0 {
                    return Err("brotli: non-zero metadata reserved bit".into());
                }
                let mskip_bytes = br.read_bits(2)? as usize;
                let mskip_len = if mskip_bytes == 0 {
                    0
                } else {
                    let raw = br.read_bits(mskip_bytes * 8)? as usize;
                    if mskip_bytes > 1 && (raw >> ((mskip_bytes - 1) * 8)) == 0 {
                        return Err("brotli: non-canonical metadata length".into());
                    }
                    raw + 1
                };
                let _ = br.read_aligned_slice(mskip_len)?;
                if is_last {
                    break;
                }
                continue;
            }

            let mnibbles = mnibbles_code as usize + 4;
            let raw_mlen = br.read_bits(mnibbles * 4)? as usize;
            if mnibbles > 4 && (raw_mlen >> ((mnibbles - 1) * 4)) == 0 {
                return Err("brotli: non-canonical MLEN encoding".into());
            }
            let mlen = raw_mlen + 1;
            if output.len().checked_add(mlen).map_or(true, |n| n > max_out) {
                return Err(format!("brotli: output exceeds max_out limit ({max_out})"));
            }

            if !is_last && br.read_bits(1)? != 0 {
                let raw = br.read_aligned_slice(mlen)?;
                output.extend_from_slice(raw);
                continue;
            }

            output.reserve(mlen.min(64 * 1024));
            decode_compressed_metablock(
                &mut br,
                mlen,
                max_backward_distance,
                &mut dist_rb,
                &mut dist_rb_idx,
                &mut output,
            )?;

            if is_last {
                br.align_to_byte()?;
                break;
            }
        }

        if !br.is_at_end() {
            return Err("brotli: trailing bytes after final meta-block".into());
        }
        Ok(output)
    }

    fn decode_compressed_metablock(
        br: &mut BrBitReader<'_>,
        mlen: usize,
        max_backward_distance: usize,
        dist_rb: &mut [usize; 4],
        dist_rb_idx: &mut usize,
        output: &mut Vec<u8>,
    ) -> Result<(), String> {
        let mut blk_l = BlockState::read(br)?;
        let mut blk_i = BlockState::read(br)?;
        let mut blk_d = BlockState::read(br)?;

        let npostfix = br.read_bits(2)? as usize;
        let ndirect = (br.read_bits(4)? as usize) << npostfix;
        let postfix_mask = (1usize << npostfix) - 1;

        let mut context_modes = Vec::with_capacity(blk_l.nbltypes);
        for _ in 0..blk_l.nbltypes {
            context_modes.push(br.read_bits(2)? as u8);
        }

        let ntrees_l = read_var_1_to_256(br)?;
        let cmap_l = read_context_map(br, blk_l.nbltypes * 64, ntrees_l)?;
        let ntrees_d = read_var_1_to_256(br)?;
        let cmap_d = read_context_map(br, blk_d.nbltypes * 4, ntrees_d)?;

        let mut lit_trees = Vec::with_capacity(ntrees_l);
        for _ in 0..ntrees_l {
            lit_trees.push(BrHuffTable::read(br, 256)?);
        }
        let mut cmd_trees = Vec::with_capacity(blk_i.nbltypes);
        for _ in 0..blk_i.nbltypes {
            cmd_trees.push(BrHuffTable::read(br, 704)?);
        }
        let dist_alphabet_size = 16 + ndirect + (48 << npostfix);
        let mut dist_trees = Vec::with_capacity(ntrees_d);
        for _ in 0..ntrees_d {
            dist_trees.push(BrHuffTable::read(br, dist_alphabet_size)?);
        }

        let mut remaining = mlen;
        while remaining > 0 {
            let btype_i = blk_i.step(br)?;
            let cmd = cmd_trees[btype_i].read_symbol(br)? as usize;
            if cmd >= 704 {
                return Err("brotli: insert-and-copy command out of range".into());
            }
            let range_idx = cmd >> 6;
            let insert_code = CMD_RANGE_INSERT_OFF[range_idx] + ((cmd >> 3) & 7);
            let copy_code = CMD_RANGE_COPY_OFF[range_idx] + (cmd & 7);
            let implicit_dist_zero = cmd < 128;

            let insert_len = INSERT_LEN_BASE[insert_code] as usize
                + br.read_bits(INSERT_LEN_NBITS[insert_code] as usize)? as usize;
            let copy_len = COPY_LEN_BASE[copy_code] as usize
                + br.read_bits(COPY_LEN_NBITS[copy_code] as usize)? as usize;

            if insert_len > remaining {
                return Err("brotli: insert length exceeds meta-block remaining bytes".into());
            }
            for _ in 0..insert_len {
                let btype_l = blk_l.step(br)?;
                let len = output.len();
                let p1 = if len >= 1 { output[len - 1] } else { 0 };
                let p2 = if len >= 2 { output[len - 2] } else { 0 };
                let cid = literal_context_id(context_modes[btype_l], p1, p2);
                let tree_idx = cmap_l[btype_l * 64 + cid] as usize;
                let lit = lit_trees[tree_idx].read_symbol(br)? as u8;
                output.push(lit);
            }
            remaining -= insert_len;
            if remaining == 0 {
                break;
            }

            let max_distance = output.len().min(max_backward_distance);
            let (distance, push_rb) = if implicit_dist_zero {
                (dist_rb[(*dist_rb_idx + 3) & 3], false)
            } else {
                let btype_d = blk_d.step(br)?;
                let cid_d = (copy_len - 2).min(3);
                let tree_idx = cmap_d[btype_d * 4 + cid_d] as usize;
                let dcode = dist_trees[tree_idx].read_symbol(br)? as usize;
                let dist = if dcode < 16 {
                    let base = dist_rb[(*dist_rb_idx + DIST_SHORT_INDEX_OFFSET[dcode]) & 3] as i64;
                    let resolved = base + DIST_SHORT_VALUE_OFFSET[dcode] as i64;
                    if resolved <= 0 {
                        return Err("brotli: non-positive short distance".into());
                    }
                    resolved as usize
                } else if dcode < 16 + ndirect {
                    dcode - 15
                } else {
                    let d = dcode - ndirect - 16;
                    let ndistbits = 1 + (d >> (npostfix + 1));
                    let hcode = d >> npostfix;
                    let lcode = d & postfix_mask;
                    let dextra = br.read_bits(ndistbits)? as usize;
                    let offset = ((2 + (hcode & 1)) << ndistbits) - 4;
                    ((offset + dextra) << npostfix) + lcode + ndirect + 1
                };
                (dist, dcode > 0)
            };

            if distance > max_distance {
                return Err(
                    "brotli: static dictionary reference requires static dictionary".into(),
                );
            }
            if push_rb {
                dist_rb[*dist_rb_idx & 3] = distance;
                *dist_rb_idx = (*dist_rb_idx + 1) & 3;
            }
            if copy_len > remaining {
                return Err("brotli: copy length exceeds meta-block remaining bytes".into());
            }
            copy_overlap(output, distance, copy_len);
            remaining -= copy_len;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        let clean: Vec<u8> = hex.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        assert_eq!(clean.len() % 2, 0);
        let mut out = Vec::with_capacity(clean.len() / 2);
        for pair in clean.chunks_exact(2) {
            let hi = (pair[0] as char).to_digit(16).unwrap() as u8;
            let lo = (pair[1] as char).to_digit(16).unwrap() as u8;
            out.push((hi << 4) | lo);
        }
        out
    }

    fn crc32_rfc7932(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    struct LsbBitWriter {
        buf: Vec<u8>,
        bit_pos: usize,
    }

    impl LsbBitWriter {
        fn new() -> Self {
            Self {
                buf: Vec::new(),
                bit_pos: 0,
            }
        }

        fn write_bits(&mut self, val: u64, n: usize) {
            for i in 0..n {
                let byte_idx = self.bit_pos >> 3;
                let bit_off = self.bit_pos & 7;
                if byte_idx == self.buf.len() {
                    self.buf.push(0);
                }
                if ((val >> i) & 1) != 0 {
                    self.buf[byte_idx] |= 1u8 << bit_off;
                }
                self.bit_pos += 1;
            }
        }

        fn align_zero(&mut self) {
            let rem = self.bit_pos & 7;
            if rem != 0 {
                self.write_bits(0, 8 - rem);
            }
        }

        fn write_bytes_aligned(&mut self, bytes: &[u8]) {
            self.align_zero();
            self.buf.extend_from_slice(bytes);
            self.bit_pos += bytes.len() * 8;
        }

        fn finish(mut self) -> Vec<u8> {
            self.align_zero();
            self.buf
        }
    }

    /// Writes bits into a Zstd reverse bitstream (MSB-first in decode order -> pushed forward,
    /// then packed from LSB upwards with trailing sentinel `1` bit).
    struct ZstdRevBitWriter {
        bits: Vec<u8>,
    }

    impl ZstdRevBitWriter {
        fn new() -> Self {
            Self { bits: Vec::new() }
        }

        fn push_msb(&mut self, val: u64, n: usize) {
            for i in (0..n).rev() {
                self.bits.push(((val >> i) & 1) as u8);
            }
        }

        fn finish(self) -> Vec<u8> {
            let mut w = LsbBitWriter::new();
            for &b in self.bits.iter().rev() {
                w.write_bits(b as u64, 1);
            }
            w.write_bits(1, 1);
            w.finish()
        }
    }

    fn fse_find_prev(table: &zstd::FseTable, sym: u8, target_next: usize) -> (usize, usize, usize) {
        for (state, e) in table.entries.iter().enumerate() {
            if e.symbol == sym {
                let base = e.baseline as usize;
                let span = 1usize << e.num_bits;
                if target_next >= base && target_next < base + span {
                    return (state, target_next - base, e.num_bits as usize);
                }
            }
        }
        panic!("no FSE transition found for sym={sym}, target_next={target_next}");
    }

    fn fse_any_state(table: &zstd::FseTable, sym: u8) -> usize {
        table
            .entries
            .iter()
            .position(|e| e.symbol == sym)
            .expect("symbol present in FSE table")
    }

    #[test]
    fn phase4a_zstd_raw_rle_compressed_fse_huffman_and_checksum() {
        // 1. Verify XXH64 implementation against official test vectors (seed 0).
        assert_eq!(zstd::xxh64(b"", 0), 0xEF46_DB37_51D8_E999);
        assert_eq!(zstd::xxh64(b"abc", 0), 0x44BC_2CF5_AD77_0999);
        assert_eq!(zstd::xxh64(b"hello world", 0), 0x45AB_6734_B21E_6968);
        assert_eq!(
            zstd::xxh64(b"The quick brown fox jumps over the lazy dog", 0),
            0x0B24_2D36_1FDA_71BC
        );

        // 2. Official libzstd reference frames (empty, raw, RLE-pattern, FSE+1-stream Huffman,
        //    and FSE+4-stream Huffman with content checksums).
        let empty_frame = hex_to_bytes("28b52ffd240001000099e9d851");
        assert_eq!(decompress_zstd(&empty_frame, 1024).unwrap(), b"");

        let hello_frame = hex_to_bytes("28b52ffd240b59000068656c6c6f20776f726c6468691eb2");
        assert_eq!(decompress_zstd(&hello_frame, 1024).unwrap(), b"hello world");

        let zstd_rle_frame = hex_to_bytes("28b52ffd642c004d0000105a5a0100272ac00283a310ba");
        assert_eq!(decompress_zstd(&zstd_rle_frame, 1024).unwrap(), vec![b'Z'; 300]);

        let zstd_rep_expected = "alpha-0123456789/beta-9876543210/gamma-abcdef! ".repeat(24);
        let zstd_rep_frame = hex_to_bytes(
            "28b52ffd646803c50100f402616c7068612d303132333435363738392f626574\
             612d393837363534333231302f67616d6d612d61626364656621200100b741fe\
             aa0cd61d51e9",
        );
        assert_eq!(
            decompress_zstd(&zstd_rep_frame, 4096).unwrap(),
            zstd_rep_expected.as_bytes()
        );

        let mut varied_expected = String::new();
        for i in 0..40 {
            varied_expected.push_str(&format!(
                "item_{i}:{{\"k\":\"val_{}\",\"n\":{},\"ok\":true}};",
                i % 7,
                i * 13
            ));
        }
        let zstd_varied_frame = hex_to_bytes(
            "28b52ffd642d05ed0600b20c201980b9d006dab8bd7facdb2132b0f47b65f74e\
             2995506e420a0425733fa3bd8c4e9ef9b8ff7dbd4d7c6d392d677195ef64e3b8\
             cca64e3d2dfddeb9646d5d65852aadf7ee1adb3229716e683c89e6b03c690a8b\
             bc8bf1ca8a6868a6f39f6d6a6b92000b098483c561280c86410ea36018862006\
             0212c6612886c241100489854055a8114075beff1d90334b07112414610a1166\
             da0ff9c7b8b85aac2f1bed7d5b6b5f97a9260be53979bb0ddfd4c8c5851189ae\
             051e2a0a2a542548831282402107a3bad2904994416a8018672c74c01209d334\
             6088ad45c0af026f313f2b",
        );
        assert_eq!(
            decompress_zstd(&zstd_varied_frame, 8192).unwrap(),
            varied_expected.as_bytes()
        );

        let mut four_stream_expected = String::new();
        for i in 0..36usize {
            let c1 = (65 + (i % 26)) as u8 as char;
            let c2 = (97 + ((i * 3) % 26)) as u8 as char;
            four_stream_expected.push_str(&format!(
                "rec#{:02x}=[x={},y={},tag={}{}];",
                i,
                (i * 37 + 11) % 997,
                (i * 53 + 29) % 991,
                c1,
                c2
            ));
        }
        let zstd_4stream_frame = hex_to_bytes(
            "28b52ffd64e602550b0096123923f096d206511964b13bf01f7d808293d6882c\
             7648c6bbbbbb7b47c9642cb2896c222f01320032002e001374673a6280ad9d20\
             05c74eec206036fb7106f2be2628d93202c66b82185fb944018b1379a0b63541\
             fffa682ca500309a4eacb92171d8b5d484347c1b331e0caa89988d85eb51d228\
             749e23c9a22ad70421f69470b9eaf80441295c13a4764b0e166f052618ead7cc\
             ef5c6c9af25ec4029519eb3f2a9ee7e4a0782e7e3381df3b46827bd59e12718d\
             faa3402c2b55f73c58958b64b96675a690d7cc96f76e78db57c6aa9b9b9ae6b9\
             c9999b6562de7ae97adc8e3e19a777dd0f8087a86134f5a5b49f0190a3247910\
             70691d200d2f148d0600c282266575a4c150622dc1d89c11ee594b606c6404d7\
             d6e2ab0c0194c54c0cd8b5dcf12ad99a1c6c74c122e674f618223919ac817414\
             eb0196c63037f7667fec1f345f562919b95185d190194cd1a3899cc32e02fe0f\
             5e1f4f2d3dea0b053e7e426c7b1ff0f45d9ba12a98399999",
        );
        assert_eq!(
            decompress_zstd(&zstd_4stream_frame, 8192).unwrap(),
            four_stream_expected.as_bytes()
        );

        // 3. Multi-frame stream with Skippable frame + Raw block + RLE block + Compressed block
        //    (Predefined FSE sequences exercising explicit offset, Repeat_Offset1, ll==0 Repeat_Offset2,
        //     Direct 4-bit Huffman literals, Treeless literals in block 2, Repeat_Mode, and checksum).
        let mut multi = Vec::new();
        // Skippable frame (magic 0x184D2A53, 4 bytes metadata)
        multi.extend_from_slice(&0x184D_2A53u32.to_le_bytes());
        multi.extend_from_slice(&4u32.to_le_bytes());
        multi.extend_from_slice(b"SKIP");

        // Frame A: Raw block ("Hi") + RLE block ("!!!!") + checksum
        let frame_a_expected = b"Hi!!!!";
        multi.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        multi.push(0x24); // Single_Segment=1, Checksum=1, FCS=1 byte
        multi.push(frame_a_expected.len() as u8);
        // Raw block: last=0, type=0, size=2
        let hdr_raw = (2u32 << 3) | (0 << 1);
        multi.extend_from_slice(&hdr_raw.to_le_bytes()[..3]);
        multi.extend_from_slice(b"Hi");
        // RLE block: last=1, type=1, size=4
        let hdr_rle = (4u32 << 3) | (1 << 1) | 1;
        multi.extend_from_slice(&hdr_rle.to_le_bytes()[..3]);
        multi.push(b'!');
        multi.extend_from_slice(&(zstd::xxh64(frame_a_expected, 0) as u32).to_le_bytes());

        // Frame B: Block 1 (Direct 4-bit Huffman literals + 3 Predefined FSE sequences covering
        // explicit offset, Repeat_Offset1, and ll==0 Repeat_Offset2) + Block 2 (Treeless literals
        // + Repeat_Mode sequence tables).
        let ll_tbl = zstd::default_ll_table();
        let of_tbl = zstd::default_of_table();
        let ml_tbl = zstd::default_ml_table();

        // Direct 4-bit Huffman table with 8 equal-weight symbols (max_bits=3):
        // '!'(33)=000, 'A'(65)=001, 'B'(66)=010, 'C'(67)=011, 'D'(68)=100, 'W'(87)=101, 'X'(88)=110, 'Y'(89)=111.
        let mut huff_desc = Vec::new();
        huff_desc.push(127 + 89); // direct 4-bit weights for symbols 0..89 (implied last = 89 = 'Y')
        let mut raw_weights = vec![0u8; 89];
        for &s in &[b'!', b'A', b'B', b'C', b'D', b'W', b'X'] {
            raw_weights[s as usize] = 1;
        }
        for pair in raw_weights.chunks(2) {
            let hi = pair[0];
            let lo = *pair.get(1).unwrap_or(&0);
            huff_desc.push((hi << 4) | lo);
        }
        let encode_huff = |bytes: &[u8]| -> Vec<u8> {
            let mut bw = ZstdRevBitWriter::new();
            for &b in bytes {
                let code = match b {
                    b'!' => 0u64,
                    b'A' => 1,
                    b'B' => 2,
                    b'C' => 3,
                    b'D' => 4,
                    b'W' => 5,
                    b'X' => 6,
                    b'Y' => 7,
                    _ => unreachable!(),
                };
                bw.push_msb(code, 3);
            }
            bw.finish()
        };
        let b1_lit_stream = encode_huff(b"ABCDXY!");
        let b1_lit_payload_len = huff_desc.len() + b1_lit_stream.len();
        let mut b1 = Vec::new();
        // Compressed_Literals_Block (type=2), single-stream (size_format=0), regen=7, comp=b1_lit_payload_len
        let lit_hdr1: u32 = 2 | ((7u32) << 4) | ((b1_lit_payload_len as u32) << 14);
        b1.extend_from_slice(&lit_hdr1.to_le_bytes()[..3]);
        b1.extend_from_slice(&huff_desc);
        b1.extend_from_slice(&b1_lit_stream);

        // Sequences section for Block 1: 3 sequences, Predefined modes (0x00)
        // Seq 0: ll_code=4 (0 extra), of_code=2 (extra=3 -> 4+3=7 -> offset=4), ml_code=1 (0 extra -> ml=4)
        // Seq 1: ll_code=2 (0 extra), of_code=0 (0 extra -> val=1 -> rep[0]=4), ml_code=1 (0 extra -> ml=4)
        // Seq 2: ll_code=0 (0 extra), of_code=0 (0 extra -> val=1 -> ll==0 => rep[1]=1), ml_code=1 (0 extra -> ml=4)
        let s2_ll = fse_any_state(&ll_tbl, 0);
        let s2_of = fse_any_state(&of_tbl, 0);
        let s2_ml = fse_any_state(&ml_tbl, 1);
        let (s1_ll, b1_ll, n1_ll) = fse_find_prev(&ll_tbl, 2, s2_ll);
        let (s1_of, b1_of, n1_of) = fse_find_prev(&of_tbl, 0, s2_of);
        let (s1_ml, b1_ml, n1_ml) = fse_find_prev(&ml_tbl, 1, s2_ml);
        let (s0_ll, b0_ll, n0_ll) = fse_find_prev(&ll_tbl, 4, s1_ll);
        let (s0_of, b0_of, n0_of) = fse_find_prev(&of_tbl, 2, s1_of);
        let (s0_ml, b0_ml, n0_ml) = fse_find_prev(&ml_tbl, 1, s1_ml);

        let mut sbw = ZstdRevBitWriter::new();
        // Decode order: init LL, OF, ML
        sbw.push_msb(s0_ll as u64, 6);
        sbw.push_msb(s0_of as u64, 5);
        sbw.push_msb(s0_ml as u64, 6);
        // Seq 0: extra OF (2 bits = 3), ML (0), LL (0); updates LL, ML, OF
        sbw.push_msb(3, 2);
        sbw.push_msb(b0_ll as u64, n0_ll);
        sbw.push_msb(b0_ml as u64, n0_ml);
        sbw.push_msb(b0_of as u64, n0_of);
        // Seq 1: extra OF (0), ML (0), LL (0); updates LL, ML, OF
        sbw.push_msb(b1_ll as u64, n1_ll);
        sbw.push_msb(b1_ml as u64, n1_ml);
        sbw.push_msb(b1_of as u64, n1_of);
        // Seq 2: extra OF (0), ML (0), LL (0); last sequence => no state updates
        let seq_bits = sbw.finish();
        b1.push(3); // nb_sequences = 3
        b1.push(0x00); // Predefined LL/OF/ML
        b1.extend_from_slice(&seq_bits);

        // Block 2: Treeless_Literals_Block (reusing Block 1's Huffman table) + Repeat_Mode (0xFC).
        let b2_lit_stream = encode_huff(b"ABCD");
        let mut b2 = Vec::new();
        let lit_hdr2: u32 = 3 | ((4u32) << 4) | ((b2_lit_stream.len() as u32) << 14);
        b2.extend_from_slice(&lit_hdr2.to_le_bytes()[..3]);
        b2.extend_from_slice(&b2_lit_stream);
        let mut sbw2 = ZstdRevBitWriter::new();
        sbw2.push_msb(fse_any_state(&ll_tbl, 4) as u64, 6);
        sbw2.push_msb(fse_any_state(&of_tbl, 0) as u64, 5);
        sbw2.push_msb(fse_any_state(&ml_tbl, 0) as u64, 6);
        b2.push(1); // nb_sequences = 1
        b2.push(0xFC); // LL=Repeat(3), OF=Repeat(3), ML=Repeat(3), Reserved=0
        b2.extend_from_slice(&sbw2.finish());

        let frame_b_expected = b"ABCDABCDXYCDXYYYYY!ABCDDDD";
        multi.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        multi.push(0x24); // Single_Segment=1, Checksum=1, FCS=1 byte
        multi.push(frame_b_expected.len() as u8);
        let hdr_b1 = ((b1.len() as u32) << 3) | (2 << 1);
        multi.extend_from_slice(&hdr_b1.to_le_bytes()[..3]);
        multi.extend_from_slice(&b1);
        let hdr_b2 = ((b2.len() as u32) << 3) | (2 << 1) | 1;
        multi.extend_from_slice(&hdr_b2.to_le_bytes()[..3]);
        multi.extend_from_slice(&b2);
        multi.extend_from_slice(&(zstd::xxh64(frame_b_expected, 0) as u32).to_le_bytes());

        let mut multi_expected = Vec::new();
        multi_expected.extend_from_slice(frame_a_expected);
        multi_expected.extend_from_slice(frame_b_expected);
        assert_eq!(decompress_zstd(&multi, 1024).unwrap(), multi_expected);

        // 4. Content-Encoding dispatcher & helper checks
        assert!(is_supported_in_process_encoding("zstd"));
        assert!(is_supported_in_process_encoding(" BR "));
        assert!(!is_supported_in_process_encoding("gzip"));
        assert!(!is_supported_in_process_encoding("identity"));

        assert_eq!(
            decompress_content_encoding("zstd", &hello_frame, 1024).unwrap(),
            b"hello world"
        );
        assert_eq!(
            decompress_content_encoding("identity, ZSTD", &hello_frame, 1024).unwrap(),
            b"hello world"
        );
        assert_eq!(
            decompress_content_encoding("", b"plain", 1024).unwrap(),
            b"plain"
        );
        assert!(decompress_content_encoding("lz4", b"data", 1024).is_err());

        // Corrupted checksum must fail cleanly.
        let mut bad_csum = hello_frame.clone();
        *bad_csum.last_mut().unwrap() ^= 0xFF;
        assert!(decompress_zstd(&bad_csum, 1024).is_err());
    }

    #[test]
    fn phase4a_brotli_uncompressed_and_lz77_compressed_and_fuzz_guards() {
        // 1. Verify RFC 7932 §7.1 context lookup tables match official RFC CRC-32 values.
        let lut0: Vec<u8> = (0u8..=255).map(brotli::utf8_lut0).collect();
        let lut1: Vec<u8> = (0u8..=255).map(brotli::utf8_lut1).collect();
        let lut2: Vec<u8> = (0u8..=255).map(brotli::signed_lut2).collect();
        assert_eq!(crc32_rfc7932(&lut0), 0x8E91_EFB7);
        assert_eq!(crc32_rfc7932(&lut1), 0xD01A_32F4);
        assert_eq!(crc32_rfc7932(&lut2), 0x0DD7_A0D6);

        // 2. Empty Brotli streams (WBITS=16 -> 0x06, WBITS=22 -> 0x3B).
        assert_eq!(decompress_brotli(&[0x06], 1024).unwrap(), b"");
        assert_eq!(decompress_brotli(&[0x3B], 1024).unwrap(), b"");

        // 3. Uncompressed meta-block + Metadata meta-block + Final empty meta-block.
        let mut bw = LsbBitWriter::new();
        bw.write_bits(0, 1); // WBITS = 16
        // Metadata meta-block: ISLAST=0, MNIBBLES=3(0b11), RESERVED=0, MSKIPBYTES=1, MSKIPLEN-1=3 (4 bytes)
        bw.write_bits(0, 1);
        bw.write_bits(3, 2);
        bw.write_bits(0, 1);
        bw.write_bits(1, 2);
        bw.write_bits(3, 8);
        bw.write_bytes_aligned(b"META");
        // Uncompressed meta-block: ISLAST=0, MNIBBLES=0 (4 nibbles), MLEN-1=10 (11 bytes), ISUNCOMPRESSED=1
        bw.write_bits(0, 1);
        bw.write_bits(0, 2);
        bw.write_bits(10, 16);
        bw.write_bits(1, 1);
        bw.write_bytes_aligned(b"hello world");
        // Final empty meta-block: ISLAST=1, ISLASTEMPTY=1
        bw.write_bits(1, 1);
        bw.write_bits(1, 1);
        let br_uncomp = bw.finish();
        assert_eq!(decompress_brotli(&br_uncomp, 1024).unwrap(), b"hello world");

        // 4. Real Google libbrotli LZ77+Huffman compressed payload (384 high-bit bytes -> 89 bytes).
        let mut pat = [0u8; 32];
        for (i, slot) in pat.iter_mut().enumerate() {
            *slot = 0x80 + (((i * 7 + 3) & 0x7F) as u8);
        }
        let mut br_bin_expected = Vec::with_capacity(384);
        for k in 0..12usize {
            let mut chunk = pat;
            chunk[k % 32] = 0x80 + (((k * 13 + 5) & 0x7F) as u8);
            br_bin_expected.extend_from_slice(&chunk);
        }
        let br_bin_stream = hex_to_bytes(
            "e22f0080911aa9696eb7eec029b9b407edd22eed52977669490b0209249040fa\
             742167135817bb29a698629aa6bd3dab98a2acb086384062511bcba266ef7d60\
             1f532ead4ff56c0c23c08255a80b6f91237ac59e8c2f8bd204",
        );
        assert_eq!(
            decompress_brotli(&br_bin_stream, 4096).unwrap(),
            br_bin_expected
        );

        // 5. Hand-crafted RFC 7932 compressed meta-block exercising explicit direct distance,
        //    implicit distance 0 (cmd < 128), overlapping periodic copy (distance < copy_len),
        //    and trailing literals termination before distance decode.
        //    Output: "ABABABABABAB!" (13 bytes):
        //      Cmd 0: cmd=145 (range 2: insert_code=2 (ilen=2), copy_code=1 (clen=3), explicit dist)
        //        literals 'A','B', dcode=17 (ndirect=4 => distance = 17-15 = 2) -> "ABABA" (dist_rb last=2)
        //      Cmd 1: cmd=5 (range 0: insert_code=0 (ilen=0), copy_code=5 (clen=7), implicit dist 0 => last=2)
        //        -> overlapping copy 7 bytes at distance 2: "BABABAB" -> "ABABABABABAB" (12 bytes)
        //      Cmd 2: cmd=8 (range 0: insert_code=1 (ilen=1), copy_code=0 (ignored at mlen!))
        //        literal '!' -> "ABABABABABAB!" (13 bytes, mlen reached => breaks before copy!)
        let mut cbw = LsbBitWriter::new();
        cbw.write_bits(0, 1); // WBITS = 16
        cbw.write_bits(1, 1); // ISLAST = 1
        cbw.write_bits(0, 1); // ISLASTEMPTY = 0
        cbw.write_bits(0, 2); // MNIBBLES = 4
        cbw.write_bits(12, 16); // MLEN = 13
        cbw.write_bits(0, 1); // NBLTYPESL = 1
        cbw.write_bits(0, 1); // NBLTYPESI = 1
        cbw.write_bits(0, 1); // NBLTYPESD = 1
        cbw.write_bits(0, 2); // NPOSTFIX = 0
        cbw.write_bits(4, 4); // NDIRECT = 4 (shifted by 0)
        cbw.write_bits(0, 2); // CMODE[0] = LSB6
        cbw.write_bits(0, 1); // NTREESL = 1
        cbw.write_bits(0, 1); // NTREESD = 1
        // HTREEL[0] (alphabet 256 -> 8 bits/sym): Simple 3-sym: 'A'(65)=0, '!'(33)=10(lsb 01), 'B'(66)=11.
        cbw.write_bits(1, 2); // hskip = 1 (simple)
        cbw.write_bits(2, 2); // nsym = 3
        cbw.write_bits(b'A' as u64, 8);
        cbw.write_bits(b'B' as u64, 8);
        cbw.write_bits(b'!' as u64, 8);
        // HTREEI[0] (alphabet 704 -> 10 bits/sym): Simple 3-sym: 5(len 1 -> '0'), 8 & 145 (len 2: 8='10'(lsb 01), 145='11')
        cbw.write_bits(1, 2); // hskip = 1
        cbw.write_bits(2, 2); // nsym = 3
        cbw.write_bits(5, 10);
        cbw.write_bits(8, 10);
        cbw.write_bits(145, 10);
        // HTREED[0] (alphabet 16 + 4 + 48 = 68 -> 7 bits/sym): Simple 1-sym: dcode=17 (0 bits!)
        cbw.write_bits(1, 2); // hskip = 1
        cbw.write_bits(0, 2); // nsym = 1
        cbw.write_bits(17, 7);
        // Payload:
        // Cmd 0 = 145 ('11')
        cbw.write_bits(0b11, 2);
        // Literals 'A' ('0'), 'B' ('11')
        cbw.write_bits(0b0, 1);
        cbw.write_bits(0b11, 2);
        // Distance dcode=17 consumes 0 bits!
        // Cmd 1 = 5 ('0') (implicit dist 0, 0 literals, 7 copy)
        cbw.write_bits(0b0, 1);
        // Cmd 2 = 8 ('10' -> LSB-first: bit0=1, bit1=0 => value 0b01)
        cbw.write_bits(0b01, 2);
        // Literal '!' ('10' -> LSB-first: bit0=1, bit1=0 => value 0b01)
        cbw.write_bits(0b01, 2);
        let br_lz77_hand = cbw.finish();
        assert_eq!(
            decompress_brotli(&br_lz77_hand, 1024).unwrap(),
            b"ABABABABABAB!"
        );

        // 6. Stacked RFC 9110 Content-Encoding: "br, zstd" (zstd applied second => decoded first).
        let stacked_zstd = {
            let mut f = Vec::new();
            f.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
            f.push(0x20); // Single_Segment=1, FCS=1 byte
            f.push(br_lz77_hand.len() as u8);
            let hdr = ((br_lz77_hand.len() as u32) << 3) | 1;
            f.extend_from_slice(&hdr.to_le_bytes()[..3]);
            f.extend_from_slice(&br_lz77_hand);
            f
        };
        assert_eq!(
            decompress_content_encoding("br, zstd", &stacked_zstd, 1024).unwrap(),
            b"ABABABABABAB!"
        );

        // 7. Static dictionary reference reports structured Err without panicking.
        let br_static_dict = hex_to_bytes(
            "1b4700608d54b5bfc4a1abeb969d1e33e09003872f0cfd21061eb294ae32c98c\
             10d5e3d6e9c63893ec5513fc03",
        );
        let dict_err = decompress_brotli(&br_static_dict, 1024).unwrap_err();
        assert!(
            dict_err.contains("static dictionary"),
            "unexpected error: {dict_err}"
        );

        // 8. Zip-bomb max_out caps & malformed/truncated/adversarial fuzz guards (zero panics).
        assert!(decompress_brotli(&br_bin_stream, 100).is_err());
        assert!(decompress_brotli(&br_uncomp, 5).is_err());

        // Zstd RLE zip-bomb claiming 65536 bytes with max_out=256.
        let mut zstd_bomb = Vec::new();
        zstd_bomb.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        zstd_bomb.push(0x00); // not single segment, no FCS
        zstd_bomb.push(0x30); // window_log = 16 (64 KiB)
        let rle_hdr = (65536u32 << 3) | (1 << 1) | 1;
        zstd_bomb.extend_from_slice(&rle_hdr.to_le_bytes()[..3]);
        zstd_bomb.push(b'A');
        assert!(decompress_zstd(&zstd_bomb, 256).is_err());
        assert_eq!(decompress_zstd(&zstd_bomb, 65536).unwrap().len(), 65536);

        // Truncated, empty, reserved-bit, and adversarial inputs must return Err, never panic.
        let hostile_zstd: &[&[u8]] = &[
            b"",
            b"\x28\xb5\x2f",
            b"\x00\x00\x00\x00",
            b"\x28\xb5\x2f\xfd",
            b"\x28\xb5\x2f\xfd\x08\x00",             // reserved FHD bit set
            b"\x28\xb5\x2f\xfd\x20\x05\x07\x00\x00", // reserved block type 3
            b"\x28\xb5\x2f\xfd\x20\x05\x0d\x00\x00\x00", // truncated compressed block
            b"\x28\xb5\x2f\xfd\x01\x00\x05\x01\x00\x00", // non-zero dict_id
            b"\x50\x2a\x4d\x18\xff\xff\xff\x7f",     // huge truncated skippable frame
            b"\x28\xb5\x2f\xfd\x00\xff\x01\x00\x00", // huge window_descriptor (2 TiB)
        ];
        for &case in hostile_zstd {
            assert!(decompress_zstd(case, 4096).is_err());
        }

        let hostile_brotli: &[&[u8]] = &[
            b"",
            b"\x11",                         // reserved WBITS (1 000 001)
            b"\x86",                         // non-zero padding bits after ISLASTEMPTY
            b"\x06\x00",                     // trailing byte after stream
            b"\x00\x00\x00",                 // truncated meta-block
            b"\x1c\x00",                     // metadata reserved bit = 1
            b"\x02\x00\x00\x00",             // non-canonical MLEN or truncated
            b"\xff\xff\xff\xff\xff\xff\xff", // garbage
        ];
        for &case in hostile_brotli {
            assert!(decompress_brotli(case, 4096).is_err());
        }

        // Deterministic pseudo-random fuzz sweep: neither decoder may panic on any input.
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        for len in 0..64usize {
            let mut buf = vec![0u8; len];
            for b in &mut buf {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                *b = rng as u8;
            }
            let _ = decompress_zstd(&buf, 4096);
            let _ = decompress_brotli(&buf, 4096);
            if len >= 4 {
                buf[0..4].copy_from_slice(&0xFD2F_B528u32.to_le_bytes());
                let _ = decompress_zstd(&buf, 4096);
            }
        }
    }
}
