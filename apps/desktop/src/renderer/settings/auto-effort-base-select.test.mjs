import assert from 'node:assert/strict';
import test from 'node:test';
import React, { act } from 'react';
import { installTestDom } from '../test-support/test-dom.mjs';
import { WorkPanel } from './general-panel.tsx';
import { t as translate } from '../i18n.ts';

function mount(t, run) {
  const { dom, root } = installTestDom(t, {
    expose: ['HTMLElement', 'Element', 'Node', 'MouseEvent', 'PointerEvent', 'Event', 'KeyboardEvent'],
    rootId: 'root',
  });
  const api = new Proxy({}, { get: () => async () => undefined });
  dom.window.mixdogDesktop = api;
  const render = (modules) =>
    act(async () =>
      root.render(React.createElement(WorkPanel, { data: { toolModules: modules }, pending: '', run, api }))
    );
  return { document: dom.window.document, window: dom.window, render };
}

const select = (document) => document.querySelector(`button[aria-label="${translate('Auto reasoning base')}"]`);

test('the Auto reasoning base select reads the setting (default Medium) and saves a pick', async (t) => {
  const calls = [];
  const { document, render } = mount(t, async (name, args) => calls.push([name, args]));
  await render({});
  assert.equal(select(document).textContent, translate('Medium'));
  await render({ autoEffortBase: 'high' });
  assert.equal(select(document).textContent, translate('High'));
  await act(async () => select(document).click());
  const items = [...document.querySelectorAll('[role="option"]')];
  assert.deepEqual(
    items.map((node) => node.textContent),
    ['Low', 'Medium', 'High'].map((l) => translate(l))
  );
  await act(async () => items[0].click());
  assert.deepEqual(calls, [['setAutoEffortBase', ['low']]]);
});

const judgeSelect = (document) => document.querySelector(`button[aria-label="${translate('Auto reasoning judge')}"]`);
const field = (document, label) => document.querySelector(`input[aria-label="${translate(label)}"]`);
const button = (document, label) =>
  [...document.querySelectorAll('button')].find((b) => b.textContent === translate(label));
const remote = (extra = {}) => ({
  autoEffort: {
    info: { device: 'remote', model: 'typesafe/jev-1.14.0', engine: 'TypeSafe System One', ready: true },
    lastError: '',
    ...extra,
  },
});
const pick = async (document, index) => {
  await act(async () => judgeSelect(document).click());
  await act(async () => [...document.querySelectorAll('[role="option"]')][index].click());
};
const type = (window, input, value) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set.call(input, value);
    input.dispatchEvent(new window.Event('input', { bubbles: true }));
  });

test('the Auto reasoning judge select reads the active judge and Built-in switches back to local', async (t) => {
  const calls = [];
  const { document, render } = mount(t, async (name, args) => calls.push([name, args]));
  await render({ autoEffort: { info: { device: 'CPU', model: 'x', ready: true } } });
  assert.equal(judgeSelect(document).textContent, translate('Built-in (on this PC)'));
  assert.equal(field(document, 'Judge model'), null);
  await render(remote());
  assert.equal(judgeSelect(document).textContent, translate('TypeSafe Jev (remote)'));
  assert.equal(field(document, 'Judge model').value, 'typesafe/jev-1.14.0');
  await pick(document, 0);
  assert.deepEqual(calls, [['setEffortJudge', ['local']]]);
});

test('choosing TypeSafe Jev opens the form; Save sends the model and the typed key, then clears the key field', async (t) => {
  const calls = [];
  const { document, window, render } = mount(t, async (name, args) => calls.push([name, args]));
  await render({ autoEffort: { info: { device: 'CPU', ready: true } } });
  await pick(document, 1);
  assert.deepEqual(calls, []);
  assert.equal(field(document, 'Judge model').value, 'jev-1.14.0');
  assert.equal(field(document, 'TypeSafe API key').placeholder, translate('TypeSafe API key'));
  assert.equal(button(document, 'Forget key'), undefined);
  await type(window, field(document, 'TypeSafe API key'), ' tsk-secret ');
  await act(async () => button(document, 'Save').click());
  assert.deepEqual(calls, [['setEffortJudge', ['jev-1.14.0', 'tsk-secret']]]);
  assert.equal(field(document, 'TypeSafe API key').value, '');
});

test('with a saved key, Save without a typed key omits it and Forget key sends an empty one', async (t) => {
  const calls = [];
  const { document, window, render } = mount(t, async (name, args) => calls.push([name, args]));
  await render(remote({ lastError: 'remote effort judge: HTTP 401: denied' }));
  assert.equal(field(document, 'TypeSafe API key').placeholder, translate('A key is saved'));
  assert.ok(document.body.textContent.includes('remote effort judge: HTTP 401: denied'));
  await type(window, field(document, 'Judge model'), ' jev-2 ');
  await act(async () => button(document, 'Save').click());
  await act(async () => button(document, 'Forget key').click());
  assert.deepEqual(calls, [
    ['setEffortJudge', ['jev-2']],
    ['setEffortJudge', ['jev-2', '']],
  ]);
});

test('a model id the core would reject is not sent', async (t) => {
  const calls = [];
  const { document, window, render } = mount(t, async (name, args) => calls.push([name, args]));
  await render(remote());
  await type(window, field(document, 'Judge model'), 'bad model!');
  assert.equal(button(document, 'Save').disabled, true);
  await act(async () => button(document, 'Save').click());
  assert.deepEqual(calls, []);
});
