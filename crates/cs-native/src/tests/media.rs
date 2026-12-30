//! `<video>` and `<audio>`: the clips in `tests/fixtures/media` in pages,
//! with a mixer that the test moves in place of the speakers.

use std::io::Write;

use cs_audio::RATE;

use super::*;
use crate::media::TEST_MIXER;

fn clip(name: &str) -> Vec<u8> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/media/");
    std::fs::read(format!("{dir}{name}")).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Writes down the events of the element `v` in `log`.
const LOG: &str = "const v = document.querySelector('video, audio'), log = [];
for (const t of ['loadstart', 'emptied', 'durationchange', 'loadedmetadata', 'resize', 'loadeddata', 'canplay',
  'canplaythrough', 'play', 'playing', 'pause', 'seeking', 'seeked', 'ended', 'error', 'volumechange', 'ratechange',
  'waiting', 'timeupdate'])
  v.addEventListener(t, () => { if (log[log.length - 1] !== t) log.push(t); });
let result = '';
const report = (p) => p.then(() => { result = 'ok'; }, (e) => { result = e.name; });";

/// A server with the clips and `body` as its page.
fn site(body: &str) -> (u16, Seen) {
    let mut routes = vec![route(
        "/",
        "text/html",
        "",
        &format!("<!doctype html><style>body {{ margin: 0 }}</style>{body}<script>{LOG}</script>"),
    )];
    for (key, name, ty) in [
        ("/a.webm", "clip-vp9.webm", "video/webm"),
        ("/b.webm", "clip-vp8.webm", "video/webm"),
        ("/a.mp4", "clip-vp9.mp4", "video/mp4"),
        ("/c.webm", "clip-av1.webm", "video/webm"),
        ("/c.mp4", "clip-av1.mp4", "video/mp4"),
        ("/a.mp3", "stereo.mp3", "audio/mpeg"),
        ("/bad.webm", "s16.wav", "video/webm"),
    ] {
        let mut bytes = clip(name);
        if key == "/bad.webm" {
            bytes = vec![7; 5000];
        }
        routes.push(route(key, ty, "", "").bytes(&bytes));
    }
    serve(routes)
}

fn open(body: &str) -> H {
    let (port, _) = site(body);
    open_port(port)
}

