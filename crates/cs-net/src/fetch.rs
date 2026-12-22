//! A pool of worker threads performing requests in the background. Results
//! are collected with [`Fetcher::take_results`]; the waker is called when
//! a result arrives so an event loop can sleep until then.

use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use crate::cache::CacheMode;
use crate::http::{Client, ErrorKind, NetError, Request, Response};

/// A worker with nothing to do for this long ends.
const IDLE: Duration = Duration::from_secs(20);

thread_local! {
    static CONTAINED: Cell<bool> = const { Cell::new(false) };
}

/// Is this a thread of the network code (a fetch worker, or the reader of
/// an HTTP/2 connection)? Its panics are caught and reported as failed
/// requests, so a panic hook need not treat them as a crash.
pub fn in_worker() -> bool {
    CONTAINED.with(|c| c.get())
}

/// Panics on this thread are caught from now on.
pub(crate) fn mark_worker() {
    CONTAINED.with(|c| c.set(true));
}

/// Run `f` on a thread that serves one request: a panic in it is caught (the
/// message is returned), and [`in_worker`] says so meanwhile.
pub fn contained<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    mark_worker();
    catch_unwind(AssertUnwindSafe(f))
        .map_err(|p| format!("internal error: {}", crate::panic_text(p.as_ref())))
}

pub type FetchResult = (u64, Result<Response, NetError>);

#[derive(Default)]
struct Queue {
    jobs: VecDeque<(u64, Request)>,
    next: u64,
    threads: usize,
    /// Threads waiting for a job.
    idle: usize,
    closed: bool,
}

struct Pool {
    queue: Mutex<Queue>,
    wake: Condvar,
    results: Mutex<Vec<FetchResult>>,
    client: Arc<Client>,
    waker: Arc<dyn Fn() + Send + Sync>,
}

pub struct Fetcher {
    pool: Arc<Pool>,
    max: usize,
    fresh: AtomicBool,
    pub client: Arc<Client>,
}

impl Fetcher {
    /// A pool of up to `threads` threads, started as requests need them.
    pub fn new(client: Arc<Client>, threads: usize, waker: Arc<dyn Fn() + Send + Sync>) -> Fetcher {
        Fetcher {
            pool: Arc::new(Pool {
                queue: Mutex::default(),
                wake: Condvar::new(),
                results: Mutex::default(),
                client: client.clone(),
                waker,
            }),
            max: threads.max(1),
            fresh: AtomicBool::new(false),
            client,
        }
    }

    /// From now on, load everything anew instead of from the cache (the
    /// page is being reloaded for that reason), or stop doing so.
    pub fn bypass_cache(&self, on: bool) {
        self.fresh.store(on, Relaxed);
    }

    /// Queue a request; returns its id.
    pub fn submit(&self, mut req: Request) -> u64 {
        if req.cache == CacheMode::Default && self.fresh.load(Relaxed) {
            req.cache = CacheMode::Reload;
        }
        let mut q = crate::lock(&self.pool.queue);
        q.next += 1;
        let id = q.next;
        q.jobs.push_back((id, req));
        if q.jobs.len() > q.idle && q.threads < self.max {
            let pool = self.pool.clone();
            let started = std::thread::Builder::new()
                .name(format!("fetch-{}", q.threads))
                .spawn(move || pool.work());
            match started {
                Ok(_) => q.threads += 1,
                // out of threads: the ones there are will get to it
                Err(_) if q.threads > 0 => {}
                Err(e) => {
                    q.jobs.pop_back();
                    drop(q);
                    let e = NetError::new(ErrorKind::Io, format!("no thread to fetch with: {e}"));
                    self.pool.finish(id, Err(e));
                    return id;
                }
            }
        }
        drop(q);
        self.pool.wake.notify_one();
        id
    }

    pub fn take_results(&self) -> Vec<FetchResult> {
        std::mem::take(&mut *crate::lock(&self.pool.results))
    }

    pub fn has_results(&self) -> bool {
        !crate::lock(&self.pool.results).is_empty()
    }
}

impl Pool {
    fn finish(&self, id: u64, r: Result<Response, NetError>) {
        crate::lock(&self.results).push((id, r));
        (self.waker)();
    }

    fn work(&self) {
        mark_worker();
        while let Some((id, req)) = self.next() {
            // What a server sends must never end a worker: a panic while
            // handling one response fails that request and nothing else.
            let r = catch_unwind(AssertUnwindSafe(|| self.client.fetch(req))).unwrap_or_else(|p| {
                Err(NetError::new(
                    ErrorKind::Io,
                    format!("internal error: {}", crate::panic_text(p.as_ref())),
                ))
            });
            self.finish(id, r);
        }
    }

    /// The next job; `None` ends the thread.
    fn next(&self) -> Option<(u64, Request)> {
        let mut q = crate::lock(&self.queue);
        loop {
            if let Some(job) = q.jobs.pop_front() {
                return Some(job);
            }
            if q.closed {
                return None;
            }
            q.idle += 1;
            let (guard, timeout) = self
                .wake
                .wait_timeout(q, IDLE)
                .unwrap_or_else(PoisonError::into_inner);
            q = guard;
            q.idle -= 1;
            if timeout.timed_out() && q.jobs.is_empty() {
                q.threads -= 1;
                return None;
            }
        }
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        let mut q = crate::lock(&self.pool.queue);
        q.closed = true;
        // the tab is gone and nobody will see these; what a request may
        // change on the server still goes out
        q.jobs.retain(|(_, r)| r.method != "GET");
        drop(q);
        self.pool.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::url::Url;
    use std::time::{Duration, Instant};

    fn wait(f: &Fetcher, n: usize) -> Vec<FetchResult> {
        let mut got = Vec::new();
        let end = Instant::now() + Duration::from_secs(5);
        while got.len() < n && Instant::now() < end {
            got.extend(f.take_results());
            std::thread::sleep(Duration::from_millis(5));
        }
        got
    }

    /// A panic while handling one request fails that request; the worker
    /// (here the only one) goes on to the next.
    #[test]
    fn workers_survive_a_panic() {
        // the browser's panic hook asks in_worker() to decide whether a
        // panic is contained (and the terminal must be left alone): record
        // what it says at the moment of the test panic
        use std::sync::atomic::{AtomicU8, Ordering};
        static SEEN: AtomicU8 = AtomicU8::new(0);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.to_string().contains("test panic in a fetch worker") {
                SEEN.store(if in_worker() { 2 } else { 1 }, Ordering::SeqCst);
            }
            prev(info);
        }));
        let f = Fetcher::new(Arc::new(Client::new()), 1, Arc::new(|| {}));
        let bad = f.submit(Request::get(Url::parse("panic:now").unwrap()));
        let good = f.submit(Request::get(Url::parse("about:blank").unwrap()));
        let bad2 = f.submit(Request::get(Url::parse("panic:again").unwrap()));
        let good2 = f.submit(Request::get(Url::parse("about:blank").unwrap()));
        let got = wait(&f, 4);
        assert_eq!(got.len(), 4, "all four requests are answered");
        for (id, r) in got {
            if id == bad || id == bad2 {
                let e = r.expect_err("the panicking request fails");
                assert!(e.message.contains("internal error: test panic"), "{e}");
            } else {
                assert!(id == good || id == good2);
                assert_eq!(r.expect("about:blank loads").status, 200);
            }
        }
        // the flag a panic hook reads is set on workers only
        assert_eq!(
            SEEN.load(Ordering::SeqCst),
            2,
            "in_worker() during the panic"
        );
        assert!(!in_worker());
    }
}
