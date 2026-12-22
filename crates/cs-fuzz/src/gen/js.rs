//! Random JavaScript that mostly parses and mostly runs: declarations
//! first, so names resolve; loops are bounded; statements are often
//! wrapped in `try` so one exception doesn't end the program. With `dom`,
//! expressions also call the DOM (for whole pages).

use crate::rng::Rng;

pub struct Js<'r> {
    rng: &'r mut Rng,
    out: String,
    depth: usize,
    dom: bool,
    /// Inside a function (return allowed), a generator (yield) or an async
    /// function (await).
    in_fn: bool,
    in_gen: bool,
    in_async: bool,
    in_loop: bool,
    loops: usize,
}

const VARS: &[&str] = &[
    "a", "b", "c", "o", "s", "n", "arr", "f", "g", "m", "re", "p", "x",
];

const NUMBERS: &[&str] = &[
    "0",
    "-0",
    "1",
    "-1",
    "2",
    "3",
    "7",
    "10",
    "255",
    "256",
    "65535",
    "65536",
    "2147483647",
    "2147483648",
    "-2147483649",
    "4294967295",
    "4294967296",
    "9007199254740991",
    "9007199254740993",
    "1e21",
    "1e-7",
    "5e-324",
    "1.7976931348623157e308",
    "1e309",
    "0.1",
    "0.5",
    "1.5",
    "-1.5",
    "NaN",
    "Infinity",
    "-Infinity",
    "0x10",
    "0o17",
    "0b101",
    "1_000",
    ".5",
    "5.",
    "3.14159",
    "123456789012345678901234567890",
];

const STRINGS: &[&str] = &[
    "''",
    "'a'",
    "'abc'",
    "'hello world'",
    "'0'",
    "'-1'",
    "'1e3'",
    "' 12 '",
    "'NaN'",
    "'\\u0000'",
    "'\\ud800'",
    "'\\udc00'",
    "'\\ud83d\\ude00'",
    "'\\u{10FFFF}'",
    "'\\x41'",
    "'é'",
    "'中文'",
    "'😀'",
    "'\\n\\r\\t'",
    "'a,b,c'",
    "'__proto__'",
    "'constructor'",
    "'length'",
    "'toString'",
    "'valueOf'",
    "'then'",
    "'prototype'",
    "'<p>x</p>'",
    "'İ'",
    "'ß'",
    "'ǅ'",
    "'ﬃ'",
    "'\\u2028'",
    "'a'.repeat(100)",
];

const METHODS_ANY: &[&str] = &["toString()", "valueOf()", "toLocaleString()", "constructor"];

const METHODS_STR: &[&str] = &[
    "length",
    "charAt(N)",
    "charCodeAt(N)",
    "codePointAt(N)",
    "at(N)",
    "indexOf(S)",
    "lastIndexOf(S)",
    "includes(S)",
    "startsWith(S)",
    "endsWith(S)",
    "slice(N, N)",
    "substring(N, N)",
    "substr(N, N)",
    "toUpperCase()",
    "toLowerCase()",
    "trim()",
    "trimStart()",
    "padStart(N, S)",
    "padEnd(N, S)",
    "repeat(SMALL)",
    "split(S)",
    "split(R)",
    "replace(R, S)",
    "replaceAll(S, S)",
    "replace(R, (m) => m + 1)",
    "match(R)",
    "matchAll(RG)",
    "search(R)",
    "concat(S, N)",
    "normalize('NFC')",
    "localeCompare(S)",
    "isWellFormed()",
    "toWellFormed()",
    "normalize()",
    "split('')[0]",
];

const METHODS_ARR: &[&str] = &[
    "length",
    "push(E)",
    "pop()",
    "shift()",
    "unshift(E)",
    "slice(N, N)",
    "splice(N, N, E)",
    "concat(E, E)",
    "join(S)",
    "reverse()",
    "sort()",
    "sort((x, y) => x - y)",
    "indexOf(E)",
    "lastIndexOf(E)",
    "includes(E)",
    "find((v) => v)",
    "findIndex((v) => !v)",
    "findLast((v) => v)",
    "filter((v, i) => i % 2)",
    "map((v) => [v])",
    "flat(SMALL)",
    "flatMap((v) => [v, v])",
    "reduce((x, y) => x + y, E)",
    "reduceRight((x, y) => [y, x])",
    "every(Boolean)",
    "some(Number)",
    "forEach((v) => v)",
    "fill(E, N)",
    "copyWithin(N, N)",
    "keys().next()",
    "entries().next()",
    "at(N)",
    "toSorted()",
    "toReversed()",
    "with(0, E)",
    "toSpliced(N, N)",
    "length = SMALL",
    "length = 4294967295",
];

