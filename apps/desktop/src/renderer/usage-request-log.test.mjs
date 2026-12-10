import assert from 'node:assert/strict';
import test from 'node:test';
import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { installTestDom } from './test-support/test-dom.mjs';
import { CommandSurface } from './CommandSurface.tsx';
import { t } from './i18n.ts';
import { focusRequestSession, forgetUsageFocus } from './usage-surface-mode.ts';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function harness(context) {
  const { dom } = installTestDom(null, {
    html: '<!doctype html><html><body><main></main></body></html>',
    jsdom: { url: 'https://mixdog.test/' },
    expose: ['HTMLElement', 'Node', 'history'],
    actEnvironment: false,
  });
  // The list's end: the test scrolls it into view by hand.
  const observers = [];
  globalThis.IntersectionObserver = class {
    constructor(callback) {
      this.callback = callback;
      observers.push(this);
    }
    observe(target) {
      this.target = target;
    }
    disconnect() {
      this.target = null;
    }
  };
  const root = createRoot(document.querySelector('main'));
  context.after(async () => {
    await act(async () => root.unmount());
    delete globalThis.IntersectionObserver;
    dom.window.close();
  });
  return {
    render: async (props) => act(async () => root.render(React.createElement(CommandSurface, props))),
    // `sightings` intersections land back to back, before React commits any of them.
    scrollToEnd: async (sightings = 1) =>
      act(async () => {
        for (let sighting = 0; sighting < sightings; sighting += 1) {
          for (const observer of observers) {
            if (observer.target?.isConnected) observer.callback([{ isIntersecting: true }]);
          }
        }
      }),
  };
}

const SESSIONS = {
  lead: { sessionTitle: 'Dev session' },
  agent: { sessionTitle: 'Dev session', agent: true, agentRole: 'reviewer' },
};

/** The request log as the core answers it: newest first, `limit` rows a page behind an offset cursor, the status, model and
 *  session filters applied, and the models (and, from a host that lists them, the `sessions`) of the whole period for the
 *  filter menus. A row belongs to the session it names as its `group`, else to its own. */
function pagedLog(rows, sessions) {
  const generatedAt = Date.now();
  const asked = [];
  const control = { failFirstPage: false, failPage: false };
  const answer = (question) => {
    asked.push(question);
    if (control.failFirstPage && !question.cursor) throw new Error('first page failed');
    if (control.failPage && question.cursor) throw new Error('page failed');
    const matching = rows.filter(
      (row) =>
        (!question.status || row.status === question.status) &&
        (!question.model || row.model === question.model) &&
        (!question.session || (row.group ?? row.sessionId) === question.session)
    );
    const from = question.cursor ? Number(question.cursor) : 0;
    const page = matching.slice(from, from + question.limit);
    return {
      requests: page,
      generatedAt,
      period: {},
      models: [...new Set(rows.map((row) => row.model))].sort(),
      ...(sessions ? { sessions } : {}),
      ...(from + question.limit < matching.length ? { nextCursor: String(from + question.limit) } : {}),
    };
  };
  return {
    asked,
    control,
    api: {
      invokeCapability: async ({ capability, args = [] }) =>
        capability === 'getUsageRequests'
          ? { value: answer(args[0]) }
          : { value: { totals: {}, providers: [], period: {} } },
    },
  };
}

function requestApi(_context, count) {
  const now = Date.now();
  const rows = [];
  for (let index = 0; index < count; index += 1) {
    const status = index === 2 ? 'failed' : index === 3 || index === 4 ? 'substituted' : 'completed';
    rows.push({
      id: `request-${index}`,
      ts: now - (index + 1) * 60_000,
      provider: index === 1 ? 'openai-oauth' : 'openai',
      model: index === 1 ? 'gpt-5.6-luna' : 'gpt-5.6',
      ...(index === 3 ? { requestedModel: 'gpt-6-astra' } : {}),
      // A fallback hop to another provider that serves the same model name.
      ...(index === 4 ? { requestedProvider: 'anthropic', requestedModel: 'gpt-5.6' } : {}),
      ...(index === 0 ? SESSIONS.agent : SESSIONS.lead),
      input: 1000,
      cacheRead: 0,
      cacheWrite: 0,
      output: 500,
      tokens: 1500,
      costUsd: index === 1 ? null : 0.04,
      durationMs: 6000,
      status,
    });
  }
  const { api, asked, control } = pagedLog(rows);
  return { api, asked, control };
}

