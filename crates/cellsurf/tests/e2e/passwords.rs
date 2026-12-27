//! Logins from a password manager (here a stand-in for `pass`), in both
//! engines.

use super::*;

const SIGN_IN: &str = r#"<!doctype html><title>sign in</title>
<form onsubmit="return false">
<p><input id=u name=user autocomplete=username>
<p><input id=p type=password>
<p><input id=new type=password autocomplete=new-password>
</form>
<p>nothing yet
<script>
document.querySelector('form').addEventListener('input', function () {
  document.title = 'got ' + u.value + ' ' + p.value + ' ' + document.getElementById('new').value + '.';
});
</script>"#;

fn fills_a_login(engine: &'static str) {
    use std::os::unix::fs::PermissionsExt;
    let port = serve(vec![("/", SIGN_IN.into())]);
    let home = temp_home(&format!("passwords-{engine}"));
    let store = home.join("store");
    let site = format!("127.0.0.1:{port}");
    for dir in [site.as_str(), "other.example"] {
        std::fs::create_dir_all(store.join(dir)).unwrap();
    }
    std::fs::write(store.join(&site).join("al.gpg"), "").unwrap();
    std::fs::write(store.join("other.example/mallory.gpg"), "").unwrap();
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // what `pass show -- ENTRY` prints
    let pass = "#!/bin/sh\ncase \"$3\" in */al) printf 's\"\\\\ 1\\n';; *) exit 1;; esac\n";
    std::fs::write(bin.join("pass"), pass).unwrap();
    std::fs::set_permissions(bin.join("pass"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(home.join("config"), "passwords = pass\n").unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let env = [
        ("PATH", path.as_str()),
        ("PASSWORD_STORE_DIR", store.to_str().unwrap()),
    ];
    let mut b = Browser::with(engine, &home, &url(port), "sign in", &env);
    b.see("nothing yet");
    b.send("gp");
    b.see("Fill in on http://127.0.0.1");
    b.see("/al");
    // nothing of another site
    assert!(find_text(&b.t.screen, "mallory").is_none());
    // nothing without the user's choice
    b.settle();
    assert!(b.t.screen.row_text(0).contains("sign in"));
    b.send("\r");
    b.title(r#"got al s"\ 1 ."#);
    b.quit();
}

#[test]
fn native_fills_a_login_from_pass() {
    fills_a_login("native");
}

#[test]
fn chromium_fills_a_login_from_pass() {
    if chromium() {
        fills_a_login("cef");
    }
}