const GLOBAL_CALLS: &[&str] = &[
    "Math.max(E, E)",
    "Math.min(E)",
    "Math.floor(E)",
    "Math.round(E)",
    "Math.sqrt(E)",
    "Math.pow(E, E)",
    "Math.abs(E)",
    "Math.sign(E)",
    "Math.trunc(E)",
    "Math.clz32(E)",
    "Math.imul(E, E)",
    "Math.fround(E)",
    "Math.hypot(E, E)",
    "Math.atan2(E, E)",
    "Number(E)",
    "String(E)",
    "Boolean(E)",
    "Object(E)",
    "Array(SMALL)",
    "Array.of(E, E)",
    "Array.from(E)",
    "Array.isArray(E)",
    "parseInt(E, N)",
    "parseFloat(E)",
    "isNaN(E)",
    "isFinite(E)",
    "Number.isInteger(E)",
    "Number.parseFloat(E)",
    "(E).toFixed(SMALL)",
    "(N).toString(RADIX)",
    "(N).toPrecision(SMALL)",
    "(N).toExponential(SMALL)",
    "JSON.stringify(E)",
    "JSON.stringify(E, null, N)",
    "JSON.parse(JSON.stringify(E))",
    "JSON.parse(S)",
    "Object.keys(E)",
    "Object.values(E)",
    "Object.entries(E)",
    "Object.assign({}, E)",
    "Object.freeze(E)",
    "Object.seal(E)",
    "Object.create(E)",
    "Object.getPrototypeOf(E)",
    "Object.setPrototypeOf(E, E)",
    "Object.defineProperty(E, S, { value: E, writable: false })",
    "Object.defineProperty(E, S, { get() { return E; }, configurable: true })",
    "Object.getOwnPropertyNames(E)",
    "Object.getOwnPropertyDescriptor(E, S)",
    "Object.fromEntries([[S, E]])",
    "Object.is(E, E)",
    "Object.groupBy([E, E], (v) => typeof v)",
    "Reflect.ownKeys(E)",
    "Reflect.has(E, S)",
    "Reflect.get(E, S)",
    "Reflect.apply(f, E, [E])",
    "Reflect.construct(Array, [SMALL])",
    "Symbol(S)",
    "Symbol.for(S)",
    "Symbol.iterator",
    "new Map([[E, E]])",
    "new Set([E, E])",
    "new WeakMap()",
    "new WeakSet()",
    "new WeakRef({})",
    "new Date(N)",
    "new Date(S)",
    "Date.UTC(N, N)",
    "new Date(N).toISOString()",
    "new Date(N).getTimezoneOffset()",
    "new Error(S)",
    "new TypeError(S, { cause: E })",
    "new RangeError(S).stack",
    "new AggregateError([E])",
    "Promise.resolve(E)",
    "Promise.reject(E).catch((e) => e)",
    "Promise.all([E, E])",
    "Promise.race([E])",
    "Promise.allSettled([E])",
    "Promise.any([E])",
    "new Promise((r) => r(E))",
    "queueMicrotask(() => E)",
    "String.fromCharCode(N, N)",
    "String.fromCodePoint(N)",
    "String.raw`a\\b${E}`",
    "encodeURIComponent(S)",
    "decodeURIComponent(S)",
    "encodeURI(S)",
    "decodeURI(S)",
    "escape(S)",
    "unescape(S)",
    "structuredClone(E)",
    "globalThis",
    "Function.prototype.call.call(f, E)",
    "f.bind(E, E)",
    "f.apply(E, [E, E])",
    "f.length",
    "f.name",
    "(function () { return arguments; })(E, E)",
    "new Function('a', 'return a')(E)",
    "Atomics",
    "Intl",
    "new RegExp(S)",
    "new RegExp(S, 'g')",
    "RegExp.prototype.source",
    "Array.prototype.concat.call(E, E)",
    "Number.MAX_SAFE_INTEGER",
    "Math.random() < 2",
];

const REGEX: &[&str] = &[
    "/a/",
    "/a|b/g",
    "/(a)(b)?/",
    "/^\\d+$/",
    "/\\w+/g",
    "/[a-z]+/gi",
    "/(?<y>\\d{4})-(?<m>\\d\\d)/",
    "/(a*)*b/",
    "/(?=a)a/",
    "/(?<!a)b/",
    "/(?<=x)y/",
    "/\\bx\\b/",
    "/./su",
    "/\\p{L}+/u",
    "/[\\u{1F600}-\\u{1F64F}]/u",
    "/(a)\\1/",
    "/\\k<n>(?<n>a)/",
    "/x*?/y",
    "/$/m",
    "/[^]/",
    "/(?:)/",
    "/a{2,3}/",
    "/a{3,}?/",
    "/[\\d-z]/",
    "/\\cJ/",
    "/\\0/",
    "/[\\b]/",
    "/a/d",
];

