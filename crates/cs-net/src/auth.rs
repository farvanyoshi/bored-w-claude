//! HTTP Basic sign-in (RFC 7617) for pages: reading a server's challenge,
//! and the names and passwords the user gave, kept until the program ends
//! and never written anywhere.

use crate::http::Headers;
use crate::url::Url;

/// Most sign-ins kept at once.
const MAX_LOGINS: usize = 200;

/// The schemes in a `WWW-Authenticate` response, in the words of the server.
#[derive(Debug, PartialEq, Clone, Default)]
pub struct Challenge {
    /// The realm of the Basic challenge, if there is one.
    pub basic: Option<String>,
    /// The first other scheme.
    pub other: Option<String>,
}

impl Challenge {
    pub fn of(headers: &Headers) -> Challenge {
        let mut out = Challenge::default();
        for line in headers.get_all("www-authenticate") {
            for (scheme, realm) in challenges(line) {
                if !scheme.eq_ignore_ascii_case("basic") {
                    out.other.get_or_insert(scheme);
                } else if out.basic.is_none() {
                    out.basic = Some(realm.unwrap_or_default());
                }
            }
        }
        out
    }
}

/// `Basic realm="a, b", Digest realm=c, nonce=d`: each scheme with its realm.
fn challenges(line: &str) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut rest = line.chars().peekable();
    loop {
        while rest
            .next_if(|c| c.is_ascii_whitespace() || *c == ',')
            .is_some()
        {}
        let mut word = String::new();
        while let Some(c) = rest.next_if(|c| !c.is_ascii_whitespace() && !matches!(c, ',' | '=')) {
            word.push(c);
        }
        while rest.next_if(|c| c.is_ascii_whitespace()).is_some() {}
        if rest.next_if_eq(&'=').is_none() {
            if word.is_empty() {
                if rest.next().is_none() {
                    return out;
                }
                continue;
            }
            out.push((word, None));
            continue;
        }
        while rest.next_if(|c| c.is_ascii_whitespace()).is_some() {}
        let mut value = String::new();
        if rest.next_if_eq(&'"').is_some() {
            while let Some(c) = rest.next() {
                match c {
                    '"' => break,
                    '\\' => value.extend(rest.next()),
                    c => value.push(c),
                }
            }
        } else {
            while let Some(c) = rest.next_if(|c| *c != ',' && !c.is_ascii_whitespace()) {
                value.push(c);
            }
        }
        if let Some((_, realm)) = out.last_mut() {
            if word.eq_ignore_ascii_case("realm") {
                realm.get_or_insert(value);
            }
        }
    }
}

struct Login {
    origin: String,
    realm: String,
    /// Paths that start with this get it.
    under: String,
    /// The value of `Authorization`.
    header: String,
}

/// The user's sign-ins, by origin and realm.
#[derive(Default)]
pub struct Logins(Vec<Login>);

/// What to do about a server that wants a sign-in.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Next {
    /// The user has to say.
    Ask,
    /// The server turned down what the user said before.
    AskAgain,
    /// Try once more: there is one for this realm, from another path.
    Retry,
}

/// The directory of a URL's path.
fn directory(url: &Url) -> &str {
    url.path.rfind('/').map_or("/", |i| &url.path[..=i])
}

impl Logins {
    /// The `Authorization` for a request to `url`.
    pub fn header(&self, url: &Url) -> Option<&str> {
        if !matches!(url.scheme.as_str(), "http" | "https") {
            return None;
        }
        let origin = url.origin();
        self.0
            .iter()
            .filter(|l| l.origin == origin && url.path.starts_with(&l.under))
            .max_by_key(|l| l.under.len())
            .map(|l| l.header.as_str())
    }

    pub fn add(&mut self, url: &Url, realm: &str, user: &str, password: &str) {
        let token = cs_codec::base64::encode(format!("{user}:{password}").as_bytes());
        self.insert(url, realm, format!("Basic {token}"));
    }

    fn insert(&mut self, url: &Url, realm: &str, header: String) {
        let (origin, under) = (url.origin(), directory(url).to_string());
        self.0.retain(|l| l.origin != origin || l.under != under);
        if self.0.len() >= MAX_LOGINS {
            self.0.remove(0);
        }
        self.0.push(Login {
            origin,
            realm: realm.to_string(),
            under,
            header,
        });
    }

    /// The server answered a request to `url` with a Basic challenge.
    pub fn challenged(&mut self, url: &Url, realm: &str) -> Next {
        let origin = url.origin();
        let of = |l: &Login| l.origin == origin && l.realm == realm;
        let Some(known) = self.0.iter().rfind(|l| of(l)).map(|l| l.header.clone()) else {
            return Next::Ask;
        };
        if self.header(url) == Some(known.as_str()) {
            self.0.retain(|l| !of(l));
            return Next::AskAgain;
        }
        self.insert(url, realm, known);
        Next::Retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(lines: &[&str]) -> Challenge {
        let h = lines
            .iter()
            .map(|l| ("WWW-Authenticate".into(), l.to_string()));
        Challenge::of(&Headers(h.collect()))
    }

    #[test]
    fn reads_challenges() {
        let basic = |s: &str| of(&[s]).basic;
        assert_eq!(basic("Basic realm=\"a, b\"").as_deref(), Some("a, b"));
        assert_eq!(basic("basic REALM = plain").as_deref(), Some("plain"));
        assert_eq!(
            basic(r#"Basic charset="UTF-8", realm="q\"t""#).as_deref(),
            Some("q\"t")
        );
        assert_eq!(basic("Basic").as_deref(), Some(""));
        let both = of(&["Digest realm=\"d\", nonce=\"Basic\", qop=auth, Basic realm=\"b\""]);
        assert_eq!(both.basic.as_deref(), Some("b"));
        assert_eq!(both.other.as_deref(), Some("Digest"));
        assert_eq!(of(&["Negotiate", "Basic realm=x"]).basic.unwrap(), "x");
        assert_eq!(of(&["Bearer abc=="]).basic, None);
        assert_eq!(of(&[""]), Challenge::default());
        // garbage ends
        for s in ["=", "\"", "Basic realm=\"open", ",,=,=", "Basic realm=\"\\"] {
            of(&[s]);
        }
    }

    #[test]
    fn sign_ins_stay_with_their_part_of_the_site() {
        let u = |s: &str| Url::parse(s).unwrap();
        let mut l = Logins::default();
        let page = u("https://a.example/club/page");
        assert_eq!(l.challenged(&page, "r"), Next::Ask);
        l.add(&page, "r", "Aladdin", "open sesame");
        let header = Some("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==");
        assert_eq!(l.header(&page), header);
        assert_eq!(l.header(&u("https://a.example/club/x/y")), header);
        for other in [
            "https://a.example/",
            "https://a.example/clubs",
            "http://a.example/club/page",
            "https://a.example:444/club/page",
            "https://b.a.example/club/page",
        ] {
            assert_eq!(l.header(&u(other)), None, "{other}");
        }
        // the same realm elsewhere on the site
        let more = u("https://a.example/more/");
        assert_eq!(l.challenged(&more, "r"), Next::Retry);
        assert_eq!(l.header(&more), header);
        assert_eq!(l.challenged(&u("https://b.example/more/"), "r"), Next::Ask);
        // refused: forgotten
        assert_eq!(l.challenged(&more, "r"), Next::AskAgain);
        assert_eq!(l.header(&page), None);
        assert_eq!(l.challenged(&more, "r"), Next::Ask);
    }
}
