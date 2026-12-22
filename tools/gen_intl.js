#!/usr/bin/env node
// Writes crates/kelp/src/intl_data.txt, the locale tables behind kelp's
// `Intl`, by asking Node's ICU (made with Node 22: ICU 78, CLDR 48).
//
//   node tools/gen_intl.js
//
// One line per locale: the tag, a tab, then JSON (read by intl.js).
"use strict";
const fs = require("fs");
const path = require("path");

const LOCALES = [
  "en-US", "en-GB", "en-IN", "de-DE", "fr-FR", "es-ES", "es-MX", "it-IT", "pt-BR", "nl-NL",
  "sv-SE", "pl-PL", "ru-RU", "tr-TR", "ja-JP", "ko-KR", "zh-CN", "zh-TW",
];
const UNITS = ["second", "minute", "hour", "day", "week", "month", "quarter", "year"];
const CURRENCIES = [
  "USD", "EUR", "GBP", "JPY", "CNY", "INR", "CAD", "AUD", "NZD", "HKD", "MXN", "BRL", "KRW", "ILS",
  "TWD", "VND", "CHF", "SEK", "PLN", "RUB", "TRY",
];
// Narrow no-break spaces become plain ones, as sites (and our tests) expect.
const clean = (s) => s.replace(/\u202f(?=\{a\}|[AP]M)|(?<=\{a\}|[AP]M)\u202f/g, " ").replace(/\u2009/g, " ");

function numbers(tag) {
  const nf = (o, x) => new Intl.NumberFormat(tag, o).formatToParts(x);
  const get = (parts, type) => parts.find((p) => p.type === type)?.value;
  const big = nf({}, 123456789.5);
  const groups = big.filter((p) => p.type === "integer").map((p) => p.value.length);
  // The text around the digits, with n for the number.
  const pattern = (o, x) => {
    let out = "";
    for (const p of nf(o, x)) {
      if (["integer", "group", "decimal", "fraction", "nan", "infinity"].includes(p.type)) {
        if (!out.endsWith("n")) out += "n";
      } else if (p.type === "currency") out += "¤";
      else if (p.type === "minusSign") out += "-";
      else if (p.type === "percentSign") out += "%";
      else out += p.value;
    }
    return out;
  };
  const eur = { style: "currency", currency: "EUR" };
  const acct = { ...eur, currencySign: "accounting" };
  const symbols = {}, narrow = {};
  for (const c of CURRENCIES) {
    const sym = (d) => get(nf({ style: "currency", currency: c, currencyDisplay: d }, 1), "currency");
    const s = sym("symbol"), n = sym("narrowSymbol");
    if (s !== c) symbols[c] = s;
    if (n !== s) narrow[c] = n;
  }
  return {
    dec: get(big, "decimal"),
    group: get(big, "group"),
    min: get(nf({}, 1234), "group") === undefined ? 2 : 1,
    indian: groups.length === 4 ? 1 : 0,
    nan: get(nf({}, NaN), "nan"),
    minus: get(nf({}, -1), "minusSign"),
    percent: pattern({ style: "percent" }, -0.5),
    currency: [pattern(eur, 1), pattern(eur, -1), pattern(acct, -1)],
    symbols,
    narrow,
    compact: { short: compact(tag, "short"), long: compact(tag, "long") },
  };
}

// For each power of ten from 3: [digits dropped, {plural category: suffix}], or 0.
function compact(tag, compactDisplay) {
  const f = new Intl.NumberFormat(tag, { notation: "compact", compactDisplay });
  const rules = new Intl.PluralRules(tag);
  const out = [];
  for (let e = 3; e <= 14; e++) {
    let entry = 0;
    const seen = {};
    let drop = 0;
    // 1.5 last: how a fraction is said is what "other" means.
    for (const lead of [1, 2, 5, 1.5]) {
      const parts = f.formatToParts(lead * 10 ** e);
      const i = parts.findIndex((p) => p.type === "compact");
      if (i < 0) continue;
      // "mille" says it all: "!" means the suffix replaces the number.
      if (i === 0) {
        seen.one = "!" + parts[i].value;
        continue;
      }
      const whole = parts.filter((p) => p.type === "integer").map((p) => p.value).join("");
      const frac = parts.find((p) => p.type === "fraction")?.value;
      drop = e - (whole.length - 1);
      const space = parts[i - 1].type === "literal" ? parts[i - 1].value : "";
      if (lead === 1.5) {
        if (frac) seen[rules.select(Number(`${whole}.${frac}`))] = space + parts[i].value;
        continue;
      }
      seen[rules.select(Number(whole))] ??= space + parts[i].value;
      if (lead === 5) seen.other ??= space + parts[i].value;
    }
    const names = Object.keys(seen);
    if (names.length > 0) {
      seen.other ??= seen[names[names.length - 1]];
      for (const k of names) if (k !== "other" && seen[k] === seen.other) delete seen[k];
      entry = [drop, seen];
    }
    out.push(entry);
  }
  return out;
}

