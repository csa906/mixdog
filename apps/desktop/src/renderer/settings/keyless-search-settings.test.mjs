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
window.HTMLElement.prototype.attachEvent = () => {};
window.HTMLElement.prototype.detachEvent = () => {};
window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
window.mixdogDesktop = { setTitleBarDimmed() {}, rendererDiagnostic() {} };

const { createRoot } = await import('react-dom/client');
const { BuiltInFeaturesPanel } = await import('./built-in-features-panel.tsx');
const { t: translate } = await import('../i18n.ts');

const api = { invokeCapability: async () => ({ value: {} }) };

const DEFAULT_KEYLESS = () => ({
  enabled: true,
  mode: 'fallback',
  engines: [
    { id: 'parallel', enabled: true },
    { id: 'keenable', enabled: true },
    { id: 'exa', enabled: true },
    { id: 'duckduckgo', enabled: true },
    { id: 'firecrawl', enabled: true },
    { id: 'tavily', enabled: true },
  ],
});

/** What the core answers for a stored setting: each engine with whether its key is saved. */
const answered = (setting, saved = []) => ({
  ...setting,
  engines: setting.engines.map((entry) => ({ ...entry, keySaved: saved.includes(entry.id) })),
});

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

async function openKeyless(t, run, initial = DEFAULT_KEYLESS()) {
  const root = mountRoot(t);
  const render = (keylessSearch = initial) =>
    act(async () =>
      root.render(
        React.createElement(BuiltInFeaturesPanel, {
          api,
          data: { toolModules: { keylessSearch } },
          snapshot: {},
          pending: '',
          run,
        })
      )
    );
  await render(initial);
  const row = document.querySelector('[data-built-in-feature="keylessSearch"]');
  assert.ok(row, 'Keyless web search row renders in built-in features');
  await act(async () => row.click());
  return render;
}

const dialog = () => document.querySelector('[data-feature-id="keylessSearch"]');
const modeSelect = () => dialog().querySelector(`button[aria-label="${translate('Search mode')}"]`);
const cardSwitch = () => dialog().querySelector(`header input[aria-label="${translate('Keyless web search')}"]`);
const engineRows = () => [...dialog().querySelectorAll('[data-keyless-engine]')];
const engineIds = () => engineRows().map((node) => node.getAttribute('data-keyless-engine'));
const engineNames = () => engineRows().map((node) => node.querySelector('.extensions-item-title b').textContent);
const engineSwitch = (name) => dialog().querySelector(`input[aria-label="${name}"]`);
const moveUp = (name) => dialog().querySelector(`button[aria-label="${translate('Move {{name}} up', { name })}"]`);
const moveDown = (name) => dialog().querySelector(`button[aria-label="${translate('Move {{name}} down', { name })}"]`);
const engineRow = (id) => dialog().querySelector(`[data-keyless-engine="${id}"]`);
const keyField = (name) => dialog().querySelector(`input[aria-label="${translate('{{name}} API key', { name })}"]`);
const saveKey = (name) =>
  dialog().querySelector(`button[aria-label="${translate('Save {{name}} API key', { name })}"]`);
const forgetKey = (name) =>
  dialog().querySelector(`button[aria-label="${translate('Forget {{name}} API key', { name })}"]`);
const keySavedShown = (id) => engineRow(id).textContent.includes(translate('Key saved'));
const type = (input, value) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, 'value').set.call(input, value);
    input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
  });

