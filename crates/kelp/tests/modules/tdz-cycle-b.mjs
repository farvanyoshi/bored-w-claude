import { a, c, K, fa, v } from './tdz-cycle-a.mjs';
import * as ns from './tdz-cycle-a.mjs';
export const log = [];
function probe(name, f) {
  try { f(); log.push(name + ' ok'); } catch (e) { log.push(name + ' ' + e.name); }
}
probe('read let', () => a);
probe('read const', () => c);
probe('read class', () => K);
probe('typeof', () => typeof a);
probe('ns.a', () => ns.a);
probe('ns.default', () => ns.default);
probe('getOwnPropertyDescriptor', () => Object.getOwnPropertyDescriptor(ns, 'a'));
probe('getOwnPropertyDescriptors', () => Object.getOwnPropertyDescriptors(ns));
probe('spread', () => ({ ...ns }));
probe('assign', () => Object.assign({}, ns));
probe('keys', () => Object.keys(ns));
probe('hasOwnProperty', () => Object.prototype.hasOwnProperty.call(ns, 'a'));
probe('propertyIsEnumerable', () => Object.prototype.propertyIsEnumerable.call(ns, 'a'));
probe('defineProperty', () => Object.defineProperty(ns, 'a', { value: undefined }));
probe('Reflect.getOwnPropertyDescriptor', () => Reflect.getOwnPropertyDescriptor(ns, 'a'));
probe('in', () => 'a' in ns);
probe('var', () => v);
probe('console.log', () => console.log(ns));
log.push(fa());
