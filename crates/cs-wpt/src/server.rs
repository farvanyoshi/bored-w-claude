//! The checkout's own test server (`wpt serve`), which the tests need for
//! root-relative paths, generated wrappers and Python handlers.

use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Replaces `resources/testharnessreport.js`, the file the harness leaves to
/// whoever runs it. The harness timeout is halved (5 s, 30 s for long tests)
/// because nothing here is interactive and hung tests add up.
const REPORT: &str = r#"// written by cellsurf's cs-wpt
setup({output: false, timeout_multiplier: 0.5});
add_result_callback(function (t) {
  console.log("__wpt_result " + t.status + " " + t.name + ": " + t.message);
});
add_completion_callback(function (tests, status) {
  console.log("__wpt_done " + status.status + " " + status.message);
});
"#;

pub struct Server {
    child: Child,
    pub base: String,
}

impl Server {
    pub fn start(root: &Path, port: u16) -> Result<Server, String> {
        let report = root.join("resources/testharnessreport.js");
        std::fs::write(&report, REPORT).map_err(|e| format!("{}: {e}", report.display()))?;
        // The HTTPS and WebSocket ports are there because scripts the server
        // fills in (`*.sub.js`) name them; no test that needs them is run.
        // `127.0.0.1` and `localhost` stand in for two origins, so that no
        // entries in /etc/hosts are needed
        let config = std::env::temp_dir().join(format!("cs-wpt-{port}.json"));
        let text = format!(
            r#"{{"browser_host":"127.0.0.1","alternate_hosts":{{"alt":"localhost"}},
"check_subdomains":false,"bind_address":true,
"ports":{{"http":[{},{}],"https":[{},{}],"ws":[{}],"wss":[{}],"h2":[],"webtransport-h3":[]}}}}"#,
            port,
            port + 1,
            port + 2,
            port + 3,
            port + 4,
            port + 5
        );
        std::fs::write(&config, text).map_err(|e| format!("{}: {e}", config.display()))?;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if TcpStream::connect(addr).is_ok() {
            return Err(format!("port {port} is already in use"));
        }
        let log = std::env::temp_dir().join(format!("cs-wpt-{port}.log"));
        let log_file = std::fs::File::create(&log).map_err(|e| e.to_string())?;
        let child = Command::new("python3")
            .args(["wpt", "serve", "--no-h2", "--config"])
            .arg(&config)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(log_file.try_clone().map_err(|e| e.to_string())?)
            .stderr(log_file)
            .spawn()
            .map_err(|e| format!("python3: {e}"))?;
        let mut server = Server {
            child,
            base: format!("http://127.0.0.1:{port}/"),
        };
        let limit = Instant::now() + Duration::from_secs(60);
        while TcpStream::connect(addr).is_err() {
            let exited = matches!(server.child.try_wait(), Ok(Some(_)));
            if exited || Instant::now() > limit {
                return Err(format!("`wpt serve` did not start; see {}", log.display()));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(server)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // an interrupt lets it stop its own child processes
        let _ = Command::new("kill")
            .args(["-INT", &self.child.id().to_string()])
            .status();
        let limit = Instant::now() + Duration::from_secs(10);
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() > limit {
                let _ = self.child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.wait();
    }
}
