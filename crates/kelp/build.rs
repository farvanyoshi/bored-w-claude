//! Compresses `kelp`'s static Unicode tables with delta-varint + zlib-9 so
//! `cellsurf` stays small and untouched pages allocate zero heap for them.

use std::path::Path;

fn put_uleb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn put_zleb(out: &mut Vec<u8>, v: i64) {
    let zz = ((v << 1) ^ (v >> 63)) as u64;
    put_uleb(out, zz);
}

fn parse_u32(s: &str) -> u32 {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x") {
        u32::from_str_radix(hex, 16).expect("hex u32")
    } else {
        s.parse::<u32>().expect("dec u32")
    }
}

fn section_body<'a>(src: &'a str, name: &str) -> &'a str {
    let marker = format!("pub static {name}:");
    let start = src.find(&marker).expect("section marker");
    let eq = src[start..].find("= &[").expect("section array start") + start + 4;
    let end = src[eq..].find("];").expect("section array end") + eq;
    &src[eq..end]
}

fn encode_props(body: &str) -> Vec<u8> {
    let mut props: Vec<(Vec<&str>, Vec<(u32, u32)>)> = Vec::new();
    let mut pos = 0;
    while let Some(rel) = body[pos..].find("Prop {") {
        let p = pos + rel;
        let ns = body[p..].find("names: &[").expect("names") + p + 9;
        let ne = body[ns..].find("],").expect("names end") + ns;
        let mut names = Vec::new();
        let mut np = ns;
        while let Some(q1) = body[np..ne].find('"') {
            let s = np + q1 + 1;
            let q2 = body[s..ne].find('"').expect("name quote") + s;
            names.push(&body[s..q2]);
            np = q2 + 1;
        }
        let rs = body[ne..].find("ranges: &[").expect("ranges") + ne + 10;
        let re = body[rs..]
            .find("]}")
            .or_else(|| body[rs..].find("] }"))
            .expect("ranges end")
            + rs;
        let mut ranges = Vec::new();
        let mut rp = rs;
        while let Some(p1) = body[rp..re].find('(') {
            let s = rp + p1 + 1;
            let comma = body[s..re].find(',').expect("range comma") + s;
            let p2 = body[comma..re].find(')').expect("range close") + comma;
            ranges.push((parse_u32(&body[s..comma]), parse_u32(&body[comma + 1..p2])));
            rp = p2 + 1;
        }
        props.push((names, ranges));
        pos = re + 2;
    }

    let mut out = Vec::new();
    put_uleb(&mut out, props.len() as u64);
    for (names, ranges) in props {
        put_uleb(&mut out, names.len() as u64);
        for n in names {
            put_uleb(&mut out, n.len() as u64);
            out.extend_from_slice(n.as_bytes());
        }
        put_uleb(&mut out, ranges.len() as u64);
        let mut prev = 0u32;
        for (lo, hi) in ranges {
            assert!(lo >= prev && hi >= lo, "unsorted range");
            put_uleb(&mut out, (lo - prev) as u64);
            put_uleb(&mut out, (hi - lo) as u64);
            prev = hi;
        }
    }
    out
}

fn encode_case_folding(body: &str) -> Vec<u8> {
    let mut pairs = Vec::new();
    let mut pos = 0;
    while let Some(p1) = body[pos..].find('(') {
        let s = pos + p1 + 1;
        let comma = body[s..].find(',').expect("pair comma") + s;
        let p2 = body[comma..].find(')').expect("pair close") + comma;
        pairs.push((parse_u32(&body[s..comma]), parse_u32(&body[comma + 1..p2])));
        pos = p2 + 1;
    }
    let mut out = Vec::new();
    put_uleb(&mut out, pairs.len() as u64);
    let mut prev = 0u32;
    for (from, to) in pairs {
        assert!(from >= prev, "unsorted case folding");
        put_uleb(&mut out, (from - prev) as u64);
        put_zleb(&mut out, to as i64 - from as i64);
        prev = from;
    }
    out
}

fn encode_string_props(body: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(q1) = body[pos..].find('"') {
        let ns = pos + q1 + 1;
        let q2 = body[ns..].find('"').expect("name end") + ns;
        let q3 = body[q2 + 1..].find('"').expect("val start") + q2 + 1 + 1;
        let q4 = body[q3..].find('"').expect("val end") + q3;
        out.extend_from_slice(&body.as_bytes()[ns..q2]);
        out.push(b'\t');
        out.extend_from_slice(&body.as_bytes()[q3..q4]);
        out.push(b'\n');
        pos = q4 + 1;
    }
    out
}

fn encode_triples_u32_u32_u8(body: &str, delta_second: bool) -> Vec<u8> {
    let mut rows = Vec::new();
    let mut pos = 0;
    while let Some(p1) = body[pos..].find('(') {
        let s = pos + p1 + 1;
        let c1 = body[s..].find(',').expect("c1") + s;
        let c2 = body[c1 + 1..].find(',').expect("c2") + c1 + 1;
        let p2 = body[c2 + 1..].find(')').expect("p2") + c2 + 1;
        let a = parse_u32(&body[s..c1]);
        let b = parse_u32(&body[c1 + 1..c2]);
        let c = parse_u32(&body[c2 + 1..p2]) as u8;
        rows.push((a, b, c));
        pos = p2 + 1;
    }
    let mut out = Vec::new();
    put_uleb(&mut out, rows.len() as u64);
    let (mut pa, mut pb) = (0u32, 0i64);
    for (a, b, c) in rows {
        assert!(a >= pa, "unsorted triple");
        put_uleb(&mut out, (a - pa) as u64);
        if delta_second {
            put_zleb(&mut out, b as i64 - pb);
            pb = b as i64;
        } else {
            put_uleb(&mut out, (b - a) as u64);
        }
        out.push(c);
        pa = a;
    }
    out
}