const ASSIGN_OPS: &[&str] = &[
    "=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=",
    "??=",
];
const BIN_OPS: &[&str] = &[
    "+",
    "-",
    "*",
    "/",
    "%",
    "**",
    "<<",
    ">>",
    ">>>",
    "&",
    "|",
    "^",
    "&&",
    "||",
    "??",
    "==",
    "!=",
    "===",
    "!==",
    "<",
    ">",
    "<=",
    ">=",
    "in",
    "instanceof",
    ",",
];
const UN_OPS: &[&str] = &["!", "-", "+", "~", "typeof ", "void ", "delete "];

const DOM_EXPR: &[&str] = &[
    "document.body", "document.documentElement", "document.head", "document.title",
    "document.title = S", "document.createElement(TAG)", "document.createTextNode(S)",
    "document.createDocumentFragment()", "document.createComment(S)",
    "document.querySelector(SEL)", "document.querySelectorAll(SEL)",
    "document.getElementById(S)", "document.getElementsByTagName(TAG)",
    "document.getElementsByClassName(S)", "document.body.appendChild(document.createElement(TAG))",
    "document.body.innerHTML += HTML", "document.body.insertAdjacentHTML('beforeend', HTML)",
    "document.body.firstChild", "document.body.lastElementChild", "document.body.children.length",
    "document.body.childNodes[N]", "document.body.textContent", "document.body.innerText",
    "document.body.outerHTML.length", "document.body.style.cssText = CSS",
    "document.body.className = S", "document.body.setAttribute(S, S)", "document.body.getAttribute(S)",
    "document.body.removeAttribute(S)", "document.body.toggleAttribute('hidden')",
    "document.body.classList.add(S)", "document.body.classList.toggle(S)",
    "document.body.dataset.x = S", "document.body.getBoundingClientRect()",
    "document.body.getClientRects()", "document.body.offsetWidth", "document.body.scrollHeight",
    "document.body.scrollTop = N", "window.scrollTo(N, N)", "getComputedStyle(document.body).display",
    "getComputedStyle(document.body).getPropertyValue(S)", "document.body.cloneNode(true)",
    "document.body.contains(document.body.firstChild)", "document.body.normalize()",
    "document.body.remove()", "document.documentElement.appendChild(document.createElement('body'))",
    "document.body.replaceChildren()", "document.body.append(S, document.createElement(TAG))",
    "document.body.prepend(document.createElement(TAG))", "document.body.before(S)",
    "document.body.closest(SEL)", "document.body.matches(SEL)", "document.write(HTML)",
    "document.open()", "document.close()", "document.body.focus()", "document.activeElement",
    "document.body.click()", "document.body.dispatchEvent(new Event(S))",
    "document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }))",
    "document.body.addEventListener(S, f)", "document.body.removeEventListener(S, f)",
    "document.addEventListener('DOMContentLoaded', f)", "window.addEventListener('load', f)",
    "setTimeout(f, N)", "setInterval(f, SMALL)", "clearTimeout(N)", "requestAnimationFrame(f)",
    "new MutationObserver(f).observe(document.body, { childList: true, subtree: true, attributes: true })",
    "customElements.define('x-' + N, class extends HTMLElement { connectedCallback() { f(); } disconnectedCallback() { this.remove(); } })",
    "customElements.define('x-a', class extends HTMLElement { static observedAttributes = ['a']; attributeChangedCallback() { document.body.append(this); } })",
    "document.body.append(document.createElement('x-a'))", "document.body.innerHTML += '<x-a a=1><x-a></x-a></x-a>'",
    "document.querySelectorAll('x-a').forEach((e) => e.setAttribute('a', S))", "document.body.replaceWith(document.body.cloneNode(true))",
    "new IntersectionObserver(f, { rootMargin: N + 'px' }).observe(document.body)",
    "new IntersectionObserver(() => document.body.append(S), { root: document.body }).observe(document.body.firstElementChild)",
    "new ResizeObserver(f).observe(document.body)", "new ResizeObserver(() => document.body.append(document.createElement(TAG))).observe(document.body)",
    "localStorage.setItem(S, S)", "localStorage.getItem(S)", "sessionStorage.clear()",
    "location.href", "location.hash = S", "history.pushState(null, '', S)", "history.length",
    "navigator.userAgent", "innerWidth", "devicePixelRatio", "matchMedia(S).matches",
    "new URL(S, 'https://e.x/')", "new URLSearchParams(S).toString()", "btoa(S)", "atob(S)",
    "new TextEncoder().encode(S)", "new TextDecoder().decode(new TextEncoder().encode(S))",
    "CSS.supports(S, S)", "CSS.escape(S)", "document.styleSheets.length",
    "document.createElement('style').sheet", "new DOMParser().parseFromString(HTML, 'text/html').body",
    "document.createRange()", "getSelection()", "document.elementFromPoint(N, N)",
    "document.cookie = S", "document.cookie", "console.log(E)", "fetch(S).catch((e) => e)",
    "Promise.resolve().then(f)", "document.forms.length", "document.images.length",
    "document.body.attachShadow", "customElements", "performance.now() >= 0",
];

