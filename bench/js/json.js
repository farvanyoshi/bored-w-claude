// JSON: parse and stringify a generated structure of records with nested
// arrays, strings that need escaping, numbers, booleans and nulls.
'use strict';

let seed = 4242;
function rnd(n) {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return (seed >>> 8) % n;
}

function makeRecord(i) {
  const tags = [];
  for (let k = 0; k < rnd(5); k++) tags.push('tag' + rnd(100));
  return {
    id: i,
    name: 'user "' + i + '"\t\\ é',
    score: rnd(100000) / 8,
    active: rnd(2) === 0,
    parent: i % 7 === 0 ? null : i - 1,
    tags,
    address: { street: rnd(999) + ' Main St', zip: String(10000 + rnd(89999)), geo: [rnd(180) - 90, rnd(360) - 180] },
    history: Array.from({ length: rnd(4) }, (_, j) => ({ at: i * 10 + j, ok: j % 2 === 0 })),
  };
}

const data = { version: 3, generated: 'fixed', items: Array.from({ length: 3000 }, (_, i) => makeRecord(i)) };

const text = JSON.stringify(data);
const back = JSON.parse(text);
const again = JSON.stringify(back);
if (again !== text) throw new Error('json: round trip differs');

let revived = 0;
JSON.parse(text, function (k, v) { if (typeof v === 'number') revived++; return v; });

const pretty = JSON.stringify(back, null, 2);
const filtered = JSON.stringify(back.items.slice(0, 300), ['id', 'name', 'tags']);
const replacer = JSON.stringify(back.items.slice(0, 300), (k, v) => (typeof v === 'number' ? v + 1 : v));

let active = 0, scoreSum = 0, tagCount = 0;
for (const it of back.items) {
  if (it.active) active++;
  scoreSum += it.score;
  tagCount += it.tags.length;
}
const result = [text.length, pretty.length, filtered.length, replacer.length, revived, active, scoreSum, tagCount].join(':');
const EXPECTED = '646137:1327856:17608:63643:18948:1500:18621913.375:4438';
if (result !== EXPECTED) throw new Error('json: got ' + result);
result;
