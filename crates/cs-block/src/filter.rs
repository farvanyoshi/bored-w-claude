//! The network rules of filter lists in Adblock Plus syntax (EasyList and
//! its like), and of hosts files. Rules that hide elements, and rules with
//! an option that isn't known here (rewrites, added headers, ...), are left
//! out, so a list never blocks more than it says.

use std::collections::{HashMap, HashSet};

/// What a request is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Script,
    Style,
    Image,
    Font,
    /// Audio and video.
    Media,
    /// `fetch` and `XMLHttpRequest`.
    Fetch,
    WebSocket,
    /// A page in a frame.
    Frame,
    /// Beacons and `<a ping>`.
    Ping,
    Other,
}

impl Kind {
    fn bit(self) -> u16 {
        1 << self as u16
    }
}

/// Every [`Kind`]; what a rule without types is about.
const REQUESTS: u16 = (1 << 10) - 1;
/// The tab's page itself: only exceptions use it (`$document`), to leave a
/// whole page alone.
const PAGE: u16 = 1 << 10;

const START: u8 = 1;
const END: u8 = 2;
/// `||`: at the start of the host or of one of its labels.
const HOST: u8 = 4;
const THIRD: u8 = 8;
const FIRST: u8 = 16;
const MATCH_CASE: u8 = 32;

/// Longer lines are no rules that anyone wrote.
const MAX_LINE: usize = 4096;
/// More than the biggest lists together; a list can't use up all memory.
const MAX_RULES: usize = 500_000;

#[derive(Default)]
struct Domains {
    only: Vec<Box<str>>,
    not: Vec<Box<str>>,
}

struct Rule {
    /// Without the anchors; in lower case unless [`MATCH_CASE`].
    pattern: Box<str>,
    types: u16,
    flags: u8,
    domains: Option<Box<Domains>>,
}

/// A request as the rules see it.
pub struct Query<'a> {
    /// The whole address, as sent.
    url: &'a str,
    lower: String,
    /// Where the host is in the address.
    host: (usize, usize),
    kind: u16,
    third_party: bool,
    /// The host of the document that asks.
    from: &'a str,
}

impl<'a> Query<'a> {
    /// `host` is the host of `url` as it is written there.
    pub fn new(url: &'a str, host: &str, kind: Kind, third_party: bool, from: &'a str) -> Self {
        Self::with_bit(url, host, kind.bit(), third_party, from)
    }

    /// For the tab's page, which `$document` exceptions are about.
    pub fn page(url: &'a str, host: &'a str) -> Self {
        Self::with_bit(url, host, PAGE, false, host)
    }

    fn with_bit(url: &'a str, host: &str, kind: u16, third_party: bool, from: &'a str) -> Self {
        let lower = url.to_ascii_lowercase();
        let scheme = lower.find("://").map_or(0, |i| i + 3);
        let start = match host.is_empty() {
            true => scheme,
            false => lower[scheme..]
                .find(&host.to_ascii_lowercase())
                .map_or(scheme, |i| scheme + i),
        };
        let end = (start + host.len()).min(lower.len());
        Query {
            url,
            lower,
            host: (start, end),
            kind,
            third_party,
            from,
        }
    }

    fn host(&self) -> &str {
        &self.lower[self.host.0..self.host.1]
    }
}

/// `host` and each domain it is in: `a.b.c`, `b.c`, `c`.
fn suffixes(host: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(host), |h| h.split_once('.').map(|(_, rest)| rest))
        .filter(|h| !h.is_empty())
}

/// What `^` stands for, besides the end of the address.
fn is_separator(c: u8) -> bool {
    !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'%') || c >= 0x80)
}

/// Where `part` (no `*` in it) ends if it is at `at`.
fn part_at(url: &[u8], at: usize, part: &[u8]) -> Option<usize> {
    let mut i = at;
    for &p in part {
        match url.get(i) {
            Some(&c) if c == p || p == b'^' && is_separator(c) => i += 1,
            None if p == b'^' => {}
            _ => return None,
        }
    }
    Some(i)
}

impl Rule {
    fn matches(&self, q: &Query) -> bool {
        if self.types & q.kind == 0
            || self.flags & THIRD != 0 && !q.third_party
            || self.flags & FIRST != 0 && q.third_party
        {
            return false;
        }
        if let Some(d) = &self.domains {
            // the closest domain named decides
            let named = suffixes(q.from).find_map(|h| {
                if d.not.iter().any(|n| **n == *h) {
                    Some(false)
                } else {
                    d.only.iter().any(|n| **n == *h).then_some(true)
                }
            });
            if !named.unwrap_or(d.only.is_empty()) {
                return false;
            }
        }
        let url = match self.flags & MATCH_CASE {
            0 => q.lower.as_bytes(),
            _ => q.url.as_bytes(),
        };
        self.matches_address(url, q.host)
    }