const TAGS: &[&str] = &[
    "'div'",
    "'span'",
    "'p'",
    "'table'",
    "'tr'",
    "'td'",
    "'ul'",
    "'li'",
    "'a'",
    "'img'",
    "'input'",
    "'select'",
    "'option'",
    "'textarea'",
    "'button'",
    "'form'",
    "'pre'",
    "'br'",
    "'template'",
    "'svg'",
    "'canvas'",
    "'iframe'",
    "'script'",
    "'style'",
    "'b'",
    "'x-y'",
    "''",
    "'1'",
];

const SELECTORS: &[&str] = &[
    "'*'",
    "'p'",
    "'div > p'",
    "'.a'",
    "'#a'",
    "'[x]'",
    "'p:first-child'",
    "'li:nth-child(2n+1)'",
    "':not(p)'",
    "':is(a, b)'",
    "':where(p)'",
    "'a ~ b'",
    "'a + b'",
    "':root'",
    "':empty'",
    "'::before'",
    "'p:has(b)'",
    "'[x=\"1\" i]'",
    "':hover'",
    "'body *'",
    "'('",
    "''",
    "'p,'",
];

impl<'r> Js<'r> {
    pub fn new(rng: &'r mut Rng, dom: bool) -> Js<'r> {
        Js {
            rng,
            out: String::new(),
            depth: 0,
            dom,
            in_fn: false,
            in_gen: false,
            in_async: false,
            in_loop: false,
            loops: 0,
        }
    }

    /// A whole program.
    pub fn program(mut self) -> String {
        self.out.push_str(
            "var a = 1, b = 'b', c = [1, 2, 3], o = { k: 1, s: 'v', n: null, arr: [1, [2]] }, s = 'str', \
             n = 42, arr = [0, 1, 'two', null, undefined, { x: 1 }], m = new Map([[1, 2]]), re = /a(b)?/g, p = Promise.resolve(1), x;\n\
             function f(u, v) { return u; }\nfunction* g() { yield 1; yield 2; return 3; }\n",
        );
        let n = self.rng.range(3, 25);
        for _ in 0..n {
            self.statement();
            self.out.push('\n');
        }
        self.out
    }

    fn deep(&self) -> bool {
        self.depth > 6
    }

    fn var(&mut self) -> &'static str {
        self.rng.pick(VARS)
    }

    fn block(&mut self, max: usize) {
        self.out.push_str("{ ");
        let n = self.rng.range(0, max);
        for _ in 0..n {
            self.statement();
            self.out.push(' ');
        }
        self.out.push('}');
    }