// One request per session kind; `kinds` is [sessionId, sourceType, what the core says of it].
function sessionKindsApi(_context, kinds) {
  const now = Date.now();
  return pagedLog(
    kinds.map(([sessionId, , fields], index) => ({
      id: `kind-${index}`,
      ts: now - (index + 1) * 60_000,
      provider: 'openai',
      model: 'gpt-5.6',
      sessionId,
      input: 10,
      output: 10,
      tokens: 20,
      status: 'completed',
      ...fields,
    }))
  ).api;
}
const tab = (label) => [...document.querySelectorAll('[role="tab"]')].find((node) => node.textContent === t(label));
const bodyRows = () => [...document.querySelectorAll('.request-log-table tbody tr:not(.request-log-more)')];
const retry = () => [...document.querySelectorAll('.stats-error button')].find((node) => node.textContent === t('Retry'));
// Under `table-layout: fixed` a row that spans more or fewer columns than the
// header adds a phantom column, or leaves one short: a blank band on the right.
function assertRowsSpanTheHeader() {
  const columns = document.querySelectorAll('.request-log-table thead th').length;
  assert.equal(document.querySelectorAll('.request-log-table col').length, columns, 'one <col> per header cell');
  const rows = [...document.querySelectorAll('.request-log-table tbody tr')];
  assert.ok(rows.length > 0);
  for (const row of rows) {
    assert.equal(
      [...row.children].reduce((sum, cell) => sum + cell.colSpan, 0),
      columns,
      row.className || row.textContent
    );
  }
}
const option = (label) =>
  [...document.querySelectorAll('.mx-menu [role="option"]')].find((node) => node.textContent === label);
const openFilter = (index) =>
  act(async () => {
    const trigger = document.querySelectorAll('.request-log-filter .mx-select-trigger')[index];
    trigger.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0 }));
  });

async function openRequestLog(context) {
  const { render, scrollToEnd } = harness(context);
  window.localStorage.clear();
  const { api, asked } = requestApi(context, 60);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  await act(async () => tab('Request log').click());
  return { asked, scrollToEnd };
}