impl H {
    /// Pump until `code` is `true`, with the sound playing.
    fn play_until(&mut self, code: &str) {
        let start = Instant::now();
        while self.js(code) != "true" {
            TEST_MIXER.with(|m| m.advance(RATE as usize / 100));
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "not {code}: {} {:?}",
                self.js("[v.currentTime, v.readyState, v.networkState, v.paused, log].join()"),
                self.console()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn a_muted_video_plays_by_itself() {
    let mut h = open("<video src=a.webm autoplay muted></video>");
    h.play_until("v.ended");
    assert_eq!(
        h.js("log.filter((t) => t !== 'timeupdate').join()"),
        "loadstart,durationchange,resize,loadedmetadata,loadeddata,canplay,canplaythrough,play,playing,pause,ended"
    );
    assert_eq!(
        h.js("[v.videoWidth, v.videoHeight, v.duration > 0.9, v.currentTime === v.duration, v.paused].join()"),
        "96,64,true,true,true"
    );
    assert_eq!(
        h.js("const r = v.getBoundingClientRect(); [r.width, r.height].join()"),
        "96,64"
    );
    // it shows its last picture
    let px = h.pixel(48, 32);
    assert_ne!(px, [255, 255, 255]);
    // and starts over
    h.js("log.length = 0; report(v.play())");
    h.play_until("!v.ended && v.currentTime > 0.2");
    assert_eq!(h.js("result"), "ok");
}

#[test]
fn av1_looks_like_the_same_in_vp9() {
    let shown = |name: &str| {
        let mut h = open(&format!("<video src={name} autoplay muted></video>"));
        h.play_until("v.ended");
        assert_eq!(h.js("[v.videoWidth, v.videoHeight].join()"), "96,64");
        [(8, 8), (30, 20), (48, 32), (80, 50)].map(|(x, y)| h.pixel(x, y))
    };
    let vp9 = shown("a.webm");
    for name in ["c.webm", "c.mp4"] {
        for (a, b) in shown(name).into_iter().zip(vp9) {
            let near = a.into_iter().zip(b).all(|(a, b)| a.abs_diff(b) < 40);
            assert!(near, "{name}: {a:?}, not {b:?}");
        }
    }
}

#[test]
fn sound_waits_for_the_user() {
    let mut h = open("<video src=a.mp4 autoplay controls></video>");
    h.wait_js("v.readyState", "4");
    h.js("report(v.play())");
    h.wait_js("result", "NotAllowedError");
    assert_eq!(h.js("v.paused"), "true");
    // a click on the picture starts it
    h.press(48.0, 10.0);
    h.play_until("v.currentTime > 0.3 && !v.paused");
    h.press(48.0, 10.0);
    assert_eq!(h.js("v.paused"), "true");
    // the page may do the same now
    h.js("report(v.play())");
    h.play_until("v.ended");
    assert_eq!(h.js("result"), "ok");
}

#[test]
fn seeking_volume_and_speed() {
    let mut h = open("<video src=a.webm></video>");
    h.wait_js("v.readyState", "4");
    assert_eq!(
        h.js("log.length = 0; v.currentTime = 0.5; [v.seeking, v.currentTime].join()"),
        "true,0.5"
    );
    h.wait_js(
        "log.join()",
        "seeking,timeupdate,seeked,canplay,canplaythrough",
    );
    let before = h.pixel(48, 32);
    h.js("v.currentTime = 0");
    h.wait_js("v.seeking", "false");
    h.run_for(Duration::from_millis(20));
    assert_ne!(h.pixel(48, 32), before);
    assert_eq!(h.js("v.volume = 0.25; v.muted = true; v.volume"), "0.25");
    h.wait_js("log.at(-1)", "volumechange");
    assert_eq!(h.js("v.playbackRate = 2; v.playbackRate"), "2");
    h.wait_js("log.at(-1)", "ratechange");
    for (code, name) in [
        ("v.volume = 2", "IndexSizeError"),
        ("v.playbackRate = 100", "NotSupportedError"),
        ("v.currentTime = NaN", "TypeError"),
        ("v.buffered.start(9)", "IndexSizeError"),
    ] {
        let code = format!("try {{ {code}; 'none' }} catch (e) {{ e.name }}");
        assert_eq!(h.js(&code), name);
    }
    h.wait_js(
        "v.buffered.length && v.buffered.end(0) === v.duration",
        "true",
    );
}

#[test]
fn the_first_source_that_works_plays() {
    let mut h = open(
        "<video muted><source src=x.mp4 type='video/mp4; codecs=\"avc1.42E01E\"'>\
         <source src=missing.webm><source src=bad.webm><source src=b.webm type=video/webm></video>",
    );
    h.wait_js("v.readyState", "4");
    assert!(h.js("v.currentSrc").ends_with("/b.webm"));
    // nothing left
    h.js("for (const s of v.querySelectorAll('source')) s.remove(); v.innerHTML = '<source src=bad.webm>'; v.load(); report(v.play())");
    h.wait_js("result", "NotSupportedError");
    assert_eq!(h.js("[v.networkState, v.error].join()"), "3,");
    // `src` has an error of its own
    h.js("result = ''; v.src = 'bad.webm'; report(v.play())");
    h.wait_js("result", "NotSupportedError");
    assert_eq!(h.js("v.error.code"), "4");
    assert!(h
        .console()
        .iter()
        .any(|l| l.contains("Failed to play video")));
}

#[test]
fn what_can_be_played() {
    let mut h = open("<audio src=a.mp3></audio>");
    for (ty, want) in [
        ("video/webm; codecs=\"vp9, opus\"", "probably"),
        ("video/webm; codecs=vp09.00.10.08", "probably"),
        ("video/webm; codecs=vp09.02.10.10", ""),
        ("video/webm; codecs=\"av01.0.04M.08, opus\"", "probably"),
        ("video/mp4; codecs=av01.0.08M.10.0.110.09", "probably"),
        ("video/mp4; codecs=av01.2.08M.12", ""),
        ("video/webm", "maybe"),
        ("video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"", ""),
        ("audio/mpeg", "probably"),
        ("application/vnd.apple.mpegurl", ""),
        ("nonsense", ""),
    ] {
        assert_eq!(h.js(&format!("v.canPlayType('{ty}')")), want, "{ty}");
    }
    h.wait_js("v.readyState", "4");
    assert_eq!(
        h.js("v.videoWidth + '|' + (v instanceof HTMLAudioElement)"),
        "undefined|true"
    );
}

#[test]
fn audio_plays_outside_the_document() {
    let mut h = open("<video></video>");
    h.press(10.0, 10.0);
    h.js("var a = new Audio('a.mp3'), done = 0; a.onended = () => { done++; }; report(a.play())");
    let mut loud = 0.0f32;
    let start = Instant::now();
    while h.js("done") != "1" {
        let pcm = TEST_MIXER.with(|m| m.advance(RATE as usize / 100));
        loud = pcm.iter().fold(loud, |a, v| a.max(v.abs()));
        assert!(start.elapsed() < Duration::from_secs(10), "it doesn't end");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(loud > 0.05, "{loud}");
    assert_eq!(h.js("result"), "ok");
}

#[test]
fn removed_and_reloaded_elements_stop() {
    let mut h = open("<video src=a.webm muted loop></video>");
    h.js("report(v.play())");
    h.play_until("v.currentTime > 0.1");
    h.js("v.remove()");
    h.wait_js("v.paused", "true");
    h.js("log.length = 0; document.body.append(v); v.load(); v.play().catch((e) => { result = e.name; }); v.src = 'b.webm'");
    h.wait_js("result", "AbortError");
    h.wait_js("v.readyState", "4");
    assert_eq!(
        h.js("[log[0], v.paused, v.currentTime].join()"),
        "emptied,true,0"
    );
    // `loop` goes on past the end
    h.js("log.length = 0; v.play()");
    h.play_until("log.filter((t) => t === 'seeked').length >= 2");
    assert_eq!(
        h.js("[v.ended, v.paused, log.includes('ended')].join()"),
        "false,false,false"
    );
}

#[test]
fn the_controls() {
    let mut h = open("<video src=a.webm controls style='width: 480px; height: 320px'></video>");
    h.wait_js("v.readyState", "4");
    h.run_for(Duration::from_millis(20));
    // the bar is dark over the picture
    let bar = h.pixel(300, 285);
    assert!(bar.iter().all(|&c| c < 120), "{bar:?}");
    // the progress: the middle is half the time
    let c = cs_paint::MediaControls {
        sound: true,
        duration: Some(1.0),
        ..Default::default()
    };
    let p = cs_paint::media_parts(&c, 480.0, 320.0, None);
    let r = p.progress.unwrap();
    h.press(r.x + r.w / 2.0, r.y + r.h / 2.0);
    h.wait_js("v.seeking", "false");
    let t: f64 = h.js("v.currentTime / v.duration").parse().unwrap();
    assert!((t - 0.5).abs() < 0.02, "{t}");
    assert_eq!(h.js("v.paused"), "true");
    // drag the volume
    let r = p.volume.unwrap();
    let y = r.y + 20.0;
    h.mouse(MouseKind::Down(MouseButton::Left), r.x + r.w, y, 1);
    h.mouse(MouseKind::Move, r.x + r.w * 0.25, y, 0);
    h.mouse(MouseKind::Up(MouseButton::Left), r.x + r.w * 0.25, y, 1);
    assert_eq!(h.js("[v.volume, v.paused].join()"), "0.25,true");
    let r = p.mute.unwrap();
    h.press(r.x + 10.0, r.y + 10.0);
    assert_eq!(h.js("v.muted"), "true");
    // play, and the keys
    h.press(p.play.x + 10.0, p.play.y + 10.0);
    assert_eq!(
        h.js("[v.paused, document.activeElement === v].join()"),
        "false,true"
    );
    for (key, want) in [
        (Key::Char(' '), "v.paused"),
        (Key::Char('m'), "!v.muted"),
        (Key::Up, "v.volume > 0.25"),
        (Key::Left, "v.currentTime === 0"),
        (Key::Char('k'), "!v.paused"),
    ] {
        h.tab.key(&KeyInput {
            key,
            mods: Modifiers::default(),
        });
        h.pump();
        assert_eq!(h.js(want), "true", "{key:?}: {want}");
    }
}

#[test]
fn canvases_draw_videos() {
    let (port, _) = site("<video src=a.webm muted></video>");
    let mut h = open_port(port);
    h.wait_js("v.readyState", "4");
    let draw = "var c = document.createElement('canvas'), x = c.getContext('2d');
      c.width = 96; c.height = 64; x.drawImage(v, 0, 0); x.getImageData(48, 32, 1, 1).data.join()";
    // (another site's video: the page may show it, not read it)
    let px = h.js(&format!("try {{ {draw} }} catch (e) {{ e.name }}"));
    assert!(px.ends_with(",255") && px != "255,255,255,255", "{px}");
    let mut other = open(&format!(
        "<video src='http://127.0.0.1:{port}/a.webm' muted></video>"
    ));
    other.wait_js("v.readyState", "4");
    let got = other.js(&format!("try {{ {draw} }} catch (e) {{ e.name }}"));
    assert_eq!(got, "SecurityError");
    // with `crossorigin` the server has to agree
    let mut third = open(&format!(
        "<video src='http://127.0.0.1:{port}/a.webm' crossorigin muted></video>"
    ));
    third.wait_js("v.error && v.error.code", "4");
}

#[test]
fn ranges_are_asked_for() {
    let data = clip("clip-vp9.mp4");
    let ranges: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let log = ranges.clone();
    let (listener, port) = bind();
    std::thread::spawn(move || {
        use std::io::Read;
        for mut s in listener.incoming().flatten() {
            let mut head = Vec::new();
            let mut b = [0];
            while !head.ends_with(b"\r\n\r\n") && matches!(s.read(&mut b), Ok(1)) {
                head.push(b[0]);
            }
            let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
            if head.starts_with("get / ") {
                let page =
                    format!("<!doctype html><video src=/v muted></video><script>{LOG}</script>");
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
                continue;
            }
            let range = head.lines().find_map(|l| l.strip_prefix("range: bytes="));
            let range = range.unwrap_or("none").to_string();
            let from: usize = range.trim_end_matches('-').parse().unwrap_or(0);
            log.lock().unwrap().push(range);
            let rest = &data[from.min(data.len())..];
            let _ = write!(s, "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes {from}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len() - 1, data.len(), rest.len());
            // the connection breaks half way, the first time
            let n = if from == 0 {
                rest.len() / 2
            } else {
                rest.len()
            };
            let _ = s.write_all(&rest[..n]);
        }
    });
    let mut h = open_port(port);
    h.wait_js("v.readyState", "4");
    h.js("report(v.play())");
    h.play_until("v.ended");
    let asked = ranges.lock().unwrap().clone();
    assert_eq!(asked[0], "0-");
    assert!(asked.len() >= 2 && asked[1] != "0-", "{asked:?}");
}

#[test]
fn without_scripts_the_controls_still_work() {
    let dir = fixture(&[(
        "index.html",
        "<body style='margin:0'><video src=a.webm controls muted></video>",
    )]);
    std::fs::write(dir.join("a.webm"), clip("clip-vp9.webm")).unwrap();
    let url = format!("file://{}/index.html", dir.display());
    let opts = NativeOptions {
        disable_javascript: true,
        ..NativeOptions::default()
    };
    let mut h = H::open_url(&url, dir, opts);
    let start = Instant::now();
    let mut first = h.pixel(48, 5);
    while first == [255, 255, 255] {
        assert!(start.elapsed() < Duration::from_secs(10), "no picture");
        first = h.pixel(48, 5);
    }
    h.press(48.0, 5.0);
    while h.pixel(48, 5) == first {
        assert!(start.elapsed() < Duration::from_secs(10), "it doesn't play");
    }
}

#[test]
fn the_page_policy_holds() {
    let (other, seen) = site("");
    let page = format!(
        "<!doctype html><video src='http://127.0.0.1:{other}/a.webm' muted></video><script>{LOG}</script>"
    );
    let policy = "Content-Security-Policy: media-src 'self'\r\n";
    let (port, _) = serve(vec![
        route("/", "text/html", policy, &page),
        route("/a.webm", "video/webm", "", "").bytes(&clip("clip-vp9.webm")),
    ]);
    let mut h = open_port(port);
    h.wait_js("v.error && v.error.code", "4");
    assert!(seen.lock().unwrap().is_empty());
    h.js("v.src = 'a.webm'");
    h.wait_js("v.readyState", "4");
}

/// Records `stream` until `until` has passed, then says what the file holds.
const RECORD: &str = "const parts = [], log = [];
function record(stream, options, slice) {
  window.r = new MediaRecorder(stream, options);
  for (const t of ['start', 'stop', 'pause', 'resume', 'error']) r['on' + t] = () => log.push(t);
  r.ondataavailable = (e) => { parts.push(e.data); log.push('data'); };
  r.start(slice);
}
async function play() {
  const b = new Blob(parts, { type: r.mimeType });
  window.w = document.createElement('video');
  w.muted = true;
  w.src = URL.createObjectURL(b);
  await new Promise((ok, no) => { w.onloadeddata = ok; w.onerror = () => no(w.error); });
  return [w.videoWidth, w.videoHeight, Math.round(w.duration * 10) / 10];
}";

#[test]
fn a_canvas_is_recorded() {
    let (port, _) = site(&format!(
        "<video></video><canvas width=64 height=48></canvas><script>{RECORD}
        const c = document.querySelector('canvas'), x = c.getContext('2d');
        let n = 0;
        const draw = () => {{ x.fillStyle = n++ < 8 ? '#f00' : '#00f'; x.fillRect(0, 0, 64, 48); }};
        draw();
        record(c.captureStream(30));
        const timer = setInterval(draw, 50);
        setTimeout(() => {{ r.stop(); clearInterval(timer); }}, 800);
        r.addEventListener('stop', () => play().then((v) => document.title = v, (e) => document.title = e.message));
        </script>"
    ));
    let mut h = open_port(port);
    h.wait_js("log.join()", "start,data,stop");
    assert_eq!(
        h.js("r.state + r.mimeType"),
        "inactivevideo/webm;codecs=vp8"
    );
    h.wait_js("document.title", "64,48,0.8");
    // red at the start, blue at the end
    h.js(
        "const look = () => { const d = document.createElement('canvas').getContext('2d');
           d.drawImage(w, 0, 0); return [...d.getImageData(30, 20, 1, 1).data].map((v) => v > 128).join(); };",
    );
    h.wait_js("look()", "true,false,false,true");
    h.js("w.currentTime = 0.75");
    h.wait_js("look()", "false,false,true,true");
}

#[test]
fn a_video_is_recorded_with_its_sound() {
    let (port, _) = site(&format!(
        "<video src=a.webm></video><script>{RECORD}
        const e = document.querySelector('video');
        onclick = () => {{ record(e.captureStream(), {{ mimeType: 'video/webm; codecs=\"vp8,opus\"' }}, 200); e.play(); }};
        </script>"
    ));
    let mut h = open_port(port);
    h.wait_js("e.readyState", "4");
    h.click("video");
    // the end of the clip ends the recording
    let start = Instant::now();
    while h.js("log.includes('stop')") != "true" {
        TEST_MIXER.with(|m| m.advance(RATE as usize / 100));
        std::thread::sleep(Duration::from_millis(10));
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{}",
            h.js("log.join()")
        );
    }
    assert_eq!(
        h.js("log.includes('error') + '' + (parts.length > 2)"),
        "falsetrue"
    );
    h.js("play().then((v) => document.title = v.slice(0, 2), (e) => document.title = e.message)");
    h.wait_js("document.title", "96,64");
    // a file with sound: a tone of the clip is in it
    h.js("new Blob(parts).arrayBuffer().then((b) => window.file = [...new Uint8Array(b)].join())");
    h.wait_js("typeof file", "string");
    let bytes: Vec<u8> = h
        .js("file")
        .split(',')
        .map(|b| b.parse().unwrap())
        .collect();
    let mut d = cs_media::demux::open(Box::new(cs_media::Memory(bytes.into()))).unwrap();
    let track = d.tracks()[1].clone();
    let mut dec = cs_media::audio::Stream::new(&track, None).unwrap();
    let mut pcm = Vec::new();
    while let Some(p) = d.next().unwrap() {
        if p.track == 1 {
            dec.decode(&p, &mut pcm).unwrap();
        }
    }
    let loud = pcm.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(loud > 0.1 && loud < 1.1, "{loud}");
}

#[test]
fn recordings_have_rules() {
    let (port, _) = site(&format!(
        "<video></video><canvas></canvas><script>{RECORD}
        const c = document.querySelector('canvas'), x = c.getContext('2d');</script>"
    ));
    let mut h = open_port(port);
    let types = "['', 'video/webm', 'video/webm;codecs=vp8', 'video/webm; codecs=\"vp8, opus\"', 'audio/webm;codecs=opus',
        'video/webm;codecs=vp9', 'video/mp4', 'audio/webm;codecs=vp8'].map((t) => +MediaRecorder.isTypeSupported(t)).join('')";
    assert_eq!(h.js(types), "11111000");
    let name = |code: &str| {
        format!("(() => {{ try {{ {code}; return 'fine'; }} catch (e) {{ return e.name; }} }})()")
    };
    assert_eq!(h.js(&name("new MediaRecorder({})")), "TypeError");
    assert_eq!(
        h.js(&name(
            "new MediaRecorder(new MediaStream(), { mimeType: 'video/mp4' })"
        )),
        "NotSupportedError"
    );
    assert_eq!(
        h.js(&name("new MediaRecorder(new MediaStream()).start()")),
        "NotSupportedError"
    );
    assert_eq!(h.js(&name("new MediaStreamTrack()")), "TypeError");
    h.js("record(c.captureStream())");
    assert_eq!(h.js(&name("r.start()")), "InvalidStateError");
    h.js("r.pause()");
    assert_eq!(h.js("r.state"), "paused");
    h.js("r.resume(); r.requestData()");
    h.wait_js("log.join()", "start,pause,resume,data");
    // a track that ends, ends the recording
    h.js("r.stream.getTracks()[0].stop()");
    h.wait_js("log.at(-1) + r.state", "stopinactive");
    assert_eq!(h.js(&name("r.requestData()")), "InvalidStateError");
    // not more than a few at once
    let many = "for (let i = 0; i < 9; i++) new MediaRecorder(c.captureStream()).start()";
    assert_eq!(h.js(&name(many)), "UnknownError");
    // what the page may not read
    let png = cs_codec::png::encode_rgba(1, 1, &[255; 4], Default::default());
    let (other, _) = serve(vec![route("/i.png", "image/png", "", "").bytes(&png)]);
    h.js(&format!("const i = new Image(); i.onload = () => {{ x.drawImage(i, 0, 0); document.title = 'drawn'; }}; i.src = 'http://127.0.0.1:{other}/i.png'"));
    h.wait_js("document.title", "drawn");
    assert_eq!(h.js(&name("c.captureStream()")), "SecurityError");
}

/// A page that fetches `/a.webm` and hands it to `v` in pieces.
const SOURCE: &str = "const v = document.querySelector('video'), log = [], ms = new MediaSource();
for (const t of ['sourceopen', 'sourceended', 'sourceclose']) ms['on' + t] = () => log.push(t + ':' + ms.readyState);
const type = 'video/webm; codecs=\"vp9,opus\"';
let b, all;
const next = (t) => new Promise((ok) => b.addEventListener(t, ok, { once: true }));
const attempt = (f) => { try { f(); return 'fine'; } catch (e) { return e.name; } };
async function start(offsets) {
  all = await (await fetch('a.webm')).arrayBuffer();
  const url = URL.createObjectURL(ms);
  v.src = url;
  URL.revokeObjectURL(url);
  await new Promise((ok) => ms.addEventListener('sourceopen', ok, { once: true }));
  b = ms.addSourceBuffer(type);
  for (const o of offsets) {
    if (o) b.timestampOffset = o;
    for (let i = 0; i < all.byteLength; i += 5000) {
      b.appendBuffer(new Uint8Array(all, i, Math.min(5000, all.byteLength - i)));
      await next('updateend');
    }
  }
}";

fn source_page(code: &str) -> H {
    let (port, _) = site(&format!(
        "<video muted></video><script>(() => {{ {SOURCE}
        Object.assign(window, {{ ms, start, next, attempt, media: log, type, buffer: () => b, bytes: () => all }});
        {code} }})()</script>"
    ));
    open_port(port)
}

