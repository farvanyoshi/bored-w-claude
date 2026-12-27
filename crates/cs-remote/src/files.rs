//! Which of the user's files the page process may have. By itself none: only
//! what the user opened or picked, and what a page from the disk is made
//! of.

use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use cs_net::host::{Direct, Entry, Host};
use cs_net::{lock, Url};

/// What pages are made of. A page from the disk may name such files
/// anywhere on it, as in every browser.
const PARTS: [&str; 34] = [
    "html", "htm", "xhtml", "xht", "css", "js", "mjs", "cjs", "wasm", "png", "jpg", "jpeg", "jfif",
    "gif", "webp", "svg", "bmp", "ico", "apng", "avif", "woff", "woff2", "ttf", "otf", "ttc",
    "webm", "mp4", "ogv", "ogg", "oga", "opus", "mp3", "wav", "vtt",
];

#[derive(Clone, Copy, PartialEq)]
enum Why {
    /// The user picked the directory for a page: all that is in it.
    Picked,
    /// The user looks at the directory: all but what is hidden.
    Shown,
    /// A page in it is open: [`PARTS`].
    Page,
}

#[derive(Default)]
struct Known {
    files: HashSet<PathBuf>,
    dirs: Vec<(PathBuf, Why)>,
    /// Addresses the shell went to, whether there is a file or not.
    addresses: HashSet<String>,
    /// Downloads of this run.
    made: HashSet<PathBuf>,
}

pub(crate) struct Files {
    known: Mutex<Known>,
    /// Pages from the disk may read their directory (`--file-access`).
    access: bool,
    download_dir: PathBuf,
}

fn refused(path: &Path) -> io::Error {
    let path = path.display();
    let why = match of_the_system(Path::new(&path.to_string())) {
        true => format!("{path}: cellsurf doesn't open files of the system itself"),
        false => format!("{path}: a page may not open this file. To see it, type its address"),
    };
    io::Error::new(io::ErrorKind::Unsupported, why)
}

/// Where the kernel shows its own data and that of other programs, this one's
/// memory among it (`/proc/self/mem`).
#[cfg(target_os = "linux")]
fn of_the_system(path: &Path) -> bool {
    ["/proc", "/sys", "/dev"]
        .iter()
        .any(|d| path.starts_with(d))
}

#[cfg(target_os = "macos")]
fn of_the_system(path: &Path) -> bool {
    path.starts_with("/dev")
}

/// The path of the file that is open.
#[cfg(target_os = "linux")]
fn path_of(file: &File) -> io::Result<PathBuf> {
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(target_os = "macos")]
fn path_of(file: &File) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut path = [0u8; libc::PATH_MAX as usize];
    // SAFETY: the call writes a string of at most PATH_MAX bytes.
    let got = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    let end = path.iter().position(|b| *b == 0).unwrap_or(path.len());
    Ok(std::ffi::OsStr::from_bytes(&path[..end]).into())
}

/// macOS has none of these.
#[cfg(target_os = "macos")]
fn on_the_system(_: &File) -> bool {
    false
}

/// Is `file` of such a file system, mounted elsewhere?
#[cfg(target_os = "linux")]
fn on_the_system(file: &File) -> bool {
    const KINDS: [i64; 6] = [
        0x9fa0,      // proc
        0x6265_6572, // sysfs
        0x6462_6720, // debugfs
        0x7472_6163, // tracefs
        0x7363_6673, // securityfs
        0x6367_7270, // cgroup2
    ];
    // SAFETY: a zeroed `statfs` is valid, and the kernel fills it in.
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        libc::fstatfs(file.as_raw_fd(), &mut s) != 0 || KINDS.contains(&(s.f_type as i64))
    }
}

/// Is there a name that starts with a dot in `rest`? (On macOS programs keep
/// their files in `Library`, which the Finder hides.)
fn hidden(rest: &Path) -> bool {
    let library = |n: &std::ffi::OsStr| cfg!(target_os = "macos") && n == "Library";
    rest.components().any(|c| {
        matches!(c, Component::Normal(n) if n.as_encoded_bytes().starts_with(b".") || library(n))
    })
}

/// What `path` has after the directories that it shares with `dir`.
fn apart(path: &Path, dir: &Path) -> PathBuf {
    let (p, d) = (path.components(), dir.components());
    let shared = p.clone().zip(d).take_while(|(a, b)| a == b).count();
    p.skip(shared).collect()
}

impl Files {
    pub fn new(download_dir: PathBuf, access: bool) -> Files {
        Files {
            known: Mutex::default(),
            access,
            download_dir,
        }
    }