test('the request log tab lists requests with every column', async (context) => {
  const { asked } = await openRequestLog(context);
  assert.equal(tab('Request log').getAttribute('aria-selected'), 'true');
  assert.deepEqual(asked[0], { view: 'hour', limit: 50 });
  assert.deepEqual(
    [...document.querySelectorAll('.request-log-table thead th')].map((node) => node.textContent),
    [
      'Time',
      'Session',
      'Model',
      'Request log: Effort',
      'Input',
      'Cache read',
      'Cache write',
      'Output',
      'Tokens',
      'Cost',
      'Time taken',
      'tok/s',
      'Status',
    ].map((label) => t(label))
  );
  assert.equal(document.querySelectorAll('.request-log-table thead th')[3].title, t('Reasoning effort'));
  assert.equal(
    document.querySelector('.stats-ranges [aria-pressed="true"]').textContent,
    t('Last 24 hours'),
    'the shared period chips, on the same default'
  );
  assert.equal(bodyRows().length, 50);
  assertRowsSpanTheHeader();
  assert.ok(document.querySelector('.request-log-more'), 'the paging sentinel row is part of that check');
  const cells = (row) => [...bodyRows()[row].children];
  assert.equal(cells(0)[1].textContent, 'Dev session · Reviewer', 'an agent names the session it ran for and its role');
  assert.equal(cells(1)[1].textContent, 'Dev session');
  assert.deepEqual(
    cells(0)
      .slice(4, 9)
      .map((cell) => cell.textContent),
    ['1K', '0', '0', '500', '1.5K'],
    'input, cache read, cache write and output each in a column, then their total'
  );
  assert.equal(cells(0)[9].textContent, '$0.04');
  // An OAuth route shows its list-price (API) value like any API row; this
  // fixture model has no catalog price, so its value is unknown, not "Subscription".
  assert.equal(cells(1)[9].textContent, '—', 'an OAuth route shows its list-price (API) value');
  assert.match(cells(1)[9].title, new RegExp(`^${t('Est. value')}`), 'and says it is a value, not a bill');
  assert.match(cells(0)[0].textContent, /\d{2}:\d{2}:\d{2}/, 'the time reads to the second');
  const pair = (selector) => [...cells(3)[2].querySelectorAll(selector)].map((node) => node.textContent);
  assert.match(pair('b').join(' '), /astra → .*5\.6/i, 'a substituted row pairs the asked-for model with the answer');
  assert.equal(pair('small').length, 3, 'and each model sits over its provider');
  assert.equal(pair('small')[1], '→');
  assert.equal(cells(2)[12].dataset.status, 'failed');
  assert.equal(cells(2)[12].textContent, t('Failed'));
  assert.equal(cells(3)[12].textContent, t('Substituted'));
  assert.equal(cells(3)[2].title, 'gpt-6-astra → gpt-5.6', 'a substituted row names the requested model');
  assert.equal(cells(0)[2].title, 'gpt-5.6');
  const hop = [...cells(4)[2].querySelectorAll('small')].map((node) => node.textContent);
  assert.equal(hop.length, 3, 'the same model on another provider is still a pair');
  assert.notEqual(hop[0], hop[2], 'the asked-for provider differs from the answering one');
  assert.match(hop[0], /anthropic/i);
});

test('the request log loads the next page on scroll', async (context) => {
  const { asked, scrollToEnd } = await openRequestLog(context);
  await scrollToEnd();
  assert.equal(asked.length, 2);
  assert.ok(asked[1].cursor, 'the next page continues after the last row');
  assert.equal(bodyRows().length, 60);
  assert.equal(document.querySelector('.request-log-more'), null, 'nothing more to load');
});

test('the request log filters by status and by model', async (context) => {
  const { asked } = await openRequestLog(context);
  await openFilter(0);
  await act(async () => option(t('Failed')).click());
  assert.equal(asked.at(-1).status, 'failed');
  assert.equal(bodyRows().length, 1);

  await openFilter(1);
  assert.deepEqual(
    [...document.querySelectorAll('.mx-menu [role="option"]')].map((node) => node.textContent),
    [t('All'), 'gpt-5.6', 'gpt-5.6-luna']
  );
  await act(async () => option('gpt-5.6-luna').click());
  assert.equal(asked.at(-1).model, 'gpt-5.6-luna');
  assert.equal(bodyRows()[0].textContent, t('No requests recorded in this period.'));
});