// Friday, 5 January 2024, so that one-digit days and months show padding.
const AT = Date.UTC(2024, 0, 5, 14, 3, 9);
const dtf = (tag, o) => new Intl.DateTimeFormat(tag, { timeZone: "UTC", ...o });

function template(tag, o, at = AT) {
  let out = "";
  for (const p of dtf(tag, o).formatToParts(at)) {
    const two = /^0\d$/.test(p.value);
    if (p.type === "literal") out += p.value;
    else if (p.type === "day") out += two && o.day !== "2-digit" ? "{dd}" : "{d}";
    else if (p.type === "month") out += two && o.month !== "2-digit" ? "{mm}" : "{m}";
    else if (p.type === "weekday") out += "{w}";
    else if (p.type === "year" || p.type === "relatedYear") out += "{y}";
    else if (p.type === "hour") out += two ? "{hh}" : "{h}";
    else if (p.type === "minute") out += "{i}";
    else if (p.type === "second") out += "{s}";
    else if (p.type === "dayPeriod") out += "{a}";
    else throw new Error(`${tag}: ${p.type}`);
  }
  return clean(out);
}

function dates(tag) {
  const value = (o, at, type) => clean(dtf(tag, o).formatToParts(at).find((p) => p.type === type).value);
  // Names change with their company ("январь" alone, "января" after a day).
  const months = (width, o = {}) => Array.from({ length: 12 }, (_, i) =>
    value({ month: width, ...o }, Date.UTC(2024, i, 15), "month"));
  const days = (width, o = {}) => Array.from({ length: 7 }, (_, i) =>
    value({ weekday: width, ...o }, Date.UTC(2024, 0, 7 + i), "weekday"));
  const dated = { month: "short", day: "numeric" };
  // Keys are weekday, year, month class and day: "w y l d" without spaces.
  const fields = {};
  for (const w of ["", "w"]) for (const y of ["", "y"]) for (const m of ["", "n", "s", "l"]) for (const d of ["", "d"]) {
    const key = w + y + m + d;
    if (key === "") continue;
    const o = {};
    if (w) o.weekday = "short";
    if (y) o.year = "numeric";
    if (m) o.month = { n: "numeric", s: "short", l: "long" }[m];
    if (d) o.day = "numeric";
    fields[key] = template(tag, o);
    // A long weekday, where it is written differently (Japanese).
    if (w) {
      const long = template(tag, { ...o, weekday: "long" });
      if (long !== fields[key]) fields["W" + key.slice(1)] = long;
    }
  }
  // [pattern, month, year, weekday] widths as the style shows them.
  const styles = ["full", "long", "medium", "short"].map((dateStyle) => {
    const parts = dtf(tag, { dateStyle }).formatToParts(AT);
    const of = (type) => parts.find((p) => p.type === type)?.value;
    const month = of("month");
    const width = /^\d+$/.test(month) ? "numeric"
      : [...months("long", { day: "numeric" }), ...months("long")].includes(month) ? "long" : "short";
    const weekday = of("weekday") === undefined ? undefined : days("long").includes(clean(of("weekday"))) ? "long" : "short";
    return [template(tag, { dateStyle }), width, of("year").length === 2 ? "2-digit" : "numeric", weekday];
  });
  const hms = { hour: "numeric", minute: "2-digit", second: "2-digit" };
  const early = Date.UTC(2024, 0, 5, 3, 3, 9);
  const period = (h) => value({ hour: "numeric", hour12: true }, Date.UTC(2024, 0, 5, h), "dayPeriod");
  const join = (dateStyle) => {
    const date = clean(dtf(tag, { dateStyle }).format(AT));
    const time = clean(dtf(tag, { timeStyle: "short" }).format(AT));
    const both = clean(dtf(tag, { dateStyle, timeStyle: "short" }).format(AT));
    return both.replace(date, "{1}").replace(time, "{0}");
  };
  return {
    cycle: dtf(tag, { hour: "numeric" }).resolvedOptions().hourCycle,
    months: {
      long: months("long", { day: "numeric" }), short: months("short", { day: "numeric" }), narrow: months("narrow"),
      longYear: months("long", { year: "numeric" }), shortYear: months("short", { year: "numeric" }),
      longAlone: months("long"), shortAlone: months("short"),
    },
    days: {
      long: days("long"), short: days("short", dated), narrow: days("narrow"), shortAlone: days("short"),
    },
    // Whether 24-hour times read "03:00" unless asked otherwise.
    pad: /^0/.test(dtf(tag, { timeStyle: "short" }).format(early)) ? 1 : 0,
    periods: [period(3), period(15)],
    fields,
    styles,
    // [12-hour, 24-hour] for hours with minutes and seconds, then hours alone.
    time: [true, false].map((hour12) => template(tag, { ...hms, hour12 }, early)),
    hour: [
      template(tag, { hour: "numeric", hour12: true }, early),
      // h23 locales write their own default differently from an explicit 24-hour one.
      template(tag, dtf(tag, { hour: "numeric" }).resolvedOptions().hourCycle === "h23"
        ? { hour: "numeric" } : { hour: "numeric", hour12: false }, early),
    ],
    join: [join("long"), join("medium"), join("short")],
  };
}

