const nf = (o, x) => new Intl.NumberFormat("en-US", o).format(x);

test("NumberFormat", () => {
  eq(nf({}, 1234567.891), "1,234,567.891");
  eq(nf({}, 1.0005), "1.001");
  eq(nf({}, -0.5), "-0.5");
  eq(nf({}, 12345678901234567890n), "12,345,678,901,234,567,890");
  eq(nf({ maximumFractionDigits: 0 }, 2.5), "3");
  eq(nf({ minimumFractionDigits: 2 }, 5), "5.00");
  eq(nf({ maximumSignificantDigits: 3 }, 123456), "123,000");
  eq(nf({ minimumIntegerDigits: 2 }, 7), "07");
  eq(nf({ useGrouping: false }, 10000), "10000");
  eq(nf({ style: "percent" }, 0.256), "26%");
  eq(nf({ style: "currency", currency: "USD" }, -1234.5), "-$1,234.50");
  eq(nf({ style: "currency", currency: "JPY" }, 1234.5), "¥1,235");
  eq(nf({ style: "currency", currency: "eur", currencyDisplay: "name" }, 2), "2.00 euros");
  eq(nf({ style: "currency", currency: "CHF" }, 3), "CHF\u00a03.00");
  eq(nf({ style: "currency", currency: "USD", currencySign: "accounting" }, -1), "($1.00)");
  eq(nf({ style: "unit", unit: "kilobyte" }, 5), "5 kB");
  eq(nf({ style: "unit", unit: "day", unitDisplay: "long" }, 2), "2 days");
  eq(nf({ style: "unit", unit: "mile-per-hour", unitDisplay: "narrow" }, 5), "5mph");
  eq(nf({ style: "unit", unit: "celsius" }, 21), "21°C");
  eq(nf({ signDisplay: "exceptZero" }, 1), "+1");
  const compact = { notation: "compact" };
  eq([1, 999, 1000, 1234, 12345, 999999, 1.5e9, 0.00123].map((x) => nf(compact, x)),
    ["1", "999", "1K", "1.2K", "12K", "1M", "1.5B", "0.0012"]);
  eq(nf({ notation: "compact", compactDisplay: "long" }, 2.5e6), "2.5 million");
  eq(nf({ notation: "scientific" }, 123456), "1.235E5");
  eq(nf({ notation: "engineering" }, 0.00012), "120E-6");
  eq([NaN, -Infinity].map((x) => nf({}, x)), ["NaN", "-∞"]);
  eq(new Intl.NumberFormat().formatToParts(-1234.5).map((p) => p.type),
    ["minusSign", "integer", "group", "integer", "decimal", "fraction"]);
  eq(Intl.NumberFormat("de-DE").resolvedOptions().locale, "en-US");
  eq([1, 2].map(new Intl.NumberFormat().format), ["1", "2"]);
  throws(TypeError, () => new Intl.NumberFormat("en", { style: "currency" }));
  throws(RangeError, () => new Intl.NumberFormat("en", { style: "unit", unit: "parsec" }));
});

const at = new Date(Date.UTC(2024, 0, 5, 14, 3, 9, 45));
const df = (o) => new Intl.DateTimeFormat("en-US", o).format(at);

