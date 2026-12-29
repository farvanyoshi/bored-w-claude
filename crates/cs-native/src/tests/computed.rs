//! What `getComputedStyle` says.

use super::*;

/// `getComputedStyle(x)[prop]` for each `prop value` of `want`.
fn check(css: &str, body: &str, want: &[(&str, &str)]) {
    let page = format!("<!doctype html><style>body {{ margin: 0 }} {css}</style>{body}");
    let mut h = H::open(&[("index.html", &page)]);
    for (prop, value) in want {
        let got = h.js(&format!("getComputedStyle(x).getPropertyValue('{prop}')"));
        assert_eq!(got, *value, "{prop} of {css}");
    }
}

#[test]
fn lengths_are_absolute_and_sums_simple() {
    check(
        "#x { font-size: 20px; width: 50%; max-width: calc(100% - (10px + 1em));
              min-width: min(50%, 20px); padding: 1em 2px 3px; text-indent: calc(1px + 2px) }",
        "<div style='width: 400px'><div id=x></div></div>",
        &[
            ("width", "200px"),
            ("max-width", "calc(100% - 30px)"),
            ("min-width", "min(50%, 20px)"),
            ("padding", "20px 2px 3px"),
            ("text-indent", "3px"),
            ("no-such-thing", ""),
        ],
    );
}

#[test]
fn flex_and_grid_properties_have_values() {
    check(
        "#x { display: flex; flex-flow: column wrap; justify-content: space-between;
              align-items: center; flex: 2 1 0%; gap: 1px 2px; order: -1 }",
        "<div id=x></div>",
        &[
            ("flex-direction", "column"),
            ("flex-wrap", "wrap"),
            ("justify-content", "space-between"),
            ("align-items", "center"),
            ("flex-grow", "2"),
            ("flex-basis", "0%"),
            ("gap", "1px 2px"),
            ("order", "-1"),
        ],
    );
    // the tracks as laid out
    check(
        "#x { display: grid; width: 300px; grid-template-columns: 50px repeat(2, 1fr);
              grid-template-rows: [top] 10px [end]; grid-auto-rows: 5px }",
        "<div id=x><p><p><p><p></div>",
        &[
            ("grid-template-columns", "50px 125px 125px"),
            ("grid-template-rows", "[top] 10px [end] 5px"),
        ],
    );
    check(
        "#x { display: none; grid-template-columns: 50px minmax(10px, 1fr) }",
        "<div id=x></div>",
        &[("grid-template-columns", "50px minmax(10px, 1fr)")],
    );
}

#[test]
fn a_style_element_counts_in_the_script_that_adds_it() {
    let mut h = H::open(&[(
        "index.html",
        "<!doctype html><p id=p>x</p><div id=host></div>",
    )]);
    let read = "getComputedStyle(p).color";
    assert_eq!(
        h.js(&format!(
            "{{ const st = document.createElement('style'), out = [];
               st.textContent = 'p {{ color: rgb(1, 1, 1) }}';
               const box = document.createElement('div');
               box.append(st);
               document.body.append(box); out.push({read});
               st.textContent = 'p {{ color: rgb(2, 2, 2) }}'; out.push({read});
               st.firstChild.data = 'p {{ color: rgb(3, 3, 3) }}'; out.push({read});
               st.media = 'print'; out.push({read});
               st.media = ''; out.push({read});
               box.remove(); out.push({read});
               out.join(' ').replaceAll(', ', '') }}"
        )),
        "rgb(111) rgb(222) rgb(333) rgb(000) rgb(333) rgb(000)"
    );
    assert_eq!(
        h.js("{ const r = host.attachShadow({ mode: 'open' });
               r.innerHTML = '<style>b { color: rgb(4, 4, 4) }</style><b>x</b>';
               getComputedStyle(r.querySelector('b')).color }"),
        "rgb(4, 4, 4)"
    );
}
