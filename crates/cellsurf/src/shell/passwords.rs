//! Logins from the user's password manager: `pass`, Bitwarden or 1Password.
//! cellsurf stores none.
//!
//! The managers are run by a helper process, cellsurf started with
//! `--password-helper`, before cellsurf confines itself: what they start
//! (gpg and its agent, 1Password's desktop link) must work as it does in a
//! shell. It gives the logins of one origin, without their passwords, and
//! then the password of the one the user picked. Only a key press of the
//! user asks it (`:password`, `gp`).

use cs_mem::LeanSort;
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use cs_net::url::Url;

use super::{Menu, MenuAction, Shell};

/// The argument that makes cellsurf the helper.
pub const HELPER: &str = "--password-helper";

/// How long a password manager may take, its own questions included.
const PATIENCE: Duration = Duration::from_secs(60);
const MAX_OUTPUT: u64 = 8 << 20;
/// Logins offered for one site.
const MAX_LOGINS: usize = 50;

/// The origin whose logins may be filled into the page at `url`: an https
/// one, or this computer's.
pub fn login_origin(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let here = matches!(u.host_str(), "localhost" | "127.0.0.1" | "[::1]");
    let safe = u.scheme == "https" || u.scheme == "http" && here;
    (safe && !u.host_str().is_empty()).then(|| u.origin())
}

/// Is a login's address of exactly this origin? No other host of the same
/// site, and no other scheme or port. An address without a scheme takes the
/// origin's: https, or this computer's http.
fn is_of(address: &str, origin: &str) -> bool {
    let full = match address.contains("://") {
        true => address.to_string(),
        false => format!(
            "{}{address}",
            &origin[..origin.find("://").map_or(0, |i| i + 3)]
        ),
    };
    login_origin(&full).is_some_and(|o| o == origin)
}

// ------------------------------------------------------- the shell's side

/// What the shell keeps of a login in the making.
pub(super) struct Passwords {
    helper: Option<Helper>,
    /// What the helper was asked, until it answers: the tab (by its own
    /// cell), the origin, and whether for one login.
    asked: Option<(Tab, String, bool)>,
    /// The tab and origin of the logins in the menu.
    offered: Option<(Tab, String)>,
}

type Tab = Rc<RefCell<super::dialogs::Asked>>;

impl Passwords {
    pub(super) fn new(helper: Option<Helper>) -> Passwords {
        Passwords {
            helper,
            asked: None,
            offered: None,
        }
    }
}

impl Shell {
    /// `:password`: ask for the logins of the page in front.
    pub(super) fn ask_for_logins(&mut self) {
        let tab = &self.tabs[self.active];
        let (tab, origin) = (tab.asked.clone(), login_origin(&tab.url));
        let Some(helper) = self.passwords.helper.as_mut() else {
            self.flash_error("put `passwords = pass`, bitwarden or 1password in the config");
            return;
        };
        let name = helper.name;
        let Some(origin) = origin else {
            self.flash_error("logins are only filled into https pages");
            return;
        };
        if self.passwords.asked.is_some() {
            self.flash(format!("still waiting for {name}"));
        } else if helper.list(&origin) {
            self.passwords.asked = Some((tab, origin, false));
            self.flash(format!("asking {name}…"));
        } else {
            self.flash_error(format!("the link to {name} is gone: restart cellsurf"));
        }
    }

    /// The user picked one in the menu.
    pub(super) fn pick_login(&mut self, i: usize) {
        let Some((tab, origin)) = self.passwords.offered.take() else {
            return;
        };
        let here = &self.tabs[self.active];
        let same = Rc::ptr_eq(&here.asked, &tab) && login_origin(&here.url) == Some(origin.clone());
        let free = same && self.passwords.asked.is_none();
        let helper = self.passwords.helper.as_mut().filter(|_| free);
        if helper.is_some_and(|h| h.get(&origin, i)) {
            self.passwords.asked = Some((tab, origin, true));
        } else {
            self.flash_error("not filled: the page changed");
        }
    }