test('Keyless web search renders stored order, names, mode options, and privacy note', async (t) => {
  const stored = {
    enabled: true,
    mode: 'fallback',
    engines: [
      { id: 'exa', enabled: true },
      { id: 'parallel', enabled: false },
      { id: 'firecrawl', enabled: true },
      { id: 'duckduckgo', enabled: true },
      { id: 'tavily', enabled: false },
      { id: 'keenable', enabled: true },
    ],
  };
  await openKeyless(t, async (_cap, args) => args[0], stored);

  assert.equal(cardSwitch().checked, true);
  assert.equal(modeSelect().textContent, translate('Fallback only'));
  assert.deepEqual(engineIds(), ['exa', 'parallel', 'firecrawl', 'duckduckgo', 'tavily', 'keenable']);
  assert.deepEqual(engineNames(), ['Exa', 'Parallel', 'Firecrawl', 'DuckDuckGo', 'Tavily', 'Keenable']);
  assert.equal(engineSwitch('Exa').checked, true);
  assert.equal(engineSwitch('Parallel').checked, false);
  assert.equal(engineSwitch('Tavily').checked, false);
  assert.equal(moveUp('Exa').disabled, true);
  assert.equal(moveDown('Exa').disabled, false);
  assert.equal(moveUp('Keenable').disabled, false);
  assert.equal(moveDown('Keenable').disabled, true);
  assert.match(dialog().textContent, new RegExp(translate('Search queries are sent to the enabled search services.')));

  await act(async () => modeSelect().click());
  const options = [...document.querySelectorAll('[role="option"]')];
  assert.equal(options.length, 2);
  assert.ok(options[0].textContent.includes(translate('Fallback only')));
  assert.ok(options[1].textContent.includes(translate('Keyless first')));
});

test('toggling the card switch, mode, engine switches, and order saves full objects through setKeylessSearch', async (t) => {
  const calls = [];
  let stored = DEFAULT_KEYLESS();
  const run = async (capability, args) => {
    calls.push([capability, structuredClone(args)]);
    stored = structuredClone(args[0]);
    return structuredClone(stored);
  };
  await openKeyless(t, run, stored);

  // 1. Toggle card switch off
  await act(async () => cardSwitch().click());
  assert.equal(calls.at(-1)[0], 'setKeylessSearch');
  assert.deepEqual(calls.at(-1)[1], [{ ...DEFAULT_KEYLESS(), enabled: false }]);
  assert.equal(cardSwitch().checked, false);
  const rowTag = document.querySelector('[data-built-in-feature="keylessSearch"] .sidebar-resource-tag');
  assert.equal(rowTag?.textContent, translate('Disabled'));

  // 2. Change mode to Keyless first
  await act(async () => modeSelect().click());
  await act(async () => document.querySelectorAll('[role="option"]')[1].click());
  assert.equal(calls.at(-1)[0], 'setKeylessSearch');
  assert.equal(calls.at(-1)[1][0].mode, 'first');
  assert.equal(calls.at(-1)[1][0].enabled, false);
  assert.equal(calls.at(-1)[1][0].engines.length, 6);
  assert.equal(modeSelect().textContent, translate('Keyless first'));

  // 3. Toggle DuckDuckGo off
  await act(async () => engineSwitch('DuckDuckGo').click());
  assert.equal(calls.at(-1)[0], 'setKeylessSearch');
  assert.equal(calls.at(-1)[1][0].engines.find((entry) => entry.id === 'duckduckgo').enabled, false);
  assert.equal(engineSwitch('DuckDuckGo').checked, false);

  // 4. Move Exa up (index 2 -> 1)
  await act(async () => moveUp('Exa').click());
  assert.deepEqual(
    calls.at(-1)[1][0].engines.map((entry) => entry.id),
    ['parallel', 'exa', 'keenable', 'duckduckgo', 'firecrawl', 'tavily']
  );
  assert.deepEqual(engineIds(), ['parallel', 'exa', 'keenable', 'duckduckgo', 'firecrawl', 'tavily']);

  // 5. Move Parallel down (index 0 -> 1)
  await act(async () => moveDown('Parallel').click());
  assert.deepEqual(
    calls.at(-1)[1][0].engines.map((entry) => entry.id),
    ['exa', 'parallel', 'keenable', 'duckduckgo', 'firecrawl', 'tavily']
  );
  assert.deepEqual(engineIds(), ['exa', 'parallel', 'keenable', 'duckduckgo', 'firecrawl', 'tavily']);
});

