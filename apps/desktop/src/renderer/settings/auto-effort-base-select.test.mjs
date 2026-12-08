import assert from 'node:assert/strict';
import test from 'node:test';
import React, { act } from 'react';
import { installTestDom } from '../test-support/test-dom.mjs';

const { dom } = installTestDom(null, {
  html: '<!doctype html><html><body></body></html>',
  jsdom: { url: 'https://mixdog.test/', pretendToBeVisual: true },
  expose: ['HTMLElement', 'Element', 'Node', 'MouseEvent', 'PointerEvent', 'Event', 'KeyboardEvent'],
  actEnvironment: false,
});
globalThis.getComputedStyle = dom.window.getComputedStyle.bind(dom.window);
globalThis.React = React;
globalThis.IS_REACT_ACT_ENVIRONMENT = true;
Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { userAgent: 'Windows' } });
window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
window.mixdogDesktop = { setTitleBarDimmed() {}, rendererDiagnostic() {} };

const { createRoot } = await import('react-dom/client');
const { BuiltInFeaturesPanel } = await import('./built-in-features-panel.tsx');
const { t: translate } = await import('../i18n.ts');

const api = { invokeCapability: async () => ({ value: {} }) };
const select = () => document.querySelector(`button[aria-label="${translate('Auto reasoning base')}"]`);

function mountRoot(t) {
  const host = document.createElement('main');
  document.body.append(host);
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  return root;
}

async function openAutoEffort(t, run, autoEffort, base) {
  const root = mountRoot(t);
  const render = (autoEffortBase, status = autoEffort) =>
    act(async () =>
      root.render(
        React.createElement(BuiltInFeaturesPanel, {
          api,
          data: { toolModules: { autoEffort: status, ...(autoEffortBase ? { autoEffortBase } : {}) } },
          snapshot: {},
          pending: '',
          run,
        })
      )
    );
  await render(base);
  await act(async () => document.querySelector('[data-built-in-feature="autoEffort"]').click());
  return render;
}

test('the Auto reasoning detail reads the base (default High) and saves a pick through setAutoEffortBase', async (t) => {
  const calls = [];
  const run = async (name, args) => {
    calls.push([name, args]);
    return {};
  };
  const render = await openAutoEffort(t, run, { installed: true, enabled: true, supported: true });
  assert.equal(select().textContent, translate('High'));
  await render('medium');
  assert.equal(select().textContent, translate('Medium'));
  await act(async () => select().click());
  const items = [...document.querySelectorAll('[role="option"]')];
  assert.deepEqual(
    items.map((node) => node.textContent),
    ['Low', 'Medium', 'High'].map((label) => translate(label))
  );
  await act(async () => items[0].click());
  assert.deepEqual(
    calls.filter(([name]) => name === 'setAutoEffortBase'),
    [['setAutoEffortBase', ['low']]]
  );
});

test('the Auto reasoning base is offered only once the feature is installed on a supported host', async (t) => {
  await openAutoEffort(t, async () => ({}), { installed: false, enabled: false, supported: true });
  assert.ok(document.querySelector('[data-feature-id="autoEffort"]'));
  assert.equal(select(), null);
});

test('an installed Auto reasoning on an unsupported host offers no base', async (t) => {
  await openAutoEffort(t, async () => ({}), { installed: true, enabled: false, supported: false });
  assert.ok(document.querySelector('[data-feature-id="autoEffort"]'));
  assert.equal(select(), null);
});

const judgeSelect = () => document.querySelector(`button[aria-label="${translate('Auto reasoning judge')}"]`);
const field = (label) => document.querySelector(`input[aria-label="${translate(label)}"]`);
const button = (label) => [...document.querySelectorAll('button')].find((b) => b.textContent === translate(label));
const local = { installed: true, enabled: true, supported: true, info: { device: 'CPU', model: 'x', ready: true } };
const remote = (extra = {}) => ({
  installed: true,
  enabled: true,
  supported: true,
  info: { device: 'remote', model: 'typesafe/jev-1.14.0', engine: 'TypeSafe System One', ready: true },
  lastError: '',
  ...extra,
});
const recorder = () => {
  const calls = [];
  const run = async (name, args) => {
    calls.push([name, args]);
    return {};
  };
  return { run, judge: () => calls.filter(([name]) => name === 'setEffortJudge') };
};
const pick = async (index) => {
  await act(async () => judgeSelect().click());
  await act(async () => [...document.querySelectorAll('[role="option"]')][index].click());
};
const type = (input, value) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, 'value').set.call(input, value);
    input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
  });

test('the Auto reasoning judge select reads the active judge and Built-in switches back to local', async (t) => {
  const { run, judge } = recorder();
  const render = await openAutoEffort(t, run, local);
  assert.equal(judgeSelect().textContent, translate('Built-in (on this PC)'));
  assert.equal(field('Judge model'), null);
  await render(undefined, remote());
  assert.equal(judgeSelect().textContent, translate('TypeSafe Jev (remote)'));
  assert.equal(field('Judge model').value, 'typesafe/jev-1.14.0');
  await pick(0);
  assert.deepEqual(judge(), [['setEffortJudge', ['local']]]);
});

test('the judge is offered before the local judge is installed', async (t) => {
  await openAutoEffort(t, async () => ({}), { installed: false, enabled: false, supported: true });
  assert.equal(judgeSelect().textContent, translate('Built-in (on this PC)'));
});

test('choosing TypeSafe Jev opens the form; Save sends the model and the typed key, then clears the key field', async (t) => {
  const { run, judge } = recorder();
  await openAutoEffort(t, run, local);
  await pick(1);
  assert.deepEqual(judge(), []);
  assert.equal(field('Judge model').value, 'jev-1.14.0');
  assert.equal(field('TypeSafe API key').placeholder, translate('TypeSafe API key'));
  assert.equal(button('Forget key'), undefined);
  await type(field('TypeSafe API key'), ' tsk-secret ');
  await act(async () => button('Save').click());
  assert.deepEqual(judge(), [['setEffortJudge', ['jev-1.14.0', 'tsk-secret']]]);
  assert.equal(field('TypeSafe API key').value, '');
});

test('with a saved key, Save without a typed key omits it and Forget key sends an empty one', async (t) => {
  const { run, judge } = recorder();
  await openAutoEffort(t, run, remote({ lastError: 'remote effort judge: HTTP 401: denied' }));
  assert.equal(field('TypeSafe API key').placeholder, translate('A key is saved'));
  assert.ok(document.body.textContent.includes('remote effort judge: HTTP 401: denied'));
  await type(field('Judge model'), ' jev-2 ');
  await act(async () => button('Save').click());
  await act(async () => button('Forget key').click());
  assert.deepEqual(judge(), [
    ['setEffortJudge', ['jev-2']],
    ['setEffortJudge', ['jev-2', '']],
  ]);
});

test('a model id the core would reject is not sent', async (t) => {
  const { run, judge } = recorder();
  await openAutoEffort(t, run, remote());
  await type(field('Judge model'), 'bad model!');
  assert.equal(button('Save').disabled, true);
  await act(async () => button('Save').click());
  assert.deepEqual(judge(), []);
});
