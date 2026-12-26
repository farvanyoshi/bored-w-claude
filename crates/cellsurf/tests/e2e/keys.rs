//! Keys of the user's own: `key … = …` in the config, `:bind` and `:keys`.

use super::*;

const SOON: Duration = Duration::from_secs(8);

#[test]
fn own_keys_work_and_can_be_changed_while_running() {
    let page = "<!doctype html><title>own keys</title><body style='height:5000px'>\
                <script>onscroll = () => document.title = 'at ' + Math.round(scrollY);\
                onkeydown = e => document.title = 'page got ' + e.key</script>";
    let (port, _) = serve_logged(vec![("/", page.to_string())]);
    let home = temp_home("own-keys");
    std::fs::write(
        home.join("config"),
        "key ctrl+n = down   # mine\n\
         key , space = :zoom 150\n\
         key x = none\n\
         key f5 = tab 1\n\
         key esc = quit\n",
    )
    .unwrap();
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(&["--engine", "native", &url], &home);
    t.wait_for("the page, and what is wrong", SOON, |s| {
        tabs_show(s, "own keys") && status_shows(s, "key esc: Esc and Ctrl-Q can't be changed")
    });
    t.send(b"\x1b");
    t.pump(Duration::from_millis(500)); // (or Esc and the next make Alt)
    let mut press = |keys: &[u8], what: &str, cond: &dyn Fn(&VirtualScreen) -> bool| {
        t.send(keys);
        t.wait_for(what, SOON, cond);
    };
    press(b"\x0e", "ctrl+n", &|s| tabs_show(s, "at 108"));
    press(b"k", "a default key", &|s| tabs_show(s, "at 0"));
    press(b",", "the first of two", &|s| status_shows(s, ",…"));
    press(b" ", "both", &|s| status_shows(s, "150%"));
    press(b"x", "one taken away", &|s| tabs_show(s, "page got x"));

    // changed here, and in the file
    press(b":bind zz zoom-reset\r", "bind", &|s| {
        status_shows(s, "key zz = zoom-reset")
    });
    press(b"zz", "the new keys", &|s| !status_shows(s, "150%"));
    press(b":bind x default\r", "unbind", &|s| {
        status_shows(s, "key x = default")
    });
    press(b":bind zzz top\r", "a clash", &|s| {
        status_shows(s, "key zzz is in the way of zz")
    });
    press(b":bind zzz default\r", "no clash", &|s| {
        status_shows(s, "key zzz = default")
    });
    press(b":keys\r", "the list", &|s| {
        anywhere(s, "zoom-reset  (yours)") && anywhere(s, "ctrl+n")
    });
    press(b"\x1b", "closed", &|s| status_shows(s, "NORMAL"));
    let config = std::fs::read_to_string(home.join("config")).unwrap();
    assert_eq!(
        config,
        "key ctrl+n = down   # mine\n\
         key , space = :zoom 150\n\
         key f5 = tab 1\n\
         key esc = quit\n\
         key zz = zoom-reset\n"
    );
    // x closes again: the last tab, and so cellsurf
    t.send(b"x");
    assert!(t.wait_exit(SOON), "x did not close the tab");
    let _ = std::fs::remove_dir_all(&home);
}