test('the request log lists the sessions of the period and shows one of them alone', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'requests');
  const now = Date.now();
  const request = (index, sessionId, fields) => ({
    id: `request-${index}`,
    ts: now - index * 60_000,
    provider: 'openai',
    model: 'gpt-5.6',
    sessionId,
    input: 1,
    output: 1,
    tokens: 2,
    status: index === 1 ? 'failed' : 'completed',
    ...fields,
  });
  const { api, asked } = pagedLog(
    [
      request(1, 'dev', { sessionTitle: 'Dev session' }),
      request(2, 'dev-agent', { sessionTitle: 'Dev session', agent: true, agentRole: 'reviewer', group: 'dev' }),
      request(3, 'gone', { sessionTitle: '' }),
    ],
    [
      { id: 'dev', title: 'Dev session', agent: false, agentRole: '', lastTs: now - 60_000 },
      { id: 'gone', title: '', agent: false, agentRole: '', lastTs: now - 180_000 },
    ]
  );
  await render({ surface: 'stats', open: true, onClose() {}, api });
  const triggers = () =>
    [...document.querySelectorAll('.request-log-filter .mx-select-trigger')].map((node) => node.textContent);
  assert.equal(triggers().length, 3);
  assert.equal(triggers()[0], `${t('Session')}: ${t('All')}`);
  assert.equal(bodyRows().length, 3);

  await openFilter(0);
  assert.deepEqual(
    [...document.querySelectorAll('.mx-menu [role="option"]')].map((node) => node.textContent),
    [t('All'), 'Dev session', t('Untitled session')],
    'each session once, an untitled one named as its rows are'
  );
  await act(async () => option('Dev session').click());
  assert.equal(asked.at(-1).session, 'dev');
  assert.equal(triggers()[0], `${t('Session')}: Dev session`);
  assert.deepEqual(
    bodyRows().map((row) => row.children[1].textContent),
    ['Dev session', 'Dev session · Reviewer'],
    'the session and the agents that ran for it'
  );

  // The other filters narrow the session's requests.
  await openFilter(1);
  await act(async () => option(t('Failed')).click());
  assert.deepEqual(asked.at(-1), { view: 'hour', status: 'failed', session: 'dev', limit: 50 });
  assert.equal(bodyRows().length, 1);

  await openFilter(0);
  await act(async () => option(t('All')).click());
  assert.equal('session' in asked.at(-1), false, 'every session again');
  assert.equal(triggers()[0], `${t('Session')}: ${t('All')}`);
});

test('usage opened from a session shows the request log of that session alone, once', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'tokens');
  const now = Date.now();
  const request = (id, sessionId, sessionTitle) => ({
    id,
    ts: now - 60_000,
    provider: 'openai',
    model: 'gpt-5.6',
    sessionId,
    sessionTitle,
    input: 1,
    output: 1,
    tokens: 2,
    status: 'completed',
  });
  const { api, asked } = pagedLog(
    [request('mine', 'dev', 'Dev session'), request('theirs', 'other', 'Other session')],
    [
      { id: 'dev', title: 'Dev session', agent: false, agentRole: '', lastTs: now - 60_000 },
      { id: 'other', title: 'Other session', agent: false, agentRole: '', lastTs: now - 60_000 },
    ]
  );
  const sessionFilter = () => document.querySelector('.request-log-filter-session .mx-select-trigger').textContent;
  const shownSessions = () => bodyRows().map((row) => row.children[1].textContent);

  focusRequestSession({ id: 'dev', name: 'Current session' });
  await render({ surface: 'stats', open: true, onClose() {}, api });
  assert.equal(asked.at(-1).session, 'dev');
  assert.equal(sessionFilter(), `${t('Session')}: Dev session`, 'named as the period lists it');
  assert.deepEqual(shownSessions(), ['Dev session']);

  // The session is the opening's: another tab and back still shows it alone.
  await act(async () => tab('Token usage').click());
  await act(async () => tab('Request log').click());
  assert.equal(sessionFilter(), `${t('Session')}: Dev session`);
  assert.deepEqual(shownSessions(), ['Dev session']);

  // Picking the session already shown changes nothing.
  await openFilter(0);
  await act(async () => option('Dev session').click());
  await act(async () => tab('Token usage').click());
  await act(async () => tab('Request log').click());
  assert.equal(sessionFilter(), `${t('Session')}: Dev session`);

  // Until every session is chosen: that choice is kept the same way.
  await openFilter(0);
  await act(async () => option(t('All')).click());
  await act(async () => tab('Token usage').click());
  await act(async () => tab('Request log').click());
  assert.equal(sessionFilter(), `${t('Session')}: ${t('All')}`);
  assert.equal(bodyRows().length, 2);

  // Closed and opened again from elsewhere: every session, on the tab the click chose.
  await render({ surface: 'stats', open: false, onClose() {}, api });
  focusRequestSession({ id: 'dev', name: 'Current session' });
  await render({ surface: 'stats', open: true, onClose() {}, api });
  assert.equal(sessionFilter(), `${t('Session')}: Dev session`);
  await render({ surface: 'stats', open: false, onClose() {}, api });
  await render({ surface: 'stats', open: true, onClose() {}, api });
  assert.equal(sessionFilter(), `${t('Session')}: ${t('All')}`);
  assert.equal(bodyRows().length, 2);

  // A session with no request in the period keeps the name it was asked for by.
  await render({ surface: 'stats', open: false, onClose() {}, api });
  focusRequestSession({ id: 'idle', name: 'Current session' });
  await render({ surface: 'stats', open: true, onClose() {}, api });
  assert.equal(sessionFilter(), `${t('Session')}: Current session`);
  assert.equal(bodyRows()[0].textContent, t('No requests recorded in this period.'));
});

