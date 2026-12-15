// The model picker's slider style: a head with the speed bolt, the model
// button and an effort slider in place of the Model, Reasoning effort and
// Speed rows, only where the owner opted in.
import assert from 'node:assert/strict';
import test, { after } from 'node:test';
import React, { act } from 'react';
import { installTestDom } from './test-support/test-dom.mjs';

const { restore } = installTestDom(null, {
  html: '<!doctype html><html><body></body></html>',
  jsdom: { url: 'https://mixdog.test/' },
  expose: ['Node', 'HTMLElement', 'Event', 'KeyboardEvent', 'PointerEvent', 'navigator'],
});
window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
window.requestAnimationFrame = (callback) => window.setTimeout(callback, 0);
window.cancelAnimationFrame = (handle) => window.clearTimeout(handle);
window.HTMLElement.prototype.scrollIntoView = () => {};
window.HTMLElement.prototype.setPointerCapture = () => {};
window.mixdogDesktop = { rendererDiagnostic() {} };
after(restore);

const { createRoot } = await import('react-dom/client');
const { RouteEditor } = await import('./RouteEditor.tsx');
const { setModelPickerStyle, useModelPickerStyle } = await import('./model-picker-style-preference.ts');

const LEVELS = [
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'xhigh', label: 'Extra High' },
];
const ULTRAFAST_TIER = {
  id: 'serviceTier',
  label: 'Service tier',
  options: [
    { value: 'priority', label: 'Priority' },
    { value: 'ultrafast', label: 'Ultrafast' },
  ],
};

function baseProps(calls, props) {
  return {
    models: [],
    provider: 'openai-oauth',
    model: 'gpt-6-sol',
    triggerModel: 'GPT-6 Sol',
    effort: 'high',
    effortOptions: LEVELS,
    fast: false,
    fastVisible: true,
    fastAvailable: true,
    contextVisible: true,
    contextPercent: 100,
    contextDefaultPercent: 100,
    contextTokens: 272000,
    contextMaxTokens: 272000,
    catalogLoaded: true,
    catalogRefreshing: false,
    catalogError: '',
    providerSetupError: '',
    modelDisabled: false,
    tuningDisabled: false,
    autoEffort: { enabled: false, pending: false },
    sessionChoices: [
      {
        id: 'mode',
        label: 'Delegation mode',
        value: 'swarm',
        valueLabel: 'Swarm',
        options: [{ value: 'swarm', label: 'Swarm' }],
        onSelect() {},
      },
    ],
    onSelectModel() {},
    onChangeEffort: (value) => calls.push(['effort', value]),
    onChangeAutoEffort: (enabled) => calls.push(['auto', enabled]),
    onChangeSpeed: (speed) => calls.push(['speed', speed]),
    onChangeContext() {},
    ...props,
  };
}

async function openSheet(t, element) {
  const host = document.createElement('main');
  document.body.append(host);
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(element));
  await act(async () => host.querySelector('.model-trigger').click());
  return root;
}

async function openRouteEditor(t, props = {}) {
  const calls = [];
  await openSheet(t, React.createElement(RouteEditor, baseProps(calls, props)));
  return calls;
}

const rowLabels = () =>
  [...document.querySelectorAll('.route-sheet-rows > .route-sheet-row .route-sheet-label')].map((node) => node.textContent);
const slider = () => document.querySelector('[role="slider"]');
const bolt = () => document.querySelector('.route-slider-speed');
const press = async (node, key) =>
  act(async () => node.dispatchEvent(new window.KeyboardEvent('keydown', { key, bubbles: true })));

test('the list style keeps the Model, Reasoning effort and Speed rows and shows no slider', async (t) => {
  await openRouteEditor(t);
  assert.deepEqual(rowLabels(), ['Model', 'Reasoning effort', 'Context', 'Speed', 'Delegation mode']);
  assert.equal(slider(), null);
  assert.equal(document.querySelector('.route-slider-head'), null);
});

