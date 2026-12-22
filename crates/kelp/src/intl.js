// kelp's `Intl`: en-US only, approximate. Compiled and run on first use
// (builtins/intl.rs). Times are shown in the host's zone unless `timeZone`
// names a zone (IANA names via the host's zoneinfo, see tzif.rs) or a fixed offset.
(function (internal) {
  "use strict";

  const { collate, zone: namedOffset } = internal;
  const Object_ = Object, Math_ = Math, Number_ = Number, String_ = String, Array_ = Array;
  const Date_ = Date, RegExp_ = RegExp, Set_ = Set, Reflect_ = Reflect, Symbol_ = Symbol;
  const RangeError_ = RangeError, TypeError_ = TypeError;
  const LOCALE = "en-US";

  // ---------------------------------------------------------- locales, options

  function canonicalTag(tag) {
    if (typeof tag !== "string" && (typeof tag !== "object" || tag === null)) {
      throw new TypeError_("Locale should be a string or object");
    }
    const s = String_(tag);
    if (!/^[a-z]{2,8}(-[a-z0-9]{1,8})*$/i.test(s)) throw new RangeError_(`Invalid language tag: ${s}`);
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

  const options = (o) => (o === undefined ? {} : Object_(o));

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

  const SYMBOLS = {
    USD: "$", EUR: "€", GBP: "£", JPY: "¥", CNY: "CN¥", INR: "₹", CAD: "CA$", AUD: "A$",
    NZD: "NZ$", HKD: "HK$", MXN: "MX$", BRL: "R$", KRW: "₩", ILS: "₪", TWD: "NT$", VND: "₫",
  };
  const NARROW = { CNY: "¥", CAD: "$", AUD: "$", NZD: "$", HKD: "$", MXN: "$", TWD: "$" };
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
  const COMPACT = { short: ["K", "M", "B", "T"], long: ["thousand", "million", "billion", "trillion"] };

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

  function numberParts(o, x) {
    if (typeof x !== "bigint") x = Number_(x);
    const out = [];
    const neg = x < 0 || Object_.is(x, -0);
    let zero = false, one = false, tier = 0, exp = 0;
    if (typeof x === "number" && !Number_.isFinite(x)) {
      out.push(x !== x ? part("nan", "NaN") : part("infinity", "∞"));
    } else {
      let [d, p] = decimal(x);
      if (o.style === "percent" && d !== "") p += 2;
      let whole, frac;
      if (o.notation === "compact") {
        tier = Math_.max(0, Math_.min(4, Math_.floor((p - 1) / 3)));
        [whole, frac] = digits([d, p - 3 * tier], o);
        if (whole.length > 3 && tier < 4) [whole, frac] = digits([d, p - 3 * ++tier], o);
      } else if (o.notation !== "standard") {
        const step = o.notation === "engineering" ? 3 : 1;
        exp = d === "" ? 0 : Math_.floor((p - 1) / step) * step;
        [whole, frac] = digits([d, p - exp], o);
        if (whole.length > step) [whole, frac] = digits([d, p - (exp += step)], o);
      } else {
        [whole, frac] = digits([d, p], o);
      }
      zero = !/[1-9]/.test(whole + frac);
      one = whole === "1" && frac === "";
      const g = o.useGrouping;
      let head = g !== false && whole.length > (g === "min2" ? 4 : 3) ? whole.length % 3 || 3 : whole.length;
      out.push(part("integer", whole.slice(0, head)));
      for (; head < whole.length; head += 3) out.push(part("group", ","), part("integer", whole.slice(head, head + 3)));
      if (frac !== "") out.push(part("decimal", "."), part("fraction", frac));
      if (tier > 0) {
        if (o.compactDisplay === "long") out.push(literal(" "));
        out.push(part("compact", COMPACT[o.compactDisplay][tier - 1]));
      }
      if (o.notation === "scientific" || o.notation === "engineering") {
        out.push(part("exponentSeparator", "E"));
        if (exp < 0) out.push(part("exponentMinusSign", "-"));
        out.push(part("exponentInteger", String_(Math_.abs(exp))));
      }
    }
    if (o.style === "percent") out.push(part("percentSign", "%"));
    if (o.style === "unit") {
      if (o.unitDisplay === "long") {
        out.push(literal(" "), part("unit", longUnit(o.unit, one && tier === 0)));
      } else {
        const narrow = o.unitDisplay === "narrow";
        if (!narrow && !/^(percent|celsius|fahrenheit)$/.test(o.unit)) out.push(literal(" "));
        out.push(part("unit", shortUnit(o.unit, one, narrow)));
      }
    }
    if (o.style === "currency") {
      const c = o.currency;
      if (o.currencyDisplay === "name") {
        const name = CURRENCY_NAMES[c];
        const plural = one || c === "JPY" || c === "CNY" ? "" : "s";
        out.push(literal(" "), part("currency", name === undefined ? c : name + plural));
      } else {
        const sym = o.currencyDisplay === "code" ? c
          : (o.currencyDisplay === "narrowSymbol" && NARROW[c]) || SYMBOLS[c] || c;
        out.unshift(part("currency", sym), ...(/[A-Za-z]$/.test(sym) ? [literal("\u00a0")] : []));
      }
    }
    const s = o.signDisplay;
    const minus = neg && s !== "never" && !(zero && (s === "exceptZero" || s === "negative"));
    const plus = !neg && x === x && (s === "always" || (s === "exceptZero" && !zero));
    if (minus && o.currencySign === "accounting") {
      out.unshift(literal("("));
      out.push(literal(")"));
    } else if (minus) {
      out.unshift(part("minusSign", "-"));
    } else if (plus) {
      out.unshift(part("plusSign", "+"));
    }
    return out;
  }

  class NumberFormat {
    #o;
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
      this.#o = {
        locale: LOCALE,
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
      return (this.#format ??= ((o) => (x) => join(numberParts(o, x)))(this.#o));
    }
    formatToParts(x) {
      return numberParts(this.#o, x);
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

  const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August",
    "September", "October", "November", "December"];
  const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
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
  const named = (name, width) => (width === "long" ? name : name.slice(0, width === "short" ? 3 : 1));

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
      let f = {};
      for (const k in FIELDS) f[k] = str(o, k, FIELDS[k]);
      f.fractionalSecondDigits = int(o, "fractionalSecondDigits", 1, 3);
      const dateStyle = str(o, "dateStyle", STYLES);
      const timeStyle = str(o, "timeStyle", STYLES);
      const has = (...keys) => keys.some((k) => f[k] !== undefined);
      const hasDate = has("weekday", "year", "month", "day");
      const hasTime = has("dayPeriod", "hour", "minute", "second", "fractionalSecondDigits");
      if (dateStyle !== undefined || timeStyle !== undefined) {
        if (hasDate || hasTime || has("era", "timeZoneName")) {
          throw new TypeError_("Can't set option when dateStyle or timeStyle is used");
        }
        f = { ...DATE_STYLES[dateStyle], ...TIME_STYLES[timeStyle] };
      } else if (!((required !== "time" && hasDate) || (required !== "date" && hasTime))) {
        if (defaults !== "time") f.year = f.month = f.day = "numeric";
        if (defaults !== "date") Object_.assign(f, hms);
      }
      const h12 = o.hour12;
      const cycle = str(o, "hourCycle", ["h11", "h12", "h23", "h24"], "h12");
      const hourCycle = h12 === undefined ? cycle : h12 ? "h12" : "h23";
      f.hourCycle = hourCycle;
      f.joiner = dateStyle === "full" || dateStyle === "long" || (dateStyle === undefined && f.month === "long") ? " at " : ", ";
      this.#f = f;
      const hasHour = f.hour !== undefined;
      this.#o = defined({
        locale: LOCALE,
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
      const d = new Date_(t + offset * 60000);
      const f = this.#f;
      const date = [], clock = [];
      const y = d.getUTCFullYear();
      const year = f.year && (f.year === "2-digit" ? pad(Math_.abs(y) % 100) : String_(y > 0 ? y : 1 - y));
      const textMonth = f.month !== undefined && !NUMERIC.includes(f.month);
      const month = f.month && (textMonth ? named(MONTHS[d.getUTCMonth()], f.month)
        : f.month === "2-digit" ? pad(d.getUTCMonth() + 1) : String_(d.getUTCMonth() + 1));
      const day = f.day && (f.day === "2-digit" ? pad(d.getUTCDate()) : String_(d.getUTCDate()));
      const add = (list, sep, type, value) => {
        if (value === undefined) return;
        if (list.length > 0) list.push(literal(sep));
        list.push(part(type, value));
      };
      add(date, "", "weekday", f.weekday && named(DAYS[d.getUTCDay()], f.weekday));
      add(date, ", ", "month", month);
      add(date, textMonth ? " " : date.at(-1)?.type === "weekday" ? ", " : "/", "day", day);
      add(date, textMonth ? (day ? ", " : " ") : "/", "year", year);
      add(date, " ", "era", f.era && (y > 0 ? { long: "Anno Domini", short: "AD", narrow: "A" } : { long: "Before Christ", short: "BC", narrow: "B" })[f.era]);
      const h = d.getUTCHours();
      const half = f.hourCycle < "h2";
      if (f.hour !== undefined) {
        const n = half ? h % 12 || (f.hourCycle === "h12" ? 12 : 0) : h || (f.hourCycle === "h24" ? 24 : 0);
        add(clock, "", "hour", f.hour === "2-digit" || !half ? pad(n) : String_(n));
      }
      const two = (v, width, alone) => (alone && width === "numeric" ? String_(v) : pad(v));
      const alone = f.hour === undefined && f.second === undefined;
      add(clock, ":", "minute", f.minute && two(d.getUTCMinutes(), f.minute, alone));
      add(clock, ":", "second", f.second && two(d.getUTCSeconds(), f.second, f.hour === undefined && f.minute === undefined));
      const fraction = f.fractionalSecondDigits;
      if (fraction !== undefined) add(clock, ".", "fractionalSecond", pad(d.getUTCMilliseconds(), 3).slice(0, fraction));
      if (f.hour !== undefined && half) add(clock, " ", "dayPeriod", h < 12 ? "AM" : "PM");
      const out = date;
      if (clock.length > 0) {
        if (out.length > 0) out.push(literal(f.joiner));
        out.push(...clock);
      }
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
    #compare;
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      this.#o = {
        locale: LOCALE,
        usage: str(o, "usage", ["sort", "search"], "sort"),
        sensitivity: str(o, "sensitivity", ["base", "accent", "case", "variant"], "variant"),
        ignorePunctuation: Boolean(o.ignorePunctuation),
        collation: "default",
        numeric: Boolean(o.numeric),
        caseFirst: str(o, "caseFirst", ["upper", "lower", "false"], "false"),
      };
    }
    get compare() {
      return (this.#compare ??= ((o) => {
        const level = ["base", "accent", "case", "variant"].indexOf(o.sensitivity);
        const upper = o.caseFirst === "upper";
        return (a, b) => collate(`${a}`, `${b}`, o.numeric, level, o.ignorePunctuation, upper);
      })(this.#o));
    }
    resolvedOptions() {
      return { ...this.#o };
    }
  }

  class PluralRules {
    #type;
    #digits;
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      this.#type = str(o, "type", ["cardinal", "ordinal"], "cardinal");
      this.#digits = new NumberFormat(LOCALE, {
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
      const s = this.#digits.format(Math_.abs(x));
      if (this.#type === "cardinal") return s === "1" ? "one" : "other";
      const ten = Number_(s) % 10, hundred = Number_(s) % 100;
      if (ten === 1 && hundred !== 11) return "one";
      if (ten === 2 && hundred !== 12) return "two";
      return ten === 3 && hundred !== 13 ? "few" : "other";
    }
    selectRange() {
      return "other";
    }
    resolvedOptions() {
      const d = this.#digits.resolvedOptions();
      const categories = this.#type === "cardinal" ? ["one", "other"] : ["few", "one", "two", "other"];
      return defined({
        locale: LOCALE,
        type: this.#type,
        minimumIntegerDigits: 1,
        minimumFractionDigits: d.minimumFractionDigits,
        maximumFractionDigits: d.maximumFractionDigits,
        minimumSignificantDigits: d.minimumSignificantDigits,
        maximumSignificantDigits: d.maximumSignificantDigits,
        pluralCategories: categories,
      });
    }
  }

  const SHORT_TIME = {
    second: "sec.", minute: "min.", hour: "hr.", day: "day", week: "wk.", month: "mo.", quarter: "qtr.", year: "yr.",
  };

  class RelativeTimeFormat {
    #o;
    #number = new NumberFormat();
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      this.#o = {
        locale: LOCALE,
        style: str(o, "style", WIDTHS, "long"),
        numeric: str(o, "numeric", ["always", "auto"], "always"),
        numberingSystem: "latn",
      };
    }
    formatToParts(value, unit) {
      const v = Number_(value);
      const u = String_(unit).replace(/s$/, "");
      if (!Number_.isFinite(v)) throw new RangeError_("Invalid time value");
      if (!Object_.hasOwn(SHORT_TIME, u)) throw new RangeError_(`Invalid unit argument '${unit}'`);
      const long = this.#o.style === "long";
      if (this.#o.numeric === "auto") {
        const name = long ? u : SHORT_TIME[u];
        let phrase;
        if (u === "day") phrase = { "-1": "yesterday", 0: "today", 1: "tomorrow" }[v];
        else if (u === "week" || u === "month" || u === "quarter" || u === "year") {
          phrase = { "-1": `last ${name}`, 0: `this ${name}`, 1: `next ${name}` }[v];
        } else if (v === 0) phrase = u === "second" ? "now" : `this ${name}`;
        if (phrase !== undefined) return [literal(phrase)];
      }
      const n = Math_.abs(v);
      let name = long ? u : SHORT_TIME[u];
      if (n !== 1) name = long || u === "day" ? `${name}s` : u === "quarter" ? "qtrs." : name;
      const number = this.#number.formatToParts(n).map((p) => ({ ...p, unit: u }));
      return v < 0 || Object_.is(v, -0)
        ? [...number, literal(` ${name} ago`)]
        : [literal("in "), ...number, literal(` ${name}`)];
    }
    format(value, unit) {
      return join(this.formatToParts(value, unit));
    }
    resolvedOptions() {
      return { ...this.#o };
    }
  }

  class ListFormat {
    #o;
    constructor(locales = undefined, opts = undefined) {
      const o = options(opts);
      this.#o = {
        locale: LOCALE,
        type: str(o, "type", ["conjunction", "disjunction", "unit"], "conjunction"),
        style: str(o, "style", WIDTHS, "long"),
      };
    }
    formatToParts(list) {
      const items = list === undefined ? [] : Array_.from(list);
      const { type, style } = this.#o;
      const word = type === "disjunction" ? "or"
        : type === "unit" || style === "narrow" ? "" : style === "short" ? "&" : "and";
      const comma = type === "unit" && style === "narrow" ? " " : ", ";
      const out = [];
      items.forEach((item, i) => {
        if (typeof item !== "string") throw new TypeError_("Iterable yielded a non-string value");
        if (i > 0) {
          const last = i === items.length - 1 && word !== "";
          out.push(literal(!last ? comma : items.length === 2 ? ` ${word} ` : `, ${word} `));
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
    #granularity;
    constructor(locales = undefined, opts = undefined) {
      this.#granularity = str(options(opts), "granularity", ["grapheme", "word", "sentence"], "grapheme");
    }
    segment(input) {
      return new Segments(`${input}`, this.#granularity);
    }
    resolvedOptions() {
      return { locale: LOCALE, granularity: this.#granularity };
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
    Object_.defineProperty(F, "supportedLocalesOf", hidden({
      supportedLocalesOf(locales) {
        return getCanonicalLocales(locales).filter((l) => /^en(-|$)/.test(l));
      },
    }.supportedLocalesOf));
    Object_.defineProperty(Intl, C.name, hidden(F));
  }

  // What the `toLocale…String` and `localeCompare` builtins call.
  const KINDS = [["any", "all"], ["date", "date"], ["time", "time"]];
  return {
    intl: Intl,
    number: (x, locales, opts) => new NumberFormat(locales, opts).format(x),
    date: (t, locales, opts, kind) => new DateTimeFormat(locales, opts, ...KINDS[kind]).format(t),
    compare: (a, b, locales, opts) => new Collator(locales, opts).compare(a, b),
  };
});
