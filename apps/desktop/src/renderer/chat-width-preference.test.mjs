import test from 'node:test';
import assert from 'node:assert/strict';

const KEY = 'mixdog.desktop.chat-width.v1';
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

const { getChatWidth, installChatWidth, setChatWidth } = await import('./chat-width-preference.ts');

test('chat width is the default 800px with nothing or garbage stored', () => {
  assert.equal(getChatWidth(), 800);
  storage.set(KEY, 'wide');
  assert.equal(getChatWidth(), 800);
});

test('set persists the width per device, snapped to the 50px step inside 600–2400', () => {
  for (const [requested, kept] of [
    [1200, 1200],
    [1230, 1250],
    [100, 600],
    [9000, 2400],
    [800, 800],
  ]) {
    assert.equal(setChatWidth(requested), true);
    assert.equal(storage.get(KEY), String(kept));
    assert.equal(getChatWidth(), kept);
  }
});

test('a refused write keeps the new pick over the older stored value', () => {
  storage.set(KEY, '800');
  const setItem = window.localStorage.setItem;
  window.localStorage.setItem = () => {
    throw new Error('quota');
  };
  try {
    assert.equal(setChatWidth(1400), false);
    assert.equal(getChatWidth(), 1400);
  } finally {
    window.localStorage.setItem = setItem;
  }
  assert.equal(setChatWidth(800), true);
  assert.equal(getChatWidth(), 800);
});

test('install paints the stored column on the root, follows changes, and clears it at the default', () => {
  storage.set(KEY, '1000');
  const remove = installChatWidth();
  // The column is the message box plus a 24px pane inset on each side.
  assert.equal(rootStyle.get('--mx-chat-column'), '1048px');
  setChatWidth(600);
  assert.equal(rootStyle.get('--mx-chat-column'), '648px');
  setChatWidth(800);
  assert.equal(rootStyle.has('--mx-chat-column'), false);
  remove();
  setChatWidth(1600);
  assert.equal(rootStyle.has('--mx-chat-column'), false);
});
