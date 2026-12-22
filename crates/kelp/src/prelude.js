// kelp prelude: the self-hosted part of the standard library.
//
// Builtins that call back into user code live here so that they run as
// ordinary bytecode. The script evaluates to a function; the engine calls
// it once per realm with an object of private helper natives.
//
// Rules for this file:
//  * capture every global builtin in a const before use, so user code that
//    replaces globals later cannot change how builtins behave;
//  * call user functions with `call(f, thisArg, ...args)` (the interpreter
//    turns it into a direct call), never with `f.call(...)`;
//  * keep `length` right: parameters after the first default or rest
//    parameter don't count, so optional ones are written `x = undefined`.
(function (internal) {
  "use strict";

  const {
    toObject,
    toLength,
    toIntegerOrInfinity,
    toPropertyKey,
    isConstructor,
    isPromise,
    createDataProperty,
    arraySpeciesCreate,
    sortDefault,
    taValidate,
    taSpeciesCreate,
    taCreateSameType,
    taCreate,
    taSortDefault,
    describe,
    classOf,
    call,
    newPromise,
    resolvePromise,
    rejectPromise,
    promiseResolve: intrinsicPromiseResolve,
    performThen,
    setAsyncFromSync,
    setUsingHelpers,
  } = internal;

  const Array_ = Array;
  const Object_ = Object;
  const Promise_ = Promise;
  const TypeError_ = TypeError;
  const RangeError_ = RangeError;
  const AggregateError_ = AggregateError;
  const isArray = Array.isArray;
  const defineProperty = Object.defineProperty;
  const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const createObject = Object.create;
  const iteratorSymbol = Symbol.iterator;
  const speciesSymbol = Symbol.species;
  const MAX_SAFE_INTEGER = 9007199254740991;
  const MAX_ARRAY_LENGTH = 4294967295;

  function install(target, methods) {
    for (const k in methods) {
      defineProperty(target, k, { value: methods[k], writable: true, enumerable: false, configurable: true });
    }
  }

  function notCallable(f) {
    return new TypeError_(`${describe(f)} is not a function`);
  }

  function isObject(v) {
    return v !== null && (typeof v === "object" || typeof v === "function");
  }

  function closeIterator(iter) {
    try {
      const ret = iter.return;
      if (ret !== undefined && ret !== null) call(ret, iter);
    } catch (_) {
      // the original error wins
    }
  }

  function min(a, b) {
    return a < b ? a : b;
  }

  function max(a, b) {
    return a > b ? a : b;
  }

  // ---------------------------------------------------------------- sorting

  // Stable bottom-up merge sort with insertion-sorted runs. Uses only
  // `cmp(earlier, later) > 0` so boolean comparators still sort.
  function mergeSort(a, cmp) {
    const n = a.length;
    const RUN = 8;
    for (let lo = 0; lo < n; lo += RUN) {
      const hi = min(lo + RUN, n);
      for (let i = lo + 1; i < hi; i++) {
        const x = a[i];
        let j = i - 1;
        while (j >= lo && call(cmp, undefined, a[j], x) > 0) {
          a[j + 1] = a[j];
          j--;
        }
        a[j + 1] = x;
      }
    }
    if (n <= RUN) return a;
    let src = a;
    // writes to existing elements never reach setters on Array.prototype
    let dst = [];
    for (let i = 0; i < n; i++) createDataProperty(dst, i, a[i]);
    for (let w = RUN; w < n; w *= 2) {
      for (let lo = 0; lo < n; lo += 2 * w) {
        const mid = min(lo + w, n);
        const hi = min(lo + 2 * w, n);
        let i = lo;
        let j = mid;
        let k = lo;
        while (i < mid && j < hi) {
          if (call(cmp, undefined, src[i], src[j]) > 0) dst[k++] = src[j++];
          else dst[k++] = src[i++];
        }
        while (i < mid) dst[k++] = src[i++];
        while (j < hi) dst[k++] = src[j++];
      }
      const t = src;
      src = dst;
      dst = t;
    }
    return src;
  }

  // SortIndexedProperties on a list: undefined values go last.
  function sortList(list, comparefn) {
    const vals = [];
    let n = 0;
    let undefs = 0;
    for (let i = 0; i < list.length; i++) {
      const v = list[i];
      if (v === undefined) undefs++;
      else createDataProperty(vals, n++, v);
    }
    const out = comparefn === undefined ? sortDefault(vals) : mergeSort(vals, comparefn);
    for (let i = 0; i < undefs; i++) createDataProperty(out, n++, undefined);
    return out;
  }

  function checkComparator(comparefn) {
    if (comparefn !== undefined && typeof comparefn !== "function") {
      throw new TypeError_("The comparison function must be either a function or undefined");
    }
  }

  // ---------------------------------------------------------------- arrays

  function flattenIntoArray(target, source, sourceLen, start, depth, mapper, thisArg) {
    let targetIndex = start;
    for (let sourceIndex = 0; sourceIndex < sourceLen; sourceIndex++) {
      if (!(sourceIndex in source)) continue;
      let element = source[sourceIndex];
      if (mapper !== undefined) element = call(mapper, thisArg, element, sourceIndex, source);
      if (depth > 0 && isArray(element)) {
        targetIndex = flattenIntoArray(target, element, toLength(element), targetIndex, depth - 1);
      } else {
        if (targetIndex >= MAX_SAFE_INTEGER) throw new TypeError_("array too long");
        createDataProperty(target, targetIndex, element);
        targetIndex++;
      }
    }
    return targetIndex;
  }

  function checkCopyLength(len) {
    if (len > MAX_ARRAY_LENGTH) throw new RangeError_("Invalid array length");
  }

  install(Array_.prototype, {
    forEach(callbackfn, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      for (let k = 0; k < len; k++) {
        if (k in O) call(callbackfn, thisArg, O[k], k, O);
      }
    },

    map(callbackfn, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      const A = arraySpeciesCreate(O, len);
      for (let k = 0; k < len; k++) {
        if (k in O) createDataProperty(A, k, call(callbackfn, thisArg, O[k], k, O));
      }
      return A;
    },

    filter(callbackfn, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      const A = arraySpeciesCreate(O, 0);
      let to = 0;
      for (let k = 0; k < len; k++) {
        if (k in O) {
          const v = O[k];
          if (call(callbackfn, thisArg, v, k, O)) createDataProperty(A, to++, v);
        }
      }
      return A;
    },

    reduce(callbackfn, ...initial) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      let k = 0;
      let acc;
      if (initial.length > 0) {
        acc = initial[0];
      } else {
        while (k < len && !(k in O)) k++;
        if (k >= len) throw new TypeError_("Reduce of empty array with no initial value");
        acc = O[k++];
      }
      for (; k < len; k++) {
        if (k in O) acc = call(callbackfn, undefined, acc, O[k], k, O);
      }
      return acc;
    },

    reduceRight(callbackfn, ...initial) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      let k = len - 1;
      let acc;
      if (initial.length > 0) {
        acc = initial[0];
      } else {
        while (k >= 0 && !(k in O)) k--;
        if (k < 0) throw new TypeError_("Reduce of empty array with no initial value");
        acc = O[k--];
      }
      for (; k >= 0; k--) {
        if (k in O) acc = call(callbackfn, undefined, acc, O[k], k, O);
      }
      return acc;
    },

    some(callbackfn, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      for (let k = 0; k < len; k++) {
        if (k in O && call(callbackfn, thisArg, O[k], k, O)) return true;
      }
      return false;
    },

    every(callbackfn, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      for (let k = 0; k < len; k++) {
        if (k in O && !call(callbackfn, thisArg, O[k], k, O)) return false;
      }
      return true;
    },

    find(predicate, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof predicate !== "function") throw notCallable(predicate);
      for (let k = 0; k < len; k++) {
        const v = O[k];
        if (call(predicate, thisArg, v, k, O)) return v;
      }
      return undefined;
    },

    findIndex(predicate, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof predicate !== "function") throw notCallable(predicate);
      for (let k = 0; k < len; k++) {
        if (call(predicate, thisArg, O[k], k, O)) return k;
      }
      return -1;
    },

    findLast(predicate, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof predicate !== "function") throw notCallable(predicate);
      for (let k = len - 1; k >= 0; k--) {
        const v = O[k];
        if (call(predicate, thisArg, v, k, O)) return v;
      }
      return undefined;
    },

    findLastIndex(predicate, thisArg = undefined) {
      const O = toObject(this);
      const len = toLength(O);
      if (typeof predicate !== "function") throw notCallable(predicate);
      for (let k = len - 1; k >= 0; k--) {
        if (call(predicate, thisArg, O[k], k, O)) return k;
      }
      return -1;
    },

    flat(depth = undefined) {
      const O = toObject(this);
      const sourceLen = toLength(O);
      let d = 1;
      if (depth !== undefined) {
        d = toIntegerOrInfinity(depth);
        if (d < 0) d = 0;
      }
      const A = arraySpeciesCreate(O, 0);
      flattenIntoArray(A, O, sourceLen, 0, d);
      return A;
    },

    flatMap(mapper, thisArg = undefined) {
      const O = toObject(this);
      const sourceLen = toLength(O);
      if (typeof mapper !== "function") throw notCallable(mapper);
      const A = arraySpeciesCreate(O, 0);
      flattenIntoArray(A, O, sourceLen, 0, 1, mapper, thisArg);
      return A;
    },

    sort(comparefn) {
      checkComparator(comparefn);
      const O = toObject(this);
      const len = toLength(O);
      const items = [];
      let n = 0;
      for (let k = 0; k < len; k++) {
        if (k in O) createDataProperty(items, n++, O[k]);
      }
      const sorted = sortList(items, comparefn);
      let k = 0;
      for (; k < n; k++) O[k] = sorted[k];
      // the holes move to the end
      for (; k < len; k++) {
        if (k in O) delete O[k];
      }
      return O;
    },

    toSorted(comparefn) {
      checkComparator(comparefn);
      const O = toObject(this);
      const len = toLength(O);
      checkCopyLength(len);
      const items = new Array_(len);
      for (let k = 0; k < len; k++) items[k] = O[k];
      return sortList(items, comparefn);
    },

    toReversed() {
      const O = toObject(this);
      const len = toLength(O);
      checkCopyLength(len);
      const A = new Array_(len);
      for (let k = 0; k < len; k++) A[k] = O[len - 1 - k];
      return A;
    },

    toSpliced(start, skipCount, ...items) {
      const O = toObject(this);
      const len = toLength(O);
      const rs = toIntegerOrInfinity(start);
      const actualStart = rs < 0 ? max(len + rs, 0) : min(rs, len);
      let skip;
      if (arguments.length === 0) skip = 0;
      else if (arguments.length === 1) skip = len - actualStart;
      else skip = min(max(toIntegerOrInfinity(skipCount), 0), len - actualStart);
      const newLen = len + items.length - skip;
      if (newLen > MAX_SAFE_INTEGER) throw new TypeError_("Invalid array length");
      checkCopyLength(newLen);
      const A = new Array_(newLen);
      let i = 0;
      let r = actualStart + skip;
      for (; i < actualStart; i++) A[i] = O[i];
      for (let j = 0; j < items.length; j++) A[i++] = items[j];
      for (; i < newLen; i++, r++) A[i] = O[r];
      return A;
    },

    with(index, value) {
      const O = toObject(this);
      const len = toLength(O);
      const rel = toIntegerOrInfinity(index);
      const actual = rel >= 0 ? rel : len + rel;
      if (actual >= len || actual < 0) throw new RangeError_(`Invalid index : ${rel}`);
      checkCopyLength(len);
      const A = new Array_(len);
      for (let k = 0; k < len; k++) A[k] = k === actual ? value : O[k];
      return A;
    },
  });

  install(Array_, {
    from(items, mapfn = undefined, thisArg = undefined) {
      const C = this;
      const mapping = mapfn !== undefined;
      if (mapping && typeof mapfn !== "function") throw notCallable(mapfn);
      if (items === undefined || items === null) {
        throw new TypeError_(`${items} is not iterable (cannot read property Symbol(Symbol.iterator))`);
      }
      const usingIterator = items[iteratorSymbol];
      if (usingIterator !== undefined && usingIterator !== null) {
        if (typeof usingIterator !== "function") throw new TypeError_(`${describe(items)} is not iterable`);
        const A = isConstructor(C) ? new C() : [];
        const iter = call(usingIterator, items);
        if (!isObject(iter)) throw new TypeError_("Result of the Symbol.iterator method is not an object");
        const next = iter.next;
        let k = 0;
        for (;;) {
          const r = call(next, iter);
          if (!isObject(r)) throw new TypeError_(`Iterator result ${describe(r)} is not an object`);
          if (r.done) {
            A.length = k;
            return A;
          }
          const v = r.value;
          try {
            createDataProperty(A, k, mapping ? call(mapfn, thisArg, v, k) : v);
          } catch (e) {
            closeIterator(iter);
            throw e;
          }
          k++;
        }
      }
      const arrayLike = toObject(items);
      const len = toLength(arrayLike);
      const A = isConstructor(C) ? new C(len) : new Array_(len);
      for (let k = 0; k < len; k++) {
        const v = arrayLike[k];
        createDataProperty(A, k, mapping ? call(mapfn, thisArg, v, k) : v);
      }
      A.length = len;
      return A;
    },
  });

  const asyncIteratorSymbol = Symbol.asyncIterator;
  let asyncFromSync; // set where AsyncFromSyncIterator is defined

  async function closeAsync(iter) {
    try {
      const ret = iter.return;
      if (ret !== undefined && ret !== null) await call(ret, iter);
    } catch (_) {
      // the original error wins
    }
  }

  install(Array_, {
    fromAsync(asyncItems, mapfn = undefined, thisArg = undefined) {
      const C = this;
      const run = async () => {
        const mapping = mapfn !== undefined;
        if (mapping && typeof mapfn !== "function") throw notCallable(mapfn);
        const usingAsync = asyncItems[asyncIteratorSymbol];
        let usingSync;
        if (usingAsync === undefined || usingAsync === null) {
          usingSync = asyncItems[iteratorSymbol];
          if (usingSync === null) usingSync = undefined;
        }
        if (usingAsync !== undefined && usingAsync !== null) {
          if (typeof usingAsync !== "function") throw notCallable(usingAsync);
        } else if (usingSync !== undefined && typeof usingSync !== "function") {
          throw notCallable(usingSync);
        }
        if (usingSync !== undefined || (usingAsync !== undefined && usingAsync !== null)) {
          const A = isConstructor(C) ? new C() : [];
          let iter;
          let next;
          if (usingSync === undefined) {
            iter = call(usingAsync, asyncItems);
            if (!isObject(iter)) throw new TypeError_("Result of the Symbol.asyncIterator method is not an object");
            next = iter.next;
          } else {
            const sync = call(usingSync, asyncItems);
            if (!isObject(sync)) throw new TypeError_("Result of the Symbol.iterator method is not an object");
            next = sync.next;
            iter = asyncFromSync(sync, next);
            next = iter.next;
          }
          let k = 0;
          for (;;) {
            const r = await call(next, iter);
            if (!isObject(r)) throw new TypeError_(`Iterator result ${describe(r)} is not an object`);
            if (r.done) {
              A.length = k;
              return A;
            }
            let v = r.value;
            try {
              if (mapping) v = await call(mapfn, thisArg, v, k);
              createDataProperty(A, k, v);
            } catch (e) {
              await closeAsync(iter);
              throw e;
            }
            k++;
          }
        }
        const arrayLike = toObject(asyncItems);
        const len = toLength(arrayLike);
        const A = isConstructor(C) ? new C(len) : new Array_(len);
        for (let k = 0; k < len; k++) {
          let v = await arrayLike[k];
          if (mapping) v = await call(mapfn, thisArg, v, k);
          createDataProperty(A, k, v);
        }
        A.length = len;
        return A;
      };
      return run();
    },
  });

  // ------------------------------------------------------------ typed arrays
  //
  // The natives (at, set, slice, subarray, …) are in builtins/typedarray.rs;
  // these are the methods that call back into user code. Each starts with
  // ValidateTypedArray and reads `this[k]` afresh on every step: a callback
  // may detach or shrink the buffer, which reads as undefined.

  const TypedArray = Object_.getPrototypeOf(Int8Array);

  function sortTypedArray(O, len, comparefn) {
    const items = [];
    for (let k = 0; k < len; k++) items[k] = O[k];
    // SortCompare: a NaN result counts as 0
    return mergeSort(items, comparefn);
  }

  install(TypedArray.prototype, {
    forEach(callbackfn, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      for (let k = 0; k < len; k++) call(callbackfn, thisArg, this[k], k, this);
    },

    map(callbackfn, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      const A = taSpeciesCreate(this, len);
      for (let k = 0; k < len; k++) A[k] = call(callbackfn, thisArg, this[k], k, this);
      return A;
    },

    filter(callbackfn, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      const kept = [];
      for (let k = 0; k < len; k++) {
        const v = this[k];
        if (call(callbackfn, thisArg, v, k, this)) kept.push(v);
      }
      const A = taSpeciesCreate(this, kept.length);
      for (let n = 0; n < kept.length; n++) A[n] = kept[n];
      return A;
    },

    every(callbackfn, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      for (let k = 0; k < len; k++) {
        if (!call(callbackfn, thisArg, this[k], k, this)) return false;
      }
      return true;
    },

    some(callbackfn, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      for (let k = 0; k < len; k++) {
        if (call(callbackfn, thisArg, this[k], k, this)) return true;
      }
      return false;
    },

    find(predicate, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof predicate !== "function") throw notCallable(predicate);
      for (let k = 0; k < len; k++) {
        const v = this[k];
        if (call(predicate, thisArg, v, k, this)) return v;
      }
      return undefined;
    },

    findIndex(predicate, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof predicate !== "function") throw notCallable(predicate);
      for (let k = 0; k < len; k++) {
        if (call(predicate, thisArg, this[k], k, this)) return k;
      }
      return -1;
    },

    findLast(predicate, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof predicate !== "function") throw notCallable(predicate);
      for (let k = len - 1; k >= 0; k--) {
        const v = this[k];
        if (call(predicate, thisArg, v, k, this)) return v;
      }
      return undefined;
    },

    findLastIndex(predicate, thisArg = undefined) {
      const len = taValidate(this);
      if (typeof predicate !== "function") throw notCallable(predicate);
      for (let k = len - 1; k >= 0; k--) {
        if (call(predicate, thisArg, this[k], k, this)) return k;
      }
      return -1;
    },

    reduce(callbackfn, ...initial) {
      const len = taValidate(this);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      let k = 0;
      let acc;
      if (initial.length > 0) {
        acc = initial[0];
      } else {
        if (len === 0) throw new TypeError_("Reduce of empty array with no initial value");
        acc = this[k++];
      }
      for (; k < len; k++) acc = call(callbackfn, undefined, acc, this[k], k, this);
      return acc;
    },

    reduceRight(callbackfn, ...initial) {
      const len = taValidate(this);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      let k = len - 1;
      let acc;
      if (initial.length > 0) {
        acc = initial[0];
      } else {
        if (len === 0) throw new TypeError_("Reduce of empty array with no initial value");
        acc = this[k--];
      }
      for (; k >= 0; k--) acc = call(callbackfn, undefined, acc, this[k], k, this);
      return acc;
    },

    sort(comparefn) {
      checkComparator(comparefn);
      const len = taValidate(this);
      if (comparefn === undefined) return taSortDefault(this);
      const sorted = sortTypedArray(this, len, comparefn);
      for (let j = 0; j < len; j++) this[j] = sorted[j];
      return this;
    },

    toSorted(comparefn) {
      checkComparator(comparefn);
      const len = taValidate(this);
      const A = taCreateSameType(this, len);
      if (comparefn === undefined) {
        for (let k = 0; k < len; k++) A[k] = this[k];
        return taSortDefault(A);
      }
      const sorted = sortTypedArray(this, len, comparefn);
      for (let j = 0; j < len; j++) A[j] = sorted[j];
      return A;
    },

    toLocaleString() {
      const len = taValidate(this);
      let r = "";
      for (let k = 0; k < len; k++) {
        if (k > 0) r += ",";
        const e = this[k];
        if (e !== undefined && e !== null) r += `${e.toLocaleString()}`;
      }
      return r;
    },
  });

  install(TypedArray, {
    from(source, mapfn = undefined, thisArg = undefined) {
      const C = this;
      if (!isConstructor(C)) throw new TypeError_(`${describe(C)} is not a constructor`);
      const mapping = mapfn !== undefined;
      if (mapping && typeof mapfn !== "function") throw notCallable(mapfn);
      if (source === undefined || source === null) {
        throw new TypeError_(`${source} is not iterable (cannot read property Symbol(Symbol.iterator))`);
      }
      const usingIterator = source[iteratorSymbol];
      if (usingIterator !== undefined && usingIterator !== null) {
        if (typeof usingIterator !== "function") throw new TypeError_(`${describe(source)} is not iterable`);
        const iter = call(usingIterator, source);
        if (!isObject(iter)) throw new TypeError_("Result of the Symbol.iterator method is not an object");
        const next = iter.next;
        const values = [];
        for (;;) {
          const r = call(next, iter);
          if (!isObject(r)) throw new TypeError_(`Iterator result ${describe(r)} is not an object`);
          if (r.done) break;
          values.push(r.value);
        }
        const len = values.length;
        const target = taCreate(C, len);
        for (let k = 0; k < len; k++) {
          target[k] = mapping ? call(mapfn, thisArg, values[k], k) : values[k];
        }
        return target;
      }
      const arrayLike = toObject(source);
      const len = toLength(arrayLike);
      const target = taCreate(C, len);
      for (let k = 0; k < len; k++) {
        const v = arrayLike[k];
        target[k] = mapping ? call(mapfn, thisArg, v, k) : v;
      }
      return target;
    },

    of(...items) {
      const C = this;
      const len = items.length;
      if (!isConstructor(C)) throw new TypeError_(`${describe(C)} is not a constructor`);
      const target = taCreate(C, len);
      for (let k = 0; k < len; k++) target[k] = items[k];
      return target;
    },
  });

  install(Object_, {
    groupBy(items, callbackfn) {
      if (items === undefined || items === null) throw new TypeError_(`${items} is not iterable`);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      const groups = createObject(null);
      let k = 0;
      for (const v of items) {
        const key = toPropertyKey(call(callbackfn, undefined, v, k++));
        const g = groups[key];
        if (g === undefined) groups[key] = [v];
        else g[g.length] = v;
      }
      return groups;
    },
  });

  // ---------------------------------------------------------------- promises

  function newPromiseCapability(C) {
    if (!isConstructor(C)) throw new TypeError_(`${describe(C)} is not a constructor`);
    let resolve;
    let reject;
    const promise = new C((res, rej) => {
      if (resolve !== undefined || reject !== undefined) {
        throw new TypeError_("Promise executor has already been invoked with non-undefined arguments");
      }
      resolve = res;
      reject = rej;
    });
    if (typeof resolve !== "function" || typeof reject !== "function") {
      throw new TypeError_("Promise resolve or reject function is not callable");
    }
    return { promise, resolve, reject };
  }

  function getPromiseResolve(C) {
    const r = C.resolve;
    if (typeof r !== "function") throw new TypeError_("Promise resolve or reject function is not callable");
    return r;
  }

  function promiseResolve(C, x) {
    if (isPromise(x) && x.constructor === C) return x;
    const cap = newPromiseCapability(C);
    call(cap.resolve, undefined, x);
    return cap.promise;
  }

  function speciesConstructor(O, dflt) {
    const C = O.constructor;
    if (C === undefined) return dflt;
    if (!isObject(C)) throw new TypeError_("object.constructor is not an object");
    const S = C[speciesSymbol];
    if (S === undefined || S === null) return dflt;
    if (isConstructor(S)) return S;
    throw new TypeError_("object.constructor[Symbol.species] is not a constructor");
  }

  install(Promise_, {
    all(iterable) {
      const C = this;
      const cap = newPromiseCapability(C);
      try {
        const resolveFn = getPromiseResolve(C);
        const values = [];
        let remaining = 1;
        let index = 0;
        for (const next of iterable) {
          const i = index++;
          createDataProperty(values, i, undefined);
          const p = call(resolveFn, C, next);
          let called = false;
          remaining++;
          p.then((x) => {
            if (called) return;
            called = true;
            createDataProperty(values, i, x);
            if (--remaining === 0) call(cap.resolve, undefined, values);
          }, cap.reject);
        }
        if (--remaining === 0) call(cap.resolve, undefined, values);
      } catch (e) {
        call(cap.reject, undefined, e);
      }
      return cap.promise;
    },

    allSettled(iterable) {
      const C = this;
      const cap = newPromiseCapability(C);
      try {
        const resolveFn = getPromiseResolve(C);
        const values = [];
        let remaining = 1;
        let index = 0;
        for (const next of iterable) {
          const i = index++;
          createDataProperty(values, i, undefined);
          const p = call(resolveFn, C, next);
          let called = false;
          remaining++;
          p.then(
            (x) => {
              if (called) return;
              called = true;
              createDataProperty(values, i, { status: "fulfilled", value: x });
              if (--remaining === 0) call(cap.resolve, undefined, values);
            },
            (e) => {
              if (called) return;
              called = true;
              createDataProperty(values, i, { status: "rejected", reason: e });
              if (--remaining === 0) call(cap.resolve, undefined, values);
            },
          );
        }
        if (--remaining === 0) call(cap.resolve, undefined, values);
      } catch (e) {
        call(cap.reject, undefined, e);
      }
      return cap.promise;
    },

    any(iterable) {
      const C = this;
      const cap = newPromiseCapability(C);
      try {
        const resolveFn = getPromiseResolve(C);
        const errors = [];
        let remaining = 1;
        let index = 0;
        for (const next of iterable) {
          const i = index++;
          createDataProperty(errors, i, undefined);
          const p = call(resolveFn, C, next);
          let called = false;
          remaining++;
          p.then(cap.resolve, (e) => {
            if (called) return;
            called = true;
            createDataProperty(errors, i, e);
            if (--remaining === 0) call(cap.reject, undefined, new AggregateError_(errors, "All promises were rejected"));
          });
        }
        if (--remaining === 0) call(cap.reject, undefined, new AggregateError_(errors, "All promises were rejected"));
      } catch (e) {
        call(cap.reject, undefined, e);
      }
      return cap.promise;
    },

    race(iterable) {
      const C = this;
      const cap = newPromiseCapability(C);
      try {
        const resolveFn = getPromiseResolve(C);
        for (const next of iterable) {
          call(resolveFn, C, next).then(cap.resolve, cap.reject);
        }
      } catch (e) {
        call(cap.reject, undefined, e);
      }
      return cap.promise;
    },
  });

  install(Promise_.prototype, {
    finally(onFinally) {
      const promise = this;
      if (!isObject(promise)) throw new TypeError_("Promise.prototype.finally called on a non-object");
      const C = speciesConstructor(promise, Promise_);
      let thenFinally = onFinally;
      let catchFinally = onFinally;
      if (typeof onFinally === "function") {
        thenFinally = (0, (value) => promiseResolve(C, call(onFinally, undefined)).then(() => value)); // (0, …): no inferred name
        catchFinally = (0, (reason) =>
          promiseResolve(C, call(onFinally, undefined)).then(() => {
            throw reason;
          }));
      }
      return promise.then(thenFinally, catchFinally);
    },
  });

  // resolve, reject and withResolvers honour a subclass `this`.
  const promiseResolveNative = Promise_.resolve;
  const promiseRejectNative = Promise_.reject;
  const promiseWithResolversNative = Promise_.withResolvers;
  install(Promise_, {
    resolve(x) {
      if (!isObject(this)) throw new TypeError_("PromiseResolve called on non-object");
      if (this === Promise_) return call(promiseResolveNative, this, x);
      if (isPromise(x) && x.constructor === this) return x;
      const cap = newPromiseCapability(this);
      call(cap.resolve, undefined, x);
      return cap.promise;
    },
    reject(r) {
      if (this === Promise_) return call(promiseRejectNative, this, r);
      const cap = newPromiseCapability(this);
      call(cap.reject, undefined, r);
      return cap.promise;
    },
    withResolvers() {
      if (this === Promise_) return call(promiseWithResolversNative, this);
      const { promise, resolve, reject } = newPromiseCapability(this);
      return { promise, resolve, reject };
    },
  });

  install(Promise_, {
    try(callbackfn, ...args) {
      const C = this;
      if (!isObject(C)) throw new TypeError_("Promise.try called on a non-object");
      const cap = newPromiseCapability(C);
      try {
        const v = call(callbackfn, undefined, ...args);
        // a promise of this constructor passes through unwrapped
        if (isPromise(v) && v.constructor === C) return v;
        call(cap.resolve, undefined, v);
      } catch (e) {
        call(cap.reject, undefined, e);
      }
      return cap.promise;
    },
  });

  // ---------------------------------------------------------------- Map and Set

  const Map_ = Map;
  const Set_ = Set;
  const mapEntries = Map.prototype.entries;
  const mapSet = Map.prototype.set;
  const mapGet = Map.prototype.get;
  const setValues = Set.prototype.values;
  const setAdd = Set.prototype.add;
  const setHas = Set.prototype.has;
  const setDelete = Set.prototype.delete;
  const setSize = getOwnPropertyDescriptor(Set.prototype, "size").get;
  const iterNext = (it) => it.next();

  function requireClass(o, cls, method) {
    if (classOf(o) !== cls) throw new TypeError_(`Method ${cls}.prototype.${method} called on incompatible receiver ${describe(o)}`);
  }

  install(Map_.prototype, {
    forEach(callbackfn, thisArg = undefined) {
      requireClass(this, "Map", "forEach");
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      const it = call(mapEntries, this);
      for (let r = iterNext(it); !r.done; r = iterNext(it)) {
        call(callbackfn, thisArg, r.value[1], r.value[0], this);
      }
    },
  });

  install(Set_.prototype, {
    forEach(callbackfn, thisArg = undefined) {
      requireClass(this, "Set", "forEach");
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      const it = call(setValues, this);
      for (let r = iterNext(it); !r.done; r = iterNext(it)) {
        call(callbackfn, thisArg, r.value, r.value, this);
      }
    },
  });

  const WeakMap_ = WeakMap;
  const mapHas = Map.prototype.has;
  const wmGet = WeakMap.prototype.get;
  const wmSet = WeakMap.prototype.set;
  const wmHas = WeakMap.prototype.has;
  const canHoldWeakly = (k) => isObject(k) || (typeof k === "symbol" && Symbol.keyFor(k) === undefined);

  install(Map_.prototype, {
    getOrInsert(key, value) {
      requireClass(this, "Map", "getOrInsert");
      if (key === 0) key = 0; // -0 → +0
      if (call(mapHas, this, key)) return call(mapGet, this, key);
      call(mapSet, this, key, value);
      return value;
    },
    getOrInsertComputed(key, callbackfn) {
      requireClass(this, "Map", "getOrInsertComputed");
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      if (key === 0) key = 0;
      if (call(mapHas, this, key)) return call(mapGet, this, key);
      const value = call(callbackfn, undefined, key);
      call(mapSet, this, key, value);
      return value;
    },
  });

  install(WeakMap_.prototype, {
    getOrInsert(key, value) {
      requireClass(this, "WeakMap", "getOrInsert");
      if (!canHoldWeakly(key)) throw new TypeError_(`Invalid value used as weak map key: ${describe(key)}`);
      if (call(wmHas, this, key)) return call(wmGet, this, key);
      call(wmSet, this, key, value);
      return value;
    },
    getOrInsertComputed(key, callbackfn) {
      requireClass(this, "WeakMap", "getOrInsertComputed");
      if (!canHoldWeakly(key)) throw new TypeError_(`Invalid value used as weak map key: ${describe(key)}`);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      if (call(wmHas, this, key)) return call(wmGet, this, key);
      const value = call(callbackfn, undefined, key);
      call(wmSet, this, key, value);
      return value;
    },
  });

  install(Map_, {
    groupBy(items, callbackfn) {
      if (items === undefined || items === null) throw new TypeError_(`${items} is not iterable`);
      if (typeof callbackfn !== "function") throw notCallable(callbackfn);
      const groups = new Map_();
      let k = 0;
      for (const v of items) {
        let key = call(callbackfn, undefined, v, k++);
        if (key === 0) key = 0; // -0 → +0
        const g = call(mapGet, groups, key);
        if (g === undefined) call(mapSet, groups, key, [v]);
        else g[g.length] = v;
      }
      return groups;
    },
  });

  // GetSetRecord for the set-algebra methods
  function getSetRecord(obj) {
    if (!isObject(obj)) throw new TypeError_(`${describe(obj)} is not an object`);
    const rawSize = obj.size;
    const numSize = +rawSize;
    if (numSize !== numSize) throw new TypeError_("The 'size' property must be a number");
    const intSize = toIntegerOrInfinity(numSize);
    if (intSize < 0) throw new RangeError_("The 'size' property must not be negative");
    const has = obj.has;
    if (typeof has !== "function") throw new TypeError_("The 'has' property must be a function");
    const keys = obj.keys;
    if (typeof keys !== "function") throw new TypeError_("The 'keys' property must be a function");
    return { set: obj, size: intSize, has, keys };
  }

  function keysOf(rec) {
    const it = call(rec.keys, rec.set);
    if (!isObject(it)) throw new TypeError_("keys() did not return an object");
    return { it, next: it.next };
  }

  function copySet(s) {
    const out = new Set_();
    const it = call(setValues, s);
    for (let r = iterNext(it); !r.done; r = iterNext(it)) call(setAdd, out, r.value);
    return out;
  }

  function setList(s) {
    const out = [];
    const it = call(setValues, s);
    for (let r = iterNext(it); !r.done; r = iterNext(it)) out[out.length] = r.value;
    return out;
  }

  install(Set_.prototype, {
    union(other) {
      requireClass(this, "Set", "union");
      const rec = getSetRecord(other);
      const out = copySet(this);
      const k = keysOf(rec);
      for (let r = call(k.next, k.it); !r.done; r = call(k.next, k.it)) {
        const v = r.value;
        call(setAdd, out, v === 0 ? 0 : v);
      }
      return out;
    },
    intersection(other) {
      requireClass(this, "Set", "intersection");
      const rec = getSetRecord(other);
      const out = new Set_();
      if (call(setSize, this) <= rec.size) {
        const it = call(setValues, this);
        for (let r = iterNext(it); !r.done; r = iterNext(it)) {
          const v = r.value;
          if (call(rec.has, rec.set, v)) call(setAdd, out, v);
        }
      } else {
        const k = keysOf(rec);
        for (let r = call(k.next, k.it); !r.done; r = call(k.next, k.it)) {
          const v0 = r.value;
          const v = v0 === 0 ? 0 : v0;
          if (call(setHas, this, v)) call(setAdd, out, v);
        }
      }
      return out;
    },
    difference(other) {
      requireClass(this, "Set", "difference");
      const rec = getSetRecord(other);
      const out = copySet(this);
      if (call(setSize, this) <= rec.size) {
        const it = call(setValues, this);
        for (let r = iterNext(it); !r.done; r = iterNext(it)) {
          const v = r.value;
          if (call(rec.has, rec.set, v)) call(setDelete, out, v);
        }
      } else {
        const k = keysOf(rec);
        for (let r = call(k.next, k.it); !r.done; r = call(k.next, k.it)) {
          const v = r.value;
          call(setDelete, out, v);
        }
      }
      return out;
    },
    symmetricDifference(other) {
      requireClass(this, "Set", "symmetricDifference");
      const rec = getSetRecord(other);
      const out = copySet(this);
      const k = keysOf(rec);
      for (let r = call(k.next, k.it); !r.done; r = call(k.next, k.it)) {
        const v0 = r.value;
        const v = v0 === 0 ? 0 : v0;
        if (call(setHas, this, v)) call(setDelete, out, v);
        else call(setAdd, out, v);
      }
      return out;
    },
    isSubsetOf(other) {
      requireClass(this, "Set", "isSubsetOf");
      const rec = getSetRecord(other);
      if (call(setSize, this) > rec.size) return false;
      const it = call(setValues, this);
      for (let r = iterNext(it); !r.done; r = iterNext(it)) {
        if (!call(rec.has, rec.set, r.value)) return false;
      }
      return true;
    },
    isSupersetOf(other) {
      requireClass(this, "Set", "isSupersetOf");
      const rec = getSetRecord(other);
      if (call(setSize, this) < rec.size) return false;
      const k = keysOf(rec);
      for (let r = call(k.next, k.it); !r.done; r = call(k.next, k.it)) {
        if (!call(setHas, this, r.value)) {
          closeIterator(k.it);
          return false;
        }
      }
      return true;
    },
    isDisjointFrom(other) {
      requireClass(this, "Set", "isDisjointFrom");
      const rec = getSetRecord(other);
      if (call(setSize, this) <= rec.size) {
        const it = call(setValues, this);
        for (let r = iterNext(it); !r.done; r = iterNext(it)) {
          if (call(rec.has, rec.set, r.value)) return false;
        }
      } else {
        const k = keysOf(rec);
        for (let r = call(k.next, k.it); !r.done; r = call(k.next, k.it)) {
          if (call(setHas, this, r.value)) {
            closeIterator(k.it);
            return false;
          }
        }
      }
      return true;
    },
  });

  // ---------------------------------------------------------------- species

  const speciesGetter = getOwnPropertyDescriptor(
    {
      get [speciesSymbol]() {
        return this;
      },
    },
    speciesSymbol,
  ).get;
  for (const C of [Array_, Promise_]) {
    defineProperty(C, speciesSymbol, { get: speciesGetter, enumerable: false, configurable: true });
  }

  // ---------------------------------------------------------------- Annex B

  const getPrototypeOf = Object.getPrototypeOf;

  // B.2.2.2 - B.2.2.5: the legacy accessor methods of Object.prototype
  function lookupAccessor(self, P, which) {
    let O = toObject(self);
    const key = toPropertyKey(P);
    while (O !== null) {
      const desc = getOwnPropertyDescriptor(O, key);
      if (desc !== undefined) return "get" in desc || "set" in desc ? desc[which] : undefined;
      O = getPrototypeOf(O);
    }
    return undefined;
  }
  install(Object_.prototype, {
    __defineGetter__(P, getter) {
      const O = toObject(this);
      if (typeof getter !== "function") throw notCallable(getter);
      defineProperty(O, toPropertyKey(P), { get: getter, enumerable: true, configurable: true });
    },
    __defineSetter__(P, setter) {
      const O = toObject(this);
      if (typeof setter !== "function") throw notCallable(setter);
      defineProperty(O, toPropertyKey(P), { set: setter, enumerable: true, configurable: true });
    },
    __lookupGetter__(P) {
      return lookupAccessor(this, P, "get");
    },
    __lookupSetter__(P) {
      return lookupAccessor(this, P, "set");
    },
  });

  // B.2.2.2.1 CreateHTML: String.prototype.anchor and friends
  function createHTML(string, tag, attribute, value) {
    if (string === undefined || string === null) {
      throw new TypeError_(`String.prototype.${tag} called on null or undefined`);
    }
    const S = `${string}`;
    let p1 = "<" + tag;
    if (attribute !== "") {
      const V = `${value}`;
      let escaped = "";
      for (let i = 0; i < V.length; i++) escaped += V[i] === '"' ? "&quot;" : V[i];
      p1 += " " + attribute + '="' + escaped + '"';
    }
    return p1 + ">" + S + "</" + tag + ">";
  }
  install(String.prototype, {
    anchor(name) {
      return createHTML(this, "a", "name", name);
    },
    big() {
      return createHTML(this, "big", "", "");
    },
    blink() {
      return createHTML(this, "blink", "", "");
    },
    bold() {
      return createHTML(this, "b", "", "");
    },
    fixed() {
      return createHTML(this, "tt", "", "");
    },
    fontcolor(color) {
      return createHTML(this, "font", "color", color);
    },
    fontsize(size) {
      return createHTML(this, "font", "size", size);
    },
    italics() {
      return createHTML(this, "i", "", "");
    },
    link(url) {
      return createHTML(this, "a", "href", url);
    },
    small() {
      return createHTML(this, "small", "", "");
    },
    strike() {
      return createHTML(this, "strike", "", "");
    },
    sub() {
      return createHTML(this, "sub", "", "");
    },
    sup() {
      return createHTML(this, "sup", "", "");
    },
  });

  // Array.prototype[@@unscopables]: names `with (array)` doesn't expose.
  {
    const u = Object.create(null);
    for (const k of ["at", "copyWithin", "entries", "fill", "find", "findIndex", "findLast",
      "findLastIndex", "flat", "flatMap", "includes", "keys", "toReversed", "toSorted",
      "toSpliced", "values"]) {
      createDataProperty(u, k, true);
    }
    defineProperty(Array.prototype, Symbol.unscopables, { value: u, writable: false, enumerable: false, configurable: true });
  }
  // %AsyncFromSyncIteratorPrototype%: the wrapper `for await` and async
  // `yield*` put around a sync iterator. Nothing here is reachable from user
  // code; the engine gets one function that builds a wrapper.
  {
    const isObject = (x) => (typeof x === "object" && x !== null) || typeof x === "function";

    // IteratorClose(record, throw completion): errors from return() lose.
    function closeQuiet(iter) {
      try {
        const ret = iter.return;
        if (ret !== undefined && ret !== null) call(ret, iter);
      } catch (e) {}
    }

    // AsyncFromSyncIteratorContinuation
    function continuation(result, cap, iter, closeOnRejection) {
      let done, value, wrapper;
      try {
        done = !!result.done;
        value = result.value;
      } catch (e) {
        rejectPromise(cap, e);
        return cap;
      }
      try {
        wrapper = intrinsicPromiseResolve(value);
      } catch (e) {
        if (!done && closeOnRejection) closeQuiet(iter);
        rejectPromise(cap, e);
        return cap;
      }
      const onFulfilled = (v) => ({ value: v, done });
      let onRejected;
      if (!done && closeOnRejection) {
        onRejected = (e) => {
          closeQuiet(iter);
          throw e;
        };
      }
      performThen(wrapper, onFulfilled, onRejected, cap);
      return cap;
    }

    class AsyncFromSyncIterator {
      #iter;
      #next;
      constructor(iter, next) {
        this.#iter = iter;
        this.#next = next;
      }
      next(value) {
        const cap = newPromise();
        const iter = this.#iter;
        let result;
        try {
          result = arguments.length > 0 ? call(this.#next, iter, value) : call(this.#next, iter);
          if (!isObject(result)) throw new TypeError_("Iterator result is not an object");
        } catch (e) {
          rejectPromise(cap, e);
          return cap;
        }
        return continuation(result, cap, iter, true);
      }
      return(value) {
        const cap = newPromise();
        const iter = this.#iter;
        let result;
        try {
          const ret = iter.return;
          if (ret === undefined || ret === null) {
            resolvePromise(cap, { value, done: true });
            return cap;
          }
          if (typeof ret !== "function") throw notCallable(ret);
          result = arguments.length > 0 ? call(ret, iter, value) : call(ret, iter);
          if (!isObject(result)) throw new TypeError_("Iterator result is not an object");
        } catch (e) {
          rejectPromise(cap, e);
          return cap;
        }
        return continuation(result, cap, iter, false);
      }
      throw(value) {
        const cap = newPromise();
        const iter = this.#iter;
        let result;
        try {
          const thr = iter.throw;
          if (thr === undefined || thr === null) {
            // protocol violation: close the iterator, then fail
            const ret = iter.return;
            if (ret !== undefined && ret !== null) {
              if (typeof ret !== "function") throw notCallable(ret);
              if (!isObject(call(ret, iter))) throw new TypeError_("Iterator result is not an object");
            }
            throw new TypeError_("The iterator does not provide a 'throw' method");
          }
          if (typeof thr !== "function") throw notCallable(thr);
          result = arguments.length > 0 ? call(thr, iter, value) : call(thr, iter);
          if (!isObject(result)) throw new TypeError_("Iterator result is not an object");
        } catch (e) {
          rejectPromise(cap, e);
          return cap;
        }
        return continuation(result, cap, iter, true);
      }
    }
    Object.setPrototypeOf(
      AsyncFromSyncIterator.prototype,
      Object.getPrototypeOf(Object.getPrototypeOf(async function* () {}.prototype)),
    );
    asyncFromSync = (iter, next) => new AsyncFromSyncIterator(iter, next);
    setAsyncFromSync(asyncFromSync);
  }
  // ------------------------------------------------ explicit resource management

  // A resource list is a flat array of [value, method, kind] triples:
  //   kind 0: `method` is the sync dispose method;
  //   kind 1: async dispose method, its result is awaited;
  //   kind 2: a sync method used by `await using` (result ignored, one await);
  //   kind 3: `await using x = null`: no method, only the await.
  {
    const SuppressedError_ = SuppressedError;
    const ReferenceError_ = ReferenceError;
    const disposeSymbol = Symbol.dispose;
    const asyncDisposeSymbol = Symbol.asyncDispose;

    function getMethod(v, key) {
      const f = v[key];
      if (f === undefined || f === null) return undefined;
      if (typeof f !== "function") throw notCallable(f);
      return f;
    }

    // AddDisposableResource; `hint` is 0 (sync) or 1 (async).
    function addResource(list, value, hint) {
      if (value === undefined || value === null) {
        if (hint === 1) list.push(undefined, undefined, 3);
        return;
      }
      if (!isObject(value)) throw new TypeError_(`${describe(value)} is not an object`);
      let method;
      let kind = hint;
      if (hint === 1) {
        method = getMethod(value, asyncDisposeSymbol);
        if (method === undefined) {
          method = getMethod(value, disposeSymbol);
          kind = 2;
        }
      } else {
        method = getMethod(value, disposeSymbol);
      }
      if (method === undefined) throw new TypeError_(`${describe(value)} is not disposable`);
      list.push(value, method, kind);
    }

    // DisposeResources for resources that don't await.
    function disposeSync(list, hasError, error) {
      let i = list.length;
      while (i > 0) {
        i -= 3;
        try {
          call(list[i + 1], list[i]);
        } catch (e) {
          if (hasError) error = new SuppressedError_(e, error);
          else (hasError = true), (error = e);
        }
      }
      list.length = 0;
      if (hasError) throw error;
    }

    async function disposeLoop(list, hasError, error) {
      let needsAwait = false;
      let hasAwaited = false;
      let i = list.length;
      while (i > 0) {
        i -= 3;
        const kind = list[i + 2];
        if (kind === 3) {
          needsAwait = true;
          continue;
        }
        try {
          if (kind === 0) {
            call(list[i + 1], list[i]);
          } else if (kind === 1) {
            const r = call(list[i + 1], list[i]);
            hasAwaited = true;
            await r;
          } else {
            let threw = false;
            let thrown;
            try {
              call(list[i + 1], list[i]);
            } catch (e) {
              (threw = true), (thrown = e);
            }
            hasAwaited = true;
            await undefined;
            if (threw) throw thrown;
          }
        } catch (e) {
          if (hasError) error = new SuppressedError_(e, error);
          else (hasError = true), (error = e);
        }
      }
      list.length = 0;
      if (needsAwait && !hasAwaited) await undefined;
      if (hasError) throw error;
    }

    // Leaving an `await using` scope: nothing is awaited (and nothing is
    // returned) unless some resource is an async one.
    function disposeAsync(list, hasError, error) {
      for (let i = 2; i < list.length; i += 3) {
        if (list[i] !== 0) return disposeLoop(list, hasError, error);
      }
      disposeSync(list, hasError, error);
      return undefined;
    }

    setUsingHelpers(addResource, disposeSync, disposeAsync);

    // The stacks' constructors (`this` is already made from
    // new.target.prototype, or Object.prototype when that isn't an object).
    const ObjectPrototype = Object_.prototype;
    function fixProto(self, newTarget, C) {
      if (newTarget !== C && Object.getPrototypeOf(self) === ObjectPrototype && !isObject(newTarget.prototype)) {
        Object.setPrototypeOf(self, C.prototype);
      }
    }

    class DisposableStack {
      #list = [];
      #disposed = false;
      constructor() {
        fixProto(this, new.target, DisposableStack);
      }
      use(value) {
        const list = this.#list;
        if (this.#disposed) throw new ReferenceError_("DisposableStack is already disposed");
        addResource(list, value, 0);
        return value;
      }
      adopt(value, onDispose) {
        const list = this.#list;
        if (this.#disposed) throw new ReferenceError_("DisposableStack is already disposed");
        if (typeof onDispose !== "function") throw notCallable(onDispose);
        list.push(undefined, () => void call(onDispose, undefined, value), 0);
        return value;
      }
      defer(onDispose) {
        const list = this.#list;
        if (this.#disposed) throw new ReferenceError_("DisposableStack is already disposed");
        if (typeof onDispose !== "function") throw notCallable(onDispose);
        list.push(undefined, () => void call(onDispose, undefined), 0);
      }
      move() {
        const list = this.#list;
        if (this.#disposed) throw new ReferenceError_("DisposableStack is already disposed");
        const other = new DisposableStack();
        other.#list = list;
        this.#list = [];
        this.#disposed = true;
        return other;
      }
      dispose() {
        const list = this.#list;
        if (this.#disposed) return undefined;
        this.#disposed = true;
        this.#list = [];
        disposeSync(list, false, undefined);
      }
      get disposed() {
        return this.#disposed;
      }
    }

    class AsyncDisposableStack {
      #list = [];
      #disposed = false;
      constructor() {
        fixProto(this, new.target, AsyncDisposableStack);
      }
      use(value) {
        const list = this.#list;
        if (this.#disposed) throw new ReferenceError_("AsyncDisposableStack is already disposed");
        addResource(list, value, 1);
        return value;
      }
      adopt(value, onDisposeAsync) {
        const list = this.#list;
        if (this.#disposed) throw new ReferenceError_("AsyncDisposableStack is already disposed");
        if (typeof onDisposeAsync !== "function") throw notCallable(onDisposeAsync);
        list.push(undefined, () => call(onDisposeAsync, undefined, value), 1);
        return value;
      }
      defer(onDisposeAsync) {
        const list = this.#list;
        if (this.#disposed) throw new ReferenceError_("AsyncDisposableStack is already disposed");
        if (typeof onDisposeAsync !== "function") throw notCallable(onDisposeAsync);
        list.push(undefined, () => call(onDisposeAsync, undefined), 1);
      }
      move() {
        const list = this.#list;
        if (this.#disposed) throw new ReferenceError_("AsyncDisposableStack is already disposed");
        const other = new AsyncDisposableStack();
        other.#list = list;
        this.#list = [];
        this.#disposed = true;
        return other;
      }
      disposeAsync() {
        let list;
        try {
          list = this.#list;
        } catch (e) {
          const cap = newPromise();
          rejectPromise(cap, e);
          return cap;
        }
        if (this.#disposed) {
          const cap = newPromise();
          resolvePromise(cap, undefined);
          return cap;
        }
        this.#disposed = true;
        this.#list = [];
        return disposeLoop(list, false, undefined);
      }
      get disposed() {
        return this.#disposed;
      }
    }

    for (const [C, name, dispose, key] of [
      [DisposableStack, "DisposableStack", "dispose", disposeSymbol],
      [AsyncDisposableStack, "AsyncDisposableStack", "disposeAsync", asyncDisposeSymbol],
    ]) {
      const proto = C.prototype;
      defineProperty(proto, key, {
        value: proto[dispose],
        writable: true,
        enumerable: false,
        configurable: true,
      });
      defineProperty(proto, Symbol.toStringTag, { value: name, configurable: true });
      defineProperty(globalThis, name, { value: C, writable: true, enumerable: false, configurable: true });
    }

    // %IteratorPrototype%[@@dispose]() and %AsyncIteratorPrototype%[@@asyncDispose]()
    const IteratorPrototype = Object.getPrototypeOf(Object.getPrototypeOf([][iteratorSymbol]()));
    const AsyncIteratorPrototype = Object.getPrototypeOf(
      Object.getPrototypeOf(async function* () {}.prototype),
    );
    const iterDispose = {
      [disposeSymbol]() {
        const ret = getMethod(this, "return");
        if (ret !== undefined) call(ret, this);
      },
    };
    const asyncIterDispose = {
      [asyncDisposeSymbol]() {
        const cap = newPromise();
        try {
          const ret = getMethod(this, "return");
          if (ret === undefined) {
            resolvePromise(cap, undefined);
          } else {
            performThen(intrinsicPromiseResolve(call(ret, this)), () => undefined, undefined, cap);
          }
        } catch (e) {
          rejectPromise(cap, e);
        }
        return cap;
      },
    };
    for (const [proto, key, o] of [
      [IteratorPrototype, disposeSymbol, iterDispose],
      [AsyncIteratorPrototype, asyncDisposeSymbol, asyncIterDispose],
    ]) {
      defineProperty(proto, key, { value: o[key], writable: true, enumerable: false, configurable: true });
    }
  }

  // ---------------------------------------------------- iterator helpers
  // `Iterator`, `Iterator.from`/`concat` and the %Iterator.prototype% helper
  // methods. A helper is an IteratorHelper whose `step` yields the next value
  // (or DONE) and whose `close` closes whatever it currently holds.
  {
    const IteratorProto = Object.getPrototypeOf(Object.getPrototypeOf([][iteratorSymbol]()));
    const DONE = {};
    const isPrototypeOf = Object.prototype.isPrototypeOf;
    const tagSymbol = Symbol.toStringTag;

    function Iterator() {
      if (new.target === undefined || new.target === Iterator) {
        throw new TypeError_("Abstract class Iterator not directly constructable");
      }
    }
    defineProperty(Iterator, "prototype", { value: IteratorProto, writable: false, enumerable: false, configurable: false });
    defineProperty(globalThis, "Iterator", { value: Iterator, writable: true, enumerable: false, configurable: true });

    // SetterThatIgnoresPrototypeProperties
    function ignoringSetter(home, key, v) {
      if (!isObject(this)) throw new TypeError_("setter called on a non-object");
      if (this === home) throw new TypeError_("Cannot assign to read only property of Iterator.prototype");
      if (getOwnPropertyDescriptor(this, key) === undefined) createDataProperty(this, key, v);
      else this[key] = v;
    }
    const accessors = {
      get constructor() {
        return Iterator;
      },
      set constructor(v) {
        call(ignoringSetter, this, IteratorProto, "constructor", v);
      },
      get [tagSymbol]() {
        return "Iterator";
      },
      set [tagSymbol](v) {
        call(ignoringSetter, this, IteratorProto, tagSymbol, v);
      },
    };
    for (const k of ["constructor", tagSymbol]) {
      const d = getOwnPropertyDescriptor(accessors, k);
      defineProperty(IteratorProto, k, { get: d.get, set: d.set, enumerable: false, configurable: true });
    }

    // IteratorClose with a normal or return completion: errors propagate.
    function closeStrict(iter) {
      const ret = iter.return;
      if (ret === undefined || ret === null) return;
      if (typeof ret !== "function") throw notCallable(ret);
      if (!isObject(call(ret, iter))) throw new TypeError_("Iterator return() result is not an object");
    }

    // GetIteratorDirect
    function direct(iter) {
      return { iter, next: iter.next };
    }

    // GetIteratorFlattenable
    function flattenable(obj, strings) {
      if (!isObject(obj) && !(strings && typeof obj === "string")) {
        throw new TypeError_(`${describe(obj)} is not an object`);
      }
      const m = obj[iteratorSymbol];
      let iter = obj;
      if (m !== undefined && m !== null) {
        if (typeof m !== "function") throw notCallable(m);
        iter = call(m, obj);
      }
      if (!isObject(iter)) throw new TypeError_("Result of the Symbol.iterator method is not an object");
      return direct(iter);
    }

    // IteratorStep: the result object, or DONE.
    function stepResult(rec) {
      const r = call(rec.next, rec.iter);
      if (!isObject(r)) throw new TypeError_(`Iterator result ${describe(r)} is not an object`);
      return r.done ? DONE : r;
    }

    // IteratorStepValue
    function stepValue(rec) {
      const r = stepResult(rec);
      return r === DONE ? DONE : r.value;
    }

    // Common prologue: `this` must be an object; a bad argument closes it.
    function thisObj(o) {
      if (!isObject(o)) throw new TypeError_("Iterator helper called on a non-object");
      return o;
    }
    function fnArg(o, f) {
      if (typeof f !== "function") {
        const e = notCallable(f);
        closeIterator(o);
        throw e;
      }
    }
    function limitArg(o, limit) {
      let n;
      try {
        n = +limit;
        if (n !== n) throw new RangeError_("limit must be a number");
        if (n > MAX_SAFE_INTEGER && n !== Infinity) throw new RangeError_("limit is too large");
        n = toIntegerOrInfinity(n);
        if (n < 0) throw new RangeError_("limit must not be negative");
      } catch (e) {
        closeIterator(o);
        throw e;
      }
      return n;
    }

    // Run `f` with the iterator closed (quietly) if it throws.
    function guarded(rec, f, a, b, c) {
      try {
        return call(f, undefined, a, b, c);
      } catch (e) {
        closeIterator(rec.iter);
        throw e;
      }
    }

    // %IteratorHelperPrototype%. States: 0 start, 1 suspended, 2 running, 3 done.
    class IteratorHelper {
      #state = 0;
      #step;
      #close;
      constructor(step, close) {
        this.#step = step;
        this.#close = close;
      }
      next() {
        const st = this.#state;
        if (st === 2) throw new TypeError_("Iterator helper is already running");
        if (st === 3) return { value: undefined, done: true };
        this.#state = 2;
        let v;
        try {
          v = this.#step();
        } catch (e) {
          this.#state = 3;
          throw e;
        }
        if (v === DONE) {
          this.#state = 3;
          return { value: undefined, done: true };
        }
        this.#state = 1;
        return { value: v, done: false };
      }
      return() {
        const st = this.#state;
        if (st === 2) throw new TypeError_("Iterator helper is already running");
        if (st === 3) return { value: undefined, done: true };
        this.#state = 2;
        try {
          this.#close();
        } finally {
          this.#state = 3;
        }
        return { value: undefined, done: true };
      }
    }
    Object.setPrototypeOf(IteratorHelper.prototype, IteratorProto);
    delete IteratorHelper.prototype.constructor;
    defineProperty(IteratorHelper.prototype, tagSymbol, { value: "Iterator Helper", writable: false, enumerable: false, configurable: true });

    // %WrapForValidIteratorPrototype%
    class WrapForValidIterator {
      #rec;
      constructor(rec) {
        this.#rec = rec;
      }
      next() {
        const rec = this.#rec;
        return call(rec.next, rec.iter);
      }
      return() {
        const iter = this.#rec.iter;
        const ret = iter.return;
        if (ret === undefined || ret === null) return { value: undefined, done: true };
        if (typeof ret !== "function") throw notCallable(ret);
        return call(ret, iter);
      }
    }
    Object.setPrototypeOf(WrapForValidIterator.prototype, IteratorProto);
    delete WrapForValidIterator.prototype.constructor;

    // Helpers whose only live iterator is the underlying one.
    function simple(rec, step) {
      return new IteratorHelper(step, () => closeStrict(rec.iter));
    }

    install(Iterator, {
      from(o) {
        const rec = flattenable(o, true);
        return call(isPrototypeOf, IteratorProto, rec.iter) ? rec.iter : new WrapForValidIterator(rec);
      },
      concat(...items) {
        const list = [];
        for (const item of items) {
          if (!isObject(item)) throw new TypeError_(`${describe(item)} is not an object`);
          const m = item[iteratorSymbol];
          if (m === undefined || m === null) throw new TypeError_(`${describe(item)} is not iterable`);
          if (typeof m !== "function") throw notCallable(m);
          list.push(item, m);
        }
        let i = 0;
        let cur = null;
        return new IteratorHelper(
          () => {
            for (;;) {
              if (cur === null) {
                if (i >= list.length) return DONE;
                const it = call(list[i + 1], list[i]);
                if (!isObject(it)) throw new TypeError_("Result of the Symbol.iterator method is not an object");
                i += 2;
                cur = direct(it);
              }
              let v;
              try {
                v = stepValue(cur);
              } catch (e) {
                cur = null;
                i = list.length;
                throw e;
              }
              if (v !== DONE) return v;
              cur = null;
            }
          },
          () => {
            const c = cur;
            cur = null;
            if (c !== null) closeStrict(c.iter);
          },
        );
      },
    });
    // Iterator.concat has length 0 (rest parameter); Iterator.from has length 1.

    install(IteratorProto, {
      map(mapper) {
        const o = thisObj(this);
        fnArg(o, mapper);
        const rec = direct(o);
        let n = 0;
        return simple(rec, () => {
          const v = stepValue(rec);
          return v === DONE ? DONE : guarded(rec, mapper, v, n++);
        });
      },
      filter(predicate) {
        const o = thisObj(this);
        fnArg(o, predicate);
        const rec = direct(o);
        let n = 0;
        return simple(rec, () => {
          for (;;) {
            const v = stepValue(rec);
            if (v === DONE) return DONE;
            if (guarded(rec, predicate, v, n++)) return v;
          }
        });
      },
      take(limit) {
        const o = thisObj(this);
        let remaining = limitArg(o, limit);
        const rec = direct(o);
        return simple(rec, () => {
          if (remaining === 0) {
            closeStrict(rec.iter);
            return DONE;
          }
          if (remaining !== Infinity) remaining--;
          return stepValue(rec);
        });
      },
      drop(limit) {
        const o = thisObj(this);
        let remaining = limitArg(o, limit);
        const rec = direct(o);
        return simple(rec, () => {
          while (remaining > 0) {
            if (remaining !== Infinity) remaining--;
            if (stepResult(rec) === DONE) return DONE;
          }
          return stepValue(rec);
        });
      },
      flatMap(mapper) {
        const o = thisObj(this);
        fnArg(o, mapper);
        const rec = direct(o);
        let n = 0;
        let inner = null;
        // an error from the inner iterator or the mapper closes the outer one
        const outerFail = (e) => {
          closeIterator(o);
          throw e;
        };
        return new IteratorHelper(
          () => {
            for (;;) {
              if (inner === null) {
                const v = stepValue(rec);
                if (v === DONE) return DONE;
                try {
                  inner = flattenable(call(mapper, undefined, v, n++), false);
                } catch (e) {
                  outerFail(e);
                }
              }
              let iv;
              try {
                iv = stepValue(inner);
              } catch (e) {
                inner = null;
                outerFail(e);
              }
              if (iv !== DONE) return iv;
              inner = null;
            }
          },
          () => {
            const c = inner;
            inner = null;
            if (c !== null) {
              try {
                closeStrict(c.iter);
              } catch (e) {
                outerFail(e);
              }
            }
            closeStrict(o);
          },
        );
      },
      reduce(reducer, initialValue = undefined) {
        const o = thisObj(this);
        fnArg(o, reducer);
        const rec = direct(o);
        let acc;
        let n = 0;
        if (arguments.length < 2) {
          acc = stepValue(rec);
          if (acc === DONE) throw new TypeError_("Reduce of empty iterator with no initial value");
          n = 1;
        } else {
          acc = initialValue;
        }
        for (;;) {
          const v = stepValue(rec);
          if (v === DONE) return acc;
          acc = guarded(rec, reducer, acc, v, n++);
        }
      },
      toArray() {
        const rec = direct(thisObj(this));
        const out = [];
        for (;;) {
          const v = stepValue(rec);
          if (v === DONE) return out;
          createDataProperty(out, out.length, v);
        }
      },
      forEach(fn) {
        const o = thisObj(this);
        fnArg(o, fn);
        const rec = direct(o);
        for (let n = 0; ; n++) {
          const v = stepValue(rec);
          if (v === DONE) return undefined;
          guarded(rec, fn, v, n);
        }
      },
      some(predicate) {
        const o = thisObj(this);
        fnArg(o, predicate);
        const rec = direct(o);
        for (let n = 0; ; n++) {
          const v = stepValue(rec);
          if (v === DONE) return false;
          if (guarded(rec, predicate, v, n)) {
            closeStrict(o);
            return true;
          }
        }
      },
      every(predicate) {
        const o = thisObj(this);
        fnArg(o, predicate);
        const rec = direct(o);
        for (let n = 0; ; n++) {
          const v = stepValue(rec);
          if (v === DONE) return true;
          if (!guarded(rec, predicate, v, n)) {
            closeStrict(o);
            return false;
          }
        }
      },
      find(predicate) {
        const o = thisObj(this);
        fnArg(o, predicate);
        const rec = direct(o);
        for (let n = 0; ; n++) {
          const v = stepValue(rec);
          if (v === DONE) return undefined;
          if (guarded(rec, predicate, v, n)) {
            closeStrict(o);
            return v;
          }
        }
      },
    });
  }
});
