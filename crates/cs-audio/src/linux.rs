//! ALSA, loaded at run time so that the binary also starts without it. The
//! `default` device goes through PulseAudio or PipeWire where they run.
//! Where ALSA has no such device, `pacat` or `pw-cat` is tried.

use crate::{Silent, Sink, AHEAD, CHANNELS, RATE};
use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CStr};
use std::io::{self, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;

pub(crate) fn open() -> Option<Box<dyn Sink>> {
    if let Some(a) = Alsa::open() {
        return Some(Box::new(a));
    }
    let (rate, ms) = (RATE.to_string(), AHEAD.as_millis().to_string());
    let pacat = [
        &format!("--rate={rate}")[..],
        "--channels=2",
        "--format=float32le",
        "--raw",
        &format!("--latency-msec={ms}"),
        "--client-name=cellsurf",
    ];
    let pw_cat = [
        "--playback",
        "--rate",
        &rate,
        "--channels",
        "2",
        "--format",
        "f32",
        "--latency",
        &format!("{ms}ms"),
        "-",
    ];
    let s = Program::open("pacat", &pacat).or_else(|| Program::open("pw-cat", &pw_cat))?;
    Some(Box::new(s))
}

type Pcm = *mut c_void;

/// The functions used, from `alsa/asoundlib.h`.
struct Api {
    open: unsafe extern "C" fn(*mut Pcm, *const c_char, c_int, c_int) -> c_int,
    set_params: unsafe extern "C" fn(Pcm, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int,
    writei: unsafe extern "C" fn(Pcm, *const c_void, c_ulong) -> c_long,
    delay: unsafe extern "C" fn(Pcm, *mut c_long) -> c_int,
    recover: unsafe extern "C" fn(Pcm, c_int, c_int) -> c_int,
    close: unsafe extern "C" fn(Pcm) -> c_int,
}

/// ALSA's messages, which would land in the middle of the screen.
unsafe extern "C" fn ignore(_: *const c_char, _: c_int, _: *const c_char, _: c_int) {}

impl Api {
    fn get() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(Api::load).as_ref()
    }

    fn load() -> Option<Api> {
        // SAFETY: the names are C strings; the library stays loaded.
        let lib = unsafe { libc::dlopen(c"libasound.so.2".as_ptr(), libc::RTLD_NOW) };
        if lib.is_null() {
            return None;
        }
        let find = |name: &CStr| {
            // SAFETY: `lib` is a loaded library and `name` a C string.
            let f = unsafe { libc::dlsym(lib, name.as_ptr()) };
            (!f.is_null()).then_some(f)
        };
        let quiet = find(c"snd_lib_error_set_handler")?;
        // SAFETY: the types are those of alsa/asoundlib.h, which has kept
        // them since version 1.0. The handler is called with more
        // arguments than it takes, which the C calling conventions of
        // Linux allow.
        unsafe {
            type Handler = unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int);
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handler) -> c_int>(quiet)(
                ignore,
            );
            Some(Api {
                open: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut Pcm, *const c_char, c_int, c_int) -> c_int,
                >(find(c"snd_pcm_open")?),
                set_params: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Pcm, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int,
                >(find(c"snd_pcm_set_params")?),
                writei: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Pcm, *const c_void, c_ulong) -> c_long,
                >(find(c"snd_pcm_writei")?),
                delay: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Pcm, *mut c_long) -> c_int,
                >(find(c"snd_pcm_delay")?),
                recover: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Pcm, c_int, c_int) -> c_int,
                >(find(c"snd_pcm_recover")?),
                close: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Pcm) -> c_int>(
                    find(c"snd_pcm_close")?,
                ),
            })
        }
    }
}

struct Alsa {
    api: &'static Api,
    pcm: Pcm,
}

impl Alsa {
    fn open() -> Option<Alsa> {
        const PLAYBACK: c_int = 0;
        const INTERLEAVED: c_int = 3;
        const FLOAT: c_int = if cfg!(target_endian = "little") {
            14
        } else {
            15
        };
        let api = Api::get()?;
        let mut pcm = std::ptr::null_mut();
        // SAFETY: `pcm` is written by open and used only if it succeeded.
        unsafe {
            if (api.open)(&mut pcm, c"default".as_ptr(), PLAYBACK, 0) < 0 {
                return None;
            }
            let a = Alsa { api, pcm };
            let us = AHEAD.as_micros() as c_uint;
            let r = (api.set_params)(pcm, FLOAT, INTERLEAVED, CHANNELS as c_uint, RATE, 1, us);
            (r >= 0).then_some(a)
        }
    }
}

impl Sink for Alsa {
    fn write(&mut self, mut pcm: &[f32]) -> io::Result<()> {
        let mut failures = 0;
        while pcm.len() >= CHANNELS {
            let n = pcm.len() / CHANNELS;
            // SAFETY: the device is open and `pcm` holds `n` frames.
            let r = unsafe { (self.api.writei)(self.pcm, pcm.as_ptr().cast(), n as c_ulong) };
            if r >= 0 {
                pcm = &pcm[(r as usize).min(n) * CHANNELS..];
                continue;
            }
            // an underrun, or the machine slept
            failures += 1;
            // SAFETY: the device is open.
            let ok = unsafe { (self.api.recover)(self.pcm, r as c_int, 1) } >= 0;
            if !ok || failures > 3 {
                return Err(io::Error::from_raw_os_error(-r as i32));
            }
        }
        Ok(())
    }
    fn delay(&mut self) -> usize {
        let mut n = 0;
        // SAFETY: the device is open and `n` a valid place.
        let r = unsafe { (self.api.delay)(self.pcm, &mut n) };
        if r < 0 {
            0
        } else {
            n.clamp(0, RATE as c_long) as usize
        }
    }
}

impl Drop for Alsa {
    fn drop(&mut self) {
        // SAFETY: the device is open, and not used again.
        unsafe { (self.api.close)(self.pcm) };
    }
}

/// A program that plays what it reads.
struct Program {
    child: Child,
    stdin: ChildStdin,
    /// The program's pipe takes everything at once, so we keep the pace.
    clock: Silent,
}

impl Program {
    fn open(name: &str, args: &[&str]) -> Option<Program> {
        let mut child = Command::new(name)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        Some(Program {
            child,
            stdin,
            clock: Silent::new(),
        })
    }
}

impl Sink for Program {
    fn write(&mut self, pcm: &[f32]) -> io::Result<()> {
        self.clock.write(pcm)?;
        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        self.stdin.write_all(&bytes)
    }
    fn delay(&mut self) -> usize {
        self.clock.delay() + AHEAD.as_millis() as usize * RATE as usize / 1000
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