#[test]
fn a_page_hands_media_over() {
    let mut h =
        source_page("start([0, 1]).then(() => { ms.endOfStream(); document.title = 'all'; });");
    h.wait_js("document.title", "all");
    assert_eq!(
        h.js("media.join() + ms.sourceBuffers.length + (ms.sourceBuffers[0] === buffer())"),
        "sourceopen:open,sourceended:ended1true"
    );
    h.wait_js("v.readyState", "4");
    let b = h.js("[v.buffered.length, Math.round(v.buffered.end(0) * 10), Math.round(v.duration * 10), v.videoWidth].join()");
    assert_eq!(b, "1,20,20,96");
    h.js("v.play()");
    h.play_until("v.ended");
    assert_eq!(h.js("v.currentTime > 1.9 && !v.error"), "true");
    // something else to play closes it
    h.js("v.src = 'b.webm'");
    h.wait_js("media[media.length - 1]", "sourceclose:closed");
    h.wait_js("v.readyState", "4");
    assert_eq!(
        h.js("[ms.sourceBuffers.length, ms.duration, attempt(() => buffer().appendBuffer(bytes()))].join()"),
        "0,NaN,InvalidStateError"
    );
}

#[test]
fn playing_waits_for_the_page() {
    let mut h = source_page("start([0]).then(() => { document.title = 'some'; v.play(); });");
    h.wait_js("document.title", "some");
    h.play_until("log.includes('waiting') && v.currentTime > 0.7 && v.readyState < 3");
    assert_eq!(h.js("v.ended + '' + v.paused"), "falsefalse");
    h.js("buffer().timestampOffset = 1; buffer().appendBuffer(bytes()); next('updateend').then(() => ms.endOfStream())");
    h.play_until("v.ended");
    assert_eq!(h.js("v.currentTime > 1.9"), "true");
    // more, after the end
    h.js("buffer().timestampOffset = 2; buffer().appendBuffer(bytes())");
    h.wait_js("Math.round(v.duration)", "3");
    assert_eq!(h.js("ms.readyState"), "open");
    h.js("v.currentTime = 2.5");
    h.wait_js("v.seeking", "false");
    // take the start away
    h.js("buffer().remove(0, 1)");
    h.wait_js("Math.round(v.buffered.start(0))", "1");
}