test('the slider style shows the head in place of those rows and keeps every other row', async (t) => {
  await openRouteEditor(t, { pickerStyle: 'slider' });
  assert.deepEqual(rowLabels(), ['Context', 'Delegation mode']);
  const model = document.querySelector('.route-slider-model');
  assert.match(model.textContent, /^HighGPT-6 Sol$/);
  assert.equal(model.querySelector('.route-slider-level').dataset.effortLevel, 'high');
  assert.equal(slider().getAttribute('aria-valuetext'), 'High');
  assert.equal(slider().getAttribute('aria-valuenow'), '3', 'Auto is the first stop, then low, medium, high');
  assert.equal(slider().getAttribute('aria-valuemax'), '4');
  assert.deepEqual(
    [...document.querySelectorAll('.route-slider-dot')].map((dot) => dot.title),
    ['Auto', 'Low', 'Medium', 'High', 'XHigh']
  );
});

test('the head shows Auto with the level it resolved, and only the model without effort levels', async (t) => {
  await openRouteEditor(t, { pickerStyle: 'slider', autoEffort: { enabled: true, pending: false }, turnEffort: 'medium' });
  assert.equal(document.querySelector('.route-slider-level').textContent, 'Auto (Medium)');
  assert.equal(document.querySelector('.route-slider-level').dataset.effortLevel, 'medium');
  assert.equal(slider().getAttribute('aria-valuenow'), '0');
  assert.equal(slider().getAttribute('aria-valuetext'), 'Auto (Medium)');
});

test('a model without effort levels shows only its name and no slider', async (t) => {
  await openRouteEditor(t, { pickerStyle: 'slider', effort: '', effortOptions: [] });
  assert.equal(document.querySelector('.route-slider-model').textContent, 'GPT-6 Sol');
  assert.equal(slider(), null);
});

test('choosing a stop with the keys or a drag calls onChangeEffort with that level, once on release', async (t) => {
  const calls = await openRouteEditor(t, { pickerStyle: 'slider' });
  await press(slider(), 'ArrowRight');
  assert.deepEqual(calls, [['effort', 'xhigh']]);

  calls.length = 0;
  const track = slider();
  track.getBoundingClientRect = () => ({ left: 0, top: 0, right: 228, bottom: 28, width: 228, height: 28 });
  const pointer = (type, clientX) =>
    act(async () =>
      track.dispatchEvent(new window.PointerEvent(type, { bubbles: true, button: 0, pointerId: 1, clientX }))
    );
  // Five stops 50px apart from 14px: Low sits at 64.
  await pointer('pointerdown', 214);
  await pointer('pointermove', 64);
  assert.equal(document.querySelector('.route-slider-level').textContent, 'Low', 'the head follows the draft');
  assert.equal(track.getAttribute('aria-valuetext'), 'Low');
  assert.deepEqual(calls, [], 'nothing is written while dragging');
  await pointer('pointerup', 64);
  assert.deepEqual(calls, [['effort', 'low']]);
});

// Auto's availability is re-read while the sheet is open: the stops can shrink under a drag.
test('a drag survives Auto leaving the stops, and a release while tuning is disabled writes nothing', async (t) => {
  const calls = [];
  const root = await openSheet(t, React.createElement(RouteEditor, baseProps(calls, { pickerStyle: 'slider' })));
  const track = slider();
  track.getBoundingClientRect = () => ({ left: 0, top: 0, right: 228, bottom: 28, width: 228, height: 28 });
  const pointer = (type, clientX) =>
    act(async () =>
      track.dispatchEvent(new window.PointerEvent(type, { bubbles: true, button: 0, pointerId: 1, clientX }))
    );
  await pointer('pointerdown', 214);
  await act(async () =>
    root.render(React.createElement(RouteEditor, baseProps(calls, { pickerStyle: 'slider', autoEffort: null })))
  );
  assert.equal(slider().getAttribute('aria-valuetext'), 'XHigh', 'the dragged level is still the one shown');
  await act(async () =>
    root.render(
      React.createElement(RouteEditor, baseProps(calls, { pickerStyle: 'slider', autoEffort: null, tuningDisabled: true }))
    )
  );
  await pointer('pointerup', 214);
  assert.deepEqual(calls, []);
});

