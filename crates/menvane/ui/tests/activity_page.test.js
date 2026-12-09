// Test for the "Atividade" page (ActivityPage in ../app.js).
//
// Run from anywhere with:   node crates/menvane/ui/tests/activity_page.test.js
// The class is extracted from app.js (between the "BEGIN/END activity-page" markers) and rendered against a fake
// DOM built by a fake h(); it needs only node.
'use strict';

const fs = require('fs');
const path = require('path');
const assert = require('assert');

const ui = path.join(__dirname, '..');
const source = fs.readFileSync(path.join(ui, 'app.js'), 'utf8');
const html = fs.readFileSync(path.join(ui, 'index.html'), 'utf8');
const match = /\/\/ BEGIN activity-page\n([\s\S]*?)\/\/ END activity-page/.exec(source);
assert(match, 'markers BEGIN/END activity-page not found in app.js');

// Fake DOM: h() returns a node that remembers its props and children; text() flattens them back.
const fakeH = (tag, props, ...kids) => {
  const node = { tag, props: props || {}, kids: kids.flat().filter((k) => k !== null && k !== undefined && k !== false) };
  node.replaceChildren = (...children) => { node.kids = children; };
  node.append = (...children) => { node.kids.push(...children); };
  return node;
};
const textOf = (node) => {
  if (typeof node === 'string') return node;
  return [node.props.text || '', ...node.kids.map(textOf)].join(' ');
};
const walk = (node, visit) => {
  if (typeof node === 'string') return;
  visit(node);
  node.kids.forEach((kid) => walk(kid, visit));
};
const classed = (root, cls) => {
  const found = [];
  walk(root, (node) => { if (String(node.props.class || '').split(' ').includes(cls)) found.push(node); });
  return found;
};

const DATA = [
  {
    kind: 'prompt', agent: 'codex', session_id: 's', delivered_at_ms: 1700000000000, prompt: 'qual a porta do nginx?',
    candidates: [
      {
        episode_id: 'e-1', title: 'Porta do nginx', started_at_ms: 1699000000000, project_name: 'owner/repo',
        injected: true, gate: true, left_out: null, opened: true,
        components: { best_cosine: 0.9, bm25: 2.5, bm25_rank: 2, vector_rank: 1, rrf: 0.03, project_boost: 0.01, host_boost: 0, score: 0.04, gate: true, left_out: null },
      },
      {
        episode_id: 'e-2', title: 'Outro assunto', started_at_ms: 1698000000000, project_name: null,
        injected: false, gate: false, left_out: 'below_gate', opened: false,
        components: { best_cosine: 0.5, bm25: 0, bm25_rank: null, vector_rank: 9, rrf: 0.01, project_boost: 0, host_boost: 0, score: 0.01, gate: false, left_out: 'below_gate' },
      },
    ],
  },
  {
    kind: 'session_start', agent: 'codex', session_id: 's', delivered_at_ms: 1699999999000, project_name: 'owner/repo',
    text: '[e-1] Porta do nginx', candidates: [
      { episode_id: 'e-1', title: 'Porta do nginx', started_at_ms: 1699000000000, project_name: 'owner/repo', injected: true, gate: null, left_out: null, opened: false, components: null },
    ],
  },
];

let passed = 0;
const check = async (name, fn) => {
  try {
    await fn();
    passed++;
    console.log(`ok - ${name}`);
  } catch (e) {
    console.log(`FAIL - ${name}\n${e.stack}`);
    process.exitCode = 1;
  }
};

const factory = new Function(
  'h', 'api', 'agentBadge', 'formatDateTime', 'dec', 'nf',
  `${match[1]}\nreturn ActivityPage;`,
);
const render = async () => {
  const ActivityPage = factory(fakeH, async () => DATA, () => fakeH('span', {}), () => '01/01 00:00', (n, d = 2) => Number(n).toFixed(d).replace('.', ','), (n) => String(n));
  const page = new ActivityPage();
  await page.mount();
  return page.el;
};

(async () => {
  await check('the nav label and the page title are Atividade', async () => {
    assert(html.includes('<span>Atividade</span>'), 'nav label');
    assert(!html.includes('em ação'), 'old nav label left in index.html');
    const order = [...html.matchAll(/data-route="(\w+)"/g)].map((m) => m[1]);
    assert.deepStrictEqual(order, ['dashboard', 'episodes', 'sessions', 'activity', 'review', 'settings']);
    assert(source.includes("activity: [ActivityPage, 'Atividade']"), 'route label');
    const el = await render();
    assert(textOf(el).includes('Atividade'), textOf(el));
  });

  await check('a prompt shows its text, a session start shows its index', async () => {
    const el = await render();
    const text = textOf(el);
    assert(text.includes('qual a porta do nginx?'), text);
    assert(text.includes('Início') && text.includes('[e-1] Porta do nginx'), text);
  });

  await check('injected candidates are highlighted, left-out ones dimmed with their reason', async () => {
    const el = await render();
    const injected = classed(el, 'cand').filter((n) => n.props.class.includes('injected'));
    const leftOut = classed(el, 'cand').filter((n) => n.props.class.includes('left-out'));
    assert.strictEqual(injected.length, 2, 'one injected entry in the prompt and one in the session start');
    assert.strictEqual(leftOut.length, 1);
    assert(textOf(leftOut[0]).includes('Outro assunto') && textOf(leftOut[0]).includes('abaixo do limiar'), textOf(leftOut[0]));
  });

  await check('the key components and the opened badge are shown', async () => {
    const el = await render();
    const first = classed(el, 'cand').find((n) => n.props.class.includes('injected'));
    const text = textOf(first);
    assert(text.includes('0,90') && text.includes('BM25 #2') && text.includes('vetor #1'), text);
    assert(text.includes('aberto'), text);
    const leftText = textOf(classed(el, 'cand').find((n) => n.props.class.includes('left-out')));
    assert(!leftText.includes('aberto'), leftText);
  });

  await check('each delivery is one collapsed line with its counts; prompts without injection are hidden by default', async () => {
    const el = await render();
    const rows = classed(el, 'delivery-row');
    assert.strictEqual(rows.length, 2);
    assert.strictEqual(rows[0].tag, 'details');
    assert(textOf(classed(rows[0], 'delivery-line')[0]).includes('1 injetado · 2 candidatos'), textOf(rows[0]));
    DATA.push({ kind: 'prompt', agent: 'codex', session_id: 's', delivered_at_ms: 1, prompt: 'sem injeção', candidates: [] });
    const filtered = await render();
    assert(!textOf(filtered).includes('sem injeção'), 'prompt without injection shown');
    assert(textOf(filtered).includes('2 de 3'), textOf(filtered));
    DATA.pop();
  });
})().then(() => console.log(`${passed} checks passed`));