    fn statement(&mut self) {
        self.depth += 1;
        if self.deep() {
            self.expr();
            self.out.push(';');
            self.depth -= 1;
            return;
        }
        match self.rng.below(24) {
            0..=4 => {
                self.expr();
                self.out.push(';');
            }
            5 => {
                let kw = *self.rng.pick(&["var", "let", "const"]);
                let v = self.var();
                self.out.push_str(&format!("{{ {kw} {v} = "));
                self.expr();
                self.out.push_str("; ");
                self.statement();
                self.out.push_str(" }");
            }
            6 => {
                self.out.push_str("if (");
                self.expr();
                self.out.push_str(") ");
                self.block(3);
                if self.rng.chance(1, 2) {
                    self.out.push_str(" else ");
                    self.block(3);
                }
            }
            7 if self.loops < 3 => {
                self.loops += 1;
                let i = format!("i{}", self.depth);
                let k = self.rng.range(0, 20);
                self.out
                    .push_str(&format!("for (let {i} = 0; {i} < {k}; {i}++) "));
                self.loop_body();
                self.loops -= 1;
            }
            8 if self.loops < 3 => {
                self.loops += 1;
                let v = self.var();
                let kind = *self.rng.pick(&["of", "in"]);
                self.out
                    .push_str(&format!("for (const k{} {kind} ", self.depth));
                let it = *self.rng.pick(&[
                    "arr",
                    "s",
                    "o",
                    "m",
                    "g()",
                    "c",
                    "[...s]",
                    "Object.entries(o)",
                ]);
                self.out.push_str(it);
                self.out.push_str(") ");
                let _ = v;
                self.loop_body();
                self.loops -= 1;
            }
            9 if self.loops < 3 => {
                self.loops += 1;
                let w = format!("w{}", self.depth);
                let k = self.rng.range(0, 10);
                if self.rng.chance(1, 2) {
                    self.out
                        .push_str(&format!("{{ let {w} = 0; while ({w}++ < {k}) "));
                    self.loop_body();
                    self.out.push_str(" }");
                } else {
                    self.out.push_str(&format!("{{ let {w} = 0; do "));
                    self.loop_body();
                    self.out.push_str(&format!(" while ({w}++ < {k}); }}"));
                }
                self.loops -= 1;
            }
            10 => {
                self.out.push_str("try ");
                self.block(4);
                if self.rng.chance(3, 4) {
                    self.out.push_str(if self.rng.chance(1, 2) {
                        " catch (e) "
                    } else {
                        " catch "
                    });
                    self.block(2);
                    if self.rng.chance(1, 4) {
                        self.out.push_str(" finally ");
                        self.block(2);
                    }
                } else {
                    self.out.push_str(" finally ");
                    self.block(2);
                }
            }
            11 => self.function_decl(),
            12 => self.class_decl(),
            13 => {
                self.out.push_str("switch (");
                self.expr();
                self.out.push_str(") { ");
                for _ in 0..self.rng.range(0, 4) {
                    self.out.push_str("case ");
                    self.primary();
                    self.out.push_str(": ");
                    self.statement();
                    if self.rng.chance(1, 2) {
                        self.out.push_str(" break;");
                    }
                    self.out.push(' ');
                }
                if self.rng.chance(1, 2) {
                    self.out.push_str("default: ");
                    self.statement();
                }
                self.out.push_str(" }");
            }
            14 if self.in_fn => {
                self.out.push_str("return ");
                self.expr();
                self.out.push(';');
            }
            15 if self.in_loop => {
                self.out.push_str(self.rng.pick(&["break;", "continue;"]));
            }
            16 => {
                self.out.push_str("throw ");
                self.expr();
                self.out.push(';');
            }
            17 => {
                // destructuring
                let v = self.var();
                let pat = *self.rng.pick(&[
                    "[q1, q2 = 5, ...q3]",
                    "{ k: q1, s = 2, ...q3 }",
                    "[, q1, [q2]]",
                    "{ arr: [q1, { x: q2 } = {}] = [] }",
                    "{ [s]: q1 }",
                ]);
                self.out.push_str(&format!(
                    "try {{ let {pat} = {v}; {v} = [q1]; }} catch (e) {{}}"
                ));
            }
            18 => {
                // a labeled loop with break and continue by label
                let k = self.rng.range(1, 5);
                self.out.push_str(&format!(
                    "lbl{d}: for (let j{d} = 0; j{d} < {k}; j{d}++) {{ for (;;) {{ if (j{d} & 1) continue lbl{d}; break lbl{d}; }} }}",
                    d = self.depth
                ));
            }
            19 => {
                self.out.push_str("(async () => { ");
                let save = (self.in_async, self.in_fn, self.in_loop, self.in_gen);
                self.in_async = true;
                self.in_fn = true;
                self.in_loop = false;
                self.in_gen = false;
                self.statement();
                self.out.push_str(" await ");
                self.expr();
                self.out.push_str("; ");
                self.statement();
                (self.in_async, self.in_fn, self.in_loop, self.in_gen) = save;
                self.out.push_str(" })().catch(() => {});");
            }
            20 => {
                let v = self.var();
                let op = *self.rng.pick(ASSIGN_OPS);
                self.out.push_str(&format!("{v} {op} "));
                self.expr();
                self.out.push(';');
            }
            21 => {
                self.out.push_str("try { ");
                self.statement();
                self.out.push_str(" } catch (e) { x = e; }");
            }
            _ => {
                self.block(3);
            }
        }
        self.depth -= 1;
    }

    fn loop_body(&mut self) {
        let save = self.in_loop;
        self.in_loop = true;
        self.block(3);
        self.in_loop = save;
    }

    fn params(&mut self) {
        let p = *self.rng.pick(&[
            "",
            "u",
            "u, v",
            "u = 1, v = u",
            "...rest",
            "{ k } = {}",
            "[u, v] = []",
            "u, u2, u3",
        ]);
        self.out.push_str(p);
    }