test('a host that lists no sessions is never asked for the session usage was opened from', async (context) => {
  const { render } = harness(context);
  const { api, asked } = requestApi(context, 3);
  focusRequestSession({ id: 'dev', name: 'Current session' });
  await render({ surface: 'stats', open: true, onClose() {}, api });
  assert.equal(bodyRows().length, 3, 'every request the host has');
  assert.ok(
    asked.every((question) => !('session' in question)),
    'a host that predates the session filter rejects a question that names a session'
  );
});

test('a usage opening that never showed leaves its session to no later opening', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'tokens');
  const { api, asked } = requestApi(context, 3);
  focusRequestSession({ id: 'dev', name: 'Current session' });
  forgetUsageFocus();
  await render({ surface: 'stats', open: true, onClose() {}, api });
  assert.ok(asked.every((question) => !('session' in question)));
});

test('a row keeps its role and an earlier day its date beside what a narrow column cuts', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'requests');
  const now = Date.now();
  const request = (id, ts, fields) => ({
    id,
    ts,
    provider: 'openai',
    model: 'gpt-5.6',
    sessionTitle: 'A session title long enough to be cut by its column',
    input: 1000,
    cacheRead: 0,
    cacheWrite: 0,
    output: 500,
    tokens: 1500,
    status: 'completed',
    ...fields,
  });
  const { api } = pagedLog([
    request('agent', now, { agent: true, agentRole: 'reviewer' }),
    request('earlier', now - 3 * 24 * 3_600_000, {}),
  ]);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  const cells = (row) => [...bodyRows()[row].children];
  const lines = (cell) => [...cell.children].map((line) => line.textContent.trim());

  // The title's ellipsis cannot reach the role: each is a line of its own.
  assert.deepEqual(lines(cells(0)[1]), ['A session title long enough to be cut by its column', '· Reviewer']);
  assert.equal(cells(1)[1].children.length, 1, 'a request of the session itself has the title alone');

  assert.equal(cells(0)[0].children.length, 0, "today's request shows the clock alone");
  const [date] = lines(cells(1)[0]);
  assert.match(date, /\d/, 'an earlier day adds its date');
  assert.match(cells(1)[0].textContent, /\d{2}:\d{2}:\d{2}/, 'under the same clock');
  assert.ok(cells(1)[0].title.includes(date), 'and the cell still names both on hover');

  // A zero steps back; a figure that says something does not.
  assert.deepEqual(
    cells(0)
      .slice(4, 9)
      .map((cell) => cell.hasAttribute('data-quiet')),
    [false, true, true, false, false]
  );
  assertRowsSpanTheHeader();
});

test('a host that lists no sessions offers no session filter', async (context) => {
  await openRequestLog(context);
  assert.deepEqual(
    [...document.querySelectorAll('.request-log-filter .mx-select-trigger')].map((node) => node.textContent),
    [`${t('Status')}: ${t('All')}`, `${t('Model')}: ${t('All')}`]
  );
});

