// kelp's `Intl`, approximate. Compiled and run on first use
// (builtins/intl.rs); the locale tables are in intl_data.txt. Times are shown in the host's zone unless `timeZone`
// names a zone (IANA names via the host's zoneinfo, see tzif.rs) or a fixed offset.
(function (internal) {
  "use strict";

  const { collate, zone: namedOffset, data: tableFor } = internal;
  const JSON_ = JSON;
  const Object_ = Object, Math_ = Math, Number_ = Number, String_ = String, Array_ = Array;
  const Date_ = Date, RegExp_ = RegExp, Set_ = Set, Reflect_ = Reflect, Symbol_ = Symbol;
  const RangeError_ = RangeError, TypeError_ = TypeError;
  const DEFAULT = "en-US";

  // ---------------------------------------------------------- locales, options

  function canonicalTag(tag) {
    if (typeof tag !== "string" && (typeof tag !== "object" || tag === null)) {
      throw new TypeError_("Locale should be a string or object");
    }
    const s = String_(tag);
    // No regular expressions here: they would change `RegExp.lastMatch`.
    const made = (p, i) => p.length >= (i === 0 ? 2 : 1) && p.length <= 8 &&
      [...p.toLowerCase()].every((c) => (c >= "a" && c <= "z") || (i > 0 && c >= "0" && c <= "9"));
    if (!s.split("-").every(made)) throw new RangeError_(`Invalid language tag: ${s}`);
    let ext = false;
    return s.split("-").map((p, i) => {
      p = p.toLowerCase();
      if (p.length === 1) ext = true;
      if (i === 0 || ext) return p;
      if (p.length === 4) return p[0].toUpperCase() + p.slice(1);
      return p.length === 2 ? p.toUpperCase() : p;
    }).join("-");
  }

  function getCanonicalLocales(locales = undefined) {
    if (locales === undefined) return [];
    const list = typeof locales === "string" ? [locales] : Array_.from(Object_(locales));
    return [...new Set_(list.map(canonicalTag))];
  }

  // The table for a language, and the region variants that have their own.
  const LANGUAGES = {
    en: "en-US", de: "de-DE", fr: "fr-FR", es: "es-ES", it: "it-IT", pt: "pt-BR", nl: "nl-NL",
    sv: "sv-SE", pl: "pl-PL", ru: "ru-RU", tr: "tr-TR", ja: "ja-JP", ko: "ko-KR", zh: "zh-CN",
  };
  function tableName(tag) {
    const [lang, ...rest] = tag.split("-");
    const has = (...subtags) => subtags.some((s) => rest.includes(s));
    if (lang === "en" && has("IN")) return "en-IN";
    if (lang === "en" && has("GB", "AU", "NZ", "IE", "SG", "ZA")) return "en-GB";
    if (lang === "es" && rest.length > 0 && !has("ES")) return "es-MX";
    if (lang === "zh" && has("Hant", "TW", "HK", "MO")) return "zh-TW";
    return Object_.hasOwn(LANGUAGES, lang) ? LANGUAGES[lang] : undefined;
  }

  const tables = Object_.create(null);
  const table = (name) => (tables[name] ??= JSON_.parse(tableFor(name)));

  // The first requested locale that `known` accepts, without its extensions.
  function resolve(locales, known = tableName) {
    for (const tag of getCanonicalLocales(locales)) {
      const subtags = tag.split("-");
      const extension = subtags.findIndex((p) => p.length === 1);
      const base = subtags.slice(0, extension < 0 ? subtags.length : extension).join("-");
      if (known(base) !== undefined) return { locale: base, lang: base.split("-")[0] };
    }
    return { locale: DEFAULT, lang: "en" };
  }

  // ---------------------------------------------------------- plural rules

  // CLDR's rules, on a number written as "123.45": n its value, i the integer
  // part, v the count of fraction digits.
  const only1 = (n) => (n === 1 ? "one" : "other");
  const integer1 = (n, i, v) => (i === 1 && v === 0 ? "one" : "other");
  const million = (i, v) => v === 0 && i !== 0 && i % 1000000 === 0;
  const few = (i) => i % 10 >= 2 && i % 10 <= 4 && (i % 100 < 12 || i % 100 > 14);
  const east = (n, i, v) => (v !== 0 ? "other" : i % 10 === 1 && i % 100 !== 11 ? "one" : few(i) ? "few" : "many");
  const czech = (n, i, v) => (v !== 0 ? "many" : i === 1 ? "one" : i >= 2 && i <= 4 ? "few" : "other");
  // [categories, rule] by language.
  const CARDINAL = Object_.create(null);
  const rules = (languages, categories, rule) => {
    for (const l of languages.split(" ")) CARDINAL[l] = [categories.split(" "), rule];
  };
  rules("en de nl sv fi", "one other", integer1);
  rules("tr el hu bg nb no", "one other", only1);
  rules("da", "one other", (n, i) => (n === 1 || (n !== i && i < 2) ? "one" : "other"));
  rules("es", "one many other", (n, i, v) => (n === 1 ? "one" : million(i, v) ? "many" : "other"));
  rules("it ca", "one many other", (n, i, v) => (i === 1 && v === 0 ? "one" : million(i, v) ? "many" : "other"));
  rules("fr pt", "one many other", (n, i, v) => (i < 2 ? "one" : million(i, v) ? "many" : "other"));
  rules("ru uk", "one few many other", east);
  rules("pl", "one few many other", (n, i, v) => (v !== 0 ? "other" : i === 1 ? "one" : few(i) ? "few" : "many"));
  rules("cs sk", "one few many other", czech);
  rules("he", "one two other", (n, i, v) =>
    ((i === 1 && v === 0) || (i === 0 && v !== 0) ? "one" : i === 2 && v === 0 ? "two" : "other"));
  rules("hi", "one other", (n, i) => (i === 0 || n === 1 ? "one" : "other"));
  rules("ar", "zero one two few many other", (n) => {
    if (n < 3) return n === 0 ? "zero" : n === 1 ? "one" : n === 2 ? "two" : "other";
    const h = n % 100;
    return h >= 3 && h <= 10 ? "few" : h >= 11 ? "many" : "other";
  });
  rules("ja zh ko id vi th", "other", () => "other");

  const ORDINAL = {
    en: [["few", "one", "two", "other"], (n) => {
      const ten = n % 10, hundred = n % 100;
      if (ten === 1 && hundred !== 11) return "one";
      if (ten === 2 && hundred !== 12) return "two";
      return ten === 3 && hundred !== 13 ? "few" : "other";
    }],
    fr: [["one", "other"], only1],
    it: [["many", "other"], (n) => (n === 11 || n === 8 || n === 80 || n === 800 ? "many" : "other")],
    sv: [["one", "other"], (n) => ((n % 10 === 1 || n % 10 === 2) && n % 100 !== 11 && n % 100 !== 12 ? "one" : "other")],
    uk: [["few", "other"], (n) => (n % 10 === 3 && n % 100 !== 13 ? "few" : "other")],
  };
  const NO_ORDINALS = [["other"], () => "other"];

  function plural(lang, type, s) {
    const [whole, frac = ""] = s.split(".");
    const set = type === "ordinal" ? ORDINAL[lang] ?? NO_ORDINALS : CARDINAL[lang] ?? CARDINAL.en;
    return set[1](Number_(s), Number_(whole), frac.length);
  }

  // ---------------------------------------------------------- options

  const options = (o) => (o === undefined ? Object_.create(null) : Object_(o));

  function str(o, key, allowed, fallback = undefined) {
    const v = o[key];
    if (v === undefined) return fallback;
    const s = String_(v);
    if (allowed !== null && !allowed.includes(s)) {
      throw new RangeError_(`Value ${s} out of range for option ${key}`);
    }
    return s;
  }

  function int(o, key, min, max) {
    const v = o[key];
    if (v === undefined) return undefined;
    const n = Number_(v);
    if (!(n >= min && n <= max)) throw new RangeError_(`${key} value is out of range`);
    return Math_.floor(n);
  }

  // A copy without the unset entries.
  const defined = (o) => Object_.fromEntries(Object_.entries(o).filter((e) => e[1] !== undefined));
  const join = (parts) => parts.map((p) => p.value).join("");
  const part = (type, value) => ({ type, value });
  const literal = (value) => part("literal", value);
  const WIDTHS = ["long", "short", "narrow"];

  // ---------------------------------------------------------- NumberFormat

  const CURRENCY_NAMES = {
    USD: "US dollar", EUR: "euro", GBP: "British pound", JPY: "Japanese yen", CNY: "Chinese yuan",
    INR: "Indian rupee", CAD: "Canadian dollar", AUD: "Australian dollar", CHF: "Swiss franc",
  };
  const CURRENCY_DIGITS = { BHD: 3, JOD: 3, KWD: 3, OMR: 3, TND: 3, CLP: 0, ISK: 0, JPY: 0, KRW: 0, VND: 0 };
  // [short, narrow]
  const UNITS = {
    second: ["sec", "s"], minute: ["min", "m"], hour: ["hr", "h"], day: ["day", "d"], week: ["wk", "w"],
    month: ["mth", "m"], year: ["yr", "y"], millisecond: ["ms"], bit: ["bit"], byte: ["byte"],
    kilobit: ["kb"], kilobyte: ["kB"], megabit: ["Mb"], megabyte: ["MB"], gigabit: ["Gb"],
    gigabyte: ["GB"], terabit: ["Tb"], terabyte: ["TB"], petabyte: ["PB"], percent: ["%"],
    celsius: ["°C"], fahrenheit: ["°F"], millimeter: ["mm"], centimeter: ["cm"], meter: ["m"],
    kilometer: ["km"], mile: ["mi"], "mile-scandinavian": ["smi"], yard: ["yd"], foot: ["ft"],
    inch: ["in"], kilogram: ["kg"], gram: ["g"], pound: ["lb"], ounce: ["oz"], stone: ["st"],
    liter: ["L"], milliliter: ["mL"], gallon: ["gal"], "fluid-ounce": ["fl oz"], degree: ["deg"],
    acre: ["ac"], hectare: ["ha"],
  };
  const PER = { "mile-per-hour": "mph", "kilometer-per-hour": "km/h" };

  function longUnit(u, one) {
    const [a, b] = u.split("-per-");
    if (b !== undefined) return `${longUnit(a, one)} per ${b}`;
    if (u === "percent") return u;
    if (u === "celsius") return `degree${one ? "" : "s"} Celsius`;
    if (u === "fahrenheit") return `degree${one ? "" : "s"} Fahrenheit`;
    if (one) return u;
    return u === "foot" ? "feet" : u === "inch" ? "inches" : `${u}s`;
  }

  function shortUnit(u, one, narrow) {
    if (u in PER) return PER[u];
    const [a, b] = u.split("-per-");
    if (b !== undefined) return `${shortUnit(a, one, narrow)}/${shortUnit(b, true, narrow)}`;
    const [s, n] = UNITS[u];
    if (narrow && n !== undefined) return n;
    return !one && /^(day|week|month|year)$/.test(u) ? `${s}s` : s;
  }

  // The shortest decimal form of |x| as [digits, point]: 0.digits × 10^point.
  function decimal(x) {
    const s = typeof x === "bigint" ? String_(x < 0n ? -x : x) : String_(Math_.abs(x));
    const [, whole, frac = "", exp = "0"] = /^(\d+)(?:\.(\d+))?(?:e([+-]\d+))?$/.exec(s);
    const all = whole + frac;
    const digits = all.replace(/^0+/, "");
    return digits === "" ? ["", 0] : [digits, whole.length + Number_(exp) - (all.length - digits.length)];
  }

  // Keep `keep` leading digits, rounding half away from zero.
  function round([d, p], keep) {
    if (keep >= d.length) return [d, p];
    const k = d.slice(0, Math_.max(keep, 0));
    if (!(keep >= 0 && d[keep] >= "5")) return k === "" ? ["", 0] : [k, p];
    const head = k.replace(/9+$/, "");
    if (head === "") return ["1", p + 1];
    return [head.slice(0, -1) + (Number_(head[head.length - 1]) + 1), p];
  }

  // [integer digits, fraction digits] of a decimal under `o`'s rounding.
  function digits(dec, o) {
    let maxSig = o.maximumSignificantDigits, minSig = o.minimumSignificantDigits;
    let minFrac = o.minimumFractionDigits, maxFrac = o.maximumFractionDigits;
    if (o.compactRounding) {
      // Below 100, two significant digits; from there, whole numbers.
      if (dec[1] < 3 && round(dec, 2)[1] < 3) (maxSig = 2), (minSig = 1);
      else maxFrac = minFrac = 0;
    }
    const [d, p] = round(dec, maxSig !== undefined ? maxSig : dec[1] + maxFrac);
    let whole = p <= 0 ? "0" : d.slice(0, p).padEnd(p, "0");
    let frac = (p <= 0 ? "0".repeat(-p) + d : d.slice(p)).replace(/0+$/, "");
    if (maxSig !== undefined) {
      const sig = whole === "0" ? frac.replace(/^0+/, "").length || 1 : whole.length + frac.length;
      if (sig < minSig) frac += "0".repeat(minSig - sig);
    } else {
      frac = frac.padEnd(minFrac, "0");
    }
    return [whole.padStart(o.minimumIntegerDigits, "0"), frac];
  }

  // The integer part, split by the locale's grouping.
  function grouped(whole, o, d) {
    const min = o.useGrouping === "min2" ? 2 : o.useGrouping === "always" ? 1 : d.min;
    const cuts = [];
    if (o.useGrouping !== false && whole.length >= 3 + min) {
      for (let at = whole.length - 3; at > 0; at -= d.indian ? 2 : 3) cuts.unshift(at);
    }
    const out = [];
    let start = 0;
    for (const at of cuts) {
      out.push(part("integer", whole.slice(start, at)), part("group", d.group));
      start = at;
    }
    out.push(part("integer", whole.slice(start)));
    return out;
  }

  // Put the number where the "n" of a pattern such as "-¤ n" is.
  function fill(pattern, number, sign, currency) {
    const out = [];
    for (const [token] of pattern.matchAll(/[n¤%-]|[^n¤%-]+/g)) {
      if (token === "n") out.push(...number);
      else if (token === "-") out.push(sign);
      else if (token === "%") out.push(part("percentSign", "%"));
      else if (token !== "¤") out.push(literal(token));
      else {
        out.push(part("currency", currency));
        // "CHF 3.00": a space between letters and digits.
        if (/[A-Za-z]$/.test(currency) && pattern.includes("¤n")) out.push(literal("\u00a0"));
      }
    }
    return out;
  }

  function numberParts(o, lang, x) {
    const d = table(tableName(o.locale)).number;
    if (typeof x !== "bigint") x = Number_(x);
    const out = [];
    const neg = x < 0 || Object_.is(x, -0);
    let zero = false, one = false, suffix;
    if (typeof x === "number" && !Number_.isFinite(x)) {
      out.push(x !== x ? part("nan", d.nan) : part("infinity", "∞"));
    } else {
      let [digitsOf, p] = decimal(x);
      if (o.style === "percent" && digitsOf !== "") p += 2;
      let whole, frac, exp = 0;
      if (o.notation === "compact") {
        const sizes = d.compact[o.compactDisplay];
        const entry = (e) => (e < 3 ? 0 : sizes[Math_.min(e, 14) - 3]);
        let e = p - 1, size = entry(e);
        [whole, frac] = digits([digitsOf, p - (size ? size[0] : 0)], o);
        const rounded = (size ? size[0] : 0) + whole.length - 1;
        if (whole !== "0" && rounded > e) {
          size = entry((e = rounded));
          [whole, frac] = digits([digitsOf, p - (size ? size[0] : 0)], o);
        }
        if (size) {
          suffix = size[1][plural(lang, "cardinal", frac === "" ? whole : `${whole}.${frac}`)] ?? size[1].other;
          // "mille" stands for exactly one thousand.
          if (suffix.startsWith("!") && !(whole === "1" && frac === "")) suffix = size[1].other;
        }
      } else if (o.notation !== "standard") {
        const step = o.notation === "engineering" ? 3 : 1;
        exp = digitsOf === "" ? 0 : Math_.floor((p - 1) / step) * step;
        [whole, frac] = digits([digitsOf, p - exp], o);
        if (whole.length > step) [whole, frac] = digits([digitsOf, p - (exp += step)], o);
      } else {
        [whole, frac] = digits([digitsOf, p], o);
      }
      zero = !/[1-9]/.test(whole + frac);
      one = whole === "1" && frac === "" && suffix === undefined;
      out.push(...grouped(whole, o, d));
      if (frac !== "") out.push(part("decimal", d.dec), part("fraction", frac));
      if (suffix !== undefined) {
        if (suffix.startsWith("!")) {
          out.length = 0;
          out.push(part("compact", suffix.slice(1)));
        } else {
          const space = /^\s*/.exec(suffix)[0];
          if (space !== "") out.push(literal(space));
          out.push(part("compact", suffix.slice(space.length)));
        }
      }
      if (o.notation === "scientific" || o.notation === "engineering") {
        out.push(part("exponentSeparator", "E"));
        if (exp < 0) out.push(part("exponentMinusSign", "-"));
        out.push(part("exponentInteger", String_(Math_.abs(exp))));
      }
    }
    if (o.style === "unit") {
      if (o.unitDisplay === "long") {
        out.push(literal(" "), part("unit", longUnit(o.unit, one)));
      } else {
        const narrow = o.unitDisplay === "narrow";
        if (!narrow && !/^(percent|celsius|fahrenheit)$/.test(o.unit)) out.push(literal(" "));
        out.push(part("unit", shortUnit(o.unit, one, narrow)));
      }
    }

    const s = o.signDisplay;
    const minus = neg && s !== "never" && !(zero && (s === "exceptZero" || s === "negative"));
    const plus = !neg && (s === "always" || (s === "exceptZero" && !zero && x === x));
    const sign = minus ? part("minusSign", d.minus) : part("plusSign", "+");
    const signed = minus || plus;
    if (o.style === "percent") {
      return fill(signed ? d.percent : d.percent.replace("-", ""), out, sign);
    }
    if (o.style === "currency" && o.currencyDisplay !== "name") {
      const c = o.currency;
      const symbol = o.currencyDisplay === "code" ? c
        : (o.currencyDisplay === "narrowSymbol" && d.narrow[c]) || d.symbols[c] || c;
      const accounting = minus && o.currencySign === "accounting";
      return fill(d.currency[accounting ? 2 : signed ? 1 : 0], out, sign, symbol);
    }
    if (o.style === "currency") {
      const name = CURRENCY_NAMES[o.currency];
      const s2 = one || o.currency === "JPY" || o.currency === "CNY" ? "" : "s";
      out.push(literal(" "), part("currency", name === undefined ? o.currency : name + s2));
    }
    if (signed) out.unshift(sign);
    return out;
  }

  class NumberFormat {
    #o;
    #lang;
    #format;
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      const style = str(o, "style", ["decimal", "percent", "currency", "unit"], "decimal");
      let currency = str(o, "currency", null);
      if (currency !== undefined) {
        if (!/^[a-z]{3}$/i.test(currency)) throw new RangeError_(`Invalid currency code : ${currency}`);
        currency = currency.toUpperCase();
      }
      const unit = str(o, "unit", null);
      if (unit !== undefined && !(unit in PER)) {
        const units = unit.split("-per-");
        if (units.length > 2 || !units.every((u) => Object_.hasOwn(UNITS, u))) {
          throw new RangeError_(`Invalid unit argument '${unit}'`);
        }
      }
      if (style === "currency" && currency === undefined) throw new TypeError_("Currency code is required with currency style.");
      if (style === "unit" && unit === undefined) throw new TypeError_("Unit is required with unit style.");
      const notation = str(o, "notation", ["standard", "scientific", "engineering", "compact"], "standard");
      const isCurrency = style === "currency";
      const money = isCurrency && notation === "standard" ? CURRENCY_DIGITS[currency] ?? 2 : undefined;
      const minimumIntegerDigits = int(o, "minimumIntegerDigits", 1, 21) ?? 1;
      let minSig = int(o, "minimumSignificantDigits", 1, 21);
      let maxSig = int(o, "maximumSignificantDigits", 1, 21);
      let minFrac = int(o, "minimumFractionDigits", 0, 100);
      let maxFrac = int(o, "maximumFractionDigits", 0, 100);
      let compactRounding;
      if (minSig !== undefined || maxSig !== undefined) {
        minSig ??= 1;
        maxSig ??= 21;
        minFrac = maxFrac = undefined;
      } else if (notation === "compact" && minFrac === undefined && maxFrac === undefined) {
        compactRounding = true;
      } else {
        const low = money ?? 0;
        if (minFrac === undefined) minFrac = Math_.min(low, maxFrac ?? low);
        maxFrac ??= Math_.max(minFrac, money ?? (style === "percent" ? 0 : 3));
      }
      if (minSig > maxSig || minFrac > maxFrac) throw new RangeError_("maximumFractionDigits value is out of range.");
      let useGrouping = o.useGrouping;
      if (useGrouping === undefined || useGrouping === "true" || useGrouping === "false") {
        useGrouping = notation === "compact" ? "min2" : "auto";
      } else if (useGrouping === true) {
        useGrouping = "always";
      } else if (useGrouping) {
        useGrouping = str(o, "useGrouping", ["min2", "auto", "always"]);
      } else {
        useGrouping = false;
      }
      const { locale, lang } = resolve(locales);
      this.#lang = lang;
      this.#o = {
        locale,
        numberingSystem: "latn",
        style,
        currency: isCurrency ? currency : undefined,
        currencyDisplay: isCurrency ? str(o, "currencyDisplay", ["code", "symbol", "narrowSymbol", "name"], "symbol") : undefined,
        currencySign: isCurrency ? str(o, "currencySign", ["standard", "accounting"], "standard") : undefined,
        unit: style === "unit" ? unit : undefined,
        unitDisplay: style === "unit" ? str(o, "unitDisplay", WIDTHS, "short") : undefined,
        minimumIntegerDigits,
        minimumFractionDigits: minFrac,
        maximumFractionDigits: maxFrac,
        minimumSignificantDigits: minSig,
        maximumSignificantDigits: maxSig,
        useGrouping,
        notation,
        compactDisplay: notation === "compact" ? str(o, "compactDisplay", ["short", "long"], "short") : undefined,
        compactRounding,
        signDisplay: str(o, "signDisplay", ["auto", "never", "always", "exceptZero", "negative"], "auto"),
      };
    }
    get format() {
      return (this.#format ??= ((o, lang) => (x) => join(numberParts(o, lang, x)))(this.#o, this.#lang));
    }
    formatToParts(x) {
      return numberParts(this.#o, this.#lang, x);
    }
    formatRange(a, b) {
      return `${this.format(a)}–${this.format(b)}`;
    }
    resolvedOptions() {
      const o = defined(this.#o);
      delete o.compactRounding;
      return o;
    }
  }

  // ---------------------------------------------------------- DateTimeFormat

  const NUMERIC = ["numeric", "2-digit"];
  const FIELDS = {
    weekday: WIDTHS, era: WIDTHS, year: NUMERIC, month: [...NUMERIC, ...WIDTHS], day: NUMERIC,
    dayPeriod: WIDTHS, hour: NUMERIC, minute: NUMERIC, second: NUMERIC,
    timeZoneName: ["short", "long", "shortOffset", "longOffset", "shortGeneric", "longGeneric"],
  };
  const DATE_STYLES = {
    full: { weekday: "long", year: "numeric", month: "long", day: "numeric" },
    long: { year: "numeric", month: "long", day: "numeric" },
    medium: { year: "numeric", month: "short", day: "numeric" },
    short: { year: "2-digit", month: "numeric", day: "numeric" },
  };
  const hms = { hour: "numeric", minute: "2-digit", second: "2-digit" };
  const TIME_STYLES = {
    full: { ...hms, timeZoneName: "long" },
    long: { ...hms, timeZoneName: "short" },
    medium: hms,
    short: { hour: "numeric", minute: "2-digit" },
  };
  const STYLES = ["full", "long", "medium", "short"];

  const pad = (n, w = 2) => String_(n).padStart(w, "0");
  const ERAS = { long: ["Before Christ", "Anno Domini"], short: ["BC", "AD"], narrow: ["B", "A"] };

  // A pattern such as "{d}. {m} {y}" as parts; `values` holds [type, text] by name.
  function expand(pattern, values) {
    const out = [];
    for (const [, name, text] of pattern.matchAll(/\{(\w+)\}|([^{]+)/g)) {
      if (name === undefined) out.push(literal(text));
      else {
        const [type, value] = values[name];
        out.push(part(type, value));
      }
    }
    return out;
  }

  // "+05:30" for an offset in minutes east of UTC.
  const offsetName = (m) => `${m < 0 ? "-" : "+"}${pad(Math_.trunc(Math_.abs(m) / 60))}:${pad(Math_.abs(m) % 60)}`;

  // The offset in minutes of a fixed `timeZone` (UTC or "+05:30"), or undefined.
  function fixedOffset(zone) {
    if (/^(etc\/)?(utc|gmt|uct|zulu|universal|greenwich)(0|\+0|-0)?$/i.test(zone)) return 0;
    const m = /^([+-])(\d\d):?(\d\d)?$/.exec(zone);
    return m ? (m[1] === "-" ? -1 : 1) * (Number_(m[2]) * 60 + Number_(m[3] ?? 0)) : undefined;
  }

  // The offset in minutes of a `timeZone` at time `t`, or undefined if unknown.
  const zoneOffset = (zone, t) => fixedOffset(zone) ?? namedOffset(zone, t);

  class DateTimeFormat {
    #f; // the fields to show
    #style; // the index of `dateStyle`, if any
    #hour12; // the `hour12` option
    #timeStyle; // whether `timeStyle` was given
    #o; // resolvedOptions()
    #zone; // the `timeZone` option, if any
    #format;
    constructor(locales = undefined, opts = undefined, required = "any", defaults = "date") {
      const o = options(opts);
      const zone = str(o, "timeZone", null);
      if (zone !== undefined && zoneOffset(zone, 0) === undefined) {
        throw new RangeError_(`Invalid time zone specified: ${zone}`);
      }
      this.#zone = zone;
      const { locale } = resolve(locales);
      const d = table(tableName(locale)).date;
      let f = {};
      for (const k in FIELDS) f[k] = str(o, k, FIELDS[k]);
      f.fractionalSecondDigits = int(o, "fractionalSecondDigits", 1, 3);
      const dateStyle = str(o, "dateStyle", STYLES);
      const timeStyle = str(o, "timeStyle", STYLES);
      this.#timeStyle = timeStyle !== undefined;
      const has = (...keys) => keys.some((k) => f[k] !== undefined);
      const hasDate = has("weekday", "year", "month", "day");
      const hasTime = has("dayPeriod", "hour", "minute", "second", "fractionalSecondDigits");
      if (dateStyle !== undefined || timeStyle !== undefined) {
        if (hasDate || hasTime || has("era", "timeZoneName")) {
          throw new TypeError_("Can't set option when dateStyle or timeStyle is used");
        }
        const widths = dateStyle === undefined ? undefined : d.styles[(this.#style = STYLES.indexOf(dateStyle))];
        f = { ...DATE_STYLES[dateStyle], ...TIME_STYLES[timeStyle] };
        if (widths !== undefined) {
          f.month = widths[1];
          f.year = widths[2];
          if (widths[3] === null) delete f.weekday;
          else f.weekday = widths[3];
        }
      } else if (!((required !== "time" && hasDate) || (required !== "date" && hasTime))) {
        if (defaults !== "time") f.year = f.month = f.day = "numeric";
        if (defaults !== "date") Object_.assign(f, hms);
      }
      const h12 = (this.#hour12 = o.hour12);
      const cycle = str(o, "hourCycle", ["h11", "h12", "h23", "h24"], d.cycle);
      const hourCycle = h12 === undefined ? cycle : h12 ? "h12" : "h23";
      f.hourCycle = hourCycle;
      const longJoin = dateStyle === "full" || dateStyle === "long" || (dateStyle === undefined && f.month === "long");
      f.joiner = longJoin ? 0 : dateStyle === "short" ? 2 : 1;
      this.#f = f;
      const hasHour = f.hour !== undefined;
      this.#o = defined({
        locale,
        calendar: "gregory",
        numberingSystem: "latn",
        timeZone: undefined,
        hourCycle: hasHour ? hourCycle : undefined,
        hour12: hasHour ? hourCycle < "h2" : undefined,
        ...(dateStyle === undefined && timeStyle === undefined
          ? { ...f, hourCycle: hasHour ? hourCycle : undefined, joiner: undefined }
          : { dateStyle, timeStyle }),
      });
    }
    #parts(time) {
      const t = new Date_(time === undefined ? Date_.now() : Number_(time)).getTime();
      if (t !== t) throw new RangeError_("Invalid time value");
      const offset = this.#zone === undefined ? -new Date_(t).getTimezoneOffset() : zoneOffset(this.#zone, t);
      const at = new Date_(t + offset * 60000);
      const f = this.#f;
      const words = table(tableName(this.#o.locale)).date;
      const y = at.getUTCFullYear();
      const textMonth = f.month !== undefined && !NUMERIC.includes(f.month);
      const values = {};
      if (f.weekday !== undefined) {
        const names = f.weekday === "short" && f.day === undefined ? "shortAlone" : f.weekday;
        values.w = ["weekday", words.days[names][at.getUTCDay()]];
      }
      if (f.year !== undefined) {
        values.y = ["year", f.year === "2-digit" ? pad(Math_.abs(y) % 100) : String_(y > 0 ? y : 1 - y)];
      }
      if (textMonth) {
        values.m = ["month", words.months[f.month][at.getUTCMonth()]];
      } else if (f.month !== undefined) {
        const m = at.getUTCMonth() + 1;
        values.m = ["month", f.month === "2-digit" ? pad(m) : String_(m)];
        values.mm = ["month", pad(m)];
      }
      if (f.day !== undefined) {
        values.d = ["day", f.day === "2-digit" ? pad(at.getUTCDate()) : String_(at.getUTCDate())];
        values.dd = ["day", pad(at.getUTCDate())];
      }
      let pattern;
      if (this.#style !== undefined) {
        pattern = words.styles[this.#style][0];
      } else {
        const month = f.month === undefined ? "" : !textMonth ? "n" : f.month === "long" ? "l" : "s";
        const key = (values.w ? "w" : "") + (values.y ? "y" : "") + month + (values.d ? "d" : "");
        pattern = (f.weekday === "long" && words.fields[`W${key.slice(1)}`]) || (words.fields[key] ?? "");
      }
      if (textMonth && f.day === undefined && f.month !== "narrow") {
        const names = pattern === "{m}" ? "Alone" : "Year";
        values.m = ["month", words.months[f.month + names][at.getUTCMonth()]];
      }
      const date = expand(pattern, values);
      if (f.era !== undefined) {
        const era = part("era", ERAS[f.era][y > 0 ? 1 : 0]);
        const year = date.findIndex((p) => p.type === "year");
        date.splice(year < 0 ? date.length : year + 1, 0, ...(date.length > 0 ? [literal(" ")] : []), era);
      }

      const h = at.getUTCHours();
      const half = f.hourCycle < "h2";
      const two = (v, width, alone) => (alone && width === "numeric" ? String_(v) : pad(v));
      let format = "";
      if (f.hour !== undefined) {
        const full = f.minute !== undefined || f.second !== undefined || f.fractionalSecondDigits !== undefined;
        format = (full ? words.time : words.hour)[half ? 0 : 1];
        if (f.second === undefined) format = format.replace(/[:.]\{s\}/, "");
        if (f.minute === undefined) format = format.replace(/[:.]\{i\}/, "");
        const n = half ? h % 12 || (f.hourCycle === "h12" ? 12 : 0) : h || (f.hourCycle === "h24" ? 24 : 0);
        // Full times read "03:00:00" in some locales, shorter ones "3:00".
        const padded = f.hour === "2-digit" || format.includes("{hh}") || (!half && words.pad === 1 &&
          this.#hour12 === undefined && (f.second !== undefined || this.#timeStyle));
        values.h = values.hh = ["hour", padded ? pad(n) : String_(n)];
        values.a = ["dayPeriod", words.periods[h < 12 ? 0 : 1]];
      } else {
        format = [f.minute && "{i}", f.second && "{s}"].filter(Boolean).join(":");
      }
      const alone = f.hour === undefined && f.second === undefined;
      if (f.minute !== undefined) values.i = ["minute", two(at.getUTCMinutes(), f.minute, alone)];
      if (f.second !== undefined) {
        values.s = ["second", two(at.getUTCSeconds(), f.second, f.hour === undefined && f.minute === undefined)];
      }
      const clock = expand(format, values);
      const fraction = f.fractionalSecondDigits;
      if (fraction !== undefined) {
        const second = clock.findIndex((p) => p.type === "second");
        const ms = part("fractionalSecond", pad(at.getUTCMilliseconds(), 3).slice(0, fraction));
        clock.splice(second < 0 ? clock.length : second + 1, 0, ...(clock.length > 0 ? [literal(".")] : []), ms);
      }

      let out = date.length > 0 ? date : clock;
      if (date.length > 0 && clock.length > 0) {
        out = [];
        for (const [, side, text] of words.join[f.joiner].matchAll(/\{([01])\}|([^{]+)/g)) {
          if (side === undefined) out.push(literal(text));
          else out.push(...(side === "1" ? date : clock));
        }
      }
      const add = (list, sep, type, value) => {
        if (list.length > 0) list.push(literal(sep));
        list.push(part(type, value));
      };
      const z = f.timeZoneName;
      if (z !== undefined) {
        const long = z.startsWith("long");
        const gmt = offset === 0 ? "GMT" : `GMT${long ? offsetName(offset) : offsetName(offset).replace(/:00$/, "").replace(/([+-])0/, "$1")}`;
        const name = offset !== 0 || z.endsWith("Offset") ? gmt : long ? "Coordinated Universal Time" : "UTC";
        add(out, clock.length > 0 ? " " : ", ", "timeZoneName", name);
      }
      return out;
    }
    get format() {
      return (this.#format ??= (time) => join(this.#parts(time)));
    }
    formatToParts(time) {
      return this.#parts(time);
    }
    formatRange(a, b) {
      const x = this.format(a), y = this.format(b);
      return x === y ? x : `${x}\u2009–\u2009${y}`;
    }
    resolvedOptions() {
      const zone = this.#zone;
      if (zone !== undefined && fixedOffset(zone) === undefined) return { ...this.#o, timeZone: zone };
      const offset = zone === undefined ? -new Date_().getTimezoneOffset() : fixedOffset(zone);
      return { ...this.#o, timeZone: offset === 0 ? "UTC" : offsetName(offset) };
    }
  }

  // ---------------------------------------------------------- the others

  class Collator {
    #o;
    #lang;
    #compare;
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      const { locale, lang } = resolve(locales);
      this.#lang = lang;
      this.#o = {
        locale,
        usage: str(o, "usage", ["sort", "search"], "sort"),
        sensitivity: str(o, "sensitivity", ["base", "accent", "case", "variant"], "variant"),
        ignorePunctuation: Boolean(o.ignorePunctuation),
        collation: "default",
        numeric: Boolean(o.numeric),
        caseFirst: str(o, "caseFirst", ["upper", "lower", "false"], "false"),
      };
    }
    get compare() {
      return (this.#compare ??= ((o, lang) => {
        const level = ["base", "accent", "case", "variant"].indexOf(o.sensitivity);
        const upper = o.caseFirst === "upper";
        return (a, b) => collate(`${a}`, `${b}`, o.numeric, level, o.ignorePunctuation, upper, lang);
      })(this.#o, this.#lang));
    }
    resolvedOptions() {
      return { ...this.#o };
    }
  }

  const pluralLocale = (tag) => (CARDINAL[tag.split("-")[0]] === undefined ? undefined : tag);

  class PluralRules {
    #type;
    #locale;
    #digits;
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      this.#locale = resolve(locales, pluralLocale);
      this.#type = str(o, "type", ["cardinal", "ordinal"], "cardinal");
      this.#digits = new NumberFormat(DEFAULT, {
        minimumFractionDigits: o.minimumFractionDigits,
        maximumFractionDigits: o.maximumFractionDigits,
        minimumSignificantDigits: o.minimumSignificantDigits,
        maximumSignificantDigits: o.maximumSignificantDigits,
        useGrouping: false,
      });
    }
    select(n) {
      const x = Number_(n);
      if (!Number_.isFinite(x)) return "other";
      return plural(this.#locale.lang, this.#type, this.#digits.format(Math_.abs(x)));
    }
    selectRange() {
      return "other";
    }
    resolvedOptions() {
      const d = this.#digits.resolvedOptions();
      const lang = this.#locale.lang;
      const set = this.#type === "ordinal" ? ORDINAL[lang] ?? NO_ORDINALS : CARDINAL[lang];
      return defined({
        locale: this.#locale.locale,
        type: this.#type,
        minimumIntegerDigits: 1,
        minimumFractionDigits: d.minimumFractionDigits,
        maximumFractionDigits: d.maximumFractionDigits,
        minimumSignificantDigits: d.minimumSignificantDigits,
        maximumSignificantDigits: d.maximumSignificantDigits,
        pluralCategories: [...set[0]],
      });
    }
  }

  const RELATIVE_UNITS = ["second", "minute", "hour", "day", "week", "month", "quarter", "year"];

  class RelativeTimeFormat {
    #o;
    #lang;
    #number;
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      const { locale, lang } = resolve(locales);
      this.#lang = lang;
      this.#number = new NumberFormat(locale);
      this.#o = {
        locale,
        style: str(o, "style", WIDTHS, "long"),
        numeric: str(o, "numeric", ["always", "auto"], "always"),
        numberingSystem: "latn",
      };
    }
    formatToParts(value, unit) {
      const v = Number_(value);
      const u = String_(unit).replace(/s$/, "");
      if (!Number_.isFinite(v)) throw new RangeError_("Invalid time value");
      const index = RELATIVE_UNITS.indexOf(u);
      if (index < 0) throw new RangeError_(`Invalid unit argument '${unit}'`);
      const words = table(tableName(this.#o.locale)).relative[this.#o.style === "long" ? "long" : "short"];
      const [past, future, named] = words[index];
      if (this.#o.numeric === "auto" && Object_.hasOwn(named, String_(v))) return [literal(named[String_(v)])];
      const forms = v < 0 || Object_.is(v, -0) ? past : future;
      const number = this.#number.formatToParts(Math_.abs(v));
      const plain = join(number.filter((p) => p.type === "integer" || p.type === "fraction" || p.type === "decimal")
        .map((p) => (p.type === "decimal" ? { ...p, value: "." } : p)));
      const [before, after = ""] = (forms[plural(this.#lang, "cardinal", plain)] ?? forms.other).split("#");
      const out = before === "" ? [] : [literal(before)];
      out.push(...number.map((p) => ({ ...p, unit: u })));
      if (after !== "") out.push(literal(after));
      return out;
    }
    format(value, unit) {
      return join(this.formatToParts(value, unit));
    }
    resolvedOptions() {
      return { ...this.#o };
    }
  }

  // Spanish "y" and "o" change before a word that starts with their sound.
  function spanish(between, next) {
    if (between === " y " && /^h?i(?![ae])/i.test(next)) return " e ";
    return between === " o " && /^(h?o|8|11\b)/i.test(next) ? " u " : between;
  }

  class ListFormat {
    #o;
    #lang;
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      const { locale, lang } = resolve(locales);
      this.#lang = lang;
      this.#o = {
        locale,
        type: str(o, "type", ["conjunction", "disjunction", "unit"], "conjunction"),
        style: str(o, "style", WIDTHS, "long"),
      };
    }
    formatToParts(list) {
      const items = list === undefined ? [] : Array_.from(list);
      const { locale, type, style } = this.#o;
      const [middle, last, pair] = table(tableName(locale)).list[type][WIDTHS.indexOf(style)];
      const out = [];
      items.forEach((item, i) => {
        if (typeof item !== "string") throw new TypeError_("Iterable yielded a non-string value");
        if (i > 0) {
          let between = i < items.length - 1 ? middle : items.length === 2 ? pair : last;
          if (this.#lang === "es") between = spanish(between, item);
          if (between !== "") out.push(literal(between));
        }
        out.push(part("element", item));
      });
      return out;
    }
    format(list) {
      return join(this.formatToParts(list));
    }
    resolvedOptions() {
      return { ...this.#o };
    }
  }

  const GRAPHEME = String.raw`\r\n|\p{RI}{2}|[^\p{Cc}](?:[\p{M}\p{Emoji_Modifier}\ufe0f\u200c\u{e0020}-\u{e007f}]|\u200d\p{Extended_Pictographic}?)*|[\s\S]`;
  const LETTER = String.raw`(?![\p{sc=Han}\p{sc=Hiragana}])[\p{L}\p{N}_]`;
  const BOUNDARIES = {
    grapheme: GRAPHEME,
    word: String.raw`${LETTER}(?:${LETTER}|\p{M}|(?<=\p{L})['’.](?=\p{L})|(?<=\p{N})[.,'’](?=\p{N}))*|[ \t\u3000]+|${GRAPHEME}`,
    sentence: String.raw`[\s\S]*?(?:[.!?…]+["'”’)\]]*(?:[ \t\u00a0]+(?![ \t\u00a0a-z])(?:\r?\n)?|$)|[。！？]+[」』"'”’)]*\s*|\r\n|[\n\r\u2029]|$)`,
  };

  class Segments {
    #input;
    #granularity;
    constructor(input, granularity) {
      this.#input = input;
      this.#granularity = granularity;
    }
    *[Symbol_.iterator]() {
      const input = this.#input, word = this.#granularity === "word";
      const re = new RegExp_(BOUNDARIES[this.#granularity], "yu");
      for (let index = 0; index < input.length; ) {
        re.lastIndex = index;
        const segment = re.exec(input)[0];
        const data = { segment, index, input };
        if (word) data.isWordLike = /[\p{L}\p{N}]/u.test(segment);
        yield data;
        index += segment.length;
      }
    }
    containing(index = 0) {
      const i = Math_.trunc(Number_(index)) || 0;
      if (i >= 0) for (const s of this) if (i < s.index + s.segment.length) return s;
      return undefined;
    }
  }

  class Segmenter {
    #locale;
    #granularity;
    constructor(locales = undefined, opts = undefined) {
      this.#locale = resolve(locales).locale;
      this.#granularity = str(options(opts), "granularity", ["grapheme", "word", "sentence"], "grapheme");
    }
    segment(input) {
      return new Segments(`${input}`, this.#granularity);
    }
    resolvedOptions() {
      return { locale: this.#locale, granularity: this.#granularity };
    }
  }

  // ---------------------------------------------------------- the namespace

  const hidden = (value) => ({ value, writable: true, configurable: true });

  // NumberFormat, DateTimeFormat and Collator also work without `new`.
  function callable(C) {
    const F = function (locales = undefined, opts = undefined) {
      return Reflect_.construct(C, [locales, opts], new.target ?? F);
    };
    Object_.defineProperty(F, "name", { value: C.name });
    Object_.defineProperty(F, "prototype", { value: C.prototype, writable: false });
    Object_.defineProperty(C.prototype, "constructor", hidden(F));
    return F;
  }

  const Intl = {};
  Object_.defineProperty(Intl, Symbol_.toStringTag, { value: "Intl", configurable: true });
  Object_.defineProperty(Intl, "getCanonicalLocales", hidden(getCanonicalLocales));
  for (const C of [Collator, DateTimeFormat, ListFormat, NumberFormat, PluralRules, RelativeTimeFormat, Segmenter]) {
    const F = C === Collator || C === DateTimeFormat || C === NumberFormat ? callable(C) : C;
    Object_.defineProperty(C.prototype, Symbol_.toStringTag, { value: `Intl.${C.name}`, configurable: true });
    const known = C === PluralRules ? pluralLocale : tableName;
    Object_.defineProperty(F, "supportedLocalesOf", hidden({
      supportedLocalesOf(locales) {
        return getCanonicalLocales(locales).filter((l) => known(l) !== undefined);
      },
    }.supportedLocalesOf));
    Object_.defineProperty(Intl, C.name, hidden(F));
  }

  // What the `toLocale…String` and `localeCompare` builtins call.
  const KINDS = [["any", "all"], ["date", "date"], ["time", "time"]];
  // Pages call `toLocaleString("de-DE")` in loops: keep those formatters.
  const formatters = Object_.create(null);
  const numberFormat = (locales, opts) =>
    opts !== undefined || typeof locales !== "string" ? new NumberFormat(locales, opts)
      : (formatters[locales] ??= new NumberFormat(locales));
  return {
    intl: Intl,
    number: (x, locales, opts) => numberFormat(locales, opts).format(x),
    date: (t, locales, opts, kind) => new DateTimeFormat(locales, opts, ...KINDS[kind]).format(t),
    compare: (a, b, locales, opts) => new Collator(locales, opts).compare(a, b),
  };
});
