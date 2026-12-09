// Test for the settings tabs (CFG_SECTIONS and settingsSectionPaths in ../app.js).
//
// Run from anywhere with:   node crates/menvane/ui/tests/settings_tabs.test.js
// The tab definitions are extracted from app.js (between the "BEGIN/END settings-tabs" markers) and run
// against a meta object with the keys that matter; it needs only node.
'use strict';

const fs = require('fs');
const path = require('path');
const assert = require('assert');

const source = fs.readFileSync(path.join(__dirname, '..', 'app.js'), 'utf8');
const match = /\/\/ BEGIN settings-tabs\n([\s\S]*?)\/\/ END settings-tabs/.exec(source);
assert(match, 'markers BEGIN/END settings-tabs not found in app.js');
const { CFG_SECTIONS, settingsSectionPaths } = new Function(`${match[1]}\nreturn { CFG_SECTIONS, settingsSectionPaths };`)();

const RECALL = ['recall.candidates', 'recall.rrf_k', 'recall.project_boost', 'recall.host_boost', 'recall.section_max_chars', 'recall.query_max_chars'];
const DELIVERY = ['delivery.episode_index_limit', 'delivery.related_enabled', 'delivery.related_limit', 'delivery.related_threshold', 'delivery.token_budget', 'delivery.token_chars', 'delivery.timeout_ms', 'daemon.inject_timeout_ms', 'search.result_limit'];
const meta = Object.fromEntries([...RECALL, ...DELIVERY, 'pipeline.enabled', 'ui.port'].map((key) => [key, { kind: 'int' }]));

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

check('the tabs are the planned layout, in order', () => {
  assert.deepStrictEqual(CFG_SECTIONS, [
    ['models', 'Modelos'],
    ['agents', 'Agentes'],
    ['pipeline', 'Pipeline'],
    ['extraction', 'Extração'],
    ['recall', 'Recall'],
    ['delivery', 'Entrega'],
    ['prompts', 'Prompts'],
    ['interface', 'Interface'],
    ['import', 'Importação'],
  ]);
});

check('a Recall tab sits between Extração and Entrega', () => {
  const ids = CFG_SECTIONS.map(([id]) => id);
  assert.deepStrictEqual(ids.slice(ids.indexOf('extraction'), ids.indexOf('delivery') + 1), ['extraction', 'recall', 'delivery']);
  assert.strictEqual(CFG_SECTIONS.find(([id]) => id === 'recall')[1], 'Recall');
});

check('the Recall tab shows every recall key and nothing else', () => {
  assert.deepStrictEqual([...settingsSectionPaths('recall', meta)].sort(), [...RECALL].sort());
});

check('the Entrega tab shows the delivery keys, including the related ones', () => {
  const paths = settingsSectionPaths('delivery', meta);
  assert.deepStrictEqual([...paths].sort(), [...DELIVERY].sort());
  assert(paths.includes('delivery.related_threshold') && paths.includes('delivery.related_limit'));
});

check('no key is on two tabs', () => {
  const seen = new Map();
  for (const [id] of CFG_SECTIONS) {
    for (const key of settingsSectionPaths(id, meta)) {
      assert(!seen.has(key), `${key} on ${seen.get(key)} and ${id}`);
      seen.set(key, id);
    }
  }
});

console.log(`${passed} checks passed`);
