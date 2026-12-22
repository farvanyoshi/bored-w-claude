//! HPACK, HTTP/2's header compression (RFC 7541): the static table, a
//! dynamic table each way, and the fixed Huffman code.

use std::collections::VecDeque;
use std::sync::OnceLock;

/// The dynamic table size both sides start with (and we never ask for more).
pub const TABLE_SIZE: usize = 4096;

/// What an entry costs beyond its bytes, by definition.
const ENTRY_OVERHEAD: usize = 32;

/// Why a header block can't be decoded. Any of these ends the connection:
/// the two sides' tables no longer agree.
#[derive(Debug, PartialEq, Eq)]
pub struct Bad(pub &'static str);

#[rustfmt::skip]
const CODE_LENGTHS: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 6, 10, 10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6,
    5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6,
    15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6, 6, 5, 6, 7, 6, 5, 5, 6, 7, 7,
    7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20, 22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23,
    24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24, 22, 21, 20, 22, 22, 23, 23, 21,
    23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21, 23, 22, 23, 23, 20, 22, 22, 22, 23, 22, 22, 23,
    26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, 19, 21, 26, 27, 27, 26, 27, 24,
    21, 21, 26, 26, 28, 27, 27, 27, 20, 24, 20, 21, 22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23,
    26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26, 30,
];

#[rustfmt::skip]
const STATIC: [(&str, &str); 61] = [
    (":authority", ""), (":method", "GET"), (":method", "POST"), (":path", "/"),
    (":path", "/index.html"), (":scheme", "http"), (":scheme", "https"), (":status", "200"),
    (":status", "204"), (":status", "206"), (":status", "304"), (":status", "400"),
    (":status", "404"), (":status", "500"), ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"), ("accept-language", ""), ("accept-ranges", ""),
    ("accept", ""), ("access-control-allow-origin", ""), ("age", ""), ("allow", ""),
    ("authorization", ""), ("cache-control", ""), ("content-disposition", ""),
    ("content-encoding", ""), ("content-language", ""), ("content-length", ""),
    ("content-location", ""), ("content-range", ""), ("content-type", ""), ("cookie", ""),
    ("date", ""), ("etag", ""), ("expect", ""), ("expires", ""), ("from", ""), ("host", ""),
    ("if-match", ""), ("if-modified-since", ""), ("if-none-match", ""), ("if-range", ""),
    ("if-unmodified-since", ""), ("last-modified", ""), ("link", ""), ("location", ""),
    ("max-forwards", ""), ("proxy-authenticate", ""), ("proxy-authorization", ""),
    ("range", ""), ("referer", ""), ("refresh", ""), ("retry-after", ""), ("server", ""),
    ("set-cookie", ""), ("strict-transport-security", ""), ("transfer-encoding", ""),
    ("user-agent", ""), ("vary", ""), ("via", ""), ("www-authenticate", ""),
];

// ----------------------------------------------------------------- Huffman

struct Huffman {
    /// (code, length) of each byte, and of the end-of-string mark.
    codes: [(u32, u8); 257],
    /// Symbols ordered by code.
    symbols: [u16; 257],
    /// For codes of each length: the first code past them, aligned to 32
    /// bits, and what to add to a code to get its place in `symbols`.
    ends: [(u64, i64); 31],
}

fn huffman() -> &'static Huffman {
    static H: OnceLock<Huffman> = OnceLock::new();
    H.get_or_init(|| {
        let mut h = Huffman {
            codes: [(0, 0); 257],
            symbols: [0; 257],
            ends: [(0, 0); 31],
        };
        // the code is canonical: in order of length, then of symbol
        let (mut code, mut at) = (0u32, 0);
        for len in 1..=30 {
            code <<= 1;
            h.ends[len].1 = at as i64 - code as i64;
            for s in 0..257 {
                if CODE_LENGTHS[s] as usize == len {
                    h.codes[s] = (code, len as u8);
                    h.symbols[at] = s as u16;
                    code += 1;
                    at += 1;
                }
            }
            h.ends[len].0 = (code as u64) << (32 - len);
        }
        h
    })
}

fn huffman_len(s: &[u8]) -> usize {
    let bits: usize = s.iter().map(|b| CODE_LENGTHS[*b as usize] as usize).sum();
    bits.div_ceil(8)
}

fn huffman_encode(s: &[u8], out: &mut Vec<u8>) {
    let h = huffman();
    let (mut acc, mut n) = (0u64, 0);
    for b in s {
        let (code, len) = h.codes[*b as usize];
        acc = acc << len | code as u64;
        n += len as u32;
        while n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
        }
    }
    if n > 0 {
        // pad with the start of the end-of-string code: all ones
        out.push((acc << (8 - n)) as u8 | (0xFF >> n));
    }
}

