//! Exact ITU-T T.81 Huffman table builder and fast 64-bit JPEG bitstream & marker writer.

use super::tables::{
    DEFAULT_CHROMA_AC_LENGTHS, DEFAULT_CHROMA_AC_VALUES, DEFAULT_CHROMA_DC_LENGTHS,
    DEFAULT_CHROMA_DC_VALUES, DEFAULT_LUMA_AC_LENGTHS, DEFAULT_LUMA_AC_VALUES,
    DEFAULT_LUMA_DC_LENGTHS, DEFAULT_LUMA_DC_VALUES, QTable, ZIGZAG,
};
use std::sync::OnceLock;

#[derive(Clone)]
pub(super) struct HuffTable {
    pub(super) lookup: [(u8, u16); 256],
    pub(super) lengths: [u8; 16],
    pub(super) values: Vec<u8>,
}

fn create_huff_lookup(lengths: &[u8; 16], values: &[u8]) -> [(u8, u16); 256] {
    let mut sizes = [0u8; 256];
    let mut k = 0usize;
    for (i, &len) in lengths.iter().enumerate() {
        for _ in 0..len {
            sizes[k] = (i + 1) as u8;
            k += 1;
        }
    }
    let mut codes = [0u16; 256];
    let mut current_code = 0u16;
    let mut current_size = sizes[0];
    for (&size, code) in sizes.iter().take_while(|&&s| s != 0).zip(codes.iter_mut()) {
        if current_size != size {
            current_code <<= (size - current_size) as usize;
            current_size = size;
        }
        *code = current_code;
        current_code += 1;
    }
    let mut lookup = [(0u8, 0u16); 256];
    for (i, &v) in values.iter().enumerate() {
        lookup[v as usize] = (sizes[i], codes[i]);
    }
    lookup
}

impl HuffTable {
    fn from_parts(lengths: &[u8; 16], values: &[u8]) -> Self {
        Self {
            lookup: create_huff_lookup(lengths, values),
            lengths: *lengths,
            values: values.to_vec(),
        }
    }

    /// Exact ITU-T T.81 Section K.2 optimized Huffman table builder matching `jpeg-encoder 0.7`,
    /// accelerated with an O(N log N) stack binary min-heap (exact `(freq ASC, sym DESC)` order)
    /// and O(256) counting sort for symbol ordering.
    pub(super) fn new_optimized(freq: [u32; 257]) -> Self {
        #[inline(always)]
        fn less(a: (u32, u16), b: (u32, u16)) -> bool {
            a.0 < b.0 || (a.0 == b.0 && a.1 > b.1)
        }
        #[inline(always)]
        fn sift_down(heap: &mut [(u32, u16); 257], len: usize, mut i: usize) {
            let item = heap[i];
            loop {
                let l = i * 2 + 1;
                if l >= len {
                    break;
                }
                let r = l + 1;
                let best = if r < len && less(heap[r], heap[l]) {
                    r
                } else {
                    l
                };
                if !less(heap[best], item) {
                    break;
                }
                heap[i] = heap[best];
                i = best;
            }
            heap[i] = item;
        }

        let mut others = [-1i32; 257];
        let mut codesize = [0usize; 257];
        let mut heap = [(0u32, 0u16); 257];
        let mut hlen = 0usize;
        for (i, &f) in freq.iter().enumerate() {
            if f > 0 {
                heap[hlen] = (f, i as u16);
                hlen += 1;
            }
        }
        let mut start = hlen / 2;
        while start > 0 {
            start -= 1;
            sift_down(&mut heap, hlen, start);
        }

        while hlen >= 2 {
            let (f1, s1) = heap[0];
            hlen -= 1;
            heap[0] = heap[hlen];
            sift_down(&mut heap, hlen, 0);

            let (f2, s2) = heap[0];
            heap[0] = (f1 + f2, s1);
            sift_down(&mut heap, hlen, 0);

            let mut v1 = s1 as usize;
            let mut v2 = s2 as usize;

            codesize[v1] += 1;
            while others[v1] >= 0 {
                v1 = others[v1] as usize;
                codesize[v1] += 1;
            }
            others[v1] = v2 as i32;

            codesize[v2] += 1;
            while others[v2] >= 0 {
                v2 = others[v2] as usize;
                codesize[v2] += 1;
            }
        }

        let mut bits = [0u8; 33];
        let mut raw_cnt = [0u16; 33];
        for (sym, &size) in codesize.iter().enumerate() {
            if size > 0 {
                bits[size] += 1;
                if sym < 256 {
                    raw_cnt[size] += 1;
                }
            }
        }

        let mut i = 32usize;
        while i > 16 {
            while bits[i] > 0 {
                let mut j = i - 2;
                while bits[j] == 0 {
                    j -= 1;
                }
                bits[i] -= 2;
                bits[i - 1] += 1;
                bits[j + 1] += 2;
                bits[j] -= 1;
            }
            i -= 1;
        }
        while bits[i] == 0 {
            i -= 1;
        }
        bits[i] -= 1;

        let mut offsets = [0usize; 33];
        let mut k = 0usize;
        for len in 1..=32 {
            offsets[len] = k;
            k += usize::from(raw_cnt[len]);
        }
        let mut huffval = [0u8; 256];
        for (sym, &cs) in codesize[..256].iter().enumerate() {
            if cs > 0 {
                let pos = offsets[cs];
                huffval[pos] = sym as u8;
                offsets[cs] = pos + 1;
            }
        }

        let mut lengths = [0u8; 16];
        lengths.copy_from_slice(&bits[1..17]);
        let values = huffval[..k].to_vec();
        let lookup = create_huff_lookup(&lengths, &values);
        Self {
            lookup,
            lengths,
            values,
        }
    }
}

