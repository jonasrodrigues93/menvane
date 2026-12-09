// Test for the episode markdown renderer (renderEpisodeMarkdown in ../app.js).
//
// Run from anywhere with:   node crates/menvane/ui/tests/render_markdown.test.js
// It needs only node (no npm packages, no browser): the renderer source is extracted from app.js
// (between the "BEGIN/END episode-markdown" markers) and run against a minimal fake of h().
// Exits with a non-zero status on the first failed check.
'use strict';

const fs = require('fs');
const path = require('path');
const assert = require('assert');

// Minimal fake of the app's h(): nodes are plain objects; strings become text nodes.
function h(tag, props, ...kids) {
  const node = { tag, props: props || {}, kids: [] };
  for (const c of kids.flat()) {
    if (c === null || c === undefined || c === false) continue;
    node.kids.push(typeof c === 'object' ? c : { text: String(c) });
  }
  if (props && props.text !== undefined) node.kids.push({ text: String(props.text) });
  return node;
}

const source = fs.readFileSync(path.join(__dirname, '..', 'app.js'), 'utf8');
const match = /\/\/ BEGIN episode-markdown\n([\s\S]*?)\/\/ END episode-markdown/.exec(source);
assert(match, 'markers BEGIN/END episode-markdown not found in app.js');
const render = new Function('h', `${match[1]}\nreturn renderEpisodeMarkdown;`)(h);

const textOf = (n) => (n.text !== undefined ? n.text : n.kids.map(textOf).join(''));
const find = (n, tag, out = []) => {
  if (n.tag === tag) out.push(n);
  (n.kids || []).forEach((k) => find(k, tag, out));
  return out;
};
const all = (n) => [n.tag, ...(n.kids || []).flatMap(all)].filter(Boolean);

let passed = 0;
const check = (name, fn) => {
  try {
    fn();
    passed++;
    console.log(`ok - ${name}`);
  } catch (e) {
    console.log(`FAIL - ${name}\n${e.stack}`);
    process.exitCode = 1;
  }
};

check('headings map to h3/h4/h5/h5', () => {
  const root = render('# A\n## B\n### C\n#### D\n##### E');
  assert.deepStrictEqual(root.kids.slice(0, 4).map((k) => k.tag), ['h3', 'h4', 'h5', 'h5']);
  assert.strictEqual(textOf(root.kids[0]), 'A');
  assert.strictEqual(root.kids[4].tag, 'p', 'five hashes is not a heading');
});

check('paragraphs split on blank lines, single newlines become spaces', () => {
  const root = render('um\ndois\n\ntres');
  assert.deepStrictEqual(root.kids.map((k) => k.tag), ['p', 'p']);
  assert.strictEqual(textOf(root.kids[0]), 'um dois');
});

check('bullet and numbered lists, with one nested level', () => {
  const ul = render('- a\n- b\n  - b1\n* c').kids;
  assert.strictEqual(ul[0].tag, 'ul');
  assert.strictEqual(find(ul[0], 'li').length, 4);
  assert.strictEqual(find(find(ul[0], 'li')[1], 'ul').length, 1);
  const ol = render('1. x\n2. y').kids[0];
  assert.strictEqual(ol.tag, 'ol');
  assert.strictEqual(ol.kids.length, 2);
});

check('section headings and bullet entries render in order', () => {
  const root = render('## Where\n- Runs on port 8080.\n## Gotchas\n- Restart after changing the model.');
  assert.deepStrictEqual(root.kids.map((node) => node.tag), ['h4', 'ul', 'h4', 'ul']);
  assert.strictEqual(textOf(root.kids[0]), 'Where');
  assert.strictEqual(textOf(root.kids[2]), 'Gotchas');
  assert.deepStrictEqual(find(root, 'li').map(textOf), ['Runs on port 8080.', 'Restart after changing the model.']);
});

check('GitHub table becomes a real table inside a scroll container', () => {
  const root = render('| Nome | Valor |\n|---|:-:|\n| a | 1 |\n| b | `x|y` |');
  const wrap = root.kids[0];
  assert.strictEqual(wrap.props.class, 'epmd-scroll');
  assert.strictEqual(find(wrap, 'table').length, 1);
  assert.deepStrictEqual(find(wrap, 'th').map(textOf), ['Nome', 'Valor']);
  assert.strictEqual(find(wrap, 'td').length, 4);
  assert.strictEqual(textOf(find(wrap, 'td')[3]), 'x|y', 'pipe inside inline code stays in the cell');
  assert.strictEqual(find(wrap, 'th')[1].props.style.textAlign, 'center');
});

check('fenced code goes to pre > code verbatim, language ignored', () => {
  const root = render('```rust\nfn main() {}\n  **not bold**\n```\ndepois');
  const pre = root.kids[0];
  assert.strictEqual(pre.tag, 'pre');
  assert.strictEqual(pre.kids[0].tag, 'code');
  assert.strictEqual(textOf(pre), 'fn main() {}\n  **not bold**');
  assert.strictEqual(root.kids[1].tag, 'p');
});

check('inline code, bold and italic', () => {
  const p = render('usa `cargo test` e **muito** *bem* com 2 * 3 * 4').kids[0];
  assert.strictEqual(textOf(find(p, 'code')[0]), 'cargo test');
  assert.strictEqual(textOf(find(p, 'strong')[0]), 'muito');
  assert.strictEqual(textOf(find(p, 'em')[0]), 'bem');
  assert.ok(textOf(p).endsWith('com 2 * 3 * 4'), 'spaced asterisks stay literal');
});

check('html and script stay as text, links lose their anchor', () => {
  const root = render('<script>alert(1)</script>\n\n[clique](javascript:alert(1)) e ![img](x.png) <b>oi</b>');
  assert.strictEqual(textOf(root.kids[0]), '<script>alert(1)</script>');
  const tags = all(root);
  for (const bad of ['script', 'a', 'img', 'b']) assert.ok(!tags.includes(bad), `unexpected <${bad}>`);
  assert.strictEqual(textOf(root.kids[1]), 'clique e img <b>oi</b>');
  const inCode = render('```\n<script>alert(1)</script>\n```');
  assert.strictEqual(textOf(inCode), '<script>alert(1)</script>');
});

check('malformed input never throws', () => {
  const inputs = [
    '```js\nsem fim', '| a | b |\n|---|\n| 1 |', '| a | b |\n| 1 | 2 |', '|---|---|', '**aberto', '*aberto', '`aberto',
    '[sem fim](', '![', '\\', '- ', '1. ', '#', '#  ', '    - fundo\n  - raso\n- topo\n      - muito fundo',
    '- a\n\n\n- b\n\ntexto', '| a |\n|---|\n', 'a|b\n---|---\n1|2|3', '**', '****', '* * *', '\u0000\ud800',
  ];
  for (const input of inputs) assert.doesNotThrow(() => render(input), JSON.stringify(input));
  for (const input of [undefined, null, 42, {}, []]) assert.doesNotThrow(() => render(input));
  assert.strictEqual(render(null).tag, 'div');
  const root = render('```js\nsem fim\nmais');
  assert.strictEqual(textOf(find(root, 'code')[0]), 'sem fim\nmais', 'unterminated fence takes the rest');
  assert.strictEqual(find(render('| a | b |\n|---|\n| 1 |'), 'table').length, 0, 'mismatched separator is plain text');
  assert.doesNotThrow(() => render('*a '.repeat(8000) + '`'.repeat(5000)));
});

console.log(`${passed} checks passed`);
