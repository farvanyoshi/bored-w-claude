// String building and splitting: concatenation in loops, join, split on
// several separators, search, slice, case mapping, padding and a checksum
// over the characters.
'use strict';

function mix(h, c) { return (Math.imul(h, 33) + c) >>> 0; }

const words = ['alpha', 'beta', 'gamma', 'delta', 'epsilon', 'zeta', 'eta', 'theta',
  'iota', 'kappa', 'lambda', 'mu', 'nu', 'xi', 'omicron', 'pi', 'rho', 'sigma'];

let seed = 12345;
function rnd(n) {
  seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
  return (seed >>> 8) % n;
}

// 1. build a long text by repeated concatenation
let text = '';
for (let i = 0; i < 36000; i++) {
  text += words[rnd(words.length)];
  text += i % 11 === 10 ? '.\n' : (i % 5 === 4 ? ', ' : ' ');
}

// 2. split into lines and words, rebuild with other separators
const lines = text.split('\n');
let wordCount = 0, longest = 0;
const rebuilt = [];
for (const line of lines) {
  const ws = line.split(/[ ,.]+/).filter(w => w.length > 0);
  wordCount += ws.length;
  for (const w of ws) if (w.length > longest) longest = w.length;
  rebuilt.push(ws.map(w => w[0].toUpperCase() + w.slice(1)).join('_'));
}
const joined = rebuilt.join('|');

// 3. search and replace
let hits = 0, from = 0;
for (;;) {
  const i = joined.indexOf('Lambda_Mu', from);
  if (i < 0) break;
  hits++;
  from = i + 1;
}
const replaced = joined.split('Sigma').join('S').replace('Alpha', 'A');

// 4. padding, substrings, char codes
let h = 0;
for (let i = 0; i < replaced.length; i += 7) h = mix(h, replaced.charCodeAt(i));
const padded = [];
for (let i = 0; i < 3000; i++) padded.push(String(i * 37 % 1000).padStart(5, '0') + replaced.substring(i, i + 3));
for (const p of padded) for (let k = 0; k < p.length; k++) h = mix(h, p.charCodeAt(k));

const result = [wordCount, longest, hits, replaced.length, lines.length, h].join(':');
const EXPECTED = '36000:7:100:179986:3273:4155064501';
if (result !== EXPECTED) throw new Error('strings: got ' + result);
result;