fn huffman_decode(s: &[u8], out: &mut Vec<u8>) -> Result<(), Bad> {
    let h = huffman();
    let (mut acc, mut n) = (0u64, 0u32);
    let mut bytes = s.iter();
    loop {
        while n <= 32 {
            let Some(b) = bytes.next() else { break };
            acc = acc << 8 | *b as u64;
            n += 8;
        }
        if n == 0 {
            return Ok(());
        }
        // the next 32 bits, filled up with ones like the padding
        let next = if n >= 32 {
            acc >> (n - 32) & 0xFFFF_FFFF
        } else {
            (acc << (32 - n) | 0xFFFF_FFFF >> n) & 0xFFFF_FFFF
        };
        let len = (5..=30)
            .find(|l| next < h.ends[*l].0)
            .ok_or(Bad("Huffman code"));
        let len = match len {
            Ok(l) if l as u32 <= n => l,
            // less than a byte left, all ones: padding
            _ if n < 8 && next == 0xFFFF_FFFF => return Ok(()),
            _ => return Err(Bad("Huffman padding")),
        };
        let i = (next >> (32 - len)) as i64 + h.ends[len].1;
        match h.symbols[i as usize] {
            256 => return Err(Bad("Huffman end of string")),
            b => out.push(b as u8),
        }
        n -= len as u32;
    }
}

// ----------------------------------------------------------- dynamic table

struct Table {
    entries: VecDeque<(String, String)>,
    size: usize,
    max: usize,
}

impl Table {
    fn new() -> Table {
        Table {
            entries: VecDeque::new(),
            size: 0,
            max: TABLE_SIZE,
        }
    }

    fn cost(e: &(String, String)) -> usize {
        e.0.len() + e.1.len() + ENTRY_OVERHEAD
    }

    fn shrink(&mut self, to: usize) {
        while self.size > to {
            let Some(e) = self.entries.pop_back() else {
                break;
            };
            self.size -= Self::cost(&e);
        }
    }

    fn resize(&mut self, max: usize) {
        self.max = max;
        self.shrink(max);
    }

    /// Add an entry; one larger than the table just empties it.
    fn add(&mut self, name: &str, value: &str) {
        let cost = name.len() + value.len() + ENTRY_OVERHEAD;
        self.shrink(self.max.saturating_sub(cost));
        if cost <= self.max {
            self.entries.push_front((name.into(), value.into()));
            self.size += cost;
        }
    }

    /// The entry at a 1-based index: static ones first, then ours.
    fn get(&self, index: usize) -> Option<(&str, &str)> {
        match index.checked_sub(1)? {
            i if i < STATIC.len() => Some(STATIC[i]),
            i => self
                .entries
                .get(i - STATIC.len())
                .map(|(n, v)| (n.as_str(), v.as_str())),
        }
    }

    /// The index of a header, and whether its value matches too.
    fn find(&self, name: &str, value: &str) -> Option<(usize, bool)> {
        let mut by_name = None;
        let ours = self.entries.iter().map(|(n, v)| (n.as_str(), v.as_str()));
        for (i, (n, v)) in STATIC.iter().copied().chain(ours).enumerate() {
            if n == name {
                if v == value {
                    return Some((i + 1, true));
                }
                by_name = by_name.or(Some((i + 1, false)));
            }
        }
        by_name
    }
}

// ----------------------------------------------------------------- decoder

pub struct Decoder(Table);

impl Default for Decoder {
    fn default() -> Self {
        Decoder(Table::new())
    }
}

impl Decoder {
    /// Decode one header block. Its names and values may hold `limit` bytes
    /// in all (each header counting 32 more): a few bytes can repeat a large
    /// table entry many times over.
    pub fn decode(&mut self, block: &[u8], limit: usize) -> Result<Vec<(String, String)>, Bad> {
        let mut r = block;
        let mut out: Vec<(String, String)> = Vec::new();
        let mut size = 0;
        while let Some(&b) = r.first() {
            if b & 0xE0 == 0x20 {
                let max = integer(&mut r, 5)?;
                if !out.is_empty() || max > TABLE_SIZE {
                    return Err(Bad("header table size"));
                }
                self.0.resize(max);
                continue;
            }
            let header = if b & 0x80 != 0 {
                let (n, v) = self.entry(integer(&mut r, 7)?)?;
                (n.to_string(), v.to_string())
            } else {
                let index = integer(&mut r, if b & 0x40 != 0 { 6 } else { 4 })?;
                let name = match index {
                    0 => string(&mut r)?,
                    i => self.entry(i)?.0.to_string(),
                };
                let value = string(&mut r)?;
                if b & 0x40 != 0 {
                    self.0.add(&name, &value);
                }
                (name, value)
            };
            size += Table::cost(&header);
            if size > limit {
                return Err(Bad("response headers too large"));
            }
            out.push(header);
        }
        Ok(out)
    }

