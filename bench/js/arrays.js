// Arrays: sort with comparators (numbers, strings, objects), map, filter,
// reduce, slice, indexOf, includes, flat and from.
'use strict';

let seed = 7;
function rnd(n) {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return (seed >>> 8) % n;
}

const nums = Array.from({ length: 20000 }, () => rnd(1000000));
const sortedNums = nums.slice().sort((a, b) => a - b);
for (let i = 1; i < sortedNums.length; i++) if (sortedNums[i - 1] > sortedNums[i]) throw new Error('arrays: not sorted');

const strs = nums.slice(0, 8000).map(n => 'k' + n.toString(36));
const sortedStrs = strs.slice().sort();
const byLen = strs.slice().sort((a, b) => a.length - b.length || (a < b ? -1 : a > b ? 1 : 0));

const objs = nums.slice(0, 6000).map((n, i) => ({ id: i, key: n % 97, w: n }));
objs.sort((a, b) => a.key - b.key || b.w - a.w);

const evens = nums.filter(n => n % 2 === 0);
const squares = evens.map(n => (n % 1000) * (n % 1000));
const total = squares.reduce((a, b) => (a + b) % 1000003, 0);

const groups = new Map();
for (const o of objs) {
  if (!groups.has(o.key)) groups.set(o.key, []);
  groups.get(o.key).push(o.w);
}
const flat = [...groups.values()].map(g => g.slice(0, 3)).flat();

let found = 0;
for (let i = 0; i < 400; i++) if (sortedNums.includes(nums[i * 3])) found++;
let idx = 0;
for (let i = 0; i < 300; i++) idx += sortedStrs.indexOf(strs[i * 7]);

const rev = sortedNums.slice(0, 5000).reverse();
const result = [sortedNums[0], sortedNums[19999], sortedStrs[100], byLen[0], objs[0].id, objs[5999].id,
  evens.length, total, groups.size, flat.length, found, idx, rev[0]].join(':');
const EXPECTED = '58:999900:k184k:k2q:1557:3229:10000:856335:97:291:400:1175821:245375';
if (result !== EXPECTED) throw new Error('arrays: got ' + result);
result;