#[test]
fn media_sources_have_rules() {
    let mut h = source_page("start([0]).then(() => document.title = 'some');");
    h.wait_js("document.title", "some");
    let types = "['video/webm; codecs=\"vp9, opus\"', 'video/mp4; codecs=\"vp09.00.10.08\"', 'audio/webm; codecs=opus',
        'video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"', 'video/webm', 'audio/mpeg', 'video/webm; codecs=vp8, x'].map((t) => +MediaSource.isTypeSupported(t)).join('')";
    assert_eq!(h.js(types), "1110000");
    for (code, want) in [
        ("ms.addSourceBuffer('')", "TypeError"),
        ("ms.addSourceBuffer('video/mp2t')", "NotSupportedError"),
        // it plays already
        ("ms.addSourceBuffer(type)", "QuotaExceededError"),
        (
            "new MediaSource().addSourceBuffer(type)",
            "InvalidStateError",
        ),
        ("new SourceBuffer()", "TypeError"),
        ("ms.duration = 0.1", "InvalidStateError"),
        ("ms.duration = NaN", "TypeError"),
        ("buffer().appendBuffer('text')", "TypeError"),
        ("buffer().appendWindowEnd = 0", "TypeError"),
        ("buffer().remove(2, 1)", "TypeError"),
        (
            "buffer().appendBuffer(bytes()); ms.endOfStream()",
            "InvalidStateError",
        ),
        (
            "buffer().appendBuffer(bytes()); buffer().appendBuffer(bytes())",
            "InvalidStateError",
        ),
        ("buffer().abort()", "fine"),
        ("ms.duration = 7", "fine"),
    ] {
        assert_eq!(
            h.js(&format!("attempt(() => {{ {code} }})")),
            want,
            "{code}"
        );
    }
    h.wait_js("v.duration", "7");
    // nonsense ends it
    h.js("buffer().addEventListener('error', () => log.push('bad')); buffer().appendBuffer(new Uint8Array(50).fill(99))");
    h.wait_js("v.error?.code", "3");
    assert_eq!(h.js("log.includes('bad') + ms.readyState"), "trueended");
    // one element at a time
    h.js("const w = document.createElement('video'), u = URL.createObjectURL(ms); v.src = u; w.src = u; document.body.append(w); window.w = w");
    h.wait_js("ms.readyState", "open");
    h.wait_js("w.error?.code", "4");
}

