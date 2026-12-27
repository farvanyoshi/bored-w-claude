// Date (the test VM runs in UTC).

test("construction", () => {
  const d = new Date(2024, 2, 5, 10, 30, 15, 123);
  eq([d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds()], [2024, 2, 5, 2, 10, 30, 15, 123]);
  eq(new Date(0).getTime(), 0);
  eq(new Date(d).getTime(), d.getTime());
  eq(new Date("2024-03-05").getTime(), 1709596800000);
  eq(new Date(99, 0).getFullYear(), 1999);
  eq(new Date(2020, 0, 31 + 29).getDate(), 29);
  ok(Number.isNaN(new Date(NaN).getTime()));
  ok(Number.isNaN(new Date(8.64e15 + 1).getTime()));
  eq(new Date(8.64e15).getTime(), 8.64e15);
  eq(typeof Date(), "string");
  eq(typeof Date.now(), "number");
  ok(Date.now() > 1.6e12);
});

test("UTC and parse", () => {
  eq(Date.UTC(2000, 0, 1), 946684800000);
  eq(Date.UTC(2000), 946684800000);
  eq(Date.parse("2000-01-01T00:00:00.000Z"), 946684800000);
  eq(Date.parse("2000-01-01T01:00:00+01:00"), 946684800000);
  eq(Date.parse("Sat, 01 Jan 2000 00:00:00 GMT"), 946684800000);
  eq(Date.parse("Sat Jan 01 2000 00:00:00 GMT+0000 (Coordinated Universal Time)"), 946684800000);
  eq(Date.parse("January 1, 2000 UTC"), 946684800000);
  eq(Date.parse("2000/01/01 00:00:00 Z"), 946684800000);
  eq(Date.parse("+275760-09-13T00:00:00.000Z"), 8.64e15);
  for (const bad of ["", "garbage", "2000-13-01", "2000-01-01T25:00"]) ok(Number.isNaN(Date.parse(bad)), bad);
});

test("formatting", () => {
  const d = new Date(Date.UTC(2024, 2, 5, 10, 30, 15, 123));
  eq(d.toISOString(), "2024-03-05T10:30:15.123Z");
  eq(d.toJSON(), "2024-03-05T10:30:15.123Z");
  eq(d.toUTCString(), "Tue, 05 Mar 2024 10:30:15 GMT");
  eq(d.toString(), "Tue Mar 05 2024 10:30:15 GMT+0000 (Coordinated Universal Time)");
  eq(d.toDateString(), "Tue Mar 05 2024");
  eq(d.toLocaleDateString(), "3/5/2024");
  eq(d.toLocaleTimeString(), "10:30:15 AM");
  eq(JSON.stringify({ d }), '{"d":"2024-03-05T10:30:15.123Z"}');
  eq(new Date(Date.UTC(-1, 0)).toISOString(), "-000001-01-01T00:00:00.000Z");
  eq(new Date(Date.UTC(10000, 0)).toISOString(), "+010000-01-01T00:00:00.000Z");
  eq(String(new Date(NaN)), "Invalid Date");
  throws(RangeError, () => new Date(NaN).toISOString());
  eq(new Date(NaN).toJSON(), null);
  eq(d.getTimezoneOffset(), 0);
});

test("setters normalize", () => {
  const d = new Date(0);
  d.setFullYear(2020, 1, 29);
  eq(d.toISOString(), "2020-02-29T00:00:00.000Z");
  d.setHours(25);
  eq(d.toISOString(), "2020-03-01T01:00:00.000Z");
  d.setMonth(13);
  eq(d.getFullYear(), 2021);
  eq(new Date(2020, 0, 31).setMonth(1), Date.UTC(2020, 2, 2));
  const n = new Date(NaN);
  eq(n.setMonth(1), NaN);
  n.setFullYear(2000);
  eq(n.getTime(), 946684800000);
  const t = new Date(0);
  eq(t.setTime(5), 5);
  t.setUTCMinutes(61, 1, 2);
  eq(t.toISOString(), "1970-01-01T01:01:01.002Z");
});

test("conversion", () => {
  const d = new Date(1000);
  eq(+d, 1000);
  eq(d - new Date(0), 1000);
  eq(typeof (d + 1), "string");
  eq(d[Symbol.toPrimitive]("number"), 1000);
  ok(new Date(1) < new Date(2));
  eq(Object.prototype.toString.call(d), "[object Date]");
  throws(TypeError, () => Date.prototype.getTime.call({}));
});

test("ISO fractional milliseconds are exact and bare offsets work after midnight/slash dates", () => {
  eq(new Date("2020-01-01T00:00:00.115Z").getUTCMilliseconds(), 115);
  eq(new Date("2020-01-01T00:00:00.029Z").getUTCMilliseconds(), 29);
  eq(new Date("2020-01-01T00:00:00.23Z").getUTCMilliseconds(), 230);
  eq(new Date("2020-01-01T00:00:00.57Z").getUTCMilliseconds(), 570);
  const a = Date.parse("Jan 1 2020 00:00 +0100");
  const b = Date.parse("Jan 1 2020 00:00 GMT+0100");
  eq(Number.isNaN(a), false);
  eq(a, b);
});
