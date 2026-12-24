//! Animated GIF and WebP images on a page.
//!
//! A page keeps one [`Player`] per image URL, so an image used several times
//! shares one decode and one position in its animation. The player swaps the
//! URL's entry in `Page::images` for the current frame (an `Arc<Raster>`
//! clone), so layout and `cs-paint` see an ordinary image and need no
//! changes. Time comes from an injected [`FrameClock`]; tests drive a
//! [`ManualClock`].
//!
//! * A player only runs while its image is inside the viewport of the active
//!   tab. Otherwise it is frozen: the time left on the current frame is kept
//!   and resumes when it shows again. A frozen player asks for no wake-up.
//! * Decoded frames count against [`FRAME_BUDGET`] for the whole page. An
//!   animation that does not fit is shown as its first frame, still.
//! * Delays of 10 ms or less become 100 ms, as in browsers.

#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use cs_paint::Raster;

/// Bytes of decoded animation frames one page may hold.
pub(crate) const FRAME_BUDGET: usize = 64 << 20;
/// Most frames kept of one animation.
pub(crate) const MAX_FRAMES: usize = 1000;

/// Milliseconds on some monotonic clock.
pub(crate) trait FrameClock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// The real clock.
pub(crate) struct SystemClock(Instant);

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock(Instant::now())
    }
}

impl FrameClock for SystemClock {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}

/// A clock that only moves when told to.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct ManualClock(AtomicU64);

#[cfg(test)]
impl ManualClock {
    pub fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

#[cfg(test)]
impl FrameClock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// How often an animation plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Loops {
    Forever,
    /// Total number of plays (1 = once).
    Plays(u32),
}

/// A browser's minimum frame delay: 10 ms or less is taken as 100 ms.
pub(crate) fn clamp_delay(ms: u32) -> u32 {
    if ms <= 10 {
        100
    } else {
        ms
    }
}

/// The loop count of a GIF: the NETSCAPE2.0 extension holds the number of
/// repeats after the first play (0 = forever); without it, it plays once.
pub(crate) fn gif_loops(data: &[u8]) -> Loops {
    const TAG: &[u8] = b"\x21\xFF\x0BNETSCAPE2.0\x03\x01";
    let found = data.windows(TAG.len() + 2).find(|w| w.starts_with(TAG));
    match found {
        Some(w) => match u16::from_le_bytes([w[TAG.len()], w[TAG.len() + 1]]) {
            0 => Loops::Forever,
            n => Loops::Plays(n as u32 + 1),
        },
        None => Loops::Plays(1),
    }
}

/// The loop count of a WebP: the `ANIM` chunk holds the number of plays
/// (0 = forever).
pub(crate) fn webp_loops(data: &[u8]) -> Loops {
    let mut at = 12;
    while let Some(h) = data.get(at..at + 8) {
        let size = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
        if &h[..4] == b"ANIM" {
            return match data.get(at + 8 + 4..at + 8 + 6) {
                Some(&[a, b]) => match u16::from_le_bytes([a, b]) {
                    0 => Loops::Forever,
                    n => Loops::Plays(n as u32),
                },
                _ => Loops::Forever,
            };
        }
        at = at.saturating_add(8 + size + (size & 1));
    }
    Loops::Forever
}

/// What a decoder worker hands back.
pub(crate) struct Decoded {
    /// The first frame: all a still image has.
    pub image: cs_codec::RgbaImage,
    /// More frames, when there are several and they fit the budget.
    pub anim: Option<AnimData>,
}

pub(crate) struct AnimData {
    pub frames: Vec<cs_codec::RgbaImage>,
    pub delays_ms: Vec<u32>,
    pub loops: Loops,
}