#[test]
fn a_policy_covers_media_sources() {
    let page = "<!doctype html><video muted></video><script>
        const v = document.querySelector('video'), ms = new MediaSource();
        v.src = URL.createObjectURL(ms);</script>";
    let policy = "Content-Security-Policy: media-src 'self'\r\n";
    let (port, _) = serve(vec![route("/", "text/html", policy, page)]);
    let mut h = open_port(port);
    h.wait_js("v.error?.code", "4");
    assert_eq!(h.js("ms.readyState"), "closed");
}

#[test]
fn text_tracks_as_players_use_them() {
    let mut h = open(
        "<video><track default srclang=en label=English src=en.vtt><track kind=chapters></video>",
    );
    for (code, want) in [
        ("var l = v.textTracks; [l.length, l === v.textTracks, l[0].kind, l[0].language, l[0].label, l[0].mode, l[1].mode, l[1].cues]", "2,true,subtitles,en,English,showing,disabled,"),
        ("var e = document.createElement('track'); [e.kind, e.readyState, e.track.mode, e.track === e.track, e.track instanceof TextTrack, HTMLTrackElement.LOADED]", "subtitles,0,disabled,true,true,2"),
        ("var t = v.addTextTrack('captions', 'Mine', 'de'); t.addCue(new VTTCue(2, 3, 'b')); t.addCue(new VTTCue(0, 1, 'a')); t.cues[0].id = 'first'; [t.mode, t.cues.length, t.cues[0].text, t.activeCues.length, t.cues.getCueById('first').text, t.cues[0].track === t, v.textTracks.length]", "hidden,2,a,1,a,true,3"),
        ("t.removeCue(t.cues[0]); [t.cues.length, [...v.textTracks].map((x) => x.kind).join('+')]", "1,subtitles+chapters+captions"),
    ] {
        assert_eq!(h.js(&format!("{code}.join()")), want, "{code}");
    }
    h.js("const seen = []; l.onaddtrack = (x) => seen.push('add ' + x.track.kind); l.onremovetrack = () => seen.push('gone'); l.onchange = () => seen.push('change'); v.appendChild(e)");
    h.wait_js("seen.join()", "add subtitles");
    h.js("e.track.mode = 'hidden'");
    h.wait_js("seen.join()", "add subtitles,change");
    h.js("e.remove()");
    h.wait_js("seen.join()", "add subtitles,change,gone");
}

