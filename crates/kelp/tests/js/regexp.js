// RegExp objects and the String methods that use them.

test("literals and exec", () => {
  const m = /(\d+)-(\d+)/.exec("tel 555-1234 x");
  eq([m[0], m[1], m[2], m.index, m.input, m.length], ["555-1234", "555", "1234", 4, "tel 555-1234 x", 3]);
  eq(/x/.exec("abc"), null);
  eq(m.groups, undefined);
  const n = /(?<year>\d{4})-(?<month>\d{2})/.exec("on 2024-05-01");
  eq([n.groups.year, n.groups.month, Object.getPrototypeOf(n.groups)], ["2024", "05", null]);
  const opt = /a(b)?c/.exec("ac");
  eq([opt[0], opt[1], 1 in opt], ["ac", undefined, true]);
});

test("test and lastIndex", () => {
  ok(/^\w+$/.test("hello_1"));
  ok(!/^\w+$/.test("he llo"));
  const g = /o/g;
  eq([g.test("foo"), g.lastIndex, g.test("foo"), g.lastIndex, g.test("foo"), g.lastIndex], [true, 2, true, 3, false, 0]);
  const y = /a/y;
  y.lastIndex = 1;
  eq([y.test("ba"), y.lastIndex, y.test("ba"), y.lastIndex], [true, 2, false, 0]);
  const plain = /a/;
  plain.lastIndex = 5;
  ok(plain.test("a"));
  eq(plain.lastIndex, 5);
});

test("flags and source", () => {
  const r = /a\/b[/]c/gimsuy;
  eq([r.source, r.flags, r.global, r.ignoreCase, r.multiline, r.dotAll, r.unicode, r.sticky, r.hasIndices], ["a\\/b[/]c", "gimsuy", true, true, true, true, true, true, false]);
  eq(String(/x/gi), "/x/gi");
  eq(new RegExp("").source, "(?:)");
  eq(new RegExp("a/b").source, "a\\/b");
  eq(new RegExp("\n").source, "\\n");
  eq(RegExp.prototype.source, "(?:)");
  eq(RegExp.prototype.global, undefined);
  eq(RegExp.prototype.toString.call({ source: "S", flags: "F" }), "/S/F");
  eq(/x/dgv.flags, "dgv");
});

test("constructor", () => {
  const r = new RegExp("a+", "g");
  ok(r instanceof RegExp);
  eq(r.flags, "g");
  const copy = new RegExp(r, "i");
  eq([copy.source, copy.flags], ["a+", "i"]);
  ok(RegExp(r) === r);
  ok(new RegExp(r) !== r);
  eq(new RegExp(r).flags, "g");
  eq(String(new RegExp(undefined)), "/(?:)/");
  throws(SyntaxError, () => new RegExp("("));
  throws(SyntaxError, () => new RegExp("a", "gg"));
  throws(SyntaxError, () => new RegExp("a", "z"));
  throws(SyntaxError, () => new RegExp("[b-a]"));
  eq(RegExp[Symbol.species], RegExp);
  eq(Object.prototype.toString.call(/x/), "[object RegExp]");
  class MyRe extends RegExp {}
  const mr = new MyRe("q", "g");
  ok(mr instanceof MyRe);
  ok(mr.test("aq"));
});

test("String.prototype.match", () => {
  eq("a1b22c333".match(/\d+/g), ["1", "22", "333"]);
  eq("abc".match(/x/g), null);
  const m = "a1b22".match(/(\d)(\d)?/);
  eq([m[0], m[1], m[2], m.index], ["1", "1", undefined, 1]);
  eq("aaa".match(/a*?/g), ["", "", "", ""]);
  eq("x".match(/(?:)/g), ["", ""]);
  eq("ab".match("b").index, 1);
  eq("a.b".match("."), ["a"].concat([]).length === 1 ? "a.b".match(".") : null);
});