test('choosing the Auto stop calls onChangeAutoEffort(true)', async (t) => {
  const calls = await openRouteEditor(t, { pickerStyle: 'slider' });
  await press(slider(), 'Home');
  assert.deepEqual(calls, [['auto', true]]);
});

test('the slider is disabled while tuning is', async (t) => {
  const calls = await openRouteEditor(t, { pickerStyle: 'slider', tuningDisabled: true });
  assert.equal(slider().getAttribute('aria-disabled'), 'true');
  await press(slider(), 'End');
  assert.deepEqual(calls, []);
  assert.equal(bolt().disabled, true);
});

test('without Ultrafast the bolt switches Standard and Fast at once', async (t) => {
  const calls = await openRouteEditor(t, { pickerStyle: 'slider' });
  assert.equal(bolt().getAttribute('aria-checked'), 'false');
  await act(async () => bolt().click());
  assert.deepEqual(calls, [['speed', 'fast']]);
  assert.equal(document.querySelector('.route-sheet-option'), null, 'no speed pane opens');
});

test('a Fast route’s bolt is on and switches back to Standard', async (t) => {
  const calls = await openRouteEditor(t, { pickerStyle: 'slider', fast: true });
  assert.equal(bolt().getAttribute('aria-checked'), 'true');
  await act(async () => bolt().click());
  assert.deepEqual(calls, [['speed', 'standard']]);
});

test('with Ultrafast on offer the bolt opens the speed pane', async (t) => {
  const calls = await openRouteEditor(t, {
    pickerStyle: 'slider',
    modelParameterOptions: [ULTRAFAST_TIER],
    modelParameters: { serviceTier: 'priority' },
  });
  await act(async () => bolt().click());
  assert.deepEqual(
    [...document.querySelectorAll('.route-sheet-option .route-sheet-option-copy > span')].map((node) => node.textContent),
    ['Standard', 'Fast', 'Ultrafast']
  );
  assert.deepEqual(calls, []);
});

test('the model button opens the model catalog like the Model row', async (t) => {
  await openRouteEditor(t, { pickerStyle: 'slider' });
  const model = document.querySelector('.route-slider-model');
  await act(async () => model.click());
  assert.equal(model.getAttribute('aria-expanded'), 'true');
  assert.ok(document.querySelector('.model-catalog-panel, .model-catalog-list'));
});

test('only a RouteEditor that opted in follows the slider preference, and a switch applies at once', async (t) => {
  setModelPickerStyle('slider');
  t.after(() => setModelPickerStyle('list'));
  const calls = [];
  function Composer() {
    return React.createElement(RouteEditor, baseProps(calls, { pickerStyle: useModelPickerStyle() }));
  }
  const root = await openSheet(
    t,
    React.createElement('div', null, React.createElement(Composer), React.createElement(RouteEditor, baseProps(calls)))
  );
  const [composer, other] = document.querySelectorAll('.model-trigger');
  const sheetOf = (trigger) => document.getElementById(trigger.getAttribute('aria-controls'));
  const labelsIn = (sheet) =>
    [...sheet.querySelectorAll('.route-sheet-rows > .route-sheet-row .route-sheet-label')].map((node) => node.textContent);
  assert.ok(sheetOf(composer).querySelector('[role="slider"]'), 'the opted-in editor shows the slider');
  await act(async () => other.click());
  assert.equal(sheetOf(other).querySelector('[role="slider"]'), null, 'the other editor keeps the list');
  assert.deepEqual(labelsIn(sheetOf(other)), ['Model', 'Reasoning effort', 'Context', 'Speed', 'Delegation mode']);
  if (composer.getAttribute('aria-expanded') !== 'true') await act(async () => composer.click());
  assert.ok(sheetOf(composer).querySelector('[role="slider"]'));
  await act(async () => setModelPickerStyle('list'));
  assert.equal(sheetOf(composer).querySelector('[role="slider"]'), null, 'switching to list applies while open');
  assert.deepEqual(labelsIn(sheetOf(composer)), ['Model', 'Reasoning effort', 'Context', 'Speed', 'Delegation mode']);
  assert.ok(root);
});
