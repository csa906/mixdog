import test from 'node:test';
import assert from 'node:assert/strict';

const KEY = 'mixdog.desktop.popup-size.v1';
const storage = new Map();
const rootStyle = new Map();
const target = new EventTarget();
globalThis.window = {
  localStorage: {
    getItem: (key) => (storage.has(key) ? storage.get(key) : null),
    setItem: (key, value) => storage.set(key, String(value)),
  },
  Event,
  addEventListener: target.addEventListener.bind(target),
  removeEventListener: target.removeEventListener.bind(target),
  dispatchEvent: target.dispatchEvent.bind(target),
};
globalThis.document = {
  documentElement: {
    style: {
      setProperty: (name, value) => rootStyle.set(name, value),
      removeProperty: (name) => rootStyle.delete(name),
    },
  },
};

const { getPopupSize, installPopupSize, setPopupSize } = await import('./popup-size-preference.ts');

test('popup size is the default 100% with nothing or garbage stored', () => {
  assert.equal(getPopupSize(), 100);
  storage.set(KEY, 'huge');
  assert.equal(getPopupSize(), 100);
});

test('set persists the size per device, snapped to the 10% step inside 100–200', () => {
  for (const [requested, kept] of [
    [150, 150],
    [134, 130],
    [50, 100],
    [900, 200],
    [100, 100],
  ]) {
    assert.equal(setPopupSize(requested), true);
    assert.equal(storage.get(KEY), String(kept));
    assert.equal(getPopupSize(), kept);
  }
});

test('a refused write keeps the new pick over the older stored value', () => {
  storage.set(KEY, '100');
  const setItem = window.localStorage.setItem;
  window.localStorage.setItem = () => {
    throw new Error('quota');
  };
  try {
    assert.equal(setPopupSize(140), false);
    assert.equal(getPopupSize(), 140);
  } finally {
    window.localStorage.setItem = setItem;
  }
  assert.equal(setPopupSize(100), true);
  assert.equal(getPopupSize(), 100);
});

test('install paints the stored scale on the root, follows changes, and clears it at the default', () => {
  storage.set(KEY, '150');
  const remove = installPopupSize();
  assert.equal(rootStyle.get('--mx-popup-scale'), '1.5');
  setPopupSize(200);
  assert.equal(rootStyle.get('--mx-popup-scale'), '2');
  setPopupSize(100);
  assert.equal(rootStyle.has('--mx-popup-scale'), false);
  remove();
  setPopupSize(180);
  assert.equal(rootStyle.has('--mx-popup-scale'), false);
});