    /// Take what the helper says.
    pub(super) fn password_answers(&mut self) {
        let Some(answer) = self.passwords.helper.as_mut().and_then(Helper::answer) else {
            return;
        };
        let Some((tab, origin, one)) = self.passwords.asked.take() else {
            return;
        };
        let here = &self.tabs[self.active];
        // only while the user is still where they asked
        let same = Rc::ptr_eq(&here.asked, &tab) && login_origin(&here.url) == Some(origin.clone());
        let fields = match answer {
            Ok(fields) => fields,
            Err(why) => return self.flash_error(why),
        };
        if !same {
            return self.flash_error("not filled: the page changed");
        }
        if one {
            if let [user, password] = &fields[..] {
                let t = &mut self.tabs[self.active];
                t.filling = Some(t.tab.fill_login(&origin, user, password));
            }
            return;
        }
        if fields.is_empty() {
            return self.flash(format!("no login for {origin}"));
        }
        // (no menu over something else that the user is doing by now)
        let busy = self.insert
            || self.menu.is_some()
            || self.prompt.is_some()
            || self.url_edit.is_some()
            || self.hints.is_some()
            || self.dialog().is_some();
        if busy {
            return self.flash("logins found: ask again when ready");
        }
        let items = fields
            .into_iter()
            .enumerate()
            .map(|(i, label)| (label, MenuAction::Login(i)));
        self.menu = Some(Menu {
            title: format!(" Fill in on {origin} — Enter fills · Esc cancels "),
            items: items.collect(),
            selected: 0,
            anchor: None,
            list: None,
            scroll: 0,
        });
        self.passwords.offered = Some((tab, origin));
        self.message = None;
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    /// (The page runs beside the script: what it answers only picks a line.)
    pub(super) fn filled(&mut self, answer: Result<String, String>) {
        match answer.as_deref().map(|a| a.trim_matches(['"', '\''])) {
            Ok("filled") => self.flash("login filled in"),
            Ok("user") => self.flash("name filled in: go on, then gp again for the password"),
            Ok("moved") => self.flash_error("not filled: the page changed"),
            Ok(_) => self.flash("no sign-in field found (none is filled inside frames)"),
            Err(_) => self.flash_error("filling needs scripts, which are off or failed here"),
        }
    }
}

pub struct Helper {
    child: Child,
    to: ChildStdin,
    from: Receiver<Result<Vec<String>, String>>,
    pub name: &'static str,
}

fn manager(name: &str) -> Option<&'static str> {
    match name {
        "pass" => Some("pass"),
        "bitwarden" | "bw" => Some("bitwarden"),
        "1password" | "op" => Some("1password"),
        _ => None,
    }
}