test('UI adopts the normalized setting returned by setKeylessSearch and refreshed toolModules', async (t) => {
  const serverNormalized = {
    enabled: true,
    mode: 'first',
    engines: [
      { id: 'firecrawl', enabled: true },
      { id: 'tavily', enabled: true },
      { id: 'duckduckgo', enabled: false },
      { id: 'exa', enabled: true },
      { id: 'keenable', enabled: true },
      { id: 'parallel', enabled: true },
    ],
  };
  const render = await openKeyless(t, async () => structuredClone(serverNormalized), DEFAULT_KEYLESS());

  await act(async () => modeSelect().click());
  await act(async () => document.querySelectorAll('[role="option"]')[1].click());
  assert.equal(modeSelect().textContent, translate('Keyless first'));
  assert.deepEqual(engineIds(), ['firecrawl', 'tavily', 'duckduckgo', 'exa', 'keenable', 'parallel']);
  assert.equal(engineSwitch('DuckDuckGo').checked, false);

  // Refreshed settings from the backend supersede the previous write answer.
  await render({
    enabled: false,
    mode: 'fallback',
    engines: [
      { id: 'keenable', enabled: true },
      { id: 'parallel', enabled: true },
      { id: 'exa', enabled: true },
      { id: 'duckduckgo', enabled: true },
      { id: 'firecrawl', enabled: false },
      { id: 'tavily', enabled: true },
    ],
  });
  assert.equal(cardSwitch().checked, false);
  assert.equal(modeSelect().textContent, translate('Fallback only'));
  assert.deepEqual(engineIds(), ['keenable', 'parallel', 'exa', 'duckduckgo', 'firecrawl', 'tavily']);
  assert.equal(engineSwitch('Firecrawl').checked, false);
});

test('a failed setKeylessSearch shows an error and keeps the previous setting', async (t) => {
  await openKeyless(
    t,
    async () => {
      throw new Error('disk full');
    },
    DEFAULT_KEYLESS()
  );

  await act(async () => moveDown('Parallel').click());
  assert.match(dialog().textContent, new RegExp(translate('Something went wrong.')));
  const showDetails = [...dialog().querySelectorAll('button')].find(
    (node) => node.textContent === translate('Show details')
  );
  assert.ok(showDetails);
  await act(async () => showDetails.click());
  assert.match(dialog().textContent, /disk full/);
  assert.deepEqual(engineIds(), ['parallel', 'keenable', 'exa', 'duckduckgo', 'firecrawl', 'tavily']);
});

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

test('a stale setKeylessSearch reply never overrides a newer toolModules snapshot or corrupts the next save', async (t) => {
  const sent = [];
  const pendingReplies = [];
  const run = (_capability, args) => {
    sent.push(structuredClone(args[0]));
    const reply = deferred();
    pendingReplies.push(reply);
    return reply.promise;
  };
  const render = await openKeyless(t, run, DEFAULT_KEYLESS());

  // Change A in flight: turn the feature off.
  await act(async () => cardSwitch().click());
  assert.equal(sent.length, 1);
  assert.equal(sent[0].enabled, false);
  assert.equal(cardSwitch().checked, false);

  // While change A is still in flight, a newer snapshot arrives from another window.
  const newerSnapshot = {
    enabled: true,
    mode: 'first',
    engines: [
      { id: 'firecrawl', enabled: false },
      { id: 'parallel', enabled: true },
      { id: 'keenable', enabled: true },
      { id: 'exa', enabled: true },
      { id: 'duckduckgo', enabled: true },
      { id: 'tavily', enabled: true },
    ],
  };
  await render(newerSnapshot);
  assert.equal(cardSwitch().checked, true);
  assert.equal(modeSelect().textContent, translate('Keyless first'));
  assert.equal(engineSwitch('Firecrawl').checked, false);
  assert.deepEqual(engineIds(), ['firecrawl', 'parallel', 'keenable', 'exa', 'duckduckgo', 'tavily']);

  // Stale reply A now resolves with the old value; the UI must keep newerSnapshot.
  await act(async () => {
    pendingReplies[0].resolve(structuredClone(sent[0]));
    await Promise.resolve();
  });
  assert.equal(cardSwitch().checked, true);
  assert.equal(modeSelect().textContent, translate('Keyless first'));
  assert.equal(engineSwitch('Firecrawl').checked, false);
  assert.deepEqual(engineIds(), ['firecrawl', 'parallel', 'keenable', 'exa', 'duckduckgo', 'tavily']);

  // The next toggle must send the newer snapshot with only the new edit applied.
  await act(async () => engineSwitch('DuckDuckGo').click());
  assert.equal(sent.length, 2);
  assert.deepEqual(sent[1], {
    ...newerSnapshot,
    engines: newerSnapshot.engines.map((entry) => (entry.id === 'duckduckgo' ? { ...entry, enabled: false } : entry)),
  });
});

