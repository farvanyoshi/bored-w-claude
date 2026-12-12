// A module that imports its own bindings before they are initialised.
import { x as y, K as k, fn as f2 } from './tdz.mjs';
import * as self from './tdz.mjs';

export const tdz = [];
for (const read of [() => y, () => typeof y, () => k, () => self.x, () => self.K]) {
  try { read(); tdz.push('no error'); } catch (e) { tdz.push(e.name); }
}
tdz.push(typeof f2);

export let x = 23;
export class K {}
export function fn() {}
tdz.push(y, typeof k, self.x);
