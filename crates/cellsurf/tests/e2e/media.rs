//! Video with sound in the whole browser, in both engines. A machine without
//! a sound card will do.

use super::*;

const PAGE: &str = r#"<!doctype html><title>loading</title>
<style>body { margin: 0 } video { display: block; width: 320px; height: 240px }</style>
<video src=/clip.webm></video>
<script>
const v = document.querySelector('video');
const c = document.createElement('canvas').getContext('2d');
let seen = new Set(), heard = 'silent';
// nobody has clicked yet
v.oncanplaythrough = () => {
  v.oncanplaythrough = null;
  v.play().then(() => document.title = 'started alone', (e) => document.title = e.name);
};
v.onerror = () => document.title = 'error ' + v.error.code;
v.onended = () => {
  // a slow machine shows few pictures of a clip this short: once more
  if (seen.size <= 5) return void v.play();
  document.title = 'ended ' + v.videoWidth + 'x' + v.videoHeight + ' moving ' + heard;
  v.onended = null;
  onmousedown = () => { v.loop = true; v.play().then(() => document.title = 'looping'); };
};
onmousedown = () => {
  let look = () => {};
  if (window.AudioContext) {
    const ctx = new AudioContext(), a = ctx.createAnalyser(), wave = new Float32Array(a.fftSize);
    ctx.createMediaElementSource(v).connect(a).connect(ctx.destination);
    look = () => {
      a.getFloatTimeDomainData(wave);
      if (wave.some((x) => Math.abs(x) > 0.05)) heard = 'heard';
    };
  }
  onmousedown = null;
  v.play().catch((e) => document.title = e.name);
  setInterval(() => {
    look();
    c.drawImage(v, 0, 0, 32, 32);
    seen.add(c.getImageData(0, 0, 32, 32).data.join());
  }, 20);
};
</script>"#;

fn clip_server() -> u16 {
    let clip = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/media/clip-vp9.webm"
    );
    let clip = std::fs::read(clip).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let clip = clip.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let (kind, body) = match buf[..n].starts_with(b"GET /clip.webm ") {
                    true => ("video/webm", &clip[..]),
                    false => ("text/html", PAGE.as_bytes()),
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body);
            });
        }
    });
    port
}

fn plays(engine: &str, profile: Profile, more: &[&str]) {
    let port = clip_server();
    let home = temp_home(&format!("media-{engine}-{profile:?}"));
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", engine, "--headless", "--temp-profile", &url];
    let args = [&args, more].concat();
    let mut t = Term::spawn_as(profile, &args, &home, &[]);
    // without a click there is no sound
    t.wait_for("the refusal", Duration::from_secs(30), |s| {
        s.row_text(0).contains("NotAllowedError")
    });
    let (x, y) = (100, 5 * u32::from(CH));
    t.click(x, y);
    let sound = if engine == "cef" { "heard" } else { "silent" };
    t.wait_for("the end", Duration::from_secs(30), |s| {
        let title = s.row_text(0);
        title.contains("ended") && title.contains(&format!("moving {sound}"))
    });
    t.click(x, y);
    t.wait_for("it again", Duration::from_secs(10), |s| {
        s.row_text(0).contains("looping")
    });
    // the pictures reach the terminal
    let mut seen = std::collections::HashSet::new();
    let start = Instant::now();
    while seen.len() < 5 {
        assert!(start.elapsed() < Duration::from_secs(15), "it stands still");
        t.pump(Duration::from_millis(50));
        let px = (0..10).map(|i| t.screen.pixel(20 + 28 * i, y as usize));
        seen.insert(px.collect::<Vec<_>>());
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn native_plays_video() {
    for profile in [Profile::Xterm, Profile::Kitty, Profile::Plain] {
        plays("native", profile, &[]);
    }
    plays("native", Profile::Xterm, &["--protocol", "iterm2"]);
}

/// (needs CEF: `CELLSURF_E2E_CEF=1`)
#[test]
fn chromium_plays_video() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    plays("cef", Profile::Kitty, &[]);
}
