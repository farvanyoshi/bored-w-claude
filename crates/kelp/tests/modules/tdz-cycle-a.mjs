// Imported cyclically by tdz-cycle-b.mjs, which runs before this body.
import { log } from './tdz-cycle-b.mjs';
export let a = 1;
export const c = 2;
export class K {}
export function fa() { return 'fa'; }
export var v = 'v';
export default 5;
import * as me from './tdz-cycle-a.mjs';
import { a as a2 } from './tdz-cycle-a.mjs';
log.push('after: ' + [a2, me.a, me.c, typeof me.K, me.v, me.default].join());
const d = Object.getOwnPropertyDescriptor(me, 'a');
log.push([d.value, d.writable, d.enumerable, d.configurable].join());
log.push(String(Reflect.defineProperty(me, 'a', { value: 1 })), String(Reflect.defineProperty(me, 'a', { value: 2 })));
log.push(Object.keys(me).join(), JSON.stringify({ ...me }));