    fn function_body(&mut self, generator: bool, is_async: bool) {
        let save = (
            self.in_fn,
            self.in_gen,
            self.in_async,
            self.in_loop,
            self.loops,
        );
        self.in_fn = true;
        self.in_gen = generator;
        self.in_async = is_async;
        self.in_loop = false;
        self.loops = 0;
        self.block(4);
        (
            self.in_fn,
            self.in_gen,
            self.in_async,
            self.in_loop,
            self.loops,
        ) = save;
    }

    fn function_decl(&mut self) {
        let is_async = self.rng.chance(1, 4);
        let generator = self.rng.chance(1, 4);
        let name = *self.rng.pick(&["f", "h", "k", "fn1"]);
        self.out.push_str(&format!(
            "{}function{} {name}(",
            if is_async { "async " } else { "" },
            if generator { "*" } else { "" }
        ));
        self.params();
        self.out.push_str(") ");
        self.function_body(generator, is_async);
    }

    fn class_decl(&mut self) {
        // in a block of its own: a class can't be declared twice in one scope
        self.out.push_str("{ ");
        let name = *self.rng.pick(&["C", "D", "E2"]);
        self.out.push_str(&format!("class {name}"));
        let derived = self.rng.chance(1, 2);
        let mut has_constructor = false;
        let mut has_private = false;
        if derived {
            self.out.push_str(self.rng.pick(&[
                " extends Array",
                " extends Error",
                " extends Object",
                " extends (class {})",
                " extends null",
                " extends Map",
            ]));
        }
        self.out.push_str(" { ");
        for _ in 0..self.rng.range(0, 5) {
            match self.rng.below(8) {
                // one constructor; super() only in a derived class
                0 if !has_constructor => {
                    has_constructor = true;
                    self.out.push_str("constructor(...args) { ");
                    if derived {
                        self.out.push_str("try { super(...args); } catch (e) {} ");
                    }
                    self.out.push_str("this.q = ");
                    self.expr();
                    self.out.push_str("; } ");
                }
                1 => {
                    self.out.push_str("static s = ");
                    self.expr();
                    self.out.push_str("; ");
                }
                2 if !has_private => {
                    has_private = true;
                    self.out.push_str("#p = ");
                    self.expr();
                    self.out.push_str("; getP() { return this.#p; } ");
                }
                3 => {
                    self.out.push_str("get v() ");
                    self.function_body(false, false);
                    self.out.push_str(" set v(z) { this.z = z; } ");
                }
                4 => {
                    // a static block is its own function body
                    self.out.push_str("static { ");
                    let save = (self.in_fn, self.in_loop, self.in_gen, self.in_async);
                    (self.in_fn, self.in_loop, self.in_gen, self.in_async) =
                        (false, false, false, false);
                    self.statement();
                    (self.in_fn, self.in_loop, self.in_gen, self.in_async) = save;
                    self.out.push_str(" } ");
                }
                5 => {
                    self.out.push_str("*[Symbol.iterator]() { yield 1; } ");
                }
                _ => {
                    self.out.push_str("m(u) ");
                    self.function_body(false, false);
                    self.out.push(' ');
                }
            }
        }
        self.out.push_str("} ");
        if self.rng.chance(2, 3) {
            self.out.push_str(&format!("try {{ x = new {name}(1, 2); x.m && x.m(1); x.v = x.v; String(x); }} catch (e) {{}}"));
        }
        self.out.push('}');
    }

