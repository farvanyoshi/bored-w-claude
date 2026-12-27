//! Filling in a login the user picked (`Tab::fill_login`).

use super::*;

const PAGE: &str = r#"<!doctype html><title>in</title>
<form id=other><input type=text id=search></form>
<form>
<input id=user type=email>
<input id=hidden type=password style="display:none">
<input id=fresh type=password autocomplete=new-password>
<input id=pass type=password>
</form>
<script>
var heard = [];
addEventListener('input', function (e) { heard.push(e.target.id); });
</script>"#;

impl H {
    fn fill(&mut self, origin: &str) -> String {
        let id = self.tab.fill_login(origin, "a\"l", "p\\w'd");
        self.wait("the answer", |h| {
            h.events
                .iter()
                .any(|e| matches!(e, TabEvent::JsResult { id: i, .. } if *i == id))
        });
        let answer = self.events.iter().find_map(|e| match e {
            TabEvent::JsResult { id: i, result } if *i == id => result.clone().ok(),
            _ => None,
        });
        answer.expect("an answer")
    }

    fn values(&mut self) -> String {
        self.js(
            "Array.from(document.querySelectorAll('input'), e => e.value).join('|') + ' ' + heard",
        )
    }
}

#[test]
fn a_login_is_filled_into_its_own_origin_only() {
    let (port, _) = serve(vec![route("/", "text/html", "", PAGE)]);
    let mut h = open_port(port);
    let origin = format!("http://127.0.0.1:{port}");
    for other in ["https://127.0.0.1", "http://localhost", "null", ""] {
        assert!(h.fill(other).contains("moved"), "{other}");
    }
    assert_eq!(h.values(), "|||| ");
    assert!(h.fill(&origin).contains("filled"));
    assert_eq!(h.values(), "|a\"l|||p\\w'd user,pass");
}

/// A sandboxed page's origin is nobody's, whatever its address says.
#[test]
fn a_sandboxed_page_gets_no_login() {
    let sandbox = "Content-Security-Policy: sandbox allow-scripts\r\n";
    let (port, _) = serve(vec![route("/", "text/html", sandbox, PAGE)]);
    let mut h = open_port(port);
    assert!(h
        .fill(&format!("http://127.0.0.1:{port}"))
        .contains("moved"));
    assert_eq!(h.values(), "|||| ");
}
