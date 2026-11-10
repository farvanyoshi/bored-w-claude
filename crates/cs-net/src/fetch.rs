//! A pool of worker threads performing requests in the background. Results
//! are collected with [`Fetcher::take_results`]; the waker is called when
//! a result arrives so an event loop can sleep until then.

use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use crate::http::{Client, NetError, Request, Response};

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
                .spawn(move || loop {
                    let job = rx.lock().unwrap().recv();
                    let Ok((id, req)) = job else { break };
                    let r = client.fetch(req);
                    results.lock().unwrap().push((id, r));
                    waker();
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
            let mut n = self.next.lock().unwrap();
            let id = *n;
            *n += 1;
            id
        };
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send((id, req));
        }
        id
    }

    pub fn take_results(&self) -> Vec<FetchResult> {
        std::mem::take(&mut *self.results.lock().unwrap())
    }

    pub fn has_results(&self) -> bool {
        !self.results.lock().unwrap().is_empty()
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        self.tx.lock().unwrap().take();
    }
}