    /// The user is to see `url`. `chosen`: they typed or picked it now, else
    /// it is a tab of theirs that is opened again. An address that a page
    /// leads to never comes here: the page process may open what it could
    /// already, and no more.
    pub fn visit(&self, url: &str, chosen: bool) {
        if !chosen && self.may_name(url) {
            return;
        }
        let Some(path) = Url::parse(url).ok().and_then(|u| u.to_file_path()) else {
            return;
        };
        let mut known = lock(&self.known);
        known.addresses.insert(url.to_string());
        let Ok(path) = path.canonicalize() else {
            known.files.insert(path);
            return;
        };
        if path.is_dir() {
            known.dirs.push((path, Why::Shown));
            return;
        }
        if let Some(dir) = path.parent() {
            let all = self.access && chosen;
            let why = if all { Why::Shown } else { Why::Page };
            known.dirs.push((dir.into(), why));
        }
        known.files.insert(path);
    }

    /// The user picked `path` for a page.
    pub fn pick(&self, path: &Path) {
        let Ok(path) = path.canonicalize() else {
            return;
        };
        let mut known = lock(&self.known);
        if path.is_dir() {
            known.dirs.push((path, Why::Picked));
        } else {
            known.files.insert(path);
        }
    }

    /// May the shell take `url` for one that this process shows or links to?
    /// If it isn't one, the user could be led to open a file for it.
    pub fn may_name(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return true;
        };
        match parsed.to_file_path() {
            None => true,
            Some(path) => {
                lock(&self.known).addresses.contains(url)
                    || path.canonicalize().is_ok_and(|p| self.allows(&p))
            }
        }
    }

    /// `path` has no links in it.
    fn allows(&self, path: &Path) -> bool {
        if of_the_system(path) {
            return false;
        }
        let known = lock(&self.known);
        if known.files.contains(path) {
            return true;
        }
        let ext = path.extension().and_then(|e| e.to_str());
        let part = ext.is_some_and(|e| PARTS.contains(&&*e.to_ascii_lowercase()));
        // (a directory can have such a name, too)
        let part = part && !path.is_dir();
        known.dirs.iter().any(|(dir, why)| {
            let inside = path.starts_with(dir);
            match why {
                Why::Picked => inside,
                Why::Shown if inside => !hidden(&apart(path, dir)),
                _ => part && !hidden(&apart(path, dir)),
            }
        })
    }

    pub fn open(&self, path: &Path) -> io::Result<File> {
        let real = path.canonicalize();
        // what is missing is told only to who may see what is there
        if !self.allows(real.as_deref().unwrap_or(path)) {
            return Err(refused(path));
        }
        let real = real?;
        // (without waiting for the writer of a pipe)
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(&real)?;
        cs_net::host::regular(&file.metadata()?)?;
        if on_the_system(&file) {
            return Err(refused(path));
        }
        // still the one that was judged?
        match path_of(&file).is_ok_and(|p| p == real) {
            true => Ok(file),
            false => Err(refused(path)),
        }
    }

    pub fn list(&self, path: &Path) -> io::Result<Vec<Entry>> {
        let real = path.canonicalize()?;
        let known = lock(&self.known);
        let listed = |(dir, why): &(PathBuf, Why)| real.starts_with(dir) && *why != Why::Page;
        let may = !of_the_system(&real) && known.dirs.iter().any(listed);
        drop(known);
        if !may {
            return Err(refused(path));
        }
        Direct.list(&real)
    }

    pub fn create(&self, name: &str) -> io::Result<(File, PathBuf)> {
        let made = cs_net::download::create(&self.download_dir, name)?;
        lock(&self.known).made.insert(made.1.clone());
        Ok(made)
    }

    pub fn discard(&self, path: &Path) {
        if lock(&self.known).made.remove(path) {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Home {
            let dir = std::env::temp_dir().join(format!("cs-remote-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for f in [
                "site/a/index.html",
                "site/a/data.json",
                "site/a/.git/x.js",
                "site/style.css",
                ".ssh/id",
                ".ssh/id.png",
                "taxes.pdf",
                "up/x",
                "up/.y",
            ] {
                let f = dir.join(f);
                fs::create_dir_all(f.parent().unwrap()).unwrap();
                fs::write(f, "x").unwrap();
            }
            std::os::unix::fs::symlink(dir.join(".ssh/id"), dir.join("site/a/pic.png")).unwrap();
            Home(dir.canonicalize().unwrap())
        }
        fn url(&self, f: &str) -> String {
            format!("file://{}/{f}", self.0.display())
        }
        fn open(&self, files: &Files, f: &str) -> bool {
            let opened = files.open(&self.0.join(f)).is_ok();
            assert_eq!(files.may_name(&self.url(f)), opened, "{f}");
            opened
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_page_gets_what_pages_are_made_of() {
        let h = Home::new("page");
        let f = Files::new(h.0.join("dl"), false);
        assert!(!h.open(&f, "site/a/index.html"), "nothing before");
        f.visit("https://a.example/", true);
        f.visit("about:blank", true);
        assert!(!h.open(&f, "site/a/index.html"));
        f.visit(&h.url("site/a/index.html"), true);
        assert!(h.open(&f, "site/a/index.html") && h.open(&f, "site/style.css"));
        for no in [
            ".ssh/id",
            ".ssh/id.png",
            "site/a/pic.png", // a link to the first
            "site/a/.git/x.js",
            "site/a/data.json",
            "taxes.pdf",
        ] {
            assert!(!h.open(&f, no), "{no}");
        }
        assert!(f.list(&h.0.join("site/a")).is_err());
        assert!(f.open(Path::new("/dev/zero")).is_err());
        assert!(!f.may_name("file:///etc/passwd"));
        f.visit("file:///no/such.html", true);
        assert!(f.may_name("file:///no/such.html"));
        let kind = |p: &str| f.open(Path::new(p)).unwrap_err().kind();
        assert_eq!(kind("/no/such.html"), io::ErrorKind::NotFound);
        assert_eq!(kind("/no/such"), io::ErrorKind::Unsupported);
    }

    #[test]
    fn file_access_and_a_directory_on_show() {
        let h = Home::new("shown");
        let f = Files::new(h.0.join("dl"), true);
        f.visit(&h.url("site/a/index.html"), true);
        assert!(h.open(&f, "site/a/data.json") && !h.open(&f, "site/a/.git/x.js"));
        let f = Files::new(h.0.join("dl"), false);
        f.visit(&h.url(""), true);
        assert!(h.open(&f, "taxes.pdf") && !h.open(&f, ".ssh/id"));
        assert_eq!(f.list(&h.0.join("site")).unwrap().len(), 2);
        let e = f.open(&h.0.join("site")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::IsADirectory);
    }

    #[test]
    fn picked_files_and_downloads() {
        let h = Home::new("picked");
        let f = Files::new(h.0.join("dl"), false);
        f.pick(&h.0.join("taxes.pdf"));
        assert!(h.open(&f, "taxes.pdf") && !h.open(&f, "up/x"));
        f.pick(&h.0.join("up"));
        assert!(h.open(&f, "up/x") && h.open(&f, "up/.y"));
        assert!(f.list(&h.0.join("up")).is_ok() && f.list(&h.0).is_err());
        let (_, new) = f.create("../../x.txt").unwrap();
        assert_eq!(new.parent().unwrap(), h.0.join("dl"));
        f.discard(&h.0.join("taxes.pdf"));
        f.discard(&new);
        assert!(h.0.join("taxes.pdf").exists() && !new.exists());
    }

    /// Whatever the user looks at, the memory of this process is not a page.
    #[test]
    #[cfg(target_os = "linux")]
    fn nothing_of_the_kernel() {
        let f = Files::new("/tmp/dl".into(), true);
        f.visit("file:///", true);
        f.visit("file:///proc/self/mem", true);
        f.pick(Path::new("/proc/self"));
        for no in [
            "/proc/self/mem",
            "/proc/self/environ",
            "/proc/1/../self/maps",
            "/sys/kernel/profiling",
            "/dev/null",
        ] {
            assert!(f.open(Path::new(no)).is_err(), "{no}");
        }
        assert!(f.list(Path::new("/proc/self")).is_err());
        assert!(f.list(Path::new("/")).is_ok());
        assert!(on_the_system(&File::open("/proc/self/environ").unwrap()));
        assert!(!on_the_system(&File::open("/etc/passwd").unwrap()));
    }

    /// A tab that the page process has opened gives it nothing new.
    #[test]
    fn rights_do_not_grow_with_a_tab_of_a_page() {
        let h = Home::new("climb");
        for f in ["lib/chart.js/secret", "lib/secret", "lib/logo.png"] {
            let f = h.0.join(f);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "x").unwrap();
        }
        let f = Files::new(h.0.join("dl"), true);
        f.visit(&h.url("site/a/index.html"), true);
        assert!(!h.open(&f, "lib/chart.js"), "a directory");
        assert!(h.open(&f, "lib/logo.png") && h.open(&f, "site/a/data.json"));
        f.visit(&h.url("lib/logo.png"), false);
        for no in ["lib/secret", "lib/chart.js", "lib/chart.js/secret"] {
            assert!(!h.open(&f, no), "{no}");
        }
        f.visit(&h.url("lib/logo.png"), true);
        assert!(h.open(&f, "lib/secret"));
        // a tab of the last run comes back
        let f = Files::new(h.0.join("dl"), true);
        f.visit(&h.url("taxes.pdf"), false);
        assert!(h.open(&f, "taxes.pdf") && !h.open(&f, "lib/secret"));
    }
}