impl Helper {
    /// Start the helper for `passwords = name`. To be called before cellsurf
    /// confines itself and before there are threads.
    pub fn start(name: &str) -> Option<Helper> {
        let name = manager(name)?;
        #[cfg(target_os = "linux")]
        let program = PathBuf::from("/proc/self/exe");
        #[cfg(not(target_os = "linux"))]
        let program = std::env::current_exe().ok()?;
        let mut child = Command::new(program)
            .args([HELPER, name])
            // (a pinentry in the terminal would draw over the page)
            .env_remove("GPG_TTY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        // the sessions are the helper's alone: not for pages' processes
        let sessions: Vec<_> = std::env::vars_os()
            .map(|(k, _)| k)
            .filter(|k| {
                let k = k.to_string_lossy();
                k == "BW_SESSION" || k.starts_with("OP_SESSION")
            })
            .collect();
        for name in sessions {
            // SAFETY: there are no other threads yet, so nothing reads the
            // environment meanwhile.
            unsafe { std::env::remove_var(name) };
        }
        let to = child.stdin.take()?;
        let answers = BufReader::new(child.stdout.take()?);
        let (tell, from) = channel();
        std::thread::spawn(move || {
            for line in answers.lines() {
                let Ok(line) = line else { break };
                let mut fields = split(&line);
                if fields.is_empty() {
                    break;
                }
                let kind = fields.remove(0);
                let answer = match kind.as_str() {
                    "ok" => Ok(fields),
                    _ => Err(fields.concat()),
                };
                if tell.send(answer).is_err() {
                    break;
                }
                cs_term::tty::wake();
            }
        });
        Some(Helper {
            child,
            to,
            from,
            name,
        })
    }

    /// Ask for the logins of `origin`; the answer is their names.
    pub fn list(&mut self, origin: &str) -> bool {
        self.ask(&["list", origin])
    }

    /// Ask for the name and password of login `i` of the last list.
    pub fn get(&mut self, origin: &str, i: usize) -> bool {
        self.ask(&["get", origin, &i.to_string()])
    }

    fn ask(&mut self, fields: &[&str]) -> bool {
        writeln!(self.to, "{}", join(fields)).is_ok()
    }

    pub fn answer(&mut self) -> Option<Result<Vec<String>, String>> {
        self.from.try_recv().ok()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Fields of a line between the two processes, separated by tabs.
fn join(fields: &[&str]) -> String {
    let escape = |f: &&str| {
        f.replace('\\', "\\\\")
            .replace('\t', "\\t")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
    };
    fields.iter().map(escape).collect::<Vec<_>>().join("\t")
}

fn split(line: &str) -> Vec<String> {
    let unescape = |f: &str| {
        let mut out = String::new();
        let mut chars = f.chars();
        while let Some(c) = chars.next() {
            out.push(match c {
                '\\' => match chars.next() {
                    Some('t') => '\t',
                    Some('n') => '\n',
                    Some('r') => '\r',
                    other => other.unwrap_or('\\'),
                },
                c => c,
            });
        }
        out
    };
    line.split('\t').map(unescape).collect()
}

// ------------------------------------------------------ the helper's side

struct Login {
    label: String,
    what: What,
}

enum What {
    /// An entry of `pass`, and the user name its path gives, if it does.
    Entry(String, String),
    /// Bitwarden tells everything at once.
    Known(String, String),
    /// An item of 1Password.
    Item(String),
}

/// Answer requests until cellsurf is gone.
pub fn serve(name: &str) {
    let mut logins: Vec<Login> = Vec::new();
    let mut of = String::new();
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let request = split(&line);
        let answer = match request.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["list", origin] => {
                of = origin.to_string();
                list(name, origin).map(|found| {
                    logins = found;
                    logins.truncate(MAX_LOGINS);
                    logins.iter().map(|l| l.label.clone()).collect()
                })
            }
            ["get", origin, i] if origin == of => i
                .parse::<usize>()
                .ok()
                .and_then(|i| logins.get(i))
                .ok_or_else(|| "that login is gone".to_string())
                .and_then(|l| secret(&l.what))
                .map(|(user, password)| vec![user, password]),
            _ => Err("that login is gone".to_string()),
        };
        let (kind, fields) = match answer {
            Ok(fields) => ("ok", fields),
            Err(why) => ("err", vec![why]),
        };
        let mut reply = vec![kind];
        reply.extend(fields.iter().map(String::as_str));
        if writeln!(out, "{}", join(&reply)).is_err() || out.flush().is_err() {
            break;
        }
    }
}

/// What a program prints, or why it couldn't.
fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("can't run {program}: {e}"))?;
    fn read(from: Option<impl Read + Send + 'static>) -> Receiver<String> {
        let (tell, told) = channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(from) = from {
                let _ = from.take(MAX_OUTPUT).read_to_end(&mut bytes);
            }
            let _ = tell.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        told
    }
    let (out, errors) = (read(child.stdout.take()), read(child.stderr.take()));
    let end = Instant::now() + PATIENCE;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} didn't answer"));
            }
        }
    };
    let wait = Duration::from_secs(2);
    if status.success() {
        return out
            .recv_timeout(wait)
            .map_err(|_| format!("{program} didn't answer"));
    }
    let errors = errors.recv_timeout(wait).unwrap_or_default();
    let last = errors.lines().rfind(|l| !l.trim().is_empty());
    let why: String = last.unwrap_or("it failed").chars().take(160).collect();
    Err(format!("{program}: {why} (is it unlocked?)"))
}

fn list(name: &str, origin: &str) -> Result<Vec<Login>, String> {
    match name {
        "pass" => {
            let store = std::env::var_os("PASSWORD_STORE_DIR").map(PathBuf::from);
            let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".password-store"));
            let store = store.or_else(home).ok_or("no password store")?;
            if !store.is_dir() {
                return Err(format!("no password store at {}", store.display()));
            }
            let mut entries = Vec::new();
            walk(&store, "", 0, &mut entries);
            entries.lean_sort();
            Ok(entries.iter().filter_map(|e| entry_of(e, origin)).collect())
        }
        "bitwarden" => {
            let json = run("bw", &["list", "items", "--url", origin, "--nointeraction"])?;
            Ok(bitwarden(&Json::parse(&json)?, origin))
        }
        _ => {
            let args = ["item", "list", "--categories", "Login", "--format", "json"];
            Ok(onepassword(&Json::parse(&run("op", &args)?)?, origin))
        }
    }
}

