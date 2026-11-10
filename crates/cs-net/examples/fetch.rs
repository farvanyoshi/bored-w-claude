//! `cargo run -p cs-net --example fetch -- URL` — print status, headers and
//! the start of the decoded body.
fn main() {
    let url = std::env::args().nth(1).expect("usage: fetch URL");
    let c = cs_net::Client::new();
    match c.fetch(cs_net::Request::get(
        cs_net::Url::parse(&url).expect("bad URL"),
    )) {
        Ok(r) => {
            println!(
                "{} {} (final URL {}, redirected: {})",
                r.status, r.status_text, r.url, r.redirected
            );
            for (k, v) in &r.headers.0 {
                println!("{k}: {v}");
            }
            let t = r.text();
            println!(
                "\n{} bytes; first 300 chars:\n{}",
                r.body.len(),
                t.chars().take(300).collect::<String>()
            );
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
