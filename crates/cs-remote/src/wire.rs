//! How values are written for the other process. The shell reads what a
//! process sent that a page may have taken over: every length is checked,
//! numbers that drawing code couldn't take are brought into range, and
//! anything else is `None`.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use cs_api::*;

/// Longer messages are nobody's (pixels are not part of one).
const MAX_MESSAGE: usize = 24 << 20;
/// Bytes that the lists of a message may take in memory. (An item can take
/// a hundred times what it does in the message.)
const MAX_LISTS: usize = 16 << 20;
/// Longer texts are cut. The five longest that go together, those of a
/// dialog, fit in a message.
pub(crate) const MAX_TEXT: usize = 4 << 20;

pub(crate) trait Wire: Sized {
    fn put(&self, out: &mut Vec<u8>);
    fn get(r: &mut Bytes) -> Option<Self>;
}

/// What is left to read of a message, and the memory left for its lists.
pub(crate) struct Bytes<'a>(&'a [u8], usize);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    /// A number of things that take at least a byte each.
    fn count(&mut self) -> Option<usize> {
        let n = u32::get(self)? as usize;
        (n <= self.0.len()).then_some(n)
    }
}

/// Add `v` to `out` as a message: its length, then the value.
pub(crate) fn push(out: &mut Vec<u8>, v: &impl Wire) {
    let at = out.len();
    out.extend_from_slice(&[0; 4]);
    v.put(out);
    let n = (out.len() - at - 4) as u32;
    out[at..at + 4].copy_from_slice(&n.to_le_bytes());
}

pub(crate) fn message(v: &impl Wire) -> Vec<u8> {
    let mut out = Vec::new();
    push(&mut out, v);
    out
}

pub(crate) fn send(to: &mut impl Write, v: &impl Wire) -> io::Result<()> {
    to.write_all(&message(v))
}

pub(crate) fn receive<T: Wire>(from: &mut impl Read) -> io::Result<T> {
    weigh(from, MAX_MESSAGE).map(|(v, _)| v)
}

/// The next message, if it has no more than `max` bytes, and about how much
/// memory it takes.
pub(crate) fn weigh<T: Wire>(from: &mut impl Read, max: usize) -> io::Result<(T, usize)> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut n = [0; 4];
    from.read_exact(&mut n)?;
    let n = u32::from_le_bytes(n) as usize;
    if n > max.min(MAX_MESSAGE) {
        return Err(bad());
    }
    // (grows with what really comes)
    let mut bytes = Vec::new();
    from.take(n as u64).read_to_end(&mut bytes)?;
    let mut r = Bytes(&bytes, MAX_LISTS);
    let v = T::get(&mut r).ok_or_else(bad)?;
    match bytes.len() == n && r.0.is_empty() {
        true => Ok((v, n + MAX_LISTS - r.1)),
        false => Err(bad()),
    }
}

macro_rules! numbers {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            fn put(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn get(r: &mut Bytes) -> Option<Self> {
                let b = r.take(size_of::<$t>())?;
                Some(<$t>::from_le_bytes(b.try_into().ok()?))
            }
        }
    )*};
}
numbers!(u8, u16, u32, u64, i32, i64);

impl Wire for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        Some(u8::get(r)? != 0)
    }
}

impl Wire for usize {
    fn put(&self, out: &mut Vec<u8>) {
        (*self as u64).put(out);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        u64::get(r)?.try_into().ok()
    }
}

impl Wire for f32 {
    fn put(&self, out: &mut Vec<u8>) {
        self.to_bits().put(out);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        let v = f32::from_bits(u32::get(r)?);
        Some(if v.is_nan() { 0.0 } else { v.clamp(-1e7, 1e7) })
    }
}

impl Wire for f64 {
    fn put(&self, out: &mut Vec<u8>) {
        self.to_bits().put(out);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        u64::get(r).map(f64::from_bits)
    }
}

impl Wire for char {
    fn put(&self, out: &mut Vec<u8>) {
        (*self as u32).put(out);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        char::from_u32(u32::get(r)?)
    }
}

fn put_bytes(b: &[u8], out: &mut Vec<u8>) {
    (b.len() as u32).put(out);
    out.extend_from_slice(b);
}

impl Wire for String {
    fn put(&self, out: &mut Vec<u8>) {
        put_bytes(&self.as_bytes()[..self.floor_char_boundary(MAX_TEXT)], out);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        let n = r.count()?;
        String::from_utf8(r.take(n)?.to_vec()).ok()
    }
}

impl Wire for PathBuf {
    fn put(&self, out: &mut Vec<u8>) {
        put_bytes(self.as_os_str().as_bytes(), out);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        let n = r.count()?;
        Some(OsString::from_vec(r.take(n)?.to_vec()).into())
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        self.iter().for_each(|v| v.put(out));
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        let n = r.count()?;
        r.1 = r.1.checked_sub(n * size_of::<T>())?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(T::get(r)?);
        }
        Some(v)
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        if let Some(v) = self {
            v.put(out);
        }
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        Some(match bool::get(r)? {
            true => Some(T::get(r)?),
            false => None,
        })
    }
}