/// The entries below `dir`, as `pass` names them.
fn walk(dir: &Path, prefix: &str, depth: u32, out: &mut Vec<String>) {
    let Ok(all) = std::fs::read_dir(dir) else {
        return;
    };
    for item in all.flatten() {
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || out.len() >= 20_000 {
            continue;
        }
        if item.path().is_dir() {
            if depth < 8 {
                walk(&item.path(), &format!("{prefix}{name}/"), depth + 1, out);
            }
        } else if let Some(stem) = name.strip_suffix(".gpg") {
            out.push(format!("{prefix}{stem}"));
        }
    }
}

/// `…/example.com` or `…/example.com/alice`.
fn entry_of(entry: &str, origin: &str) -> Option<Login> {
    let mut parts = entry.rsplit('/');
    let (last, parent) = (parts.next()?, parts.next());
    let user = if is_of(last, origin) {
        ""
    } else if parent.is_some_and(|p| is_of(p, origin)) {
        last
    } else {
        return None;
    };
    Some(Login {
        label: entry.to_string(),
        what: What::Entry(entry.to_string(), user.to_string()),
    })
}

fn bitwarden(items: &Json, origin: &str) -> Vec<Login> {
    let fits = |item: &Json| {
        let login = item.get("login");
        let fits = login.get("uris").items().iter().any(|u| {
            // (5: never to be matched)
            u.get("match") != &Json::Number(5.0) && is_of(u.get("uri").text(), origin)
        });
        let (user, password) = (login.get("username").text(), login.get("password").text());
        (fits && !password.is_empty()).then(|| Login {
            label: format!("{}  {user}", item.get("name").text()),
            what: What::Known(user.to_string(), password.to_string()),
        })
    };
    items.items().iter().filter_map(fits).collect()
}

fn onepassword(items: &Json, origin: &str) -> Vec<Login> {
    let fits = |item: &Json| {
        let urls = item.get("urls").items();
        let id = item.get("id").text();
        let fits = urls.iter().any(|u| is_of(u.get("href").text(), origin));
        // (an id is not to pass for an option)
        (fits && id.starts_with(|c: char| c.is_ascii_alphanumeric())).then(|| Login {
            label: format!(
                "{}  {}",
                item.get("title").text(),
                item.get("additional_information").text()
            ),
            what: What::Item(id.to_string()),
        })
    };
    items.items().iter().filter_map(fits).collect()
}

fn secret(what: &What) -> Result<(String, String), String> {
    let (user, password) = match what {
        What::Known(user, password) => (user.clone(), password.clone()),
        What::Entry(entry, named) => {
            let text = run("pass", &["show", "--", entry])?;
            let mut lines = text.lines();
            let password = lines.next().unwrap_or("").to_string();
            let user = lines.find_map(|l| {
                let (key, value) = l.split_once(':')?;
                let key = key.trim().to_ascii_lowercase();
                matches!(key.as_str(), "login" | "user" | "username")
                    .then(|| value.trim().to_string())
            });
            (user.unwrap_or_else(|| named.clone()), password)
        }
        What::Item(id) => {
            let json = Json::parse(&run("op", &["item", "get", id, "--format", "json"])?)?;
            let field = |purpose: &str| {
                let fields = json.get("fields").items();
                let field = fields.iter().find(|f| f.get("purpose").text() == purpose);
                field.map_or("", |f| f.get("value").text()).to_string()
            };
            (field("USERNAME"), field("PASSWORD"))
        }
    };
    if password.is_empty() {
        return Err("that entry has no password".into());
    }
    Ok((user, password))
}

// ------------------------------------------------------------------ JSON

/// What the managers print.
#[derive(Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Json>),
    Map(Vec<(String, Json)>),
}

impl Json {
    fn parse(src: &str) -> Result<Json, String> {
        let mut rest = src;
        value(&mut rest, 0).ok_or_else(|| "the password manager's answer makes no sense".into())
    }

    fn get(&self, key: &str) -> &Json {
        let found = match self {
            Json::Map(all) => all.iter().find(|(k, _)| k == key),
            _ => None,
        };
        found.map_or(&Json::Null, |(_, v)| v)
    }

    fn items(&self) -> &[Json] {
        match self {
            Json::List(items) => items,
            _ => &[],
        }
    }

    fn text(&self) -> &str {
        match self {
            Json::Text(t) => t,
            _ => "",
        }
    }
}

fn eat(rest: &mut &str, c: char) -> bool {
    let after = rest.trim_start().strip_prefix(c);
    if let Some(after) = after {
        *rest = after;
    }
    after.is_some()
}

