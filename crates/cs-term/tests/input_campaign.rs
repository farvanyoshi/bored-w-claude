//! The terminal input decoder against hostile input: random bytes and
//! mutated recordings of what terminals send (keys, SGR mouse reports,
//! bracketed pastes, focus changes, and replies to our queries, Kitty
//! graphics replies included), each fed whole and split into reads of
//! random sizes.
//!
//! Expected: no panic; the same bytes give the same events however they
//! are split into reads; an unfinished sequence never produces a key, not
//! even when it runs on for hundreds of kilobytes.
//!
//! The seeds are fixed, so a failure reproduces exactly.
//! `INPUT_ROUNDS=200000` runs a longer campaign with the same sequence.

use std::panic::{catch_unwind, AssertUnwindSafe};

use cs_api::{Key, KeyInput};
use cs_term::input::{Event, InputParser};

/// xorshift64*: small, deterministic, good enough to pick mutations.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// What terminals send, one sequence per entry.
const RECORDED: &[&[u8]] = &[
    // keys
    b"a",
    b"Z",
    b"\r",
    b"\t",
    b"\x7f",
    b"\x01",
    b"\x1c",
    "é".as_bytes(),
    "日".as_bytes(),
    "😀".as_bytes(),
    b"\x1bx",
    b"\x1b\xc3\xa9",
    b"\x1b\x01",
    b"\x1b[A",
    b"\x1b[1;5C",
    b"\x1b[1;10D",
    b"\x1b[5~",
    b"\x1b[3;2~",
    b"\x1b[15~",
    b"\x1b[24;8~",
    b"\x1b[Z",
    b"\x1b[H",
    b"\x1b[F",
    b"\x1b[1;2P",
    b"\x1b[1;5R",
    b"\x1b[97;5u",
    b"\x1b[13u",
    b"\x1b[127;3u",
    b"\x1bOP",
    b"\x1bOA",
    b"\x1bOH",
    b"\x1bOM",
    // SGR mouse, cells and pixels (1016)
    b"\x1b[<0;10;5M",
    b"\x1b[<0;10;5m",
    b"\x1b[<35;11;6M",
    b"\x1b[<32;11;6M",
    b"\x1b[<64;1;1M",
    b"\x1b[<65;1;1M",
    b"\x1b[<66;40;20M",
    b"\x1b[<2;1234;567M",
    b"\x1b[<128;3;3M",
    b"\x1b[<129;3;3m",
    b"\x1b[<20;3;4M",
    // bracketed paste
    b"\x1b[200~hello\r\nworld\x1b[201~",
    b"\x1b[200~\x1b[201~",
    "\x1b[200~日本 \u{1b}[20\x1b[201~".as_bytes(),
    // focus
    b"\x1b[I",
    b"\x1b[O",
    // replies to the probe and to drawing
    b"\x1b[?63;1;2;4;6;9c",
    b"\x1b[?62;22c",
    b"\x1b[>1;4000;0c",
    b"\x1bP>|XTerm(390)\x1b\\",
    b"\x1bP>|kitty(0.36.1)\x1b\\",
    b"\x1b[6;20;10t",
    b"\x1b[4;600;1000t",
    b"\x1b[8;30;100t",
    b"\x1b[?1;0;256S",
    b"\x1b[?2;0;1000;1000S",
    b"\x1b[?1016;2$y",
    b"\x1b[?2026;0$y",
    b"\x1b]1337;ReportCellSize=17.0;8.0;2.0\x07",
    b"\x1b]1337;ReportCellSize=17.0;8.0\x1b\\",
    b"\x1b[12;40R",
    b"\x1b_Gi=31;OK\x1b\\",
    b"\x1b_Gi=7,p=1;ENOENT:no such image\x1b\\",
    b"\x1b_Gi=4294967295;EINVAL:bad\x1b\\",
    b"\x1b]11;rgb:0000/0000/0000\x1b\\",
    b"\x1b]10;rgb:ffff/ffff/ffff\x07",
    b"\x1bP1$r0m\x1b\\",
    b"\x1b^privacy message\x1b\\",
];