pub(super) struct DefaultHuffTables {
    pub(super) luma_dc: HuffTable,
    pub(super) luma_ac: HuffTable,
    pub(super) chroma_dc: HuffTable,
    pub(super) chroma_ac: HuffTable,
}

pub(super) fn default_huff_tables() -> &'static DefaultHuffTables {
    static TABLES: OnceLock<DefaultHuffTables> = OnceLock::new();
    TABLES.get_or_init(|| DefaultHuffTables {
        luma_dc: HuffTable::from_parts(&DEFAULT_LUMA_DC_LENGTHS, &DEFAULT_LUMA_DC_VALUES),
        luma_ac: HuffTable::from_parts(&DEFAULT_LUMA_AC_LENGTHS, &DEFAULT_LUMA_AC_VALUES),
        chroma_dc: HuffTable::from_parts(&DEFAULT_CHROMA_DC_LENGTHS, &DEFAULT_CHROMA_DC_VALUES),
        chroma_ac: HuffTable::from_parts(&DEFAULT_CHROMA_AC_LENGTHS, &DEFAULT_CHROMA_AC_VALUES),
    })
}

#[inline(always)]
pub(super) fn get_num_bits(value: i16) -> u8 {
    let a = value.unsigned_abs();
    (15 - ((a << 1) | 1).leading_zeros()) as u8
}

#[inline(always)]
fn get_code(value: i16) -> (u8, u16) {
    let temp = value - (value.is_negative() as i16);
    let a = value.unsigned_abs();
    let num_bits = (15 - ((a << 1) | 1).leading_zeros()) as u16;
    let coeff = (temp as u16) & ((1u16 << num_bits) - 1);
    (num_bits as u8, coeff)
}

pub(super) struct FastBitWriter<'a> {
    out: &'a mut Vec<u8>,
    bit_buf: u64,
    free_bits: i8,
    buf: [u8; 4096],
    pos: usize,
}

