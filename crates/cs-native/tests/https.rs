//! Matrix gap G9 (verification pass): end to end, a page served over HTTPS
//! may not fetch, XHR or load images over plain HTTP (mixed content); its
//! own HTTPS origin works.
//!
//! The server is `openssl s_server -WWW` with a certificate made for the
//! test, and the client trusts it through `SSL_CERT_FILE`. cs-net reads
//! the root certificates once per process, which is why this test has a
//! file (a process) of its own. Skipped when the `openssl` command is
//! missing.

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::{Engine, Tab, TabEvent, Viewport, Waker};
use cs_native::{NativeEngine, NativeOptions};

/// The HTTPS server, stopped on drop.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn openssl(dir: &Path, args: &[&str]) -> bool {
    Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A self-signed end-entity certificate for 127.0.0.1 (CA:FALSE: webpki
/// does not accept a CA certificate as the server's own).
fn certificate(dir: &Path) -> bool {
    std::fs::write(
        dir.join("cert.cnf"),
        "[req]\ndistinguished_name = dn\nx509_extensions = ext\nprompt = no\n\
         [dn]\nCN = 127.0.0.1\n\
         [ext]\nbasicConstraints = critical, CA:FALSE\nkeyUsage = critical, digitalSignature\n\
         extendedKeyUsage = serverAuth\nsubjectAltName = IP:127.0.0.1\n",
    )
    .unwrap();
    openssl(
        dir,
        &[
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-keyout",
            "key.pem",
            "-out",
            "cert.pem",
            "-days",
            "2",
            "-config",
            "cert.cnf",
        ],
    )
}

/// `openssl s_server -WWW` serving `dir` on a free loopback port.
fn serve(dir: &Path) -> (Server, u16) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let child = Command::new("openssl")
        .args([
            "s_server", "-quiet", "-WWW", "-cert", "cert.pem", "-key", "key.pem",
        ])
        .arg("-accept")
        .arg(format!("127.0.0.1:{port}"))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start openssl s_server");
    let server = Server(child);
    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "s_server did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    (server, port)
}

/// Evaluate `code` in `tab`, pumping `engine` (an error while the page
/// is not there yet).
fn eval(
    engine: &mut NativeEngine,
    tab: &mut Box<dyn Tab>,
    code: &str,
    events: &mut Vec<TabEvent>,
) -> Result<String, String> {
    let id = tab.eval_js(code);
    let start = Instant::now();
    loop {
        engine.pump();
        let mut answer = None;
        for e in tab.poll_events() {
            match e {
                TabEvent::JsResult { id: i, result } if i == id => answer = Some(result),
                other => events.push(other),
            }
        }
        if let Some(result) = answer {
            return result;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no result for {code}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn https_pages_cannot_load_insecure_http() {
    let dir: PathBuf = std::env::temp_dir().join(format!("cs-native-https-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    if !certificate(&dir) {
        eprintln!("skipped: needs the openssl command");
        return;
    }
    // .invalid never resolves: a request that got past the check would fail
    // differently (and the console would not speak of mixed content)
    std::fs::write(
        dir.join("index.html"),
        r#"<!doctype html><script>
window.out = {};
const t = (name, p) => p.then((v) => { out[name] = String(v); }, (e) => { out[name] = e.name; });
t('same', fetch('/data.txt').then((r) => r.text()));
t('insecure', fetch('http://insecure.invalid/data.txt').then((r) => r.text()));
const x = new XMLHttpRequest();
x.open('GET', 'http://insecure.invalid/x');
x.onload = () => { out.xhr = 'loaded'; };
x.onerror = () => { out.xhr = 'error'; };
x.send();
</script><img src="http://insecure.invalid/i.png"><iframe src="http://insecure.invalid/frame"></iframe>"#,
    )
    .unwrap();
    std::fs::write(dir.join("data.txt"), "secure").unwrap();
    let (_server, port) = serve(&dir);
    // trust only the test certificate (read once, by the first TLS request)
    std::env::set_var("SSL_CERT_FILE", dir.join("cert.pem"));

    let waker: Waker = Arc::new(|| {});
    let mut engine = NativeEngine::new(NativeOptions::default(), waker);
    let vp = Viewport {
        width: 400,
        height: 300,
        scale: 1.0,
    };
    let url = format!("https://127.0.0.1:{port}/index.html");
    let mut tab = engine.create_tab(&url, vp).expect("tab");
    let mut events = Vec::new();
    let start = Instant::now();
    loop {
        let n = eval(
            &mut engine,
            &mut tab,
            "typeof out === 'object' ? Object.keys(out).length : -1",
            &mut events,
        );
        if n.as_deref() == Ok("3") {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the page did not finish ({n:?}); events: {events:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let got = eval(
        &mut engine,
        &mut tab,
        "[location.protocol, out.same, out.insecure, out.xhr].join(' ')",
        &mut events,
    );
    assert_eq!(got.as_deref(), Ok("https: secure TypeError error"));
    // each refusal is explained on the console (the image is asked for over
    // https instead)
    engine.pump();
    events.extend(tab.poll_events());
    let console: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            TabEvent::Console { message, .. } => Some(message.clone()),
            _ => None,
        })
        .filter(|m| m.contains("Mixed Content"))
        .collect();
    for what in ["data.txt", "/x", "/frame"] {
        assert!(
            console.iter().any(|m| m.contains(what)),
            "no Mixed Content message for {what}: {console:?}"
        );
    }
    drop(tab);
    let _ = std::fs::remove_dir_all(&dir);
}