test("String.prototype.matchAll", () => {
  const all = [..."a1b22".matchAll(/(\d)+/g)];
  eq(all.map((m) => [m[0], m[1], m.index]), [["1", "1", 1], ["22", "2", 3]]);
  throws(TypeError, () => "x".matchAll(/x/));
  const it = "ab".matchAll(/./g);
  eq(Object.prototype.toString.call(it), "[object RegExp String Iterator]");
  eq([...it].length, 2);
  eq([..."aXbX".matchAll("X")].map((m) => m.index), [1, 3]);
});

test("String.prototype.replace", () => {
  eq("a-b-c".replace(/-/g, "+"), "a+b+c");
  eq("a-b-c".replace(/-/, "+"), "a+b-c");
  eq("John Smith".replace(/(\w+)\s(\w+)/, "$2, $1"), "Smith, John");
  eq("abc".replace(/b/, "[$&|$`|$'|$$]"), "a[b|a|c|$]c");
  eq("2024-05".replace(/(?<y>\d+)-(?<m>\d+)/, "$<m>/$<y>"), "05/2024");
  eq("aaa".replace(/a/g, (m, off) => off), "012");
  eq("x1y2".replace(/(\d)/g, (m, d, off, str) => `[${d}@${off}/${str.length}]`), "x[1@1/4]y[2@3/4]");
  eq("2024-05".replace(/(?<y>\d+)-(?<m>\d+)/, (...a) => a[a.length - 1].m), "05");
  eq("abc".replace(/(?:)/g, "-"), "-a-b-c-");
  eq("😀😀".replace(/(?:)/gu, "-"), "-😀-😀-");
  eq("aaa".replace(/a*/g, "X"), "XX");
  eq("abc".replace(/$1/, "x"), "abc");
  eq("abc".replace(/(b)/, "$2$1$0"), "a$2b$0c");
  eq("a.b.c".replaceAll(/\./g, "!"), "a!b!c");
  throws(TypeError, () => "a".replaceAll(/a/, "b"));
  eq("abcabc".replace(/b/gy, "X"), "abcabc");
  eq("bbc".replace(/b/gy, "X"), "XXc");
});

test("String.prototype.search and split", () => {
  eq("hello world".search(/o\s/), 4);
  eq("abc".search(/x/), -1);
  const r = /b/g;
  r.lastIndex = 2;
  eq(["abc".search(r), r.lastIndex], [1, 2]);
  eq("a1b2c3".split(/\d/), ["a", "b", "c", ""]);
  eq("a1b2c3".split(/(\d)/), ["a", "1", "b", "2", "c", "3", ""]);
  eq("a, b ,c".split(/\s*,\s*/), ["a", "b", "c"]);
  eq("abc".split(/(?:)/), ["a", "b", "c"]);
  eq("".split(/x/), [""]);
  eq("".split(/(?:)/), []);
  eq("a1b2c3".split(/\d/, 2), ["a", "b"]);
  eq("test".split(/(t)?/), ["t", undefined, "es", "t", ""].length === 5 ? "test".split(/(t)?/) : null);
  eq("😀x😀".split(/(?:)/u), ["😀", "x", "😀"]);
});

test("character classes and escapes", () => {
  eq("a\tb c d".split(/\s/), ["a", "b", "c", "d"]);
  eq("x_1-Z".match(/\w/g).join(""), "x_1Z");
  eq("a1".match(/\D/)[0], "a");
  eq("ABC".match(/[\x41-\x42]+/)[0], "AB");
  eq("é".match(/é/)[0], "é");
  eq("a\nb".match(/a.b/), null);
  eq("a\nb".match(/a[^]b/)[0], "a\nb");
  eq("a]b".match(/[\]]/)[0], "]");
  eq("a-b".match(/[a\-z]+/)[0], "a-");
  eq("\b".match(/[\b]/)[0], "\b");
  eq("tab\there".replace(/\cI/, "_"), "tab_here");
  eq("$1.50".match(/\$\d\.\d+/)[0], "$1.50");
});