fn value(rest: &mut &str, depth: u32) -> Option<Json> {
    if depth > 32 {
        return None;
    }
    if eat(rest, '"') {
        return string(rest).map(Json::Text);
    }
    if eat(rest, '[') {
        let mut items = Vec::new();
        while !eat(rest, ']') {
            items.push(value(rest, depth + 1)?);
            eat(rest, ',');
        }
        return Some(Json::List(items));
    }
    if eat(rest, '{') {
        let mut all = Vec::new();
        while !eat(rest, '}') {
            eat(rest, '"').then_some(())?;
            let key = string(rest)?;
            eat(rest, ':').then_some(())?;
            all.push((key, value(rest, depth + 1)?));
            eat(rest, ',');
        }
        return Some(Json::Map(all));
    }
    *rest = rest.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c)))
        .unwrap_or(rest.len());
    let (word, after) = rest.split_at(end);
    *rest = after;
    match word {
        "null" => Some(Json::Null),
        "true" => Some(Json::Bool(true)),
        "false" => Some(Json::Bool(false)),
        _ => word.parse().ok().map(Json::Number),
    }
}

/// The rest of a string after its quote.
fn string(rest: &mut &str) -> Option<String> {
    let mut out: Vec<u16> = Vec::new();
    let mut chars = rest.chars();
    loop {
        let c = match chars.next()? {
            '"' => break,
            '\\' => match chars.next()? {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(u16::from_str_radix(&hex, 16).ok()?);
                    continue;
                }
                c => c,
            },
            c => c,
        };
        out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
    *rest = chars.as_str();
    String::from_utf16(&out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_belongs_to_one_origin() {
        let origin = login_origin("https://example.com/in?x").unwrap();
        assert_eq!(origin, "https://example.com");
        for yes in [
            "example.com",
            "https://EXAMPLE.com/login",
            "https://example.com:443",
        ] {
            assert!(is_of(yes, &origin), "{yes}");
        }
        for no in [
            "www.example.com",
            "evil-example.com",
            "example.com.evil.test",
            "https://example.com@evil.test",
            "http://example.com",
            "example.com:8443",
            "https://example.co",
            "",
        ] {
            assert!(!is_of(no, &origin), "{no}");
        }
        assert_eq!(login_origin("http://example.com/"), None);
        assert_eq!(login_origin("file:///etc/passwd"), None);
        assert_eq!(login_origin("data:text/html,x"), None);
        assert!(is_of("127.0.0.1:8000", "http://127.0.0.1:8000"));
        assert!(!is_of("127.0.0.1", "http://127.0.0.1:8000"));
    }

    #[test]
    fn a_pass_entry_is_named_after_its_site() {
        let origin = "https://example.com";
        for yes in ["example.com", "web/example.com", "web/example.com/alice"] {
            assert!(entry_of(yes, origin).is_some(), "{yes}");
        }
        for no in ["example.com/a/b", "bank/alice", "www.example.com"] {
            assert!(entry_of(no, origin).is_none(), "{no}");
        }
    }

    #[test]
    fn what_the_managers_print_is_read() {
        let bw = r#"[{"name":"Ex \u00e9","login":{"username":"al","password":"p\"w",
            "uris":[{"match":null,"uri":"https://example.com/a"}]}},
            {"name":"other","login":{"password":"x","uris":[{"uri":"https://a.example.com"}]}},
            {"name":"never","login":{"password":"x","uris":[{"match":5,"uri":"example.com"}]}}]"#;
        let found = bitwarden(&Json::parse(bw).unwrap(), "https://example.com");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label, "Ex é  al");
        assert_eq!(
            secret(&found[0].what).unwrap(),
            ("al".into(), "p\"w".into())
        );
        let op = r#"[{"id":"abc","title":"Ex","additional_information":"al",
            "urls":[{"primary":true,"href":"https://example.com"}]},
            {"id":"--help","urls":[{"href":"https://example.com"}]},
            {"id":"def","urls":[{"href":"https://evil.test"}]}]"#;
        let found = onepassword(&Json::parse(op).unwrap(), "https://example.com");
        assert_eq!(found.len(), 1);
        for bad in ["", "{", "[1,", "{\"a\" 1}", &"[".repeat(100_000)] {
            assert!(Json::parse(bad).is_err());
        }
    }

    #[test]
    fn a_line_keeps_its_fields() {
        let fields = ["a\tb", "c\nd\\", "", "e\rf"];
        assert_eq!(split(&join(&fields)), fields);
    }
}
