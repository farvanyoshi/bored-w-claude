//! Reads tar archives: ustar, with GNU and pax long names.

use std::io::{self, Read};

pub struct Entry {
    pub path: String,
    pub size: u64,
    /// Has an execute permission.
    pub executable: bool,
    /// A regular file; anything else (directories, links) has no contents
    /// here.
    pub is_file: bool,
}

pub struct Archive<R> {
    input: R,
    /// Contents and padding of the current entry not read yet.
    left: u64,
    padding: u64,
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("tar: {what}"))
}

/// A NUL-terminated field.
fn text(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn octal(field: &[u8]) -> io::Result<u64> {
    let t = text(field);
    u64::from_str_radix(t.trim(), 8).map_err(|_| invalid("bad number in a header"))
}

/// The `path` record of a pax header (`LENGTH KEY=VALUE\n` ...).
fn pax_path(mut records: &[u8]) -> Option<String> {
    let mut path = None;
    while !records.is_empty() {
        let space = records.iter().position(|b| *b == b' ')?;
        let len: usize = std::str::from_utf8(&records[..space]).ok()?.parse().ok()?;
        let record = records.get(space + 1..len.checked_sub(1)?)?;
        if let Some(p) = record.strip_prefix(b"path=") {
            path = Some(String::from_utf8_lossy(p).into_owned());
        }
        records = records.get(len..)?;
    }
    path
}

impl<R: Read> Archive<R> {
    pub fn new(input: R) -> Archive<R> {
        Archive {
            input,
            left: 0,
            padding: 0,
        }
    }

    /// Go to the next entry, past what is left of this one. Read the
    /// archive itself to get the entry's contents.
    pub fn next_entry(&mut self) -> io::Result<Option<Entry>> {
        let mut long_name = None;
        loop {
            let skip = self.left + self.padding;
            if io::copy(&mut self.input.by_ref().take(skip), &mut io::sink())? != skip {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            (self.left, self.padding) = (0, 0);
            let mut h = [0u8; 512];
            self.input.read_exact(&mut h)?;
            if h.iter().all(|b| *b == 0) {
                return Ok(None);
            }
            let sum: u64 = h
                .iter()
                .enumerate()
                .map(|(i, b)| u64::from(if (148..156).contains(&i) { b' ' } else { *b }))
                .sum();
            if octal(&h[148..156])? != sum {
                return Err(invalid("bad header checksum"));
            }
            let size = octal(&h[124..136])?;
            self.left = size;
            self.padding = size.wrapping_neg() % 512;
            match h[156] {
                b'L' | b'x' if size <= 1 << 16 => {
                    let mut v = Vec::new();
                    self.read_to_end(&mut v)?;
                    long_name = if h[156] == b'L' {
                        Some(text(&v))
                    } else {
                        pax_path(&v).or(long_name)
                    };
                }
                b'g' => {}
                kind => {
                    let path = long_name.unwrap_or_else(|| {
                        let prefix = if &h[257..263] == b"ustar\0" {
                            text(&h[345..500])
                        } else {
                            String::new()
                        };
                        let name = text(&h[..100]);
                        if prefix.is_empty() {
                            name
                        } else {
                            format!("{prefix}/{name}")
                        }
                    });
                    return Ok(Some(Entry {
                        path,
                        size,
                        executable: octal(&h[100..108])? & 0o111 != 0,
                        is_file: matches!(kind, b'0' | 0),
                    }));
                }
            }
        }
    }
}

/// The contents of the current entry.
impl<R: Read> Read for Archive<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.input.by_ref().take(self.left).read(buf)?;
        if n == 0 && self.left > 0 && !buf.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}
