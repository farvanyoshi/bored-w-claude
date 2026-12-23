//! AudioToolbox's audio queues, which every macOS has.

use crate::{Sink, CHANNELS, PERIOD, RATE};
use std::ffi::c_void;
use std::io;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::time::Duration;

/// Buffers of one period in the queue: 50 ms.
const BUFFERS: usize = 5;

#[repr(C)]
struct Format {
    rate: f64,
    id: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

#[repr(C)]
struct Buffer {
    capacity: u32,
    data: *mut c_void,
    size: u32,
    user: *mut c_void,
    packet_capacity: u32,
    packets: *mut c_void,
    packet_count: u32,
}

type Queue = *mut c_void;
type Callback = unsafe extern "C" fn(*mut c_void, Queue, *mut Buffer);

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewOutput(
        format: *const Format,
        callback: Callback,
        user: *mut c_void,
        run_loop: *mut c_void,
        mode: *mut c_void,
        flags: u32,
        queue: *mut Queue,
    ) -> i32;
    fn AudioQueueAllocateBuffer(queue: Queue, size: u32, buffer: *mut *mut Buffer) -> i32;
    fn AudioQueueEnqueueBuffer(
        queue: Queue,
        buffer: *mut Buffer,
        packets: u32,
        descriptions: *const c_void,
    ) -> i32;
    fn AudioQueueStart(queue: Queue, at: *const c_void) -> i32;
    fn AudioQueueDispose(queue: Queue, immediate: u8) -> i32;
}

struct Free(*mut Buffer);
// SAFETY: a buffer belongs to whoever holds this; the queue is done with it.
unsafe impl Send for Free {}

/// Called on the queue's thread when a buffer has been played.
unsafe extern "C" fn played(user: *mut c_void, _: Queue, buffer: *mut Buffer) {
    // SAFETY: `user` is the sender that `AudioQueue` keeps until after the
    // queue is disposed of.
    let free = unsafe { &*(user as *const SyncSender<Free>) };
    let _ = free.try_send(Free(buffer));
}

struct AudioQueue {
    queue: Queue,
    free: Receiver<Free>,
    /// Keeps the callback's end alive.
    sender: Box<SyncSender<Free>>,
    waiting: Vec<Free>,
}

pub(crate) fn open() -> Option<Box<dyn Sink>> {
    let format = Format {
        rate: RATE as f64,
        id: u32::from_be_bytes(*b"lpcm"),
        flags: 1 | 8, // float, packed
        bytes_per_packet: 4 * CHANNELS as u32,
        frames_per_packet: 1,
        bytes_per_frame: 4 * CHANNELS as u32,
        channels: CHANNELS as u32,
        bits: 32,
        reserved: 0,
    };
    let (sender, free) = sync_channel(BUFFERS);
    let sender = Box::new(sender);
    let mut queue = std::ptr::null_mut();
    let null = std::ptr::null_mut();
    // SAFETY: the types are those of AudioQueue.h; `sender` outlives the
    // queue (see `Drop`).
    let r = unsafe {
        let user = &*sender as *const SyncSender<Free> as *mut c_void;
        AudioQueueNewOutput(&format, played, user, null, null, 0, &mut queue)
    };
    if r != 0 {
        return None;
    }
    let mut q = AudioQueue {
        queue,
        free,
        sender,
        waiting: Vec::new(),
    };
    for _ in 0..BUFFERS {
        let mut b = std::ptr::null_mut();
        let size = (PERIOD * CHANNELS * 4) as u32;
        // SAFETY: the queue is open.
        if unsafe { AudioQueueAllocateBuffer(q.queue, size, &mut b) } != 0 {
            return None;
        }
        q.waiting.push(Free(b));
    }
    // SAFETY: the queue is open.
    if unsafe { AudioQueueStart(q.queue, std::ptr::null()) } != 0 {
        return None;
    }
    Some(Box::new(q))
}

impl Sink for AudioQueue {
    fn write(&mut self, pcm: &[f32]) -> io::Result<()> {
        for part in pcm.chunks(PERIOD * CHANNELS) {
            let b = match self.waiting.pop() {
                Some(b) => b,
                None => self
                    .free
                    .recv_timeout(Duration::from_secs(2))
                    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?,
            };
            // SAFETY: the buffer is ours, and holds a period.
            let r = unsafe {
                let size = std::mem::size_of_val(part);
                std::ptr::copy_nonoverlapping(part.as_ptr().cast::<u8>(), (*b.0).data.cast(), size);
                (*b.0).size = size as u32;
                AudioQueueEnqueueBuffer(self.queue, b.0, 0, std::ptr::null())
            };
            if r != 0 {
                return Err(io::Error::other(format!("AudioQueue error {r}")));
            }
        }
        Ok(())
    }
    fn delay(&mut self) -> usize {
        self.waiting.extend(self.free.try_iter());
        (BUFFERS - self.waiting.len()) * PERIOD
    }
}

impl Drop for AudioQueue {
    fn drop(&mut self) {
        // SAFETY: the queue is open; after this it calls back no more, so
        // `sender` may go.
        unsafe { AudioQueueDispose(self.queue, 1) };
        let _ = &self.sender;
    }
}
