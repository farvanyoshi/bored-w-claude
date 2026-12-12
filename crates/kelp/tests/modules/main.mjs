import def, { count, inc, PI as pi } from './counter.mjs';
import * as ns from './counter.mjs';
import * as star from './star.mjs';
import { a, b, both, "string name" as sn } from './star.mjs';
import { fromCycle } from './cycle-a.mjs';
import data from './data.json' with { type: 'json' };
import './side.mjs';
import { tdz } from './tdz.mjs';
import './tdz-cycle-a.mjs';
import { log as cycleLog } from './tdz-cycle-b.mjs';

console.log('this', typeof this);
console.log(def(), 'pi', pi);
console.log('live', count); inc(); inc(); console.log('live', count, ns.count);
console.log('ns', Object.keys(ns).join(), Object.prototype.toString.call(ns), Object.getPrototypeOf(ns), Object.isExtensible(ns));
try { ns.count = 5; } catch (e) { console.log('ns write', e.name); }
try { count = 1; } catch (e) { console.log('import write', e.name); }
console.log('star', a, b, sn, both.b, Object.keys(star).join());
console.log('cycle', fromCycle());
console.log('tdz', tdz.join());
console.log('tdz cycle', cycleLog.join('|'));
console.log('json', data.name, data.list.length);
console.log('meta', import.meta.url.endsWith('/main.mjs'), Object.getPrototypeOf(import.meta));
const late = await import('./sub/late.mjs');
console.log('dynamic', late.value, late.default, late === await import('./sub/late.mjs'));
console.log('tla', (await import('./tla.mjs')).ready);
for (const bad of ['./missing.mjs', './bad-import.mjs', './ambiguous.mjs', './undeclared-export.mjs', './duplicate-export.mjs']) {
  try { await import(bad); console.log('no error', bad); } catch (e) { console.log(bad, e.name); }
}
let first;
try { await import('./throws.mjs'); } catch (e) { first = e; }
try { await import('./throws.mjs'); } catch (e) { console.log('cached error', e.name, e === first); }