    fn matches_address(&self, url: &[u8], host: (usize, usize)) -> bool {
        let pattern = self.pattern.as_bytes();
        let (first, rest) = match pattern.iter().position(|&c| c == b'*') {
            Some(i) => (&pattern[..i], Some(&pattern[i + 1..])),
            None => (pattern, None),
        };
        // the other parts, each as early as it can be
        let tail = |mut at: usize| -> bool {
            let Some(rest) = rest else {
                return self.flags & END == 0 || at == url.len();
            };
            let mut parts = rest.split(|&c| c == b'*').peekable();
            while let Some(part) = parts.next() {
                let last = parts.peek().is_none();
                let found = if last && self.flags & END != 0 {
                    let low = at.max(url.len().saturating_sub(part.len()));
                    (low..=url.len()).find(|&i| part_at(url, i, part) == Some(url.len()))
                } else {
                    (at..=url.len()).find_map(|i| part_at(url, i, part))
                };
                match found {
                    Some(end) => at = end,
                    None => return false,
                }
            }
            true
        };
        let from = |i: usize| part_at(url, i, first).is_some_and(tail);
        if self.flags & START != 0 {
            from(0)
        } else if self.flags & HOST != 0 {
            (host.0..host.1)
                .filter(|&i| i == host.0 || url[i - 1] == b'.')
                .any(from)
        } else {
            (0..url.len()).any(from)
        }
    }
}

fn is_token_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'%'
}

fn hash(token: &[u8]) -> u32 {
    token.iter().fold(0x811c_9dc5, |h, &c| {
        (h ^ c.to_ascii_lowercase() as u32).wrapping_mul(0x0100_0193)
    })
}

/// The runs of letters and digits that every address the rule matches has
/// as whole runs.
fn tokens(rule: &Rule) -> impl Iterator<Item = u32> + '_ {
    let p = rule.pattern.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || loop {
        while i < p.len() && !is_token_char(p[i]) {
            i += 1;
        }
        let start = i;
        while i < p.len() && is_token_char(p[i]) {
            i += 1;
        }
        if start == i {
            return None;
        }
        let left = match start {
            0 => rule.flags & (START | HOST) != 0,
            _ => p[start - 1] != b'*',
        };
        let right = match i == p.len() {
            true => rule.flags & END != 0,
            false => p[i] != b'*',
        };
        if left && right && i - start >= 2 {
            return Some(hash(&p[start..i]));
        }
    })
}

/// Rules, found by a token that an address must have to match.
#[derive(Default)]
struct Set {
    rules: Vec<Rule>,
    by_token: HashMap<u32, Vec<u32>>,
    /// Those without a token: tried against every address.
    rest: Vec<u32>,
}

impl Set {
    /// File each rule under its least common token.
    fn index(&mut self) {
        let mut common: HashMap<u32, u32> = HashMap::new();
        for rule in &self.rules {
            for t in tokens(rule) {
                *common.entry(t).or_default() += 1;
            }
        }
        self.by_token.clear();
        self.rest.clear();
        for (i, rule) in self.rules.iter().enumerate() {
            match tokens(rule).min_by_key(|t| common[t]) {
                Some(t) => self.by_token.entry(t).or_default().push(i as u32),
                None => self.rest.push(i as u32),
            }
        }
    }

    fn matches(&self, q: &Query) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let hit = |i: &u32| self.rules[*i as usize].matches(q);
        q.lower
            .as_bytes()
            .split(|&c| !is_token_char(c))
            .filter(|t| t.len() >= 2)
            .filter_map(|t| self.by_token.get(&hash(t)))
            .any(|at| at.iter().any(hit))
            || self.rest.iter().any(hit)
    }
}

/// The rules of any number of lists.
#[derive(Default)]
pub struct Filter {
    /// `||host^` and hosts files: most of a tracker list.
    hosts: HashSet<Box<str>>,
    /// The same with `$third-party`.
    third_hosts: HashSet<Box<str>>,
    block: Set,
    /// `$important`: no exception counts against these.
    important: Set,
    allow: Set,
    /// Pages left alone altogether.
    pages: Set,
    count: usize,
}

