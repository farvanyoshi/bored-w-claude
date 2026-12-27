//! Downloads Chromium (the CEF build this crate is written for) the first
//! time it is needed.
//!
//! The archive comes from the CEF project's download server and is unpacked
//! only if its SHA-256 is the one below. It goes to `ROOT/VERSION-PLATFORM/`
//! by way of a temporary directory, so that directory is either complete or
//! absent. An interrupted download is continued by the next one.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cs_codec::{sha2, tar, xz};
use cs_net::http::{Client, Request};
use cs_net::url::Url;

struct Build {
    version: &'static str,
    platform: &'static str,
    url: String,
    size: u64,
    sha256: &'static str,
}

/// The CEF build for this machine: the newest of Chrome's extended stable
/// line, which gets security fixes for longer than the other versions do.
/// To update: change `cef`'s version in Cargo.toml and take the names and sizes (`minimal`) from
/// https://cef-builds.spotifycdn.com/index.json; compute the SHA-256 after
/// checking the SHA-1 given there.
fn this_build() -> Build {
    let (platform, size, sha256) = if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            (
                "macosarm64",
                105_549_160,
                "0e5581353f2afa0dcc514a11e64a69e3b168da04d5e85d92b8c820b69847d6fd",
            )
        } else {
            (
                "macosx64",
                117_356_276,
                "a07feffbbd3ad136cdb3e088868ee222d852898b7d1c6c8165f4bb432fd0cc35",
            )
        }
    } else if cfg!(target_arch = "aarch64") {
        (
            "linuxarm64",
            320_355_300,
            "0b846011517d8e712add0ecb2b5642c8bc23e10c0885c45eca78819a58e2a575",
        )
    } else {
        (
            "linux64",
            262_448_892,
            "97cfc0203daef493db706a177155d45ff086f6f34c6cf7dda9869c11f8cae663",
        )
    };
    let version = "156.0.35";
    Build {
        version,
        platform,
        url: format!(
            "https://cef-builds.spotifycdn.com/cef_binary_{version}%2Bgee5e2fa\
             %2Bchromium-156.0.8078.149_{platform}_minimal.tar.xz"
        ),
        size,
        sha256,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    /// Bytes so far, bytes in all.
    Downloading(u64, u64),
    Unpacking,
}

/// Size of the download in bytes.
pub fn download_size() -> u64 {
    this_build().size
}

/// Where Chromium is installed under `root`, if it is.
pub fn installed(root: &Path) -> Option<PathBuf> {
    Some(this_build().dir(root)).filter(|d| d.is_dir())
}