test('one save runs at a time, and each next save carries every stored change', async (t) => {
  const sent = [];
  const pendingReplies = [];
  const run = (_capability, args) => {
    sent.push(structuredClone(args[0]));
    const reply = deferred();
    pendingReplies.push(reply);
    return reply.promise;
  };
  const settle = (index, outcome) =>
    act(async () => {
      outcome(pendingReplies[index]);
      await Promise.resolve();
    });
  await openKeyless(t, run, DEFAULT_KEYLESS());

  // Clicks in the same tick and while the save is on its way start no second save.
  await act(async () => {
    cardSwitch().click();
    engineSwitch('DuckDuckGo').click();
  });
  await act(async () => moveUp('Exa').click());
  assert.equal(sent.length, 1);
  assert.equal(sent[0].enabled, false);
  assert.equal(cardSwitch().checked, false);
  assert.equal(engineSwitch('DuckDuckGo').checked, true);

  await settle(0, (reply) => reply.resolve(structuredClone(sent[0])));
  await act(async () => engineSwitch('DuckDuckGo').click());
  assert.equal(sent.length, 2);
  assert.deepEqual(sent[1], {
    ...DEFAULT_KEYLESS(),
    enabled: false,
    engines: DEFAULT_KEYLESS().engines.map((entry) =>
      entry.id === 'duckduckgo' ? { ...entry, enabled: false } : entry
    ),
  });

  // A save that fails is reported and leaves what the last save stored.
  await settle(1, (reply) => reply.resolve(structuredClone(sent[1])));
  await act(async () => engineSwitch('Firecrawl').click());
  assert.equal(sent.length, 3);
  assert.equal(engineSwitch('Firecrawl').checked, false);
  await settle(2, (reply) => reply.reject(new Error('save failed')));
  assert.equal(cardSwitch().checked, false);
  assert.equal(engineSwitch('DuckDuckGo').checked, false);
  assert.equal(engineSwitch('Firecrawl').checked, true);
  assert.match(dialog().textContent, new RegExp(translate('Something went wrong.')));
});

test('a keyless save that fails leaves another feature free to act', async (t) => {
  const pendingReplies = [];
  const calls = [];
  const run = (capability) => {
    calls.push(capability);
    const reply = deferred();
    pendingReplies.push(reply);
    return reply.promise;
  };
  const root = mountRoot(t);
  await act(async () =>
    root.render(
      React.createElement(BuiltInFeaturesPanel, {
        api,
        data: { toolModules: { keylessSearch: DEFAULT_KEYLESS(), visualize: { enabled: true, installed: true } } },
        snapshot: {},
        pending: '',
        run,
      })
    )
  );
  const open = async (id) => act(async () => document.querySelector(`[data-built-in-feature="${id}"]`).click());
  const close = async () =>
    act(async () => document.querySelector(`button[aria-label="${translate('Close')}"]`).click());
  const visualizeSwitch = () =>
    document.querySelector(`[data-feature-id="visualize"] header input[aria-label="${translate('Visualize')}"]`);

  await open('keylessSearch');
  await act(async () => cardSwitch().click());
  await close();
  await open('visualize');
  // While the keyless save is on its way no other feature starts an action.
  assert.equal(visualizeSwitch().disabled, true);
  await act(async () => {
    pendingReplies[0].reject(new Error('save failed'));
    await Promise.resolve();
  });
  assert.equal(visualizeSwitch().disabled, false);
  await act(async () => visualizeSwitch().click());
  assert.deepEqual(calls, ['setKeylessSearch', 'setBuiltinToolEnabled']);
});

