// Tree Decision Diagrams in the library's `.tdd` text format, read against
// their vtree, and the values a diagram gives its nodes. No DOM; the smoke
// test imports this file too.
//
// A diagram has one level per vtree node. A leaf level offers three nodes: 0
// is true, 1 the variable's positive literal and 2 its negative literal. A
// node of an internal level is a list of pairs, each joining a node of the
// left child level to a node of the right one: the pair is the conjunction
// of the two, and the node the disjunction of its pairs. The vtree is what
// vitri's `parseVtree` (vtree.js) returns; a diagram read onto it has a level
// for each of its nodes, whichever variables the diagram uses.

import { isLeaf, isUnder } from "./vtree.js";

// The nodes of a leaf level.
export const TRUE = 0;
export const POSITIVE = 1;
export const NEGATIVE = 2;

const isCount = (token) => /^\d+$/.test(token);

// The diagram `text` holds, read onto `tree`: `levels[t]` lists the nodes of
// internal level t, each an Int32Array of its pairs [l0, r0, l1, r1, ...],
// and `output` is the output node of the root level, or null for the false
// diagram.
//
// The library writes a diagram over the projection of the vtree on the
// variables it uses, with that projection's own node ids, and the constant
// true over no node at all (`ONE`). A projection node stands at the vtree node
// that joins its leaves. The levels between it and its parent's level, and the
// levels over no variable the diagram uses, are filled in: a level above the
// node holds it as one pair with true on the other side, and a level over
// unused variables holds true.
//
// The checks are that the records' leaves are leaves of `tree`, that their
// internal nodes split them as `tree` does, that every pair names nodes that
// exist, and that the output does. Returns {error} for text that is not such
// a diagram.
export function parseTdd(text, tree) {
  let header = null;
  const leafOf = new Map();
  const records = [];
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trim();
    if (line === "" || line.startsWith("c")) continue;
    const fields = line.split(/\s+/);
    const where = `line ${i + 1}`;
    if (header === null) {
      const numbers = fields.slice(2);
      const counts = numbers.every((field, k) => isCount(field) || (k === 4 && (field === "ZERO" || field === "ONE")));
      if (fields[0] !== "p" || fields[1] !== "tdd" || numbers.length !== 5 || !counts) {
        return { error: `${where} is not the p tdd line` };
      }
      const [version, leaves, nodes, root] = numbers.slice(0, 4).map(Number);
      if (version !== 1) return { error: `format version ${version} is not one this page reads` };
      if (leaves > tree.leaves[tree.root] || nodes > tree.count || (nodes > 0 && root >= nodes)) {
        return { error: "the diagram is on another vtree" };
      }
      if (fields[6] === "ONE" && nodes !== 0) return { error: `${where}: ONE is the true diagram over no node` };
      header = { nodes, root, output: fields[6] };
      continue;
    }
    const [kind, ...numbers] = fields;
    if (!numbers.every(isCount)) return { error: `${where} holds a field that is not a number` };
    const [a, b, c, ...pairs] = numbers.map(Number);
    if (kind === "L") {
      if (numbers.length !== 2 || a >= header.nodes || leafOf.has(a)) return { error: `${where} is not a new leaf record` };
      leafOf.set(a, b);
    } else if (kind === "I") {
      if (numbers.length < 3 || a >= header.nodes) return { error: `${where} names a node the diagram's vtree does not have` };
      if (pairs.length === 0 || pairs.length % 2 !== 0) return { error: `${where} does not hold whole pairs` };
      records.push({ node: a, left: b, right: c, pairs, where });
    } else {
      return { error: `${where} is not a p, L or I record` };
    }
  }
  if (header === null) return { error: "there is no p tdd line" };

  const levels = Array.from({ length: tree.count }, () => []);
  // The pairs each filled-in level holds, so a node is listed once.
  const filled = Array.from({ length: tree.count }, () => new Map());
  const fill = (t, pair) => {
    const key = `${pair[0]} ${pair[1]}`;
    let node = filled[t].get(key);
    if (node === undefined) {
      node = levels[t].length;
      levels[t].push(Int32Array.from(pair));
      filled[t].set(key, node);
    }
    return node;
  };
  const truth = (t) => (isLeaf(tree, t) ? TRUE : fill(t, [truth(tree.left[t]), truth(tree.right[t])]));

  if (header.output === "ZERO") return { levels, output: null };
  if (header.output === "ONE") return { levels, output: truth(tree.root) };

  // Where each node of the diagram's vtree stands in `tree`, and how many
  // nodes its level has.
  const leafAt = new Map();
  for (let t = 0; t < tree.count; t++) if (isLeaf(tree, t)) leafAt.set(tree.variable[t], t);
  const children = new Map();
  const size = new Map();
  for (const { node, left, right, where } of records) {
    const known = children.get(node);
    if (known !== undefined && (known[0] !== left || known[1] !== right)) {
      return { error: `${where} gives node ${node} other children than an earlier record` };
    }
    children.set(node, [left, right]);
    size.set(node, (size.get(node) ?? 0) + 1);
  }
  for (const node of leafOf.keys()) {
    if (children.has(node)) return { error: `node ${node} of the diagram's vtree is both a leaf and internal` };
    size.set(node, 3);
  }
  const home = new Map();
  const place = (node) => {
    if (home.has(node)) return home.get(node);
    home.set(node, -1);
    let at = -1;
    if (leafOf.has(node)) {
      at = leafAt.get(leafOf.get(node)) ?? -1;
    } else if (children.has(node)) {
      const [l, r] = children.get(node).map(place);
      if (l >= 0 && r >= 0) {
        at = l;
        while (at >= 0 && !isUnder(tree, r, at)) at = tree.parent[at];
        if (at >= 0 && !(isUnder(tree, l, tree.left[at]) && isUnder(tree, r, tree.right[at]))) at = -1;
      }
    }
    home.set(node, at);
    return at;
  };
  for (const node of size.keys()) {
    if (place(node) < 0) return { error: "the diagram is on another vtree" };
  }
  if (!size.has(header.root)) return { error: "the diagram's root level has no node" };

  // Node `local` of the diagram's level `node`, as a node of level t at or
  // above where that level stands.
  const lift = (node, local, t) => {
    const at = home.get(node);
    if (at === t) return local;
    return isUnder(tree, at, tree.left[t])
      ? fill(t, [lift(node, local, tree.left[t]), truth(tree.right[t])])
      : fill(t, [truth(tree.left[t]), lift(node, local, tree.right[t])]);
  };
  // Records are read in file order, so each level's nodes keep the order of
  // their records, which is how pairs number them.
  for (const { node, left, right, pairs, where } of records) {
    if (!size.has(left) || !size.has(right)) return { error: `${where} names a child level the diagram does not have` };
    if (pairs.some((local, k) => local >= size.get(k % 2 === 0 ? left : right))) {
      return { error: `${where} pairs a node its child level does not have` };
    }
    const t = home.get(node);
    const lifted = pairs.map((local, k) =>
      k % 2 === 0 ? lift(left, local, tree.left[t]) : lift(right, local, tree.right[t]),
    );
    levels[t].push(Int32Array.from(lifted));
  }
  const output = Number(header.output);
  if (output >= size.get(header.root)) return { error: "the output node does not exist" };
  return { levels, output: lift(header.root, output, tree.root) };
}