const VTT: &str = "WEBVTT

a
00:00.000 --> 00:00.400 line:0 align:left
One <b>two</b> &amp; three

00:00.400 --> 00:00.700
Second

00:00.900 --> 00:20.000
Last";

/// A page with `body` and `VTT` at `/en.vtt`.
fn subtitled(head: &str, body: &str) -> H {
    let page = format!(
        "<!doctype html><style>body {{ margin: 0 }} video {{ width: 480px; height: 320px }}</style>{body}<script>{LOG}
        const seen = [];
        for (const t of document.querySelectorAll('track'))
          for (const k of ['load', 'error', 'cuechange'])
            t.addEventListener(k, () => seen.push(k + (k === 'cuechange' ? ' ' + [...(t.track.activeCues || [])].map((c) => c.text) : '')));
        </script>"
    );
    let (port, _) = serve(vec![
        route("/", "text/html", head, &page),
        route("/a.webm", "video/webm", "", "").bytes(&clip("clip-vp9.webm")),
        route("/en.vtt", "text/vtt", "", VTT),
        route("/bad.vtt", "text/vtt", "", "1\n00:00.000 --> 00:01.000\nx"),
    ]);
    open_port(port)
}

impl H {
    /// Light pixels in the rows of the window from `from` to `to`.
    fn light(&mut self, from: usize, to: usize) -> usize {
        let mut n = 0;
        for (x, y) in (from..to).flat_map(|y| (0..480).map(move |x| (x, y))) {
            n += usize::from(self.pixel(x, y).iter().all(|&c| c > 200));
        }
        n
    }
}

