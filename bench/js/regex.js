// Regular expressions over generated text: global match, replace with a
// callback, an exec loop with groups, sticky scanning and line tests.
'use strict';

let seed = 99;
function rnd(n) {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return (seed >>> 8) % n;
}

const names = ['ann', 'bob', 'cy', 'dee', 'eve', 'fay', 'gus', 'hal'];
const verbs = ['sent', 'read', 'moved', 'copied', 'deleted', 'opened'];
const lines = [];
for (let i = 0; i < 7500; i++) {
  const day = 1 + rnd(28), mon = 1 + rnd(12);
  const stamp = '2024-' + String(mon).padStart(2, '0') + '-' + String(day).padStart(2, '0');
  lines.push(stamp + ' ' + names[rnd(8)] + ' ' + verbs[rnd(6)] + ' file' + rnd(500) + '.txt (' + rnd(90000) + ' bytes)');
}
const text = lines.join('\n');

// global match
const dates = text.match(/\d{4}-\d{2}-\d{2}/g);
let hash = dates.length;
for (const d of dates) hash = (hash * 31 + d.charCodeAt(9) + d.charCodeAt(6)) % 1000003;

// exec loop with named groups
const re = /(?<who>[a-z]+) (?<what>sent|read|moved) file(?<n>\d+)\.txt/g;
const perWho = {};
let m;
while ((m = re.exec(text)) !== null) {
  const g = m.groups;
  perWho[g.who] = (perWho[g.who] || 0) + Number(g.n);
}
for (const k of Object.keys(perWho).sort()) hash = (hash * 17 + perWho[k]) % 1000003;

// replace with a callback
const redacted = text.replace(/\((\d+) bytes\)/g, (all, n) => '[' + (Number(n) >> 10) + 'k]');
hash = (hash + redacted.length) % 1000003;

// per-line tests and alternation
let big = 0, deleted = 0;
const bigRe = /\b\d{5} bytes/;
const delRe = /^(2024-0[1-6]).*(deleted|copied)/;
for (const l of lines) {
  if (bigRe.test(l)) big++;
  if (delRe.test(l)) deleted++;
}

// sticky scanning for tokens
const tok = /\s*(?:(\d+)|([A-Za-z_][\w.]*)|(.))/y;
let numbers = 0, idents = 0, other = 0;
const sample = text.slice(0, 20000);
tok.lastIndex = 0;
while (tok.lastIndex < sample.length) {
  const t = tok.exec(sample);
  if (!t) break;
  if (t[1] !== undefined) numbers++;
  else if (t[2] !== undefined) idents++;
  else other++;
}

const result = [dates.length, hash, big, deleted, numbers, idents, other].join(':');
const EXPECTED = '7500:751632:6678:1205:1707:1706:1706';
if (result !== EXPECTED) throw new Error('regex: got ' + result);
result;
