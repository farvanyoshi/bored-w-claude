// Closures and classes: counter factories, memoization, composition, a class
// hierarchy with accessors, super calls, static members and private fields.
'use strict';

function makeCounter(step) {
  let n = 0;
  return { inc: () => (n += step), get: () => n };
}

function memoize(f) {
  const cache = new Map();
  return function (x) {
    if (cache.has(x)) return cache.get(x);
    const v = f(x);
    cache.set(x, v);
    return v;
  };
}

const compose = (...fs) => x => fs.reduceRight((acc, f) => f(acc), x);

class Shape {
  static count = 0;
  #id;
  constructor(name) { this.name = name; this.#id = ++Shape.count; }
  get id() { return this.#id; }
  area() { return 0; }
  describe() { return this.name + '#' + this.#id + '=' + Math.round(this.area()); }
}
class Rect extends Shape {
  constructor(w, h) { super('rect'); this.w = w; this.h = h; }
  area() { return this.w * this.h; }
}
class Square extends Rect {
  constructor(s) { super(s, s); this.name = 'square'; }
  describe() { return 'S:' + super.describe(); }
}
class Circle extends Shape {
  constructor(r) { super('circle'); this.r = r; }
  area() { return 3 * this.r * this.r; }
  get diameter() { return this.r * 2; }
  set diameter(d) { this.r = d / 2; }
}

let acc = 0;
const counters = [];
for (let i = 1; i <= 200; i++) counters.push(makeCounter(i));
for (let round = 0; round < 100; round++) for (const c of counters) c.inc();
for (const c of counters) acc = (acc + c.get()) % 1000003;

const fib = memoize(n => (n < 2 ? n : fib(n - 1) + fib(n - 2)));
for (let i = 0; i < 80; i++) acc = (acc + fib(i % 70)) % 1000003;

const slow = n => (n < 2 ? n : slow(n - 1) + slow(n - 2));
acc = (acc + slow(21)) % 1000003;

const pipeline = compose(x => x + 1, x => x * 3, x => x % 1009, x => x ^ 5);
for (let i = 0; i < 30000; i++) acc = (acc + pipeline(i)) % 1000003;

const shapes = [];
for (let i = 1; i <= 3000; i++) {
  shapes.push(i % 3 === 0 ? new Circle(i % 17 + 1) : i % 3 === 1 ? new Rect(i % 13 + 1, i % 7 + 1) : new Square(i % 11 + 1));
}
let desc = 0;
for (const s of shapes) {
  const d = s.describe();
  desc = (desc * 31 + d.length + d.charCodeAt(d.length - 1)) % 1000003;
  if (s instanceof Circle) { s.diameter = s.diameter + 2; acc = (acc + s.r) % 1000003; }
}
const result = [acc, desc, Shape.count, shapes[2999].id].join(':');
const EXPECTED = '109934:520972:3000:3000';
if (result !== EXPECTED) throw new Error('closures: got ' + result);
result;