    fn entry(&self, index: usize) -> Result<(&str, &str), Bad> {
        self.0.get(index).ok_or(Bad("header table index"))
    }
}

/// An integer that starts in the low `prefix` bits of the next byte.
fn integer(r: &mut &[u8], prefix: u32) -> Result<usize, Bad> {
    let mut byte = || {
        let (b, rest) = r.split_first().ok_or(Bad("truncated header block"))?;
        *r = rest;
        Ok::<_, Bad>(*b as usize)
    };
    let mask = (1 << prefix) - 1;
    let mut v = byte()? & mask;
    if v == mask {
        // four more bytes: 28 bits, far more than any length allowed
        for shift in [0, 7, 14, 21] {
            let b = byte()?;
            v += (b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        return Err(Bad("header integer too large"));
    }
    Ok(v)
}

fn string(r: &mut &[u8]) -> Result<String, Bad> {
    let coded = r.first().is_some_and(|b| b & 0x80 != 0);
    let n = integer(r, 7)?;
    if n > r.len() {
        return Err(Bad("truncated header block"));
    }
    let (s, rest) = r.split_at(n);
    *r = rest;
    let mut bytes = Vec::new();
    if coded {
        huffman_decode(s, &mut bytes)?;
    } else {
        bytes.extend_from_slice(s);
    }
    // like HTTP/1.1 heads: anything that isn't UTF-8 is replaced
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

// ----------------------------------------------------------------- encoder

pub struct Encoder {
    table: Table,
    /// Table sizes to announce with the next block: the smallest one since
    /// the last block, and the current one.
    resized: Option<(usize, usize)>,
}

impl Default for Encoder {
    fn default() -> Self {
        Encoder {
            table: Table::new(),
            resized: None,
        }
    }
}

impl Encoder {
    /// The other side changed how large a table it keeps for us.
    pub fn set_table_size(&mut self, size: usize) {
        let size = size.min(TABLE_SIZE);
        if size != self.table.max || self.resized.is_some() {
            let low = self.resized.map_or(size, |(low, _)| low.min(size));
            self.table.resize(size);
            self.resized = Some((low, size));
        }
    }

    /// Append the encoded header (names must be lower-case).
    pub fn encode(&mut self, name: &str, value: &str, out: &mut Vec<u8>) {
        if let Some((low, now)) = self.resized.take() {
            if low < now {
                put_integer(low, 5, 0x20, out);
            }
            put_integer(now, 5, 0x20, out);
        }
        let found = self.table.find(name, value);
        if let Some((i, true)) = found {
            return put_integer(i, 7, 0x80, out);
        }
        let index = found.map_or(0, |f| f.0);
        // secrets short enough to guess stay out of every table on the way
        // (RFC 7541, 7.1.3); values that won't come again stay out of ours
        let secret = name == "authorization" || (name == "cookie" && value.len() < 20);
        let once = matches!(
            name,
            ":path" | "content-length" | "if-none-match" | "if-modified-since"
        );
        if secret {
            put_integer(index, 4, 0x10, out);
        } else if once {
            put_integer(index, 4, 0, out);
        } else {
            put_integer(index, 6, 0x40, out);
            self.table.add(name, value);
        }
        if index == 0 {
            put_string(name, out);
        }
        put_string(value, out);
    }
}

fn put_integer(v: usize, prefix: u32, flags: u8, out: &mut Vec<u8>) {
    let mask = (1usize << prefix) - 1;
    if v < mask {
        return out.push(flags | v as u8);
    }
    out.push(flags | mask as u8);
    let mut v = v - mask;
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_string(s: &str, out: &mut Vec<u8>) {
    let n = huffman_len(s.as_bytes());
    if n < s.len() {
        put_integer(n, 7, 0x80, out);
        huffman_encode(s.as_bytes(), out);
    } else {
        put_integer(s.len(), 7, 0, out);
        out.extend_from_slice(s.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn list(h: &[(&str, &str)]) -> Vec<(String, String)> {
        h.iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    const LIMIT: usize = 1 << 16;

    /// RFC 7541, C.4: three requests on one connection, Huffman-coded.
    #[test]
    fn rfc_requests() {
        let mut d = Decoder::default();
        let first = [
            (":method", "GET"),
            (":scheme", "http"),
            (":path", "/"),
            (":authority", "www.example.com"),
        ];
        let b = hex("8286 8441 8cf1 e3c2 e5f2 3a6b a0ab 90f4 ff");
        assert_eq!(d.decode(&b, LIMIT).unwrap(), list(&first));
        let b = hex("8286 84be 5886 a8eb 1064 9cbf");
        let mut second = list(&first);
        second.extend(list(&[("cache-control", "no-cache")]));
        assert_eq!(d.decode(&b, LIMIT).unwrap(), second);
        let b = hex("8287 85bf 4088 25a8 49e9 5ba9 7d7f 8925 a849 e95b b8e8 b4bf");
        let third = [
            (":method", "GET"),
            (":scheme", "https"),
            (":path", "/index.html"),
            (":authority", "www.example.com"),
            ("custom-key", "custom-value"),
        ];
        assert_eq!(d.decode(&b, LIMIT).unwrap(), list(&third));
        assert_eq!(d.0.size, 164);
    }

    #[test]
    fn huffman_covers_every_byte() {
        let all: Vec<u8> = (0..=255).chain((0..=255).rev()).collect();
        for cut in 0..all.len() {
            let mut coded = Vec::new();
            huffman_encode(&all[cut..], &mut coded);
            assert_eq!(coded.len(), huffman_len(&all[cut..]));
            let mut back = Vec::new();
            huffman_decode(&coded, &mut back).unwrap();
            assert_eq!(back, &all[cut..]);
        }
        let decode = |s: &[u8]| huffman_decode(s, &mut Vec::new());
        assert!(decode(&[0xFF]).is_err(), "a whole byte of padding");
        assert!(decode(&[0xFF; 4]).is_err(), "the end-of-string code");
        assert!(decode(&[0x18]).is_err(), "'a', then zeros as padding");
        assert!(decode(&[0x1F]).is_ok(), "'a', then ones");
    }

    #[test]
    fn round_trips_and_tables_agree() {
        let (mut e, mut d) = (Encoder::default(), Decoder::default());
        let long = "x".repeat(3000);
        let mut sizes = Vec::new();
        for i in 0..40 {
            match i {
                10 => e.set_table_size(100),
                // shrunk and grown between two blocks: both are announced
                20 => {
                    e.set_table_size(0);
                    e.set_table_size(1 << 20);
                }
                _ => {}
            }
            let n = i.to_string();
            let h = [
                (":method", "GET"),
                (":path", n.as_str()),
                ("user-agent", "cellsurf"),
                ("cookie", "id=1"),
                ("authorization", "Basic abc"),
                ("x-long", if i % 7 == 0 { &long } else { "é" }),
            ];
            let mut block = Vec::new();
            for (n, v) in h {
                e.encode(n, v, &mut block);
            }
            sizes.push(block.len());
            assert_eq!(d.decode(&block, LIMIT).unwrap(), list(&h), "{i}");
            assert_eq!(d.0.entries, e.table.entries);
            assert!(e.table.size <= e.table.max);
            let secret = |t: &Table| {
                t.entries
                    .iter()
                    .any(|(n, _)| n == "authorization" || n == "cookie")
            };
            assert!(!secret(&e.table));
        }
        assert!(sizes[2] < sizes[1], "later blocks refer to earlier ones");
    }

    #[test]
    fn hostile_blocks() {
        let decode = |b: &[u8]| Decoder::default().decode(b, LIMIT);
        assert!(decode(&[0x80]).is_err(), "index 0");
        assert!(decode(&[0xBE]).is_err(), "past the tables");
        assert!(decode(&[0x3F, 0xE2, 0x1F]).is_err(), "table over 4096");
        assert!(decode(&[0x82, 0x20]).is_err(), "resize after a header");
        assert!(decode(&[0xFF; 20]).is_err(), "endless integer");
        assert!(decode(&[0x40, 0x7F]).is_err());
        assert!(decode(&[0x40, 0x05, b'a']).is_err());
        // one 4 KB entry, repeated by one byte each time
        let mut d = Decoder::default();
        let mut e = Vec::new();
        Encoder::default().encode("x", &"\u{1}".repeat(4000), &mut e);
        e.extend([0xBE; 1000]);
        assert_eq!(d.decode(&e, LIMIT), Err(Bad("response headers too large")));
    }
}