/// Decode an image; GIF and WebP animations keep their frames when they
/// fit in `budget` bytes.
pub(crate) fn decode(data: &[u8], budget: usize) -> cs_codec::Result<Decoded> {
    use cs_codec::ImageFormat;
    let (format, dims) = match cs_codec::sniff_image(data) {
        ImageFormat::Gif => (ImageFormat::Gif, cs_codec::gif::dimensions(data)),
        ImageFormat::Webp => (ImageFormat::Webp, cs_codec::webp::dimensions(data)),
        _ => {
            return Ok(Decoded {
                image: cs_codec::decode_image(data)?,
                anim: None,
            })
        }
    };
    let per_frame = dims.map_or(usize::MAX, |(w, h)| w as usize * h as usize * 4);
    let fits = (budget / per_frame.max(1)).min(MAX_FRAMES);
    if fits >= 2 {
        let all = match format {
            ImageFormat::Gif => cs_codec::gif::decode_frames(data, fits + 1),
            _ => cs_codec::webp::decode_frames(data, fits + 1),
        };
        if let Ok(frames) = all {
            // one frame more than fits means it does not: stay still
            if (2..=fits).contains(&frames.len()) {
                let loops = if format == ImageFormat::Gif {
                    gif_loops(data)
                } else {
                    webp_loops(data)
                };
                let delays_ms = frames.iter().map(|f| clamp_delay(f.delay_ms)).collect();
                let frames: Vec<_> = frames.into_iter().map(|f| f.image).collect();
                return Ok(Decoded {
                    image: frames[0].clone(),
                    anim: Some(AnimData {
                        frames,
                        delays_ms,
                        loops,
                    }),
                });
            }
        }
    }
    Ok(Decoded {
        image: cs_codec::decode_image(data)?,
        anim: None,
    })
}

/// The decoded frames of one image, shared by every use of its URL.
pub(crate) struct Animation {
    pub frames: Vec<Arc<Raster>>,
    pub delays_ms: Vec<u32>,
    pub loops: Loops,
    pub bytes: usize,
}

impl Animation {
    pub fn new(d: AnimData) -> Animation {
        let bytes = d.frames.iter().map(|f| f.data.len()).sum();
        let frames = d
            .frames
            .into_iter()
            .map(|f| {
                Arc::new(Raster {
                    width: f.width,
                    height: f.height,
                    rgba: f.data,
                    svg: None,
                    id: Default::default(),
                })
            })
            .collect();
        Animation {
            frames,
            delays_ms: d.delays_ms,
            loops: d.loops,
            bytes,
        }
    }
}

/// Where one animation is.
pub(crate) struct Player {
    anim: Arc<Animation>,
    index: usize,
    plays: u32,
    /// When the current frame ends, on the clock.
    due: u64,
    /// Time left on the frame while frozen (hidden or off-screen).
    frozen: Option<u64>,
    done: bool,
}

impl Player {
    /// A player that starts frozen: it begins on its first frame once shown.
    pub fn new(anim: Arc<Animation>) -> Player {
        let first = anim.delays_ms[0] as u64;
        Player {
            anim,
            index: 0,
            plays: 0,
            due: 0,
            frozen: Some(first),
            done: false,
        }
    }

    pub fn bytes(&self) -> usize {
        self.anim.bytes
    }

    pub fn frame(&self) -> Arc<Raster> {
        self.anim.frames[self.index].clone()
    }

    /// Freeze or unfreeze; with `run`, move on to every frame that is due.
    /// Returns whether the frame changed.
    pub fn step(&mut self, now: u64, run: bool) -> bool {
        if self.done {
            return false;
        }
        if !run {
            if self.frozen.is_none() {
                self.frozen = Some(self.due.saturating_sub(now));
            }
            return false;
        }
        if let Some(left) = self.frozen.take() {
            self.due = now + left;
        }
        let before = self.index;
        let n = self.anim.frames.len();
        let mut steps = 0;
        while now >= self.due && !self.done {
            if self.index + 1 == n {
                self.plays += 1;
                if matches!(self.anim.loops, Loops::Plays(p) if self.plays >= p) {
                    self.done = true;
                    break;
                }
                self.index = 0;
            } else {
                self.index += 1;
            }
            self.due += self.anim.delays_ms[self.index] as u64;
            steps += 1;
            if steps > n {
                // far behind (a stalled tab): do not replay the lost time
                self.due = now + self.anim.delays_ms[self.index] as u64;
            }
        }
        self.index != before
    }