test('request token columns distinguish unmeasured Cursor usage from measured zero', async (context) => {
  const { render } = harness(context);
  window.localStorage.clear();
  const ts = 1_793_900_000_000;
  const cursor = {
    provider: 'cursor-api',
    model: 'cursor-model',
    input: null,
    cacheRead: null,
    cacheWrite: null,
    tokens: null,
  };
  const requests = [
    { ...cursor, id: 'no-usage', ts, status: 'completed', output: null },
    { ...cursor, id: 'output-only', ts, output: 0 },
    {
      id: 'measured',
      ts,
      provider: 'openai',
      model: 'gpt-5.6',
      input: 60,
      cacheRead: 40,
      cacheWrite: 0,
      output: 100,
      tokens: 200,
    },
  ];
  const api = {
    invokeCapability: async ({ capability }) => ({
      value:
        capability === 'getUsageRequests' ? { requests, generatedAt: ts } : { totals: {}, providers: [], period: {} },
    }),
  };
  await render({ surface: 'stats', open: true, onClose() {}, api });
  await act(async () => tab('Request log').click());
  // Input, cache read, cache write, output, total.
  const tokens = bodyRows().map((row) => [...row.cells].slice(4, 9));
  assert.deepEqual(
    tokens.map((cells) => cells.map((cell) => cell.textContent)),
    [
      ['—', '—', '—', '—', '—'],
      ['—', '—', '—', '0', '—'],
      ['60', '40', '0', '100', '200'],
    ]
  );
  const hitRate = (row) => tokens[row][1].title;
  assert.equal(hitRate(1), `${t('Cache hit rate')}: —`);
  assert.equal(hitRate(2), `${t('Cache hit rate')}: 40%`, 'the cache read names its share of the prompt');
});

test('a request shows its output tokens per second of time taken, a dash when either was not measured', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'requests');
  const ts = Date.now() - 60_000;
  const request = (id, fields) => ({ id, ts, provider: 'openai', model: 'gpt-5.6', status: 'completed', ...fields });
  const { api } = pagedLog([
    request('timed', { output: 500, durationMs: 6000 }),
    request('slow', { output: 14, durationMs: 4000 }),
    request('untimed', { output: 500 }),
    request('unmeasured', { output: null, durationMs: 6000 }),
    request('silent', { output: 0, durationMs: 6000 }),
  ]);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  assert.deepEqual(
    bodyRows().map((row) => row.children[11].textContent),
    ['83', '3.5', '—', '—', '—'],
    '500 tokens over 6 s, 14 over 4 s, then no time, no output reading and no output'
  );
  assert.equal(document.querySelectorAll('.request-log-table thead th')[11].title, t('Speed'));
});

