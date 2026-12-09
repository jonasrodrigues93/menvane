// Test for the job status badge of an episode (jobStateBadge in ../app.js).
//
// Run from anywhere with:   node crates/menvane/ui/tests/job_badge.test.js
// The function is extracted from app.js and run with a fake `h`; it needs only node.
'use strict';

const fs = require('fs');
const path = require('path');
const assert = require('assert');

const source = fs.readFileSync(path.join(__dirname, '..', 'app.js'), 'utf8');
const match = /const JOB_STAGE_LABELS[\s\S]*?\nfunction jobStateBadge[\s\S]*?\n}\n/.exec(source);
assert(match, 'jobStateBadge not found in app.js');
const h = (tag, props) => ({ tag, ...props });
const { jobStateBadge } = new Function('h', `${match[0]}\nreturn { jobStateBadge };`)(h);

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

check('a finished job says only "concluído", whatever its terminal stage', () => {
  assert.strictEqual(jobStateBadge('done', 'done').text, 'concluído');
  assert.strictEqual(jobStateBadge('done', 'index').text, 'concluído');
  assert.strictEqual(jobStateBadge('done', 'done').class, 'pill ok');
});

check('a job in progress names its stage', () => {
  assert.strictEqual(jobStateBadge('running', 'index').text, 'processando: indexação');
  assert.strictEqual(jobStateBadge('ready', 'chain').text, 'aguardando: encadeamento');
  assert.strictEqual(jobStateBadge('error', 'extract').text, 'falha: extração');
});

check('no state gives no badge', () => {
  assert.strictEqual(jobStateBadge(null, 'chain'), null);
});

console.log(`${passed} passed`);