impl<A: Wire, B: Wire> Wire for Result<A, B> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_ok().put(out);
        match self {
            Ok(v) => v.put(out),
            Err(e) => e.put(out),
        }
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        Some(match bool::get(r)? {
            true => Ok(A::get(r)?),
            false => Err(B::get(r)?),
        })
    }
}

impl<A: Wire, B: Wire> Wire for (A, B) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?))
    }
}

impl Wire for [u8; 4] {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        r.take(4)?.try_into().ok()
    }
}

/// Large coordinates would overflow where they are added up.
impl Wire for Rect {
    fn put(&self, out: &mut Vec<u8>) {
        [self.x, self.y, self.w, self.h]
            .iter()
            .for_each(|v| v.put(out));
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        let mut v = || Some(i32::get(r)?.clamp(-(1 << 28), 1 << 28));
        Some(Rect::new(v()?, v()?, v()?, v()?))
    }
}

/// A struct whose fields are all written, in the order given.
macro_rules! wire_struct {
    ($t:ident { $($f:ident),* $(,)? }) => {
        impl $crate::wire::Wire for $t {
            fn put(&self, out: &mut Vec<u8>) {
                $(self.$f.put(out);)*
            }
            fn get(r: &mut $crate::wire::Bytes) -> Option<Self> {
                Some($t { $($f: $crate::wire::Wire::get(r)?),* })
            }
        }
    };
}
pub(crate) use wire_struct;

/// An enum, with the number that stands for each variant.
macro_rules! wire_enum {
    ($t:ident { $($n:literal $v:ident $(($($a:ident),*))? $({$($f:ident),*})?),* $(,)? }) => {
        impl $crate::wire::Wire for $t {
            fn put(&self, out: &mut Vec<u8>) {
                match self {
                    $($t::$v $(($($a),*))? $({$($f),*})? => {
                        out.push($n);
                        $($($a.put(out);)*)?
                        $($($f.put(out);)*)?
                    })*
                }
            }
            fn get(r: &mut $crate::wire::Bytes) -> Option<Self> {
                Some(match u8::get(r)? {
                    $($n => {
                        $($(let $a = $crate::wire::Wire::get(r)?;)*)?
                        $($(let $f = $crate::wire::Wire::get(r)?;)*)?
                        $t::$v $(($($a),*))? $({$($f),*})?
                    })*
                    _ => return None,
                })
            }
        }
    };
}
pub(crate) use wire_enum;

wire_struct!(Viewport {
    width,
    height,
    scale
});
wire_struct!(Modifiers {
    shift,
    ctrl,
    alt,
    meta
});
wire_struct!(MouseInput {
    kind,
    x,
    y,
    mods,
    click_count,
    buttons
});
wire_struct!(KeyInput { key, mods });
wire_struct!(ChoiceItem {
    label,
    group,
    disabled,
    selected
});
wire_struct!(DialogRequest {
    id,
    kind,
    message,
    origin
});
wire_struct!(HintTarget {
    rect,
    kind,
    url,
    text
});
wire_struct!(DownloadInfo {
    id,
    url,
    path,
    received,
    total,
    complete,
    canceled
});
wire_struct!(TextRun {
    x,
    y,
    text,
    width,
    clip,
    color,
    bold,
    italic,
    underline,
    strike,
    reverse
});