#[test]
fn subtitles_are_shown_in_time() {
    let mut h = subtitled(
        "",
        "<video src=a.webm muted><track default label=English src=en.vtt></video>",
    );
    h.wait_js("document.querySelector('track').readyState", "2");
    h.wait_js("v.readyState", "4");
    let track = "v.textTracks[0]";
    for (code, want) in [
        ("[t.cues.length, t.cues[0].id, t.cues[0].line, t.cues[0].align, t.cues[1].line, t.cues[1].text]", "3,a,0,left,auto,Second"),
        ("[t.cues[0].text, t.cues[0].getCueAsHTML().textContent]", "One <b>two</b> &amp; three,One two & three"),
    ] {
        assert_eq!(h.js(&format!("var t = {track}; {code}.join()")), want);
    }
    // not over the first picture, before it plays
    assert_eq!(h.light(0, 40), 0);
    h.js("v.currentTime = 0.1");
    h.wait_js("seen.at(-1)", "cuechange One <b>two</b> &amp; three");
    h.run_for(Duration::from_millis(20));
    assert!(h.light(0, 40) > 50, "{}", h.light(0, 40));
    assert_eq!(h.light(200, 320), 0);
    h.js("v.currentTime = 0; v.play()");
    h.play_until("v.ended");
    assert_eq!(
        h.js("seen.slice(-4).join('|')"),
        "cuechange One <b>two</b> &amp; three|cuechange Second|cuechange |cuechange Last"
    );
    h.run_for(Duration::from_millis(20));
    assert!(h.light(290, 320) > 30, "{}", h.light(290, 320));
    assert_eq!(h.light(0, 40), 0);
    h.js(&format!("{track}.mode = 'disabled'"));
    h.wait_js("seen.at(-1)", "cuechange ");
    h.run_for(Duration::from_millis(20));
    assert_eq!(h.light(290, 320), 0);
}