function relative(tag) {
  const rules = new Intl.PluralRules(tag);
  // One sample number per plural category, and a fraction for `other`.
  const samples = {};
  for (const n of [1.5, 0, 1, 2, 3, 5, 11, 100, 1000000]) samples[rules.select(n)] ??= n;
  const out = {};
  for (const style of ["long", "short"]) {
    const always = new Intl.RelativeTimeFormat(tag, { style });
    const auto = new Intl.RelativeTimeFormat(tag, { style, numeric: "auto" });
    out[style] = UNITS.map((unit) => {
      const template = (v) => {
        const parts = always.formatToParts(v, unit);
        let s = "";
        for (const p of parts) {
          if (p.type === "literal") s += p.value;
          else if (!s.endsWith("#")) s += "#";
        }
        return s;
      };
      const side = (sign) => {
        const t = {};
        for (const [category, n] of Object.entries(samples)) t[category] = template(sign * n);
        t.other ??= template(sign * 100);
        for (const k in t) if (k !== "other" && t[k] === t.other) delete t[k];
        return t;
      };
      const named = {};
      for (const v of [-2, -1, 0, 1, 2]) {
        const s = auto.format(v, unit);
        if (s !== always.format(v, unit)) named[v] = s;
      }
      return [side(-1), side(1), named];
    });
  }
  return out;
}

// [between items, between the last two, between a pair]
function lists(tag) {
  const out = {};
  for (const type of ["conjunction", "disjunction", "unit"]) {
    out[type] = ["long", "short", "narrow"].map((style) => {
      const f = new Intl.ListFormat(tag, { type, style });
      const between = (items) => f.formatToParts(items).filter((p) => p.type === "literal").map((p) => p.value);
      const [first, last] = between(["A", "B", "C"]);
      return [first ?? "", last ?? "", between(["A", "B"])[0] ?? ""];
    });
  }
  return out;
}

const lines = LOCALES.map((tag) =>
  `${tag}\t${JSON.stringify({ number: numbers(tag), date: dates(tag), relative: relative(tag), list: lists(tag) })}`);
const file = path.join(__dirname, "../crates/kelp/src/intl_data.txt");
fs.writeFileSync(file, lines.join("\n") + "\n");
console.log(`${file}: ${lines.length} locales, ${fs.statSync(file).size} bytes`);
