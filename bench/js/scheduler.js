// Object-heavy simulation: a small task scheduler. Tasks with priorities and
// dependencies run on four simulated workers; a binary heap orders the ready
// queue and a clock advances from one completion to the next.
'use strict';

class Rng {
  constructor(seed) { this.s = seed >>> 0; }
  next() {
    this.s = (Math.imul(this.s, 1664525) + 1013904223) >>> 0;
    return this.s >>> 8;
  }
  int(n) { return this.next() % n; }
}

class Task {
  constructor(id, prio, cost, deps) {
    this.id = id;
    this.prio = prio;
    this.cost = cost;
    this.deps = deps;
    this.waiting = deps.length;
    this.dependents = [];
    this.start = -1;
    this.finish = -1;
  }
}

class Heap {
  constructor(before) { this.items = []; this.before = before; }
  get size() { return this.items.length; }
  push(x) {
    const a = this.items;
    a.push(x);
    let i = a.length - 1;
    while (i > 0) {
      const p = (i - 1) >> 1;
      if (!this.before(a[i], a[p])) break;
      [a[i], a[p]] = [a[p], a[i]];
      i = p;
    }
  }
  pop() {
    const a = this.items;
    const top = a[0];
    const last = a.pop();
    if (a.length > 0) {
      a[0] = last;
      let i = 0;
      for (;;) {
        const l = 2 * i + 1, r = l + 1;
        let m = i;
        if (l < a.length && this.before(a[l], a[m])) m = l;
        if (r < a.length && this.before(a[r], a[m])) m = r;
        if (m === i) break;
        [a[i], a[m]] = [a[m], a[i]];
        i = m;
      }
    }
    return top;
  }
}

class Scheduler {
  constructor(workers) {
    this.workers = workers;
    this.ready = new Heap((a, b) => a.prio > b.prio || (a.prio === b.prio && a.id < b.id));
    this.running = new Heap((a, b) => a.finish < b.finish || (a.finish === b.finish && a.id < b.id));
    this.clock = 0;
    this.completed = 0;
    this.order = [];
  }
  submit(t) { if (t.waiting === 0) this.ready.push(t); }
  fill() {
    while (this.running.size < this.workers && this.ready.size > 0) {
      const t = this.ready.pop();
      t.start = this.clock;
      t.finish = this.clock + t.cost;
      this.running.push(t);
    }
  }
  run() {
    this.fill();
    while (this.running.size > 0) {
      const t = this.running.pop();
      this.clock = t.finish;
      this.completed++;
      this.order.push(t.id);
      for (const d of t.dependents) {
        if (--d.waiting === 0) this.ready.push(d);
      }
      this.fill();
    }
  }
}

function simulate(seed, count) {
  const rng = new Rng(seed);
  const tasks = [];
  for (let i = 0; i < count; i++) {
    const deps = [];
    const n = i === 0 ? 0 : rng.int(3);
    for (let k = 0; k < n; k++) {
      const d = tasks[rng.int(i)];
      if (!deps.includes(d)) deps.push(d);
    }
    const t = new Task(i, rng.int(10), 1 + rng.int(40), deps);
    for (const d of deps) d.dependents.push(t);
    tasks.push(t);
  }
  const s = new Scheduler(4);
  for (const t of tasks) s.submit(t);
  s.run();
  let h = s.clock;
  for (let i = 0; i < s.order.length; i++) h = (h * 31 + s.order[i] * (i + 1)) % 1000003;
  return { done: s.completed, clock: s.clock, hash: h };
}

let total = 0, clocks = 0, hash = 0;
for (let round = 0; round < 3; round++) {
  const r = simulate(1000 + round, 2500);
  total += r.done;
  clocks += r.clock;
  hash = (hash * 7 + r.hash) % 1000003;
}
const result = total + ':' + clocks + ':' + hash;
const EXPECTED = '7500:38351:442048';
if (result !== EXPECTED) throw new Error('scheduler: got ' + result);
result;