test('a request shows its reasoning effort and puts its account on the answering provider line', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'requests');
  const ts = Date.now() - 60_000;
  const request = (id, fields) => ({ id, ts, provider: 'openai-oauth', model: 'gpt-5.6', status: 'completed', ...fields });
  const { api } = pagedLog([
    request('labeled', { effort: 'xhigh', account: 'acct-work-42', accountLabel: 'Work' }),
    request('id-only', { effort: 'medium', account: 'acct-raw-99', accountLabel: '' }),
    request('substituted', {
      status: 'substituted',
      requestedProvider: 'anthropic',
      requestedModel: 'gpt-6-astra',
      effort: 'high',
      account: 'acct-work-42',
      accountLabel: 'Work',
    }),
    request('empty', { effort: '', account: '', accountLabel: '' }),
    request('legacy', {}),
    request('emailed', { account: 'acct-work-42', accountLabel: 'Work', accountEmail: 'work@example.com' }),
    request('email-only', { account: 'acct-raw-99', accountLabel: '', accountEmail: 'raw@example.com' }),
  ]);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  const cells = (row) => [...bodyRows()[row].children];
  assert.deepEqual(
    bodyRows().map((_, index) => cells(index)[3].textContent),
    ['XHigh', 'Medium', 'High', '—', '—', '—', '—']
  );

  const labeledProvider = cells(0)[2].querySelector('small');
  assert.equal(labeledProvider.textContent, 'OpenAI · Work');
  assert.equal(labeledProvider.title, 'Work (acct-work-42)', 'a labeled account reveals both full label and id on hover');

  const idOnlyProvider = cells(1)[2].querySelector('small');
  assert.equal(idOnlyProvider.textContent, 'OpenAI · acct-raw-99');
  assert.equal(idOnlyProvider.title, 'acct-raw-99', 'an id-only account reveals the id alone on hover');

  const subProviders = [...cells(2)[2].querySelectorAll('small')];
  assert.equal(subProviders.length, 3);
  assert.doesNotMatch(subProviders[0].textContent, /Work|acct-work-42/, 'the asked-for provider carries no account');
  assert.equal(subProviders[0].title, '');
  assert.equal(subProviders[2].textContent, 'OpenAI · Work', 'the answering provider carries the account');
  assert.equal(subProviders[2].title, 'Work (acct-work-42)');

  for (const rowIndex of [3, 4]) {
    const plainProvider = cells(rowIndex)[2].querySelector('small');
    assert.equal(plainProvider.textContent, 'OpenAI', 'no account keeps the provider line unchanged');
    assert.equal(plainProvider.title, '');
  }

  const emailedProvider = cells(5)[2].querySelector('small');
  assert.equal(emailedProvider.textContent, 'OpenAI · work@example.com', 'the email names the account ahead of its label');
  assert.equal(emailedProvider.title, 'work@example.com · Work (acct-work-42)');

  const emailOnlyProvider = cells(6)[2].querySelector('small');
  assert.equal(emailOnlyProvider.textContent, 'OpenAI · raw@example.com');
  assert.equal(emailOnlyProvider.title, 'raw@example.com (acct-raw-99)');
  assertRowsSpanTheHeader();
});

test('a failed first page of a new filter clears the old rows and pages nothing on scroll', async (context) => {
  const { render, scrollToEnd } = harness(context);
  window.localStorage.clear();
  const { api, asked, control } = requestApi(context, 120);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  await act(async () => tab('Request log').click());
  assert.equal(bodyRows().length, 50);
  await scrollToEnd();
  assert.ok(asked.at(-1).asOf > 0, "later pages carry the first page's time");
  assert.equal(bodyRows().length, 100);

  control.failFirstPage = true;
  await openFilter(0);
  await act(async () => option(t('Failed')).click());
  const count = asked.length;
  assert.equal(bodyRows().filter((row) => !row.querySelector('.usage-empty')).length, 0, 'the old rows are gone');
  await scrollToEnd();
  assert.equal(asked.length, count, 'no page is read with the old cursor');
});

test('a failed first page of a filter offers Retry, which reads that first page again', async (context) => {
  const { render } = harness(context);
  window.localStorage.clear();
  const { api, asked, control } = requestApi(context, 60);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  await act(async () => tab('Request log').click());
  assert.equal(bodyRows().length, 50);

  control.failFirstPage = true;
  await openFilter(0);
  await act(async () => option(t('Failed')).click());
  assert.ok(retry(), 'the failed first page can be read again');
  const count = asked.length;
  control.failFirstPage = false;
  await act(async () => retry().click());
  assert.equal(asked.length, count + 1);
  assert.deepEqual(asked.at(-1), { view: 'hour', status: 'failed', limit: 50 }, 'the same question, from its start');
  assert.equal(bodyRows().length, 1);
  assert.equal(document.querySelector('.stats-error'), null);
});