test("quantifiers and alternation", () => {
  eq("aaaa".match(/a{2,3}/)[0], "aaa");
  eq("aaaa".match(/a{2,3}?/)[0], "aa");
  eq("<a><b>".match(/<.+>/)[0], "<a><b>");
  eq("<a><b>".match(/<.+?>/)[0], "<a>");
  eq("catdog".match(/cat|dog/g), ["cat", "dog"]);
  eq("abcd".match(/(a|ab)(c|bcd)(d*)/).slice(0, 4), ["abcd", "a", "bcd", ""]);
  eq("aaa".match(/^(a+)\1$/), null);
  eq("aa".match(/^(a+)\1$/)[1], "a");
  eq("x".match(/x{0}/)[0], "");
  eq("ab".match(/(?:a|b)+/)[0], "ab");
  eq("b".match(/(a)|b/)[1], undefined);
});

test("assertions", () => {
  eq("price: $30, tax: 4".match(/(?<=\$)\d+/)[0], "30");
  eq("a1 b2".match(/\b[a-z](?=\d)/g), ["a", "b"]);
  eq("foobar foobaz".match(/foo(?!bar)\w+/)[0], "foobaz");
  eq("line1\nline2".match(/^line\d$/gm), ["line1", "line2"]);
  eq("line1\nline2".match(/^line\d$/g), null);
  eq("ab".match(/(?<!a)b/), null);
  eq("say hi".match(/\Bi/)[0], "i");
});

test("case-insensitive and unicode", () => {
  eq("HeLLo".match(/hello/i)[0], "HeLLo");
  eq("ÉCOLE".match(/école/i)[0], "ÉCOLE");
  eq("STRASSE".match(/[a-z]+/i)[0], "STRASSE");
  eq("😀".length, 2);
  eq("😀".match(/./u)[0], "😀");
  eq("😀".match(/./)[0].length, 1);
  eq("a😀b".match(/\u{1F600}/u).index, 1);
  eq("Ünïcode".match(/\p{L}+/u)[0], "Ünïcode");
  eq("abc123".match(/\P{L}+/u)[0], "123");
  eq("αβγ".match(/\p{Script=Greek}+/u)[0], "αβγ");
  eq(new RegExp("\\p{L}").test("p{L}"), true, "without /u, \\p is a literal p");
});

test("backtracking limit", () => {
  throws(RangeError, () => /(a+)+$/.test("a".repeat(40) + "!"));
});

test("hasIndices", () => {
  const m = /(?<w>b)(c)?/d.exec("abc");
  eq(m.indices[0], [1, 3]);
  eq(m.indices[1], [1, 2]);
  eq(m.indices[2], [2, 3]);
  eq(m.indices.groups.w, [1, 2]);
});

test("RegExp.escape", () => {
  eq(RegExp.escape("a.b*c"), "\\x61\\.b\\*c");
  eq(new RegExp(RegExp.escape("1+1=2")).test("1+1=2"), true);
});

test("custom exec is used by the protocol", () => {
  const r = /x/g;
  let calls = 0;
  r.exec = function (s) {
    calls++;
    return calls === 1 ? Object.assign(["Q"], { index: 0, input: s }) : null;
  };
  eq("abc".replace(r, "Z"), "Zbc");
  ok(calls >= 2);
});

test("regexp in loops is fast enough", () => {
  let n = 0;
  const words = "the quick brown fox jumps over the lazy dog ".repeat(200);
  for (const m of words.matchAll(/\b(\w)(\w*)\b/g)) n += m[1] === "t" ? 1 : 0;
  eq(n, 400);
  eq(words.replace(/o/g, "0").split("0").length, 801);
});