/// Bytes that matter to the decoder, for mutations and random input.
const SPECIAL: &[u8] = &[
    0x1b, b'[', b']', b'P', b'_', b'^', b'O', b'\\', 0x07, b';', b':', b'<', b'>', b'?', b'$',
    b'~', b'M', b'm', b'u', b'c', b't', b'R', b'G', b'0', b'1', b'2', b'9', 0x00, 0x08, b'\r',
    0x7f, 0x80, 0x9b, 0x9c, 0xc3, 0xe6, 0xf0, 0xff,
];

fn random_byte(rng: &mut Rng) -> u8 {
    if rng.below(2) == 0 {
        SPECIAL[rng.below(SPECIAL.len())]
    } else {
        rng.next() as u8
    }
}

fn mutate(d: &mut Vec<u8>, rng: &mut Rng) {
    if d.is_empty() {
        d.push(random_byte(rng));
        return;
    }
    match rng.below(7) {
        0 => {
            let i = rng.below(d.len());
            d[i] ^= 1 << rng.below(8);
        }
        1 => {
            let i = rng.below(d.len());
            d[i] = random_byte(rng);
        }
        2 => d.truncate(rng.below(d.len())),
        3 => {
            let i = rng.below(d.len());
            let n = (1 + rng.below(8)).min(d.len() - i);
            d.drain(i..i + n);
        }
        4 => {
            let i = rng.below(d.len());
            let n = (1 + rng.below(16)).min(d.len() - i);
            let run = d[i..i + n].to_vec();
            d.splice(i..i, run);
        }
        5 => {
            let i = rng.below(d.len() + 1);
            d.insert(i, random_byte(rng));
        }
        // another recording spliced into the middle
        _ => {
            let i = rng.below(d.len() + 1);
            let other = RECORDED[rng.below(RECORDED.len())];
            d.splice(i..i, other.iter().copied());
        }
    }
}

/// Feed `data` in one read; returns the events (as text, so NaN cell
/// sizes compare equal) and whether bytes are left pending.
fn whole(data: &[u8]) -> (String, bool) {
    let mut p = InputParser::new();
    let events = p.feed(data);
    (format!("{events:?}"), p.has_pending())
}

/// Feed `data` in reads of 1..=`max` bytes chosen by `rng`.
fn split_events(data: &[u8], rng: &mut Rng, max: usize) -> (Vec<Event>, bool) {
    let mut p = InputParser::new();
    let mut events = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let n = (1 + rng.below(max)).min(data.len() - i);
        events.extend(p.feed(&data[i..i + n]));
        i += n;
    }
    (events, p.has_pending())
}

fn split(data: &[u8], rng: &mut Rng, max: usize) -> (String, bool) {
    let (events, pending) = split_events(data, rng, max);
    (format!("{events:?}"), pending)
}

fn hex(data: &[u8]) -> String {
    let shown: String = data.iter().take(48).map(|b| format!("{b:02x}")).collect();
    if data.len() > 48 {
        format!("{shown}… ({} bytes)", data.len())
    } else {
        shown
    }
}

