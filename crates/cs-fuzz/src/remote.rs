//! The messages of a page process that a page has taken over.

use cs_api::{Rect, TabEvent};

use crate::mutate::mutate;
use crate::rng::Rng;

pub fn generate(rng: &mut Rng) -> Vec<u8> {
    let mut d = cs_remote::chatter(&mut |n| rng.below(n as usize) as u64);
    if rng.chance(2, 3) {
        mutate(
            &mut d,
            rng,
            &[b"\xff\xff\xff\xff", b"\x01\x00\x00\x00"],
            &[],
        );
    }
    d
}

pub fn run(d: &[u8]) -> Result<(), String> {
    let (events, damage, url) = cs_remote::hear(d, 8, 8);
    let mut named = vec![url];
    for e in events {
        match e {
            TabEvent::UrlChanged(u) | TabEvent::OpenTab { url: u, .. } => named.push(u),
            TabEvent::StatusText(t) => named.extend(t),
            TabEvent::HintTargets(all) => named.extend(all.into_iter().filter_map(|t| t.url)),
            _ => {}
        }
    }
    let is_file = |u: &String| cs_net::Url::parse(u).is_ok_and(|u| u.scheme == "file");
    if let Some(u) = named.iter().find(|u| is_file(u)) {
        return Err(format!("the file {u} is named"));
    }
    let whole = Rect::new(0, 0, 8, 8);
    match damage.iter().find(|r| r.intersect(&whole) != **r) {
        Some(r) => Err(format!("a change outside the picture: {r:?}")),
        None => Ok(()),
    }
}
