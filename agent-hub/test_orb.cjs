'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

function loadEngine() {
  const context = vm.createContext({});
  for (const source of ['orb.js', 'vendor/thinking-orbs/engine.js']) {
    vm.runInContext(fs.readFileSync(path.join(__dirname, source), 'utf8'), context);
  }
  return context;
}

test('wait animation changes with elapsed time and remains stable within each stage', () => {
  const {waitMotion} = loadEngine();
  assert.equal(waitMotion('test-send', 699), '');
  const initial = waitMotion('test-send', 700);
  assert.equal(waitMotion('test-send', 11999), initial);
  const changed = waitMotion('test-send', 12000);
  assert.notEqual(changed, initial);
  assert.equal(waitMotion('test-send', 34999), changed);
  assert.equal(waitMotion('test-send', 35000), 'breathing');
  const starters = new Set(['first', 'second', 'third', 'fourth', 'fifth', 'sixth'].map(id => waitMotion(id, 700)));
  assert.ok(starters.size > 1);
});

test('each chosen motion resolves and paints with the published 20 px engine', () => {
  const {exports: engine, waitMotion} = loadEngine();
  const ctx = new Proxy({}, {
    get(target, key) { return target[key] || (() => {}); },
  });
  for (const elapsed of [700, 12000, 35000]) {
    const {mode, opts} = engine.resolvePreset(waitMotion('test-send', elapsed), 20);
    assert.ok(engine.MODE_FRAMES[mode](20, 1, opts).dots.length > 0);
    for (const dark of [false, true]) {
      assert.doesNotThrow(() => engine.MODE_DRAWS[mode](ctx, 20, 1, dark, opts));
    }
  }
});