test('an older setting without Tavily shows six engines, Tavily last, and only DuckDuckGo has no key field', async (t) => {
  const older = { ...DEFAULT_KEYLESS(), engines: DEFAULT_KEYLESS().engines.filter((entry) => entry.id !== 'tavily') };
  await openKeyless(t, async (_cap, args) => args[0], older);

  assert.deepEqual(engineIds(), ['parallel', 'keenable', 'exa', 'duckduckgo', 'firecrawl', 'tavily']);
  assert.equal(engineSwitch('Tavily').checked, true);
  assert.equal(keyField('DuckDuckGo'), null);
  assert.equal(engineRow('duckduckgo').querySelector('input[type="password"]'), null);
  for (const name of ['Parallel', 'Keenable', 'Exa', 'Firecrawl', 'Tavily']) {
    assert.ok(keyField(name), `${name} takes a key`);
    assert.equal(keyField(name).type, 'password');
    assert.equal(keyField(name).placeholder, translate('API key'));
    assert.equal(saveKey(name).disabled, true, 'an empty field has nothing to save');
    assert.equal(forgetKey(name), null);
  }
  const optional = translate('API key optional. Without one, it searches without a key.');
  for (const id of ['parallel', 'keenable', 'exa', 'firecrawl'])
    assert.ok(engineRow(id).textContent.includes(optional));
  assert.ok(engineRow('tavily').textContent.includes(translate('Searches only once an API key is saved.')));
  assert.ok(!engineRow('tavily').textContent.includes(optional));
});