#[test]
fn subtitles_in_text_mode() {
    let mut h = subtitled(
        "",
        "<video src=a.webm muted controls><track default label=English src=en.vtt></video>",
    );
    h.tab.set_text_cells(Some(cs_api::TextCells {
        width: 10,
        height: 20,
        char_width: |_| 1,
    }));
    h.wait_js("document.querySelector('track').readyState", "2");
    h.wait_js("v.readyState", "4");
    h.js("v.currentTime = 0.1");
    let run = |h: &H, t: &str| {
        h.tab
            .text_runs()
            .iter()
            .find(|r| r.text.trim() == t)
            .cloned()
    };
    h.wait("a line", |h| run(h, "two").is_some());
    let (one, two) = (run(&h, "One").unwrap(), run(&h, "two").unwrap());
    assert_eq!((one.y, one.bold, two.y, two.bold), (0.0, false, 0.0, true));
    assert_eq!(two.x, one.x + 40.0);
    // the next one is above the controls, in the middle
    h.js("v.currentTime = 0.5");
    h.wait("another", |h| run(h, "Second").is_some());
    let (line, button) = (run(&h, "Second").unwrap(), run(&h, "CC").unwrap());
    assert!(
        line.y >= 240.0 && line.y + 20.0 <= button.y,
        "{} {}",
        line.y,
        button.y
    );
    assert!((line.x + 30.0 - 240.0).abs() <= 10.0, "{}", line.x);
    assert!(button.bold);
}

#[test]
fn a_button_and_a_key_turn_subtitles_on() {
    let mut h = subtitled(
        "",
        "<video src=a.webm controls muted><track srclang=de label=Deutsch src=bad.vtt>
         <track srclang=en label=English src=en.vtt><track kind=chapters src=en.vtt></video>",
    );
    h.wait_js("v.readyState", "4");
    let modes = "[...v.textTracks].map((t) => t.mode).join()";
    assert_eq!(h.js(modes), "disabled,disabled,disabled");
    let c = cs_paint::MediaControls {
        sound: true,
        tracks: Some(false),
        duration: Some(1.0),
        ..Default::default()
    };
    let p = cs_paint::media_parts(&c, 480.0, 320.0, None);
    let r = p.captions.unwrap();
    // the language of the browser first
    h.press(r.x + 10.0, r.y + 10.0);
    h.wait_js(modes, "disabled,showing,disabled");
    h.run_for(Duration::from_millis(20));
    assert!(h.light(0, 40) > 50, "it says which");
    h.wait_js("seen[0]", "load");
    for want in ["showing,disabled,disabled", "disabled,disabled,disabled"] {
        h.tab.key(&KeyInput {
            key: Key::Char('c'),
            mods: Modifiers::default(),
        });
        h.wait_js(modes, want);
    }
    h.wait_js("seen.filter((k) => k[0] !== 'c').join()", "load,error");
    assert_eq!(h.js("v.paused"), "true");
}

#[test]
fn subtitles_from_scripts_and_their_rules() {
    let mut h = subtitled(
        "Content-Security-Policy: media-src 'self'; connect-src 'none'\r\n",
        "<video><track default src=en.vtt></video>",
    );
    // (`connect-src` is not asked)
    h.wait_js("seen.join()", "load");
    h.js("const e = document.querySelector('track'); e.src = 'data:text/vtt,WEBVTT'");
    h.wait_js("seen.join()", "load,error");
    assert_eq!(h.js("e.track.cues.length"), "0");
    h.js("e.src = '/en.vtt'");
    h.wait_js("seen.join()", "load,error,load");
    h.js("const t = v.addTextTrack('metadata'), c = new VTTCue(0, 0.3, 'x'); for (const k of ['enter', 'exit']) c['on' + k] = () => seen.push(k); c.pauseOnExit = true; t.addCue(c); e.remove(); seen.length = 0; v.muted = true; v.src = 'a.webm'; v.play()");
    h.play_until("v.paused && seen.length === 2");
    assert_eq!(h.js("seen.join()"), "enter,exit");
    assert_eq!(h.js("v.currentTime >= 0.3 && v.currentTime < 0.4"), "true");
    for (code, want) in [
        ("c.size = 101", "IndexSizeError"),
        ("c.position = -1", "IndexSizeError"),
        ("c.line = 'x'", "TypeError"),
        ("c.align = 'up'; c.line = -2; c.position = 'auto'", ""),
    ] {
        let got = h.js(&format!(
            "{{ let n = ''; try {{ {code} }} catch (e) {{ n = e.name }} n }}"
        ));
        assert_eq!(got, want, "{code}");
    }
    assert_eq!(
        h.js("[c.align, c.line, c.position, c.size].join()"),
        "center,-2,auto,100"
    );
}

#[test]
fn a_source_with_an_empty_type_is_tried() {
    // (as Shaka Player makes them)
    let mut h = open("<video muted><source src=a.webm type=''></video>");
    h.wait_js("v.readyState", "4");
}

#[test]
fn a_page_without_media_goes_quiet() {
    // (`preload` means something to `<video>` only, but scripts set it on
    // other elements too)
    let mut h = H::open(&[(
        "index.html",
        "<body><script>document.body.setAttribute('preload', 'auto')</script>",
    )]);
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.core.borrow().next_wakeup(), None);
}