    /// When the next frame is due; none while frozen or finished.
    pub fn next_due(&self) -> Option<u64> {
        (!self.done && self.frozen.is_none()).then_some(self.due)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anim(delays: &[u32], loops: Loops) -> Arc<Animation> {
        let frames = delays
            .iter()
            .enumerate()
            .map(|(i, _)| cs_codec::RgbaImage {
                width: 1,
                height: 1,
                data: vec![i as u8, 0, 0, 255],
            })
            .collect();
        Arc::new(Animation::new(AnimData {
            frames,
            delays_ms: delays.iter().map(|&d| clamp_delay(d)).collect(),
            loops,
        }))
    }

    fn shown(p: &Player) -> u8 {
        p.frame().rgba[0]
    }

    #[test]
    fn short_delays_become_100ms() {
        assert_eq!(clamp_delay(0), 100);
        assert_eq!(clamp_delay(10), 100);
        assert_eq!(clamp_delay(11), 11);
        assert_eq!(clamp_delay(250), 250);
    }

    #[test]
    fn frames_advance_on_their_delays() {
        let clock = ManualClock::default();
        let mut p = Player::new(anim(&[100, 200, 50], Loops::Forever));
        assert!(!p.step(clock.now_ms(), true));
        assert_eq!(p.next_due(), Some(100));
        clock.advance(99);
        assert!(!p.step(clock.now_ms(), true));
        assert_eq!(shown(&p), 0);
        clock.advance(1);
        assert!(p.step(clock.now_ms(), true));
        assert_eq!(shown(&p), 1);
        assert_eq!(p.next_due(), Some(300));
        clock.advance(200);
        assert!(p.step(clock.now_ms(), true));
        assert_eq!(shown(&p), 2);
        // a late tick catches up over several frames
        clock.advance(400);
        assert!(p.step(clock.now_ms(), true));
        assert_eq!(shown(&p), 0); // 2, 0, 1, 2 and 0 again: ends at 700
    }

    #[test]
    fn plays_the_given_number_of_times_then_stops() {
        let clock = ManualClock::default();
        let mut p = Player::new(anim(&[100, 100], Loops::Plays(2)));
        p.step(0, true);
        for _ in 0..3 {
            clock.advance(100);
            p.step(clock.now_ms(), true);
        }
        assert_eq!(shown(&p), 1);
        assert!(p.next_due().is_some());
        clock.advance(100);
        p.step(clock.now_ms(), true);
        assert_eq!(shown(&p), 1, "stays on the last frame");
        assert_eq!(p.next_due(), None, "and wants no more repaints");
        clock.advance(10_000);
        assert!(!p.step(clock.now_ms(), true));
    }

    #[test]
    fn loops_forever() {
        let clock = ManualClock::default();
        let mut p = Player::new(anim(&[100, 100], Loops::Forever));
        p.step(0, true);
        for i in 1..=50u64 {
            clock.advance(100);
            p.step(clock.now_ms(), true);
            assert_eq!(shown(&p) as u64, i % 2);
        }
        assert!(p.next_due().is_some());
    }

    #[test]
    fn frozen_players_keep_their_time_and_ask_for_nothing() {
        let clock = ManualClock::default();
        let mut p = Player::new(anim(&[100, 100], Loops::Forever));
        p.step(0, true);
        clock.advance(60);
        p.step(clock.now_ms(), false); // the tab goes to the background
        assert_eq!(p.next_due(), None);
        clock.advance(100_000);
        assert!(!p.step(clock.now_ms(), false));
        assert_eq!(shown(&p), 0);
        // shown again: the 40 ms that were left run from now
        assert!(!p.step(clock.now_ms(), true));
        assert_eq!(p.next_due(), Some(clock.now_ms() + 40));
        clock.advance(40);
        assert!(p.step(clock.now_ms(), true));
        assert_eq!(shown(&p), 1);
    }

    #[test]
    fn a_long_stall_does_not_replay_lost_time() {
        let mut p = Player::new(anim(&[100, 100, 100], Loops::Forever));
        p.step(0, true);
        p.step(1_000_000, true);
        assert!(p.next_due().unwrap() > 1_000_000);
    }

    #[test]
    fn loop_counts_of_the_containers() {
        let mut gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00".to_vec();
        assert_eq!(gif_loops(&gif), Loops::Plays(1));
        gif.extend_from_slice(b"\x21\xFF\x0BNETSCAPE2.0\x03\x01\x00\x00\x00");
        assert_eq!(gif_loops(&gif), Loops::Forever);
        let n = gif.len() - 3;
        gif[n] = 2;
        assert_eq!(gif_loops(&gif), Loops::Plays(3));

        let mut webp = b"RIFF\x00\x00\x00\x00WEBP".to_vec();
        webp.extend_from_slice(b"VP8X\x0a\x00\x00\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00");
        webp.extend_from_slice(b"ANIM\x06\x00\x00\x00\xff\xff\xff\xff\x03\x00");
        assert_eq!(webp_loops(&webp), Loops::Plays(3));
        let n = webp.len();
        webp[n - 2] = 0;
        assert_eq!(webp_loops(&webp), Loops::Forever);
    }
}