test('saving and forgetting a key call setKeylessSearchKey and show only that a key is saved', async (t) => {
  const calls = [];
  const saved = new Set();
  const run = async (capability, args) => {
    calls.push([capability, structuredClone(args)]);
    const [engine, apiKey] = args;
    if (apiKey) saved.add(engine);
    else saved.delete(engine);
    return answered(DEFAULT_KEYLESS(), [...saved]);
  };
  await openKeyless(t, run, DEFAULT_KEYLESS());

  await type(keyField('Tavily'), '  tvly-secret  ');
  assert.equal(saveKey('Tavily').disabled, false);
  await act(async () => saveKey('Tavily').click());
  assert.deepEqual(calls, [['setKeylessSearchKey', ['tavily', 'tvly-secret']]]);
  assert.equal(keyField('Tavily').value, '');
  assert.equal(keyField('Tavily').placeholder, translate('A key is saved'));
  assert.equal(keySavedShown('tavily'), true);
  assert.equal(keySavedShown('exa'), false);
  assert.ok(!dialog().innerHTML.includes('tvly-secret'));

  // Enter saves too.
  await type(keyField('Exa'), 'exa-secret');
  await act(async () =>
    keyField('Exa').dispatchEvent(new dom.window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  );
  assert.deepEqual(calls.at(-1), ['setKeylessSearchKey', ['exa', 'exa-secret']]);
  assert.equal(keySavedShown('exa'), true);

  await act(async () => forgetKey('Tavily').click());
  assert.deepEqual(calls.at(-1), ['setKeylessSearchKey', ['tavily', '']]);
  assert.equal(keySavedShown('tavily'), false);
  assert.equal(forgetKey('Tavily'), null);
  assert.equal(keyField('Tavily').placeholder, translate('API key'));
  assert.equal(keySavedShown('exa'), true);
  assert.equal(calls.length, 3);
});

test('a saved key stays shown across a toggle, and setKeylessSearch is sent without key state', async (t) => {
  const sent = [];
  const run = async (capability, args) => {
    sent.push([capability, structuredClone(args)]);
    return answered(args[0], ['exa']);
  };
  await openKeyless(t, run, answered(DEFAULT_KEYLESS(), ['exa']));
  assert.equal(keySavedShown('exa'), true);
  assert.equal(forgetKey('Exa').disabled, false);

  await act(async () => engineSwitch('DuckDuckGo').click());
  assert.equal(sent.length, 1);
  assert.equal(sent[0][0], 'setKeylessSearch');
  assert.deepEqual(sent[0][1], [
    {
      ...DEFAULT_KEYLESS(),
      engines: DEFAULT_KEYLESS().engines.map((entry) =>
        entry.id === 'duckduckgo' ? { ...entry, enabled: false } : entry
      ),
    },
  ]);
  assert.equal(engineSwitch('DuckDuckGo').checked, false);
  assert.equal(keySavedShown('exa'), true);

  await act(async () => moveUp('Exa').click());
  assert.deepEqual(engineIds(), ['parallel', 'exa', 'keenable', 'duckduckgo', 'firecrawl', 'tavily']);
  assert.equal(keySavedShown('exa'), true);
});

test('a write answer is not shown again once the published setting moved on, even back to its old value', async (t) => {
  const run = async (capability, args) =>
    capability === 'setKeylessSearchKey' ? answered(DEFAULT_KEYLESS(), ['tavily']) : answered(args[0]);
  const before = answered(DEFAULT_KEYLESS());
  const render = await openKeyless(t, run, before);

  await type(keyField('Tavily'), 'tvly-secret');
  await act(async () => saveKey('Tavily').click());
  assert.equal(keySavedShown('tavily'), true);
  await render(answered(DEFAULT_KEYLESS(), ['tavily']));
  // Another client forgets the key: the published setting is the one this write was made on again.
  await render(answered(DEFAULT_KEYLESS()));
  assert.equal(keySavedShown('tavily'), false);
  assert.equal(forgetKey('Tavily'), null);

  await act(async () => engineSwitch('DuckDuckGo').click());
  assert.equal(engineSwitch('DuckDuckGo').checked, false);
  const off = answered({
    ...DEFAULT_KEYLESS(),
    engines: DEFAULT_KEYLESS().engines.map((entry) =>
      entry.id === 'duckduckgo' ? { ...entry, enabled: false } : entry
    ),
  });
  await render(off);
  await render(before);
  assert.equal(engineSwitch('DuckDuckGo').checked, true);
});

test('a relay surface offers no key controls but shows saved keys and where to set one', async (t) => {
  window.mixdogRemoteServer = 'https://host.test';
  t.after(() => delete window.mixdogRemoteServer);
  const calls = [];
  const run = async (capability, args) => {
    calls.push([capability, structuredClone(args)]);
    return answered(args[0], ['exa']);
  };
  await openKeyless(t, run, answered(DEFAULT_KEYLESS(), ['exa']));

  for (const name of ['Parallel', 'Keenable', 'Exa', 'Firecrawl', 'Tavily']) {
    assert.equal(keyField(name), null, name);
    assert.equal(saveKey(name), null, name);
    assert.equal(forgetKey(name), null, name);
  }
  assert.equal(keySavedShown('exa'), true);
  assert.equal(keySavedShown('tavily'), false);
  assert.ok(
    dialog().textContent.includes(
      translate('Set API keys in the desktop app on the host computer or in an SSH server window.')
    )
  );

  await act(async () => engineSwitch('DuckDuckGo').click());
  assert.deepEqual(
    calls.map(([capability]) => capability),
    ['setKeylessSearch']
  );
  assert.equal(keySavedShown('exa'), true);
});

test('a failed key save shows its reason, keeps the key state, and leaves the section usable', async (t) => {
  let fail = true;
  const calls = [];
  const run = async (capability, args) => {
    calls.push([capability, structuredClone(args)]);
    if (fail) throw new Error('Tavily refused the API key');
    return answered(DEFAULT_KEYLESS(), ['tavily']);
  };
  await openKeyless(t, run, DEFAULT_KEYLESS());

  await type(keyField('Tavily'), 'tvly-bad');
  await act(async () => saveKey('Tavily').click());
  assert.deepEqual(calls, [['setKeylessSearchKey', ['tavily', 'tvly-bad']]]);
  assert.equal(keyField('Tavily').value, '');
  assert.equal(keySavedShown('tavily'), false);
  assert.match(dialog().textContent, new RegExp(translate('Something went wrong.')));
  const showDetails = [...dialog().querySelectorAll('button')].find(
    (node) => node.textContent === translate('Show details')
  );
  assert.ok(showDetails);
  await act(async () => showDetails.click());
  assert.match(dialog().textContent, /Tavily refused the API key/);

  fail = false;
  await type(keyField('Tavily'), 'tvly-good');
  await act(async () => saveKey('Tavily').click());
  assert.deepEqual(calls.at(-1), ['setKeylessSearchKey', ['tavily', 'tvly-good']]);
  assert.equal(keySavedShown('tavily'), true);
});