impl Filter {
    /// The rules in the text of each list.
    pub fn new<'a>(lists: impl IntoIterator<Item = &'a str>) -> Filter {
        let mut f = Filter::default();
        for list in lists {
            for line in list.lines() {
                if f.count >= MAX_RULES {
                    break;
                }
                f.add(line.trim());
            }
        }
        for set in [&mut f.block, &mut f.important, &mut f.allow, &mut f.pages] {
            set.index();
        }
        f
    }

    /// How many rules are in force.
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn add(&mut self, line: &str) {
        if line.is_empty() || line.len() > MAX_LINE || line.starts_with(['!', '[', '#']) {
            return;
        }
        // a line of a hosts file
        let hosts = line
            .strip_prefix("0.0.0.0")
            .or_else(|| line.strip_prefix("127.0.0.1"))
            .filter(|rest| rest.starts_with([' ', '\t']));
        if let Some(rest) = hosts {
            let name = rest.split_whitespace().next().unwrap_or_default();
            // (not the names every hosts file has for this computer)
            if name.contains('.') && is_host(name) && name != "0.0.0.0" {
                self.hosts.insert(name.to_ascii_lowercase().into());
                self.count += 1;
            }
            return;
        }
        // rules that hide or change elements are not about requests
        if ["##", "#@#", "#?#", "#$#", "#%#"]
            .iter()
            .any(|m| line.contains(m))
            || line.contains(char::is_whitespace)
        {
            return;
        }
        let (allow, line) = match line.strip_prefix("@@") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let (mut pattern, options) = match line.rsplit_once('$') {
            Some((p, o)) if is_options(o) => (p, Some(o)),
            _ => (line, None),
        };
        // a regular expression
        if pattern.len() > 1 && pattern.starts_with('/') && pattern.ends_with('/') {
            return;
        }
        let mut flags = 0;
        let (mut wanted, mut unwanted) = (0u16, 0u16);
        let mut domains = Domains::default();
        let (mut important, mut typed) = (false, false);
        for option in options.into_iter().flat_map(|o| o.split(',')) {
            let (not, option) = match option.strip_prefix('~') {
                Some(o) => (true, o),
                None => (false, option),
            };
            let (name, value) = option.split_once('=').unwrap_or((option, ""));
            let types = match name {
                "script" => Kind::Script.bit(),
                "image" => Kind::Image.bit(),
                "stylesheet" | "css" => Kind::Style.bit(),
                "font" => Kind::Font.bit(),
                "media" => Kind::Media.bit(),
                "xmlhttprequest" | "xhr" => Kind::Fetch.bit(),
                "websocket" => Kind::WebSocket.bit(),
                "subdocument" | "frame" => Kind::Frame.bit(),
                "ping" | "beacon" => Kind::Ping.bit(),
                "other" => Kind::Other.bit(),
                "document" | "doc" => PAGE,
                "all" => REQUESTS | PAGE,
                // plugins and pop-ups: nothing here makes such requests
                "object" | "object-subrequest" | "popup" => 0,
                "third-party" | "3p" => {
                    flags |= if not { FIRST } else { THIRD };
                    continue;
                }
                "first-party" | "1p" => {
                    flags |= if not { THIRD } else { FIRST };
                    continue;
                }
                "domain" | "from" if !not => {
                    for d in value.split('|') {
                        let (list, d) = match d.strip_prefix('~') {
                            Some(d) => (&mut domains.not, d),
                            None => (&mut domains.only, d),
                        };
                        if !d.is_empty() {
                            list.push(d.to_ascii_lowercase().into());
                        }
                    }
                    continue;
                }
                "match-case" => {
                    flags |= MATCH_CASE;
                    continue;
                }
                "important" => {
                    important = true;
                    continue;
                }
                _ => return,
            };
            typed |= !not;
            if not {
                unwanted |= types;
            } else {
                wanted |= types;
            }
        }
        let types = match typed {
            true => wanted,
            false => REQUESTS & !unwanted,
        };
        if pattern.starts_with("||") {
            (pattern, flags) = (&pattern[2..], flags | HOST);
        } else if let Some(rest) = pattern.strip_prefix('|') {
            (pattern, flags) = (rest, flags | START);
        }
        if let Some(rest) = pattern.strip_suffix('|') {
            (pattern, flags) = (rest, flags | END);
        }
        // a `*` next to an anchor takes it back
        if pattern.starts_with('*') {
            flags &= !(HOST | START);
        }
        if pattern.ends_with('*') {
            flags &= !END;
        }
        let pattern = pattern.trim_matches('*');
        let pattern = match flags & MATCH_CASE {
            0 => pattern.to_ascii_lowercase(),
            _ => pattern.to_string(),
        };
        let domains = (!domains.only.is_empty() || !domains.not.is_empty()).then_some(domains);
        // one that would match every request is a mistake
        if pattern.len() < 3 && domains.is_none() && types & PAGE == 0 {
            return;
        }
        if !allow && !important && domains.is_none() && types == REQUESTS {
            let plain = flags & !THIRD == HOST;
            if let Some(host) = pattern
                .strip_suffix('^')
                .filter(|h| plain && h.contains('.') && is_host(h))
            {
                let set = match flags & THIRD {
                    0 => &mut self.hosts,
                    _ => &mut self.third_hosts,
                };
                set.insert(host.into());
                self.count += 1;
                return;
            }
        }
        let rule = |types| Rule {
            pattern: pattern.as_str().into(),
            types,
            flags,
            domains: domains.as_ref().map(|d| {
                Box::new(Domains {
                    only: d.only.clone(),
                    not: d.not.clone(),
                })
            }),
        };
        let mut added = false;
        if allow && types & PAGE != 0 {
            self.pages.rules.push(rule(PAGE));
            added = true;
        }
        if types & REQUESTS != 0 {
            let set = match (allow, important) {
                (true, _) => &mut self.allow,
                (false, true) => &mut self.important,
                (false, false) => &mut self.block,
            };
            set.rules.push(rule(types & REQUESTS));
            added = true;
        }
        self.count += added as usize;
    }

    /// Is the request one the lists block? `page` is the tab's page, asked
    /// about only when it would be.
    pub fn blocks<'a>(&self, q: &Query, page: impl FnOnce() -> Query<'a>) -> bool {
        let named = |set: &HashSet<Box<str>>| suffixes(q.host()).any(|h| set.contains(h));
        let listed = self.important.matches(q)
            || (named(&self.hosts)
                || q.third_party && named(&self.third_hosts)
                || self.block.matches(q))
                && !self.allow.matches(q);
        listed && !self.pages.matches(&page())
    }
}