test("DateTimeFormat", () => {
  eq(df(), "1/5/2024");
  eq(df({ year: "numeric", month: "long", day: "numeric" }), "January 5, 2024");
  eq(df({ weekday: "short", month: "short", day: "numeric" }), "Fri, Jan 5");
  eq(df({ month: "2-digit", day: "2-digit", year: "numeric" }), "01/05/2024");
  eq(df({ month: "long", year: "numeric" }), "January 2024");
  eq(df({ hour: "2-digit", minute: "2-digit" }), "02:03 PM");
  eq(df({ hour: "numeric", hour12: false }), "14");
  eq(df({ dateStyle: "full", timeStyle: "short" }), "Friday, January 5, 2024 at 2:03 PM");
  eq(df({ dateStyle: "short", timeStyle: "medium" }), "1/5/24, 2:03:09 PM");
  eq(df({ timeStyle: "full", timeZone: "UTC" }), "2:03:09 PM Coordinated Universal Time");
  eq(df({ hour: "numeric", timeZone: "+05:30", timeZoneName: "short" }), "7 PM GMT+5:30");
  eq(df({ minute: "2-digit", second: "2-digit", fractionalSecondDigits: 2 }), "03:09.04");
  eq(new Intl.DateTimeFormat().resolvedOptions().timeZone, "UTC");
  eq(Intl.DateTimeFormat("en", { timeZone: "Europe/Paris" }).resolvedOptions().timeZone, "Europe/Paris");
  eq(new Intl.DateTimeFormat("en", { month: "short", day: "numeric" }).formatToParts(at),
    [{ type: "month", value: "Jan" }, { type: "literal", value: " " }, { type: "day", value: "5" }]);
  throws(RangeError, () => new Intl.DateTimeFormat().format(NaN));
  throws(TypeError, () => new Intl.DateTimeFormat("en", { dateStyle: "long", day: "numeric" }));
});

test("toLocale*String", () => {
  eq(at.toLocaleString(), "1/5/2024, 2:03:09 PM");
  eq(at.toLocaleString("en-US"), "1/5/2024, 2:03:09 PM");
  eq(at.toLocaleDateString("de", { month: "short" }), "Jan");
  eq(at.toLocaleDateString(undefined, { timeZoneName: "short" }), "1/5/2024, UTC");
  eq(at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }), "02:03 PM");
  eq(new Date(NaN).toLocaleDateString("en"), "Invalid Date");
  eq((1234.5).toLocaleString("en-US", { style: "currency", currency: "USD" }), "$1,234.50");
  eq((1234n).toLocaleString("en"), "1,234");
  eq([1000, at].toLocaleString("en-US"), "1,000,1/5/2024, 2:03:09 PM");
});

test("collation", () => {
  eq(["b", "é", "a", "E", "_", "1", "e"].sort((a, b) => a.localeCompare(b)),
    ["_", "1", "a", "b", "e", "E", "é"]);
  eq(["coté", "côte", "cote"].sort(new Intl.Collator().compare), ["cote", "coté", "côte"]);
  eq("a\u0301".localeCompare("\u00e1"), 0);
  eq("a10".localeCompare("a9"), -1);
  eq("a10".localeCompare("a9", undefined, { numeric: true }), 1);
  eq("a".localeCompare("Á", "en", { sensitivity: "base" }), 0);
  eq("a".localeCompare("á", "en", { sensitivity: "case" }), 0);
  eq(new Intl.Collator("en", { caseFirst: "upper" }).compare("a", "A"), 1);
});

test("PluralRules, RelativeTimeFormat, ListFormat", () => {
  const card = new Intl.PluralRules("en-US");
  eq([0, 1, 2, 1.5].map((n) => card.select(n)), ["other", "one", "other", "other"]);
  const ord = new Intl.PluralRules("en", { type: "ordinal" });
  eq([1, 2, 3, 4, 11, 22].map((n) => ord.select(n)), ["one", "two", "few", "other", "other", "two"]);
  const rtf = new Intl.RelativeTimeFormat("en", { numeric: "auto" });
  eq([rtf.format(-1, "day"), rtf.format(0, "second"), rtf.format(1, "weeks"), rtf.format(-5, "minute")],
    ["yesterday", "now", "next week", "5 minutes ago"]);
  eq(new Intl.RelativeTimeFormat("en", { style: "short" }).format(1000, "month"), "in 1,000 mo.");
  const list = (o, l) => new Intl.ListFormat("en", o).format(l);
  eq(list({}, ["a", "b"]), "a and b");
  eq(list({}, ["a", "b", "c"]), "a, b, and c");
  eq(list({ type: "disjunction" }, ["a", "b", "c"]), "a, b, or c");
  eq(list({ type: "unit", style: "narrow" }, ["a", "b"]), "a b");
  throws(TypeError, () => list({}, [1]));
  throws(TypeError, () => Intl.ListFormat());
});

