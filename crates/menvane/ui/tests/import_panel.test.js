// Regression test for the settings > import panel (ImportPanel in ../app.js).
//
// Run from anywhere with:   node crates/menvane/ui/tests/import_panel.test.js
// The settings page calls panel.mount() on every render and re-renders on every onUpdate(). mount() used to
// fetch the status and call onUpdate() unconditionally, which re-rendered forever and rebuilt the period select
// faster than it could be opened. The class is extracted from app.js (between the "BEGIN/END import-panel"
// markers) and run against a fake api; it needs only node.
'use strict';

const fs = require('fs');
const path = require('path');
const assert = require('assert');

const source = fs.readFileSync(path.join(__dirname, '..', 'app.js'), 'utf8');
const match = /\/\/ BEGIN import-panel\n([\s\S]*?)\/\/ END import-panel/.exec(source);
assert(match, 'markers BEGIN/END import-panel not found in app.js');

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

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));
const build = (running) => {
  const calls = { api: 0 };
  const api = async () => {
    calls.api++;
    // The loop runs on promises only and would starve the event loop: cut it off so the test fails clearly.
    if (calls.api > 200) throw new Error('status fetched in a loop');
    return { state: { running, agents: [] } };
  };
  const factory = new Function('api', 'post', 'h', `${match[1]}\nreturn ImportPanel;`);
  return { calls, ImportPanel: factory(api, async () => ({}), () => ({})) };
};

(async () => {
  await check('mounting from every render does not loop through onUpdate', async () => {
    const { calls, ImportPanel } = build(false);
    let renders = 0;
    // What the settings page does: onUpdate re-renders the body, and rendering the section calls mount() again.
    const panel = new ImportPanel(() => {
      renders++;
      panel.mount();
    });
    panel.mount();
    for (let i = 0; i < 50; i++) await tick();
    assert.strictEqual(calls.api, 1, `status fetched ${calls.api} times`);
    assert(renders <= 2, `re-rendered ${renders} times`);
    panel.unmount();
  });

  await check('mounting again after unmount fetches the status once more', async () => {
    const { calls, ImportPanel } = build(false);
    const panel = new ImportPanel(() => panel.mount());
    panel.mount();
    for (let i = 0; i < 10; i++) await tick();
    panel.unmount();
    panel.mount();
    for (let i = 0; i < 10; i++) await tick();
    assert.strictEqual(calls.api, 2);
    panel.unmount();
  });

  await check('a running import starts polling once and unmount stops it', async () => {
    const { calls, ImportPanel } = build(true);
    const panel = new ImportPanel(() => panel.mount());
    panel.mount();
    for (let i = 0; i < 10; i++) await tick();
    assert(panel.pollTimer, 'polling not started');
    const before = calls.api;
    panel.mount();
    panel.mount();
    for (let i = 0; i < 10; i++) await tick();
    assert.strictEqual(calls.api, before, 'extra mount() calls must not refetch');
    panel.unmount();
    assert.strictEqual(panel.pollTimer, null);
  });

  console.log(`${passed} checks passed`);
})();