test('two sightings of the list end read the next page once, and a failed page offers Retry', async (context) => {
  const { render, scrollToEnd } = harness(context);
  window.localStorage.clear();
  const { api, asked, control } = requestApi(context, 150);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  await act(async () => tab('Request log').click());
  assert.equal(bodyRows().length, 50);
  await scrollToEnd(2);
  assert.equal(asked.length, 2, 'one read for the next page');
  assert.equal(bodyRows().length, 100, 'the page is shown once');

  control.failPage = true;
  await scrollToEnd();
  assert.equal(asked.length, 3);
  assert.ok(retry(), 'the failed page can be read again');
  control.failPage = false;
  await act(async () => retry().click());
  assert.equal(asked.length, 4);
  assert.deepEqual(asked[3].cursor, asked[2].cursor, 'Retry reads the page that failed');
  assert.equal(bodyRows().length, 150);
  assert.equal(document.querySelector('.stats-error'), null);
});

test('a host that does not advertise the request log shows no tab, and a stored choice opens token usage', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'requests');
  const { api, asked } = requestApi(context, 3);
  await render({ surface: 'stats', open: true, onClose() {}, api: { ...api, remoteUsageRequests: false } });
  assert.equal(tab('Request log'), undefined);
  assert.equal(tab('Token usage').getAttribute('aria-selected'), 'true');
  assert.equal(document.querySelector('.request-log-table'), null);
  assert.equal(asked.length, 0, 'the older host is never asked');
});

test('an empty period shows one line', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'requests');
  const { api } = requestApi(context, 0);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  assert.equal(bodyRows().length, 1);
  assert.equal(bodyRows()[0].querySelector('.usage-empty').textContent, t('No requests recorded in this period.'));
  assertRowsSpanTheHeader();
});

test('a request of an internal session shows its kind and an Internal tag, a session the user can open does not', async (context) => {
  const { render } = harness(context);
  window.localStorage.setItem('mixdog.desktop.usage-surface-mode.v1', 'requests');
  const api = sessionKindsApi(context, [
    // The summarising dispatch's title is the first line of its prompt: the core names the kind, not the title.
    ['memory', 'memory-cycle', { internalKind: 'memory-cycle' }],
    ['web', 'native-web-search', { internalKind: 'native-web-search' }],
    ['warm', 'cache-warm', { internalKind: 'cache-warm' }],
    ['run', 'exec', { internalKind: 'exec' }],
    ['plugin-run', 'some-new-runner', {}],
    ['gone-schedule', 'schedule', {}],
    ['dev', 'lead', { sessionTitle: 'Dev session' }],
    ['dev', 'cache-warm', { sessionTitle: 'Dev session', backgroundKind: 'cache-warm' }],
  ]);
  await render({ surface: 'stats', open: true, onClose() {}, api });
  const session = (row) => bodyRows()[row].children[1];
  const tag = (row) => session(row).querySelector('.request-log-internal');
  const kinds = ['Memory cycle', 'Web search', 'Cache warm-up', 'Heartbeat or exec run'];
  kinds.forEach((kind, row) => {
    assert.equal(tag(row).textContent, t('Internal'), kind);
    assert.equal(session(row).textContent, `${t('Internal')}${t(kind)}`, 'the kind, never the prompt-derived title');
    assert.ok(
      session(row).title.includes(
        t('Internal session: a background run the app started itself. You cannot open it as a conversation.')
      )
    );
  });
  assert.equal(tag(4), null, 'an unknown source type counts as conversation, as in the usage totals');
  assert.equal(session(4).textContent, t('Untitled session'));
  assert.equal(tag(5), null, 'a schedule the user can open stays labeled as before');
  assert.equal(session(5).textContent, t('Untitled session'));
  assert.equal(tag(6), null);
  assert.equal(session(6).textContent, 'Dev session');
  assert.equal(tag(7), null, 'a warm-up on a session the user can open is not internal');
  assert.equal(session(7).textContent, `Dev session · ${t('Cache warm-up')}`);
  assertRowsSpanTheHeader();
});