wire_enum!(MouseButton { 0 Left, 1 Middle, 2 Right, 3 Back, 4 Forward });
wire_enum!(MouseKind { 0 Move, 1 Down(b), 2 Up(b), 3 Wheel { dx, dy }, 4 Leave });
wire_enum!(Key {
    0 Char(c), 1 Enter, 2 Tab, 3 BackTab, 4 Backspace, 5 Escape, 6 Up, 7 Down, 8 Left, 9 Right,
    10 Home, 11 End, 12 PageUp, 13 PageDown, 14 Insert, 15 Delete, 16 F(n)
});
wire_enum!(Motion {
    0 Character, 1 Word, 2 Line, 3 LineEdge, 4 Paragraph, 5 Page, 6 Document
});
wire_enum!(LogLevel { 0 Debug, 1 Info, 2 Warn, 3 Error });
wire_enum!(HintKind { 0 Link, 1 Input, 2 Button, 3 Other });
wire_enum!(ValueKind { 0 Date, 1 Month, 2 Week, 3 Time, 4 DateTime, 5 Color });
wire_enum!(Pick { 0 File, 1 Files, 2 Folder, 3 Save(p) });
wire_enum!(CursorShape {
    0 Default, 1 Pointer, 2 Text, 3 Crosshair, 4 Move, 5 Wait, 6 Progress, 7 NotAllowed, 8 Help,
    9 ResizeEW, 10 ResizeNS, 11 ResizeNESW, 12 ResizeNWSE, 13 Grab, 14 Grabbing, 15 ZoomIn,
    16 ZoomOut, 17 None
});
wire_enum!(Permission {
    0 Camera, 1 Microphone, 2 Screen, 3 Location, 4 Notifications, 5 Clipboard, 6 Midi,
    7 LocalNetwork, 8 EmbeddedStorage, 9 ManyDownloads
});
wire_enum!(DialogKind {
    0 Alert, 1 Confirm, 2 Prompt { default }, 3 BeforeUnload, 4 Permission(p),
    5 SignIn { proxy, again }, 6 Files(p), 7 Choose { items, multiple },
    8 Value { of, value, min, max }, 9 Download
});
wire_enum!(DialogResponse {
    0 Accept(t), 1 SignIn { user, password }, 2 Files(f), 3 Chosen(c), 4 Cancel
});
wire_enum!(TabEvent {
    0 UrlChanged(u), 1 TitleChanged(t), 2 StatusText(t), 3 Cursor(c),
    4 LoadingState { loading, can_go_back, can_go_forward }, 5 Progress(p),
    6 LoadError { url, code, text }, 7 Console { level, message, source, line },
    8 JsResult { id, result }, 9 Dialog(d), 10 DialogGone(id),
    11 Notification { origin, title, body }, 12 Notice(t), 13 OpenTab { url, background },
    14 Popup { id, background }, 15 Copy(t), 16 EditableFocus(on),
    17 FindResult { active, total, final_update }, 18 HintTargets(t), 19 Download(d),
    20 CloseRequested, 21 Crashed(t)
});

#[cfg(test)]
mod tests {
    use super::*;

    fn there_and_back<T: Wire>(v: &T) -> T {
        let mut b = Vec::new();
        send(&mut b, v).unwrap();
        receive(&mut &b[..]).unwrap()
    }

    #[test]
    fn values_arrive_as_they_were() {
        let events = vec![
            TabEvent::UrlChanged("https://é.example/".into()),
            TabEvent::Cursor(CursorShape::ZoomOut),
            TabEvent::JsResult {
                id: u64::MAX,
                result: Err("no".into()),
            },
            TabEvent::Dialog(DialogRequest {
                id: 3,
                kind: DialogKind::Files(Pick::Save("/a/b".into())),
                message: String::new(),
                origin: "x".into(),
            }),
            TabEvent::CloseRequested,
        ];
        assert_eq!(there_and_back(&events), events);
        let key = KeyInput::ctrl('ß');
        assert_eq!(there_and_back(&key), key);
    }

    #[test]
    fn nonsense_is_refused_or_brought_into_range() {
        assert_eq!(there_and_back(&f32::NAN), 0.0);
        assert_eq!(there_and_back(&f32::INFINITY), 1e7);
        let far = Rect::new(i32::MIN, i32::MAX, i32::MAX, 5);
        let near = there_and_back(&far);
        assert!(near.right().abs() <= 1 << 29 && near.bottom() > 0);
        let read = |b: &[u8]| receive::<Vec<String>>(&mut &b[..]).is_ok();
        assert!(read(&[4, 0, 0, 0, 0, 0, 0, 0]));
        // more items, a longer string or message than there are bytes
        assert!(!read(&[4, 0, 0, 0, 255, 255, 255, 255]));
        assert!(!read(&[8, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0]));
        assert!(!read(&[9, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!read(&[255, 255, 255, 255, 0]));
        // something after the value
        assert!(!read(&[5, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(receive::<Key>(&mut &[1, 0, 0, 0, 77][..]).is_err());
    }

    /// Small items make a large list, which is refused before it is made.
    #[test]
    fn messages_take_no_more_memory_than_they_may() {
        let list = |n: usize| {
            let mut b = ((n + 4) as u32).to_le_bytes().to_vec();
            b.extend((n as u32).to_le_bytes());
            b.resize(8 + n, 20); // `CloseRequested`
            weigh::<Vec<TabEvent>>(&mut &b[..], MAX_MESSAGE)
        };
        let (events, weight) = list(1000).unwrap();
        assert!(events.len() == 1000 && weight >= 1000 * size_of::<TabEvent>());
        assert!(list(8 << 20).is_err());
        let text = "é".repeat(MAX_TEXT);
        assert_eq!(there_and_back(&text).len(), MAX_TEXT);
        assert!(weigh::<String>(&mut &message(&text)[..], 1 << 20).is_err());
        let too_long = (MAX_MESSAGE as u32 + 1).to_le_bytes();
        assert!(receive::<String>(&mut &too_long[..]).is_err());
    }
}
