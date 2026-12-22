//! A pool of worker threads performing requests in the background. Results
//! are collected with [`Fetcher::take_results`]; the waker is called when
//! a result arrives so an event loop can sleep until then.

use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use crate::http::{Client, ErrorKind, NetError, Request, Response};

thread_local! {
    static CONTAINED: Cell<bool> = const { Cell::new(false) };
}

/// Is this a fetch worker thread? Its panics are caught and reported as
/// failed requests, so a panic hook need not treat them as a crash.
pub fn in_worker() -> bool {
    CONTAINED.with(|c| c.get())
}

/// Run `f` on a thread that serves one request: a panic in it is caught (the
/// message is returned), and [`in_worker`] says so meanwhile.
pub fn contained<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    CONTAINED.with(|c| c.set(true));
    catch_unwind(AssertUnwindSafe(f))
        .map_err(|p| format!("internal error: {}", crate::panic_text(p.as_ref())))
}

pub type FetchResult = (u64, Result<Response, NetError>);

pub struct Fetcher {
    tx: Mutex<Option<Sender<(u64, Request)>>>,
    results: Arc<Mutex<Vec<FetchResult>>>,
    next: Mutex<u64>,
    pub client: Arc<Client>,
}

impl Fetcher {
    pub fn new(client: Arc<Client>, threads: usize, waker: Arc<dyn Fn() + Send + Sync>) -> Fetcher {
        let (tx, rx) = channel::<(u64, Request)>();
        let rx = Arc::new(Mutex::new(rx));
        let results = Arc::new(Mutex::new(Vec::new()));
        for i in 0..threads.max(1) {
            let rx = rx.clone();
            let results = results.clone();
            let client = client.clone();
            let waker = waker.clone();
            std::thread::Builder::new()
                .name(format!("fetch-{i}"))
                .spawn(move || {
                    CONTAINED.with(|c| c.set(true));
                    loop {
                        let job = crate::lock(&rx).recv();
                        let Ok((id, req)) = job else { break };
                        // What a server sends must never end a worker: a
                        // panic while handling one response fails that
                        // request and nothing else.
                        let r = catch_unwind(AssertUnwindSafe(|| client.fetch(req)))
                            .unwrap_or_else(|p| {
                                Err(NetError::new(
                                    ErrorKind::Io,
                                    format!("internal error: {}", crate::panic_text(p.as_ref())),
                                ))
                            });
                        crate::lock(&results).push((id, r));
                        waker();
                    }
                })
                .expect("spawn fetch worker");
        }
        Fetcher {
            tx: Mutex::new(Some(tx)),
            results,
            next: Mutex::new(1),
            client,
        }
    }

    /// Queue a request; returns its id.
    pub fn submit(&self, req: Request) -> u64 {
        let id = {
            let mut n = crate::lock(&self.next);
            let id = *n;
            *n += 1;
            id
        };
        if let Some(tx) = crate::lock(&self.tx).as_ref() {
            let _ = tx.send((id, req));
        }
        id
    }

    pub fn take_results(&self) -> Vec<FetchResult> {
        std::mem::take(&mut *crate::lock(&self.results))
    }

    pub fn has_results(&self) -> bool {
        !crate::lock(&self.results).is_empty()
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        crate::lock(&self.tx).take();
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