fn is_host(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

/// Is what follows a `$` a list of options, and not part of an address?
fn is_options(s: &str) -> bool {
    s.split(',').all(|o| {
        let o = o.strip_prefix('~').unwrap_or(o);
        let name = o.split_once('=').map_or(o, |(n, _)| n);
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host_of(url: &str) -> &str {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        rest.split(['/', '?', ':']).next().unwrap_or_default()
    }

    fn blocks(list: &str, url: &str, kind: Kind, page: &str) -> bool {
        let filter = Filter::new([list]);
        let (host, from) = (host_of(url), host_of(page));
        let third = !(host == from || host.ends_with(&format!(".{from}")));
        let q = Query::new(url, host, kind, third, from);
        filter.blocks(&q, || Query::page(page, from))
    }

    const PAGE_URL: &str = "https://news.example/story";

    fn image(list: &str, url: &str) -> bool {
        blocks(list, url, Kind::Image, PAGE_URL)
    }

    #[test]
    fn patterns() {
        let yes = |rule: &str, url: &str| assert!(image(rule, url), "{rule} should block {url}");
        let no = |rule: &str, url: &str| assert!(!image(rule, url), "{rule} shouldn't block {url}");
        yes("||ads.example^", "https://ads.example/x.gif");
        yes("||ads.example^", "http://cdn.ads.example/x.gif");
        yes("||ads.example^", "https://ads.example:8080/x");
        no("||ads.example^", "https://ads.example.org/x");
        no("||ads.example^", "https://badads.example/x");
        no(
            "||ads.example^",
            "https://news.example/?u=https://ads.example/",
        );
        yes("||ads.example/banner", "https://ads.example/banner/1.gif");
        no("||ads.example/banner", "https://ads.example/b/banner");
        yes(
            "||example.net^*/pixel?",
            "https://t.example.net/a/b/pixel?id=1",
        );
        yes("/adserver/*", "https://x.example/adserver/a.js");
        no("/adserver/*", "https://x.example/adservers.js");
        yes("-banner-ad.", "https://x.example/top-banner-ad.png");
        yes("&ad_type=", "https://x.example/p?a=1&ad_type=2");
        yes("^ad^", "https://x.example/ad/1");
        yes("^ad^", "https://x.example/1?ad");
        no("^ad^", "https://x.example/bad/1");
        yes("|https://x.example/a", "https://x.example/a.js");
        no("|x.example/a", "https://x.example/a.js");
        yes(".swf|", "https://x.example/movie.swf");
        no(".swf|", "https://x.example/movie.swf?x");
        yes("/a*/b.gif|", "https://x.example/a/1/b.gif?/b.gif");
        yes("/Track/*", "https://x.example/track/1");
        no("/Track/*$match-case", "https://x.example/track/1");
        yes("/Track/*$match-case", "https://x.example/Track/1");
        // what comes before or after a `*` needn't be a whole word
        yes(
            "||x.example/ban*ner.gif",
            "https://x.example/banana-corner.gif",
        );
        yes("/promo*", "https://x.example/promotions");
    }

    #[test]
    fn what_is_left_out() {
        for rule in [
            "! ||ads.example^",
            "[Adblock Plus 2.0]",
            "ads.example##.banner",
            "example.com#@#.ad",
            "/ads\\.example/",
            "||ads.example^$redirect=noop.js",
            "||ads.example^$csp=script-src 'none'",
            "||ads.example^$removeparam=x",
            "||ads.example^$popup",
            "||ads.example^$document",
            "||ads.example^$object",
            "@@||ads.example^",
            "ad",
            "*",
        ] {
            assert!(!image(rule, "https://ads.example/x.gif"), "{rule}");
        }
    }

    #[test]
    fn options() {
        let url = "https://ads.example/x.js";
        let on = |rule: &str, kind, page: &str| blocks(rule, url, kind, page);
        assert!(on("||ads.example^$script", Kind::Script, PAGE_URL));
        assert!(!on("||ads.example^$script", Kind::Image, PAGE_URL));
        assert!(on("||ads.example^$script,image", Kind::Image, PAGE_URL));
        assert!(!on("||ads.example^$~script", Kind::Script, PAGE_URL));
        assert!(on("||ads.example^$~script", Kind::Image, PAGE_URL));
        assert!(on("||ads.example^$third-party", Kind::Script, PAGE_URL));
        let own = "https://ads.example/about";
        assert!(!on("||ads.example^$third-party", Kind::Script, own));
        assert!(on("||ads.example^$~third-party", Kind::Script, own));
        assert!(!on("||ads.example^$1p", Kind::Script, PAGE_URL));
        let only = "||ads.example^$domain=news.example|~sport.news.example";
        assert!(on(only, Kind::Script, PAGE_URL));
        assert!(on(only, Kind::Script, "https://www.news.example/"));
        assert!(!on(only, Kind::Script, "https://sport.news.example/"));
        assert!(!on(only, Kind::Script, "https://other.example/"));
        let not = "/x.js$domain=~news.example";
        assert!(!on(not, Kind::Script, PAGE_URL));
        assert!(on(not, Kind::Script, "https://other.example/"));
        // a `$` in an address is not the start of options
        assert!(blocks(
            "/a$/b.js",
            "https://x.example/a$/b.js",
            Kind::Script,
            PAGE_URL
        ));
    }

    #[test]
    fn exceptions() {
        let url = "https://ads.example/lib/x.js";
        let with = |list: &str, page: &str| blocks(list, url, Kind::Script, page);
        let block = "||ads.example^\n";
        assert!(!with(&format!("{block}@@||ads.example/lib/"), PAGE_URL));
        assert!(!with(&format!("{block}@@||ads.example^$script"), PAGE_URL));
        assert!(with(&format!("{block}@@||ads.example^$image"), PAGE_URL));
        let page = format!("{block}@@||news.example^$document");
        assert!(!with(&page, PAGE_URL));
        assert!(with(&page, "https://other.example/"));
        let strong = "||ads.example^$important\n@@||ads.example^";
        assert!(with(strong, PAGE_URL));
        // what is only about hiding elements changes nothing here
        assert!(with(
            &format!("{block}@@||news.example^$generichide"),
            PAGE_URL
        ));
    }

    #[test]
    fn hosts_files() {
        let list = "# comment\n127.0.0.1 localhost\n0.0.0.0 0.0.0.0\n0.0.0.0\tads.example # why\n";
        assert!(image(list, "https://ads.example/x"));
        assert!(!image(list, "http://localhost/x"));
        assert_eq!(Filter::new([list]).len(), 1);
    }

    #[test]
    fn many_rules_are_found_by_their_tokens() {
        let mut list = String::new();
        for i in 0..2000 {
            list.push_str(&format!("/banner/{i}/*\n"));
        }
        assert!(image(&list, "https://x.example/banner/1234/a.gif"));
        assert!(!image(&list, "https://x.example/banner/2001/a.gif"));
    }
}