fn encode_u32_slice(body: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let vals: Vec<u32> = body
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_u32)
        .collect();
    put_uleb(&mut out, vals.len() as u64);
    let mut prev = 0i64;
    for v in vals {
        put_zleb(&mut out, v as i64 - prev);
        prev = v as i64;
    }
    out
}

fn encode_compose(body: &str) -> Vec<u8> {
    let mut rows = Vec::new();
    let mut pos = 0;
    while let Some(p1) = body[pos..].find('(') {
        let s = pos + p1 + 1;
        let c1 = body[s..].find(',').expect("c1") + s;
        let c2 = body[c1 + 1..].find(',').expect("c2") + c1 + 1;
        let p2 = body[c2 + 1..].find(')').expect("p2") + c2 + 1;
        rows.push((
            parse_u32(&body[s..c1]),
            parse_u32(&body[c1 + 1..c2]),
            parse_u32(&body[c2 + 1..p2]),
        ));
        pos = p2 + 1;
    }
    let mut out = Vec::new();
    put_uleb(&mut out, rows.len() as u64);
    let (mut pa, mut pb, mut pc) = (0u32, 0i64, 0i64);
    for (a, b, c) in rows {
        assert!(a >= pa, "unsorted compose");
        put_uleb(&mut out, (a - pa) as u64);
        put_zleb(&mut out, b as i64 - pb);
        put_zleb(&mut out, c as i64 - pc);
        pa = a;
        pb = b as i64;
        pc = c as i64;
    }
    out
}

/// Same stripping as `src/lean.rs`, preserving line numbers.
fn lean_bytes(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut at = 0;
    while at < src.len() {
        let mut from = at;
        while from < src.len() && (src[from] == b' ' || src[from] == b'\t') {
            from += 1;
        }
        let mut to = from;
        while to < src.len() && src[to] != b'\n' {
            to += 1;
        }
        let comment = from + 1 < src.len() && src[from] == b'/' && src[from + 1] == b'/';
        if !comment {
            out.extend_from_slice(&src[from..to]);
        }
        if to < src.len() {
            out.push(b'\n');
        }
        at = to + 1;
    }
    out
}

fn write_z(out_dir: &Path, name: &str, raw: &[u8]) {
    let packed = cs_codec::zlib::compress(raw, 9);
    std::fs::write(out_dir.join(name), packed).expect("write compressed table");
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/unicode_data.raw");
    println!("cargo::rerun-if-changed=src/normalize_data.raw");
    println!("cargo::rerun-if-changed=src/intl_data.txt");
    println!("cargo::rerun-if-changed=src/intl.js");

    let out_dir_os = std::env::var_os("OUT_DIR").expect("OUT_DIR");
    let out_dir = Path::new(&out_dir_os);
    let src = std::fs::read_to_string("src/unicode_data.raw").expect("read unicode_data.raw");

    write_z(
        out_dir,
        "uc_gc.z",
        &encode_props(section_body(&src, "GENERAL_CATEGORY")),
    );
    write_z(
        out_dir,
        "uc_sc.z",
        &encode_props(section_body(&src, "SCRIPT")),
    );
    write_z(
        out_dir,
        "uc_scx.z",
        &encode_props(section_body(&src, "SCRIPT_EXTENSIONS")),
    );
    write_z(
        out_dir,
        "uc_bin.z",
        &encode_props(section_body(&src, "BINARY")),
    );
    write_z(
        out_dir,
        "uc_cf.z",
        &encode_case_folding(section_body(&src, "SIMPLE_CASE_FOLDING")),
    );
    write_z(
        out_dir,
        "uc_str.z",
        &encode_string_props(section_body(&src, "STRING_PROPERTIES")),
    );

    let norm = std::fs::read_to_string("src/normalize_data.raw").expect("read normalize_data.raw");
    let mut norm_raw = Vec::new();
    norm_raw.extend(encode_triples_u32_u32_u8(section_body(&norm, "CCC"), false));
    norm_raw.extend(encode_triples_u32_u32_u8(
        section_body(&norm, "CANON"),
        true,
    ));
    norm_raw.extend(encode_triples_u32_u32_u8(
        section_body(&norm, "COMPAT"),
        true,
    ));
    norm_raw.extend(encode_u32_slice(section_body(&norm, "MAPPINGS")));
    norm_raw.extend(encode_compose(section_body(&norm, "COMPOSE")));
    write_z(out_dir, "norm.z", &norm_raw);

    let intl_data = std::fs::read("src/intl_data.txt").expect("read intl_data.txt");
    write_z(out_dir, "intl_data.z", &intl_data);

    let intl_js = std::fs::read("src/intl.js").expect("read intl.js");
    write_z(out_dir, "intl_js.z", &lean_bytes(&intl_js));

    println!("cargo::rerun-if-changed=src/prelude.js");
    let prelude_js = std::fs::read("src/prelude.js").expect("read prelude.js");
    write_z(out_dir, "prelude_js.z", &lean_bytes(&prelude_js));
}