#[test]
fn random_and_mutated_input_decodes_the_same_however_it_is_read() {
    let rounds: usize = std::env::var("INPUT_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4000);
    let mut rng = Rng(0x005E_ED0F_1AB5_7E12);
    let mut failures = Vec::new();
    for round in 0..rounds {
        let data: Vec<u8> = match round % 3 {
            // random bytes, biased towards the ones the decoder looks at
            0 => (0..rng.below(600)).map(|_| random_byte(&mut rng)).collect(),
            // a few recordings back to back, then a few mutations
            _ => {
                let mut d = Vec::new();
                for _ in 0..1 + rng.below(8) {
                    d.extend_from_slice(RECORDED[rng.below(RECORDED.len())]);
                }
                for _ in 0..rng.below(4) {
                    mutate(&mut d, &mut rng);
                }
                d
            }
        };
        let max = [1, 2, 3, 7, 64, 4096][rng.below(6)];
        let seed = rng.next();
        let r = catch_unwind(AssertUnwindSafe(|| {
            let a = whole(&data);
            let b = split(&data, &mut Rng(seed | 1), max);
            (a, b)
        }));
        match r {
            Err(_) => failures.push(format!("round {round}: panic on {}", hex(&data))),
            Ok((a, b)) if a != b => failures.push(format!(
                "round {round}: reads of up to {max} bytes give different events for {}:\n  whole: {}\n  split: {}",
                hex(&data),
                a.0,
                b.0
            )),
            Ok(_) => {}
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {rounds} inputs failed, e.g.:\n{}",
        failures.len(),
        failures[..failures.len().min(5)].join("\n")
    );
}

/// Every proper prefix of a recording leaves the decoder waiting: no
/// event of any kind.
#[test]
fn a_cut_sequence_produces_nothing() {
    let mut rng = Rng(0xC0FF_EE15_600D);
    let mut failures = Vec::new();
    for rec in RECORDED.iter().filter(|r| r.len() > 1) {
        for cut in 1..rec.len() {
            let prefix = &rec[..cut];
            let (events, _) = split(prefix, &mut rng, 4);
            if events != "[]" {
                failures.push(format!("{}: {events}", hex(prefix)));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "cut sequences produced events:\n{}",
        failures.join("\n")
    );
}

/// An escape sequence that runs on (a reply cut short, line noise, a
/// terminal bug) is never typed: its body must not come out as keys,
/// however long it gets and however it is read, and the decoder takes
/// keys again once the sequence ends.
#[test]
fn a_sequence_that_runs_on_never_becomes_keys() {
    // (what opens it, what its body is made of, what ends it)
    let cases: &[(&str, &[u8], &[u8], &[u8])] = &[
        ("OSC", b"\x1b]52;c;", b"QUJDREVGR0g=", b"\x07"),
        ("DCS", b"\x1bP>|", b"XTerm(390) ", b"\x1b\\"),
        (
            "APC (Kitty reply)",
            b"\x1b_Gi=31;",
            b"ENOENT:no such image ",
            b"\x1b\\",
        ),
        ("PM", b"\x1b^", b"privacy message ", b"\x1b\\"),
        ("CSI", b"\x1b[?", b"1;", b"c"),
        ("paste", b"\x1b[200~", b"pasted text ", b"\x1b[201~"),
    ];
    let lens = [10, 60, 70, 1_000, 65_000, 70_000, 300_000];
    let mut rng = Rng(0x0DD_BA11_5EED);
    let mut failures = Vec::new();
    for &(name, open, unit, end) in cases {
        for &len in &lens {
            let mut data = open.to_vec();
            data.extend(unit.iter().copied().cycle().take(len));
            data.extend_from_slice(end);
            data.push(b'x');
            let whole_read = whole(&data);
            // the tty is read 4 KiB at a time; slower links give less
            for max in [4096, 1500] {
                let (events, _) = split_events(&data, &mut rng, max);
                let keys: Vec<KeyInput> = events
                    .iter()
                    .filter_map(|e| match e {
                        Event::Key(k) => Some(*k),
                        _ => None,
                    })
                    .collect();
                let events = format!("{events:?}");
                if keys != [KeyInput::new(Key::Char('x'))] {
                    failures.push(format!(
                        "{name} with a {len}-byte body read up to {max} bytes at a time: {} keys instead of just 'x' (first: {:?})",
                        keys.len(),
                        &keys[..keys.len().min(3)]
                    ));
                }
                if events != whole_read.0 {
                    failures.push(format!(
                        "{name} with a {len}-byte body: read up to {max} bytes at a time gives other events than one read"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