    pub fn expr(&mut self) {
        self.depth += 1;
        if self.deep() {
            self.primary();
            self.depth -= 1;
            return;
        }
        match self.rng.below(20) {
            0..=3 => self.primary(),
            4..=6 => {
                self.out.push('(');
                self.expr();
                let op = *self.rng.pick(BIN_OPS);
                self.out.push_str(&format!(" {op} "));
                self.expr();
                self.out.push(')');
            }
            7 => {
                // parenthesized whole: `-x ** y` is not JavaScript
                let op = *self.rng.pick(UN_OPS);
                self.out.push('(');
                self.out.push_str(op);
                self.out.push('(');
                self.expr();
                self.out.push(')');
                self.out.push(')');
            }
            8 => {
                self.out.push('(');
                self.expr();
                self.out.push_str(" ? ");
                self.expr();
                self.out.push_str(" : ");
                self.expr();
                self.out.push(')');
            }
            9 => self.call_template(GLOBAL_CALLS),
            10 => {
                self.out.push('(');
                self.primary();
                self.out.push_str(").");
                self.method(METHODS_STR);
            }
            11 => {
                // parenthesized whole: `length = n` is an assignment
                self.out.push_str("((");
                if self.rng.chance(1, 2) {
                    self.out.push_str(self.rng.pick(&[
                        "arr",
                        "c",
                        "[]",
                        "[1, , 3]",
                        "new Array(5)",
                        "Array.from({ length: 3 })",
                    ]));
                } else {
                    self.array();
                }
                self.out.push_str(").");
                self.method(METHODS_ARR);
                self.out.push(')');
            }
            12 => {
                // functions as values
                match self.rng.below(4) {
                    0 => {
                        // parenthesized: an arrow is not an operand
                        self.out.push_str("((");
                        self.params();
                        self.out.push_str(") => ");
                        self.expr();
                        self.out.push(')');
                    }
                    1 => {
                        self.out.push_str("(function (");
                        self.params();
                        self.out.push_str(") ");
                        self.function_body(false, false);
                        self.out.push(')');
                    }
                    2 => {
                        self.out.push_str("(function* () ");
                        self.function_body(true, false);
                        self.out.push_str(")().next()");
                    }
                    _ => {
                        self.out.push_str("(async function () ");
                        self.function_body(false, true);
                        self.out.push_str(")()");
                    }
                }
            }
            13 => {
                // calls and member access
                let callee = *self.rng.pick(&["f", "g", "o.k", "s", "arr", "m"]);
                match self.rng.below(5) {
                    0 => {
                        self.out.push_str(&format!("{callee}("));
                        self.args();
                        self.out.push(')');
                    }
                    1 => {
                        self.out.push_str(&format!("{callee}?.("));
                        self.args();
                        self.out.push(')');
                    }
                    2 => {
                        self.out.push_str(&format!("{callee}?.["));
                        self.expr();
                        self.out.push(']');
                    }
                    3 => {
                        self.out.push_str(&format!("{callee}["));
                        self.expr();
                        self.out.push(']');
                    }
                    _ => {
                        self.out.push_str("new ");
                        self.out.push_str(self.rng.pick(&[
                            "f", "Object", "Array", "Map", "Set", "Date", "Error", "Promise",
                            "RegExp", "Boolean", "Number", "String",
                        ]));
                        self.out.push('(');
                        self.args();
                        self.out.push(')');
                    }
                }
            }
            14 => {
                let v = self.var();
                let op = *self.rng.pick(ASSIGN_OPS);
                self.out.push_str(&format!("({v} {op} "));
                self.expr();
                self.out.push(')');
            }
            15 => {
                // one update operator: `++a++` is not JavaScript
                let v = self.var();
                if self.rng.chance(1, 2) {
                    self.out.push_str(self.rng.pick(&["++", "--"]));
                    self.out.push_str(v);
                    self.out
                        .push_str(self.rng.pick(&["", ".length", ".k", "[0]"]));
                } else {
                    self.out.push_str(v);
                    self.out
                        .push_str(self.rng.pick(&["", ".length", ".k", "[0]"]));
                    self.out.push_str(self.rng.pick(&["++", "--"]));
                }
            }
            16 if self.in_gen => {
                self.out.push_str(self.rng.pick(&["(yield ", "(yield* "]));
                if self.out.ends_with("yield* ") {
                    self.out.push_str("[1, 2])");
                } else {
                    self.expr();
                    self.out.push(')');
                }
            }
            17 if self.in_async => {
                self.out.push_str("(await ");
                self.expr();
                self.out.push(')');
            }
            18 if self.dom => self.call_template(DOM_EXPR),
            _ => {
                // a template literal, sometimes tagged
                if self.rng.chance(1, 3) {
                    self.out.push_str("((t, ...v) => t.raw.join('|') + v)");
                }
                self.out.push_str("`a${");
                self.expr();
                self.out.push_str("}\\n${");
                self.expr();
                self.out.push_str("}`");
            }
        }
        self.depth -= 1;
    }

    fn args(&mut self) {
        for i in 0..self.rng.range(0, 3) {
            if i > 0 {
                self.out.push_str(", ");
            }
            if self.rng.chance(1, 6) {
                self.out.push_str("...");
                self.out.push_str(self.rng.pick(&["arr", "s", "[]", "c"]));
            } else {
                self.expr();
            }
        }
    }

    fn method(&mut self, list: &[&str]) {
        let m = *self.rng.pick(list);
        self.fill(m);
    }

    fn call_template(&mut self, list: &[&str]) {
        let t = *self.rng.pick(list);
        self.fill(t);
    }