impl<'a> FastBitWriter<'a> {
    #[inline]
    pub(super) fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            bit_buf: 0,
            free_bits: 64,
            buf: [0u8; 4096],
            pos: 0,
        }
    }

    #[inline(never)]
    fn drain_buf(&mut self) {
        self.out.extend_from_slice(&self.buf[..self.pos]);
        self.pos = 0;
    }

    #[inline(always)]
    fn flush_full_word(&mut self) {
        if self.pos > 4096 - 16 {
            self.drain_buf();
        }
        let w = self.bit_buf;
        // SWAR check for any 0xFF byte inside `bit_buf`.
        if (w & 0x8080_8080_8080_8080 & !(w.wrapping_add(0x0101_0101_0101_0101))) != 0 {
            let mut p = self.pos;
            for b in w.to_be_bytes() {
                self.buf[p] = b;
                p += 1;
                if b == 0xFF {
                    self.buf[p] = 0x00;
                    p += 1;
                }
            }
            self.pos = p;
        } else {
            let p = self.pos;
            self.buf[p..p + 8].copy_from_slice(&w.to_be_bytes());
            self.pos = p + 8;
        }
    }

    #[inline(always)]
    fn write_bits(&mut self, value: u32, size: u8) {
        let size = size as i8;
        let value = value as u64;
        let free = self.free_bits - size;
        if free < 0 {
            self.bit_buf = (self.bit_buf << (size + free)) | (value >> -free);
            self.flush_full_word();
            self.bit_buf = value;
            self.free_bits = free + 64;
        } else {
            self.free_bits = free;
            self.bit_buf = (self.bit_buf << size) | value;
        }
    }

    #[inline(always)]
    pub(super) fn write_block_masked(
        &mut self,
        zz: &[i16; 64],
        nz_mask: u64,
        prev_dc: i16,
        dc: &HuffTable,
        ac: &HuffTable,
    ) -> i16 {
        let dc_val = zz[0];
        let diff = dc_val - prev_dc;
        let (dc_sz, dc_bits) = get_code(diff);
        let (h_len, h_code) = dc.lookup[dc_sz as usize];
        self.write_bits(((h_code as u32) << dc_sz) | (dc_bits as u32), dc_sz + h_len);

        let mut mask = nz_mask & !1u64;
        if mask == 0 {
            let (eob_len, eob_code) = ac.lookup[0x00];
            self.write_bits(eob_code as u32, eob_len);
            return dc_val;
        }

        let (zrl_len, zrl_code) = ac.lookup[0xF0];
        let mut prev_pos = 0u32;
        while mask != 0 {
            let pos = mask.trailing_zeros();
            let mut zero_run = (pos - prev_pos - 1) as u8;
            while zero_run > 15 {
                self.write_bits(zrl_code as u32, zrl_len);
                zero_run -= 16;
            }
            let val = zz[pos as usize];
            let (sz, bits) = get_code(val);
            let sym = (zero_run << 4) | sz;
            let (a_len, a_code) = ac.lookup[sym as usize];
            self.write_bits(((a_code as u32) << sz) | (bits as u32), sz + a_len);
            prev_pos = pos;
            mask &= mask - 1;
        }
        if prev_pos < 63 {
            let (eob_len, eob_code) = ac.lookup[0x00];
            self.write_bits(eob_code as u32, eob_len);
        }
        dc_val
    }

    #[inline(always)]
    pub(super) fn write_block_bounded(
        &mut self,
        zz: &[i16; 64],
        last_nz: u8,
        prev_dc: i16,
        dc: &HuffTable,
        ac: &HuffTable,
    ) -> i16 {
        let dc_val = zz[0];
        let diff = dc_val - prev_dc;
        let (dc_sz, dc_bits) = get_code(diff);
        let (h_len, h_code) = dc.lookup[dc_sz as usize];
        self.write_bits(((h_code as u32) << dc_sz) | (dc_bits as u32), dc_sz + h_len);

        if last_nz == 0 {
            let (eob_len, eob_code) = ac.lookup[0x00];
            self.write_bits(eob_code as u32, eob_len);
            return dc_val;
        }

        let mut zero_run = 0u8;
        let (zrl_len, zrl_code) = ac.lookup[0xF0];
        for &val in &zz[1..=(last_nz as usize)] {
            if val == 0 {
                zero_run += 1;
            } else {
                while zero_run > 15 {
                    self.write_bits(zrl_code as u32, zrl_len);
                    zero_run -= 16;
                }
                let (sz, bits) = get_code(val);
                let sym = (zero_run << 4) | sz;
                let (a_len, a_code) = ac.lookup[sym as usize];
                self.write_bits(((a_code as u32) << sz) | (bits as u32), sz + a_len);
                zero_run = 0;
            }
        }
        if last_nz < 63 {
            let (eob_len, eob_code) = ac.lookup[0x00];
            self.write_bits(eob_code as u32, eob_len);
        }
        dc_val
    }

    pub(super) fn finalize(&mut self) {
        self.write_bits(0x7F, 7);
        if self.pos > 0 {
            self.drain_buf();
        }
        while self.free_bits <= 56 {
            let b = ((self.bit_buf >> (56 - self.free_bits)) & 0xFF) as u8;
            self.out.push(b);
            if b == 0xFF {
                self.out.push(0x00);
            }
            self.free_bits += 8;
        }
        self.bit_buf = 0;
        self.free_bits = 64;
    }
}

pub(super) fn write_jfif_and_sof(
    out: &mut Vec<u8>,
    width: u16,
    height: u16,
    components: &[(u8, u8, u8)], // (id, hv_sampling, qtable)
    q_luma: &QTable,
    q_chroma: &QTable,
) {
    // SOI + JFIF APP0 (1:1 aspect ratio, exact `jpeg-encoder 0.7` bytes)
    out.extend_from_slice(&[
        0xFF, 0xD8, // SOI
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x02, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);

    // SOF0 (Baseline DCT)
    let sof_len = 8 + (components.len() as u16) * 3;
    out.push(0xFF);
    out.push(0xC0);
    out.extend_from_slice(&sof_len.to_be_bytes());
    out.push(8);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.push(components.len() as u8);
    for &(id, hv, qt) in components {
        out.push(id);
        out.push(hv);
        out.push(qt);
    }

    // DQT 0 (luma) + DQT 1 (chroma) — `jpeg-encoder` always emits both even for Luma
    for (dest, qt) in [(0u8, q_luma), (1u8, q_chroma)] {
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, dest]);
        for &z in &ZIGZAG {
            out.push(qt.raw[z as usize]);
        }
    }
}

pub(super) fn write_dht(out: &mut Vec<u8>, class_dest: u8, table: &HuffTable) {
    let len = (19 + table.values.len()) as u16;
    out.push(0xFF);
    out.push(0xC4);
    out.extend_from_slice(&len.to_be_bytes());
    out.push(class_dest);
    out.extend_from_slice(&table.lengths);
    out.extend_from_slice(&table.values);
}
