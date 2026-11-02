import { bval, seeA } from './cycle-b.mjs';
export function fromCycle() { return 'a sees ' + bval + ', b sees ' + seeA(); }
export const aval = 'AV';