// The value of every node, `values[t][node]`: `leaf(variable)` gives a leaf
// level's three, and a pair is worth the product of its two sides and a node
// the sum of its pairs. With 2 for true and 1 for each literal, a node's value
// is the number of assignments to the variables under its level that satisfy
// it.
export function nodeValues(diagram, tree, leaf) {
  const values = new Array(tree.count);
  // The preorder walk, backwards, meets children before their parents.
  for (let i = tree.count - 1; i >= 0; i--) {
    const t = tree.order[i];
    if (isLeaf(tree, t)) {
      values[t] = leaf(tree.variable[t]);
      continue;
    }
    const left = values[tree.left[t]];
    const right = values[tree.right[t]];
    values[t] = diagram.levels[t].map((pairs) => {
      let sum = 0;
      for (let k = 0; k < pairs.length; k += 2) sum += left[pairs[k]] * right[pairs[k + 1]];
      return sum;
    });
  }
  return values;
}

// Each variable's [negative, positive] literal weights from the `weights` a
// drawing carries, exact rationals as text, or all 1 for null, indexed by
// variable from 1.
export function readWeights(weights, variables) {
  const rational = (text) => {
    const [numerator, denominator = "1"] = text.split("/");
    return Number(numerator) / Number(denominator);
  };
  const table = [[1, 1]];
  for (let v = 1; v <= variables; v++) table.push(weights === null ? [1, 1] : weights[v - 1].map(rational));
  return table;
}

// The leaf values under literal weights and evidence: `weights[v]` is
// variable v's [negative, positive] (both 1 to count models), and
// `evidence[v]` is 1 or -1 to pin v true or false, 0 to leave it free.
export function leafValues(weights, evidence) {
  return (v) => {
    const positive = evidence[v] < 0 ? 0 : weights[v][1];
    const negative = evidence[v] > 0 ? 0 : weights[v][0];
    return [positive + negative, positive, negative];
  };
}

// The value of the whole diagram, given its nodes' values.
export const diagramValue = (diagram, tree, values) => (diagram.output === null ? 0 : values[tree.root][diagram.output]);

// The diagram's value under `weights` and `evidence`, and for each variable
// the share of that value in which it is true, `shares[v]`: the variable's
// probability given the evidence when the weights are probabilities, and the
// fraction of the models consistent with the evidence that set it true when
// they are all 1. NaN when the value is 0.
export function marginals(diagram, tree, weights, evidence) {
  const valueUnder = (pins) => diagramValue(diagram, tree, nodeValues(diagram, tree, leafValues(weights, pins)));
  const value = valueUnder(evidence);
  const shares = new Float64Array(tree.maxVariable + 1);
  const pins = Int8Array.from(evidence);
  for (let v = 1; v <= tree.maxVariable; v++) {
    if (evidence[v] !== 0) {
      shares[v] = value === 0 ? NaN : evidence[v] > 0 ? 1 : 0;
      continue;
    }
    pins[v] = 1;
    shares[v] = valueUnder(pins) / value;
    pins[v] = 0;
  }
  return { value, shares };
}

// The node of level `top` that the output reaches, in a diagram of clauses
// whose variables all lie under `top`: every level on the way down holds one
// node of one pair, true on the side away from `top`. null for the false
// diagram.
export function nodeAt(diagram, tree, top) {
  if (diagram.output === null) return null;
  let t = tree.root;
  let node = diagram.output;
  while (t !== top) {
    const pairs = diagram.levels[t][node];
    if (pairs.length !== 2) throw new Error(`level ${t} branches above level ${top}`);
    const left = isUnder(tree, top, tree.left[t]);
    node = left ? pairs[0] : pairs[1];
    t = left ? tree.left[t] : tree.right[t];
  }
  return node;
}