test("Segmenter", () => {
  const seg = (granularity, s) => Array.from(new Intl.Segmenter("en", { granularity }).segment(s), (x) => x.segment);
  eq(seg("grapheme", "e\u0301👨‍👩‍👧🇫🇷👍🏽\r\n"), ["e\u0301", "👨‍👩‍👧", "🇫🇷", "👍🏽", "\r\n"]);
  eq(seg("word", "Don't stop,  3.14 日本"), ["Don't", " ", "stop", ",", "  ", "3.14", " ", "日", "本"]);
  eq(seg("sentence", "Hi there. How are you?\nFine e.g. this"), ["Hi there. ", "How are you?\n", "Fine e.g. this"]);
  const words = new Intl.Segmenter(undefined, { granularity: "word" }).segment("ab, cd");
  eq(words.containing(5), { segment: "cd", index: 4, input: "ab, cd", isWordLike: true });
  eq(words.containing(6), undefined);
});

test("IANA time zones", () => {
  const ny = { timeZone: "America/New_York" };
  eq(new Date(0).toLocaleString("en-US", ny), "12/31/1969, 7:00:00 PM");
  eq(new Date(Date.UTC(2024, 6, 4, 12)).toLocaleString("en-US", ny), "7/4/2024, 8:00:00 AM");
  eq(new Date(Date.UTC(2024, 0, 4, 12)).toLocaleString("en-US", ny), "1/4/2024, 7:00:00 AM");
  // Past the file's transitions: the POSIX footer rule.
  eq(new Date(Date.UTC(2099, 6, 4, 12)).toLocaleString("en-US", ny), "7/4/2099, 8:00:00 AM");
  eq(new Date(Date.UTC(2099, 0, 4, 12)).toLocaleString("en-US", ny), "1/4/2099, 7:00:00 AM");
  // Southern hemisphere DST, and a half-hour zone.
  eq(new Date(Date.UTC(2099, 0, 4, 12)).toLocaleString("en-US", { timeZone: "Australia/Sydney" }), "1/4/2099, 11:00:00 PM");
  eq(new Date(Date.UTC(2024, 0, 4, 12)).toLocaleString("en-US", { timeZone: "Asia/Kolkata" }), "1/4/2024, 5:30:00 PM");
  eq(new Date(Date.UTC(2024, 0, 4, 12)).toLocaleString("en-US", { timeZone: "Europe/Paris" }), "1/4/2024, 1:00:00 PM");
  eq(new Intl.DateTimeFormat("en", { timeZone: "Europe/Paris" }).resolvedOptions().timeZone, "Europe/Paris");
  eq(new Intl.DateTimeFormat("en", { timeZone: "Etc/UTC" }).resolvedOptions().timeZone, "UTC");
  throws(RangeError, () => new Intl.DateTimeFormat("en", { timeZone: "Mars/Olympus" }));
  throws(RangeError, () => new Intl.DateTimeFormat("en", { timeZone: "../etc/passwd" }));
  throws(RangeError, () => new Intl.DateTimeFormat("en", { timeZone: "/etc/localtime" }));
});

test("namespace", () => {
  eq(Intl.getCanonicalLocales(["EN-us", "zh-hant-tw"]), ["en-US", "zh-Hant-TW"]);
  throws(RangeError, () => Intl.getCanonicalLocales("en_US"));
  eq(Intl.NumberFormat.supportedLocalesOf(["fr", "en-GB"]), ["en-GB"]);
  eq(Object.prototype.toString.call(Intl), "[object Intl]");
  eq(Object.keys(globalThis).includes("Intl"), false);
  ok(String(Intl.ListFormat).includes("native code") || String(Intl.ListFormat).startsWith("class"));
  ok(new Intl.NumberFormat() instanceof Intl.NumberFormat);
  Intl = 1;
  eq(Intl, 1);
  eq((1).toLocaleString("en"), "1");
});
