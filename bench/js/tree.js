// Recursive tree building: many short-lived binary trees and one long-lived
// one, so the collector has to keep finding garbage between live nodes.
'use strict';

function build(depth, tag) {
  if (depth === 0) return { left: null, right: null, tag };
  return { left: build(depth - 1, tag * 2), right: build(depth - 1, tag * 2 + 1), tag };
}

function check(node) {
  if (node.left === null) return node.tag & 7;
  return (node.tag & 7) + check(node.left) + check(node.right);
}

function depthOf(node) {
  return node.left === null ? 0 : 1 + Math.max(depthOf(node.left), depthOf(node.right));
}

const longLived = build(13, 1);

let sum = 0;
for (let round = 0; round < 40; round++) {
  const t = build(10, round + 1);
  sum += check(t);
}

// a forest held in arrays, replaced piece by piece
const forest = [];
for (let i = 0; i < 64; i++) forest.push(build(6, i + 1));
for (let i = 0; i < 400; i++) forest[i % 64] = build(6, i + 100);
for (const t of forest) sum += check(t);

const result = [sum, check(longLived), depthOf(longLived)].join(':');
const EXPECTED = '315028:57344:13';
if (result !== EXPECTED) throw new Error('tree: got ' + result);
result;