    /// Write `t`, replacing E (an expression), N (a number), S (a string),
    /// R (a regex), RG (a global regex), SMALL, RADIX, TAG, SEL, HTML and
    /// CSS.
    fn fill(&mut self, t: &str) {
        let b = t.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let rest = &t[i..];
            let word = |w: &str| {
                rest.starts_with(w)
                    && !rest[w.len()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric())
                    && (i == 0 || !(b[i - 1] as char).is_ascii_alphanumeric())
            };
            if word("SMALL") {
                let n = self.rng.range(0, 30).to_string();
                self.out.push_str(&n);
                i += 5;
            } else if word("RADIX") {
                let n = self.rng.range(2, 36).to_string();
                self.out.push_str(&n);
                i += 5;
            } else if word("HTML") {
                let h = crate::gen::html::fragment(self.rng, 2);
                self.out.push_str(&js_string(&h));
                i += 4;
            } else if word("CSS") {
                let c = crate::gen::css::declarations(self.rng);
                self.out.push_str(&js_string(&c));
                i += 3;
            } else if word("TAG") {
                let tag = *self.rng.pick(TAGS);
                self.out.push_str(tag);
                i += 3;
            } else if word("SEL") {
                let s = *self.rng.pick(SELECTORS);
                self.out.push_str(s);
                i += 3;
            } else if word("RG") {
                let r = *self.rng.pick(REGEX);
                self.out.push_str(r);
                if !r.ends_with('g') && !r.ends_with('y') {
                    self.out.push('g');
                }
                i += 2;
            } else if word("E") {
                self.expr();
                i += 1;
            } else if word("N") {
                let n = *self.rng.pick(NUMBERS);
                self.out.push_str(n);
                i += 1;
            } else if word("S") {
                self.string();
                i += 1;
            } else if word("R") {
                let r = *self.rng.pick(REGEX);
                self.out.push_str(r);
                i += 1;
            } else {
                let c = rest.chars().next().unwrap();
                self.out.push(c);
                i += c.len_utf8();
            }
        }
    }

    fn string(&mut self) {
        let s = *self.rng.pick(STRINGS);
        self.out.push_str(s);
    }

    fn array(&mut self) {
        self.out.push('[');
        for i in 0..self.rng.range(0, 4) {
            if i > 0 {
                self.out.push_str(", ");
            }
            if self.rng.chance(1, 8) {
                continue; // a hole
            }
            self.expr();
        }
        self.out.push(']');
    }

    fn primary(&mut self) {
        match self.rng.below(16) {
            0..=2 => {
                let n = *self.rng.pick(NUMBERS);
                self.out.push_str(n);
            }
            3..=4 => self.string(),
            5..=7 => {
                let v = self.var();
                self.out.push_str(v);
            }
            8 => {
                let v = *self.rng.pick(&[
                    "true",
                    "false",
                    "null",
                    "undefined",
                    "this",
                    "NaN",
                    "globalThis",
                    "x",
                    "Symbol()",
                    "10n",
                ]);
                self.out.push_str(v);
            }
            9 => self.array(),
            10 => {
                self.out.push_str("({ ");
                let mut has_proto = false;
                for _ in 0..self.rng.range(0, 4) {
                    match self.rng.below(7) {
                        0 => {
                            self.out.push_str("k: ");
                            self.expr();
                        }
                        1 => {
                            self.out.push('[');
                            self.expr();
                            self.out.push_str("]: ");
                            self.expr();
                        }
                        2 => {
                            self.out.push_str("...");
                            self.out.push_str(self.rng.pick(&["o", "arr", "s", "null"]));
                        }
                        3 => self.out.push_str("get g2() { return 1; }"),
                        4 if !has_proto => {
                            has_proto = true;
                            self.out.push_str("__proto__: arr");
                        }
                        5 => self.out.push_str("m2() { return super.toString; }"),
                        _ => self.out.push('s'),
                    }
                    self.out.push_str(", ");
                }
                self.out.push_str("})");
            }
            11 => {
                let r = *self.rng.pick(REGEX);
                self.out.push_str(r);
            }
            12 => {
                self.out.push('(');
                let v = self.var();
                self.out.push_str(v);
                self.out.push('.');
                self.out.push_str(self.rng.pick(METHODS_ANY));
                self.out.push(')');
            }
            _ => {
                let v = *self.rng.pick(&[
                    "o.k",
                    "o.arr[1][0]",
                    "c[0]",
                    "arr[5].x",
                    "s[0]",
                    "s.length",
                    "m.size",
                    "o?.n?.z",
                    "c.at(-1)",
                ]);
                self.out.push_str(v);
            }
        }
    }
}

/// `s` as a JavaScript string literal (JSON is a subset of JavaScript).
pub fn js_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '<' => out.push_str("\\u003c"), // never `</script>` inside a page
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A program, as text.
pub fn program(rng: &mut Rng, dom: bool) -> String {
    Js::new(rng, dom).program()
}