/// Install Chromium under `root` unless it is there already, and return its
/// directory.
pub fn install(root: &Path, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String> {
    this_build().install(root, progress)
}

/// A running cellsurf holds a shared lock on this file of the version it
/// uses.
pub fn in_use_marker(dir: &Path) -> io::Result<File> {
    File::open(dir.join("LICENSE.txt"))
}

fn hex_sum(data: &[u8]) -> String {
    let sum = sha2::sha256(data);
    sum.iter().map(|b| format!("{b:02x}")).collect()
}

/// Bytes asked for at a time.
const CHUNK: u64 = 8 << 20;

impl Build {
    fn dir(&self, root: &Path) -> PathBuf {
        root.join(format!("{}-{}", self.version, self.platform))
    }

    fn install(&self, root: &Path, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String> {
        let dir = self.dir(root);
        let at = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
        fs::create_dir_all(root).map_err(|e| at(root, e))?;
        // one installation at a time; a second one waits and finds it done
        let lock = root.join("lock");
        let lock_file = File::create(&lock).map_err(|e| at(&lock, e))?;
        lock_file.lock().map_err(|e| at(&lock, e))?;
        if dir.is_dir() {
            return Ok(dir);
        }

        let part = dir.with_extension("part");
        self.download(&part, progress)
            .map_err(|e| format!("could not download Chromium: {e}"))?;
        progress(Progress::Unpacking);
        let temp = dir.with_extension("tmp");
        let unpacked = (|| {
            let file = File::open(&part)?;
            let map = Map::new(&file)?;
            let sum = hex_sum(&map);
            if sum != self.sha256 {
                fs::remove_file(&part)?;
                return Err(io::Error::other(format!(
                    "the download is not the expected file (SHA-256 {sum}); it was deleted"
                )));
            }
            if temp.exists() {
                fs::remove_dir_all(&temp)?;
            }
            unpack(&map, &temp)?;
            fs::rename(&temp, &dir)
        })();
        if let Err(e) = unpacked {
            let _ = fs::remove_dir_all(&temp);
            return Err(format!("could not install Chromium: {e}"));
        }
        let _ = fs::remove_file(&part);
        self.remove_other_versions(root);
        Ok(dir)
    }

    fn remove_other_versions(&self, root: &Path) {
        let mine = self.dir(root);
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            let path = entry.path();
            if path == mine || !entry.file_name().to_string_lossy().ends_with(self.platform) {
                continue;
            }
            if in_use_marker(&path).is_ok_and(|f| f.try_lock().is_ok()) {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }

    fn download(&self, part: &Path, progress: &mut dyn FnMut(Progress)) -> Result<(), String> {
        let mut file = File::options()
            .create(true)
            .append(true)
            .open(part)
            .map_err(|e| e.to_string())?;
        let mut have = file.metadata().map_err(|e| e.to_string())?.len();
        if have > self.size {
            file.set_len(0).map_err(|e| e.to_string())?;
            have = 0;
        }
        let mut client = Client::new();
        client.user_agent = concat!("cellsurf/", env!("CARGO_PKG_VERSION")).into();
        client.max_body = CHUNK as usize;
        let url = Url::parse(&self.url).map_err(|e| e.to_string())?;
        let mut failures = 0;
        while have < self.size {
            progress(Progress::Downloading(have, self.size));
            let end = (have + CHUNK).min(self.size);
            match self.fetch(&client, &url, have, end) {
                Ok(body) => {
                    file.write_all(&body).map_err(|e| e.to_string())?;
                    have = end;
                    failures = 0;
                }
                Err(e) if failures == 4 => return Err(e),
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(500 << failures));
                    failures += 1;
                }
            }
        }
        progress(Progress::Downloading(have, self.size));
        Ok(())
    }

    /// Bytes `start..end` of the archive.
    fn fetch(&self, client: &Client, url: &Url, start: u64, end: u64) -> Result<Vec<u8>, String> {
        let mut req = Request::get(url.clone());
        req.with_cookies = false;
        req.headers
            .set("Range", &format!("bytes={start}-{}", end - 1));
        req.headers.set("Accept-Encoding", "identity");
        let r = client.fetch(req).map_err(|e| e.to_string())?;
        let range = format!("bytes {start}-{}/{}", end - 1, self.size);
        if r.status != 206 || r.headers.get("content-range") != Some(&range) {
            return Err(format!("{url}: unexpected answer {}", r.status));
        }
        if r.body.len() as u64 != end - start {
            return Err(format!("{url}: incomplete answer"));
        }
        Ok(r.body)
    }
}

/// A file mapped into memory, read-only.
struct Map {
    at: *mut libc::c_void,
    len: usize,
}

impl Map {
    fn new(file: &File) -> io::Result<Map> {
        let len = file.metadata()?.len() as usize;
        // SAFETY: a private mapping of a file that only cellsurf writes, and
        // only while holding the installation lock.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if at == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Map { at, len })
    }
}

impl std::ops::Deref for Map {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: mapped in `new` and unmapped in `drop`.
        unsafe { std::slice::from_raw_parts(self.at.cast(), self.len) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { libc::munmap(self.at, self.len) };
    }
}

/// Where a file of the archive goes, or `None` for those only needed to
/// build programs.
fn destination(path: &str) -> Option<&str> {
    let (_, rest) = path.split_once('/')?;
    let to = match rest.split_once('/') {
        Some(("Release" | "Resources", to)) => to,
        _ if matches!(rest, "LICENSE.txt" | "CREDITS.html") => rest,
        _ => return None,
    };
    let safe = Path::new(to)
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    (safe && !to.is_empty()).then_some(to)
}

fn unpack(archive: &[u8], to: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut tar = tar::Archive::new(xz::Reader::new(archive, threads));
    let mut buf = vec![0; 1 << 20];
    while let Some(entry) = tar.next_entry()? {
        let Some(name) = destination(&entry.path).filter(|_| entry.is_file) else {
            continue;
        };
        let path = to.join(name);
        fs::create_dir_all(path.parent().unwrap_or(to))?;
        let mut out = File::options()
            .write(true)
            .create_new(true)
            .mode(if entry.executable { 0o755 } else { 0o644 })
            .open(&path)?;
        let mut left = entry.size;
        let mut first = true;
        while left > 0 {
            let want = buf.len().min(left as usize);
            tar.read_exact(&mut buf[..want])?;
            if std::mem::take(&mut first) {
                left = loaded_size(&mut buf[..want]).map_or(left, |n| n.clamp(want as u64, left));
            }
            out.write_all(&buf[..want])?;
            left -= want as u64;
        }
        if entry.size > 1 << 20 {
            out.sync_all()?;
        }
    }
    Ok(())
}

/// libcef.so is 1.5 GB, of which 1.2 GB are symbols for debuggers, after
/// everything that is loaded into memory. For a 64-bit ELF file that starts
/// with `head`, return the size without what isn't loaded, and remove the
/// reference to it from the header.
fn loaded_size(head: &mut [u8]) -> Option<u64> {
    if !head.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let u16_at = |at: usize| Some(u16::from_le_bytes(head.get(at..at + 2)?.try_into().ok()?));
    let u64_at = |at: usize| Some(u64::from_le_bytes(head.get(at..at + 8)?.try_into().ok()?));
    let segments = usize::try_from(u64_at(32)?).ok()?;
    let mut end = 0;
    for i in 0..usize::from(u16_at(56)?) {
        let segment = segments.checked_add(i * usize::from(u16_at(54)?))?;
        // p_offset + p_filesz
        end = end.max(u64_at(segment.checked_add(8)?)?.checked_add(u64_at(segment + 32)?)?);
    }
    if end == 0 {
        return None;
    }
    head.get_mut(40..48)?.fill(0); // e_shoff
    head.get_mut(60..64)?.fill(0); // e_shnum, e_shstrndx
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const ARCHIVE: &[u8] = include_bytes!("../../../tests/fixtures/codec/pax.tar.xz");

    /// Serve ARCHIVE, one byte range per connection; the ranges asked for
    /// are recorded.
    fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut range = String::new();
                for line in BufReader::new(&stream).lines() {
                    let line = line.unwrap();
                    if let Some(r) = line.strip_prefix("Range: bytes=") {
                        range = r.to_string();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let (a, b) = range.split_once('-').unwrap();
                let body = &ARCHIVE[a.parse().unwrap()..=b.parse().unwrap()];
                write!(
                    stream,
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range}/{}\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    ARCHIVE.len(),
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
                log.lock().unwrap().push(range);
            }
        });
        (url, asked)
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cs-cef-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn build(url: String, sha256: &'static str) -> Build {
        Build {
            version: "2",
            platform: "test",
            url,
            size: ARCHIVE.len() as u64,
            sha256,
        }
    }

    #[test]
    fn continues_a_download_and_unpacks_it() {
        let root = temp("install");
        let (url, asked) = serve();
        let sum = Box::leak(hex_sum(ARCHIVE).into_boxed_str());
        let b = build(url, sum);
        fs::write(root.join("2-test.part"), &ARCHIVE[..100]).unwrap();
        for old in ["1-test", "0-test"] {
            fs::create_dir(root.join(old)).unwrap();
            fs::write(root.join(old).join("LICENSE.txt"), "").unwrap();
        }
        let used = in_use_marker(&root.join("0-test")).unwrap();
        used.lock_shared().unwrap();

        let mut steps = Vec::new();
        let dir = b.install(&root, &mut |p| steps.push(p)).unwrap();
        assert_eq!(*asked.lock().unwrap(), [format!("100-{}", b.size - 1)]);
        assert_eq!(steps.first(), Some(&Progress::Downloading(100, b.size)));
        assert_eq!(steps.last(), Some(&Progress::Unpacking));
        assert_eq!(dir, root.join("2-test"));
        assert_eq!(fs::read(dir.join("run")).unwrap(), b"#!\n");
        assert_eq!(fs::read(dir.join("LICENSE.txt")).unwrap(), b"free");
        let big = dir.join("long name/".repeat(20)).join("big");
        assert!(fs::metadata(big).unwrap().len() > 100_000);
        let mut left: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        // the old version that is not in use is gone
        assert_eq!(left, ["0-test", "2-test", "lock"]);

        // installed: nothing more is downloaded
        b.install(&root, &mut |_| panic!("nothing to do")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_a_file_with_another_checksum() {
        let root = temp("checksum");
        let b = build(serve().0, "00");
        let e = b.install(&root, &mut |_| ()).unwrap_err();
        assert!(e.contains("SHA-256"), "{e}");
        let left = fs::read_dir(&root).unwrap().count();
        assert_eq!(left, 1, "only the lock file may be left");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_files_needed_at_run_time_are_kept() {
        assert_eq!(destination("a/Release/libcef.so"), Some("libcef.so"));
        assert_eq!(destination("a/Resources/locales/x"), Some("locales/x"));
        assert_eq!(destination("a/LICENSE.txt"), Some("LICENSE.txt"));
        for no in [
            "a/include/x.h",
            "a/Release/",
            "a/Release/../../x",
            "a/Release//x",
            "x",
        ] {
            assert_eq!(destination(no), None, "{no}");
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn debugging_symbols_are_cut_off() {
        use std::os::unix::fs::PermissionsExt;
        // a real executable: cut it, and it must still run
        let mut exe = fs::read("/bin/true").unwrap();
        let end = loaded_size(&mut exe).unwrap();
        assert!(end < exe.len() as u64);
        exe.truncate(end as usize);
        let dir = temp("elf");
        let path = dir.join("true");
        fs::write(&path, exe).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(std::process::Command::new(&path)
            .status()
            .unwrap()
            .success());
        fs::remove_dir_all(dir).unwrap();
    }
}
