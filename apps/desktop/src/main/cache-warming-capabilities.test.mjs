import assert from 'node:assert/strict';
import test from 'node:test';

import { DESKTOP_CAPABILITIES, DESKTOP_READ_CAPABILITIES } from '../shared/contract.ts';
import { requiredDesktopCapabilityReadRequests, requiredDesktopCapabilityRequest } from './ipc-capability-request.ts';

test('the cache warming getter is a read capability and the setter a registered non-read one', () => {
  assert.equal(DESKTOP_CAPABILITIES.includes('getCacheWarmingSettings'), true);
  assert.equal(DESKTOP_CAPABILITIES.includes('setCacheWarmingEnabled'), true);
  assert.equal(DESKTOP_READ_CAPABILITIES.includes('getCacheWarmingSettings'), true);
  assert.equal(DESKTOP_READ_CAPABILITIES.includes('setCacheWarmingEnabled'), false, 'a write is never a read');
  for (const list of [DESKTOP_CAPABILITIES, DESKTOP_READ_CAPABILITIES]) {
    for (const name of ['getCacheWarmingSettings', 'setCacheWarmingEnabled']) {
      assert.ok(list.filter((entry) => entry === name).length <= 1, name);
    }
  }
});

for (const [capability, valid, invalid] of [
  [
    'setCacheWarmingLevel',
    ['conservative', 'balanced', 'aggressive'],
    [[], ['medium'], ['Balanced'], [''], [1], [null], [true], [{}], ['balanced', 'balanced']],
  ],
  [
    'setCacheWarmingMaxHours',
    [2, 4, 8, 12],
    [[], [1], [6], [24], [0], [-2], ['12'], [12.5], [null], [NaN], [Infinity], [{}], [12, 12]],
  ],
]) {
  test(`${capability} is a registered non-read capability taking exactly one of its fixed choices`, () => {
    assert.equal(DESKTOP_CAPABILITIES.includes(capability), true);
    assert.equal(DESKTOP_READ_CAPABILITIES.includes(capability), false);
    assert.throws(
      () => requiredDesktopCapabilityReadRequests([{ capability, args: [valid[0]] }]),
      /not read-only/
    );
    for (const value of valid) {
      assert.deepEqual(requiredDesktopCapabilityRequest({ capability, args: [value] }).args, [value]);
    }
    for (const args of invalid) {
      assert.throws(() => requiredDesktopCapabilityRequest({ capability, args }), TypeError, JSON.stringify(args));
    }
  });
}