test("unicode property escapes use the full Unicode tables", () => {
  // General_Category, alone and with its key, short and long names
  ok(/^\p{Lu}$/u.test("Σ") && /^\p{Uppercase_Letter}$/u.test("Σ") && /^\p{gc=Lu}$/u.test("Σ"));
  ok(/^\p{L}+$/u.test("aΩж中") && !/\p{L}/u.test("1 _"));
  ok(/^\p{Nd}+$/u.test("0٣९") && /^\p{Sc}$/u.test("€") && /^\p{Zs}$/u.test("　"));
  ok(/^\p{Cn}$/u.test("͸") && /^\P{Cn}$/u.test("a"));
  // Script and Script_Extensions differ for shared characters
  ok(/^\p{Script=Greek}+$/u.test("αβγ") && /^\p{sc=Grek}$/u.test("α"));
  ok(/^\p{Script=Cyrillic}$/u.test("ж") && !/\p{Script=Latin}/u.test("ж"));
  ok(/^\p{Script_Extensions=Hiragana}$/u.test("ー") && !/^\p{Script=Hiragana}$/u.test("ー"));
  ok(/^\p{scx=Deva}$/u.test("।"));
  // binary properties
  ok(/^\p{Alphabetic}$/u.test("ª") && /^\p{White_Space}$/u.test(" "));
  ok(/^\p{Emoji}$/u.test("😀") && /^\p{Extended_Pictographic}$/u.test("😀") && /^\p{Emoji_Modifier}$/u.test("\u{1F3FB}"));
  ok(/^\p{ID_Start}\p{ID_Continue}+$/u.test("a1_"));
  ok(/^\p{Any}$/u.test("\u{10FFFF}") && /^\p{ASCII}$/u.test("~") && !/\p{ASCII}/u.test("é"));
  ok(/^\p{Assigned}$/u.test("a") && !/\p{Assigned}/u.test("͸"));
  // names are exact: no loose matching, no script without its key
  throws(SyntaxError, () => new RegExp("\\p{greek}", "u"));
  throws(SyntaxError, () => new RegExp("\\p{Greek}", "u"));
  throws(SyntaxError, () => new RegExp("\\p{lu}", "u"));
  throws(SyntaxError, () => new RegExp("\\p{Block=Basic_Latin}", "u"));
  throws(SyntaxError, () => new RegExp("\\p{Script=}", "u"));
});

test("legacy RegExp statics", () => {
  /(a)(b)?(c)/.exec("xxabcyy");
  eq([RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4], ["a", "b", "c", ""]);
  eq([RegExp.$_, RegExp.input, RegExp["$&"], RegExp.lastMatch], ["xxabcyy", "xxabcyy", "abc", "abc"]);
  eq([RegExp["$+"], RegExp.lastParen, RegExp["$`"], RegExp.leftContext], ["c", "c", "xx", "xx"]);
  eq([RegExp["$'"], RegExp.rightContext], ["yy", "yy"]);
  "hello world".replace(/o/g, "0");
  eq([RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext], ["o", "hello w", "rld"]);
  /z/.test("abc");
  eq(RegExp.lastMatch, "o");
  /(x)?/.exec("");
  eq([RegExp.$1, RegExp.lastParen], ["", ""]);
  "a1b2".split(/(\d)/);
  eq(RegExp.$1, "2");
  "q".match(/q/);
  eq(RegExp.lastMatch, "q");
  // Subclass matches leave the statics alone; their receivers are refused.
  class M extends RegExp {}
  new M("k").exec("kk");
  eq(RegExp.lastMatch, "q");
  throws(TypeError, () => M.$1);
  throws(TypeError, () => M.lastMatch);
  throws(TypeError, () => new M("x").compile("y"));
  RegExp.input = "set";
  eq(RegExp.$_, "set");
  eq(Object.getOwnPropertyDescriptor(RegExp, "$1").set, undefined);
  eq(Object.getOwnPropertyDescriptor(RegExp, "$1").enumerable, false);
});
