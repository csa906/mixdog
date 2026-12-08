import assert from 'node:assert/strict';
import { test } from 'node:test';
import React, { act } from 'react';
import { installTestDom } from './test-support/test-dom.mjs';

/** Sessions s-0.. newest first: Recent lists them in index order. */
function catalog(count) {
  return Array.from({ length: count }, (_, i) => ({
    id: `s-${i}`,
    title: `Session ${i}`,
    preview: '',
    updatedAt: count - i,
    activityAt: count - i,
    messageCount: 1,
    cwd: '',
    classification: 'task',
    projectPath: null,
    working: false,
  }));
}

/** Row pitch the list assumes before it can measure (jsdom has no layout). */
const PITCH = 32;

/** The sidebar over `sessions`, recording what its rows and menus ask of the
 *  host, with a scroller whose scrollTop/clientHeight the test drives. */
async function mountSidebar(t, sessions, selection = { kind: 'new' }) {
  const { root, document, window } = installTestDom(t, { rootId: 'root', expose: ['HTMLElement', 'CustomEvent'] });
  const { SessionSidebar } = await import('./session-sidebar.tsx');
  const calls = [];
  await act(async () =>
    root.render(
      React.createElement(SessionSidebar, {
        open: true,
        sessions,
        sessionsReady: true,
        selection,
        onNewTask() {},
        onResumeSession(id) {
          calls.push(`open:${id}`);
        },
        async onRenameSession() {},
        async onFavoriteSession() {},
        async onArchiveSession(id, archived) {
          calls.push(`archive:${id}:${archived}`);
        },
        async onDeleteSession(id) {
          calls.push(`delete:${id}`);
        },
      })
    )
  );
  const scroller = document.querySelector('.session-sidebar-sessions .session-sidebar-scroll');
  let top = 0;
  Object.defineProperty(scroller, 'scrollTop', {
    configurable: true,
    get: () => top,
    set: (value) => {
      top = value;
    },
  });
  Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => window.innerHeight });
  const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 5)));
  const scrollToRow = async (index) => {
    top = index * PITCH;
    await act(async () => scroller.dispatchEvent(new window.Event('scroll')));
    await settle();
  };
  const row = (id) => document.querySelector(`.session-row[data-session-id="${id}"]`);
  const mouse = (type, id, modifiers = {}) =>
    act(async () =>
      row(id).dispatchEvent(
        new window.MouseEvent(type, { bubbles: true, cancelable: true, clientX: 5, clientY: 5, ...modifiers })
      )
    );
  const pressEscape = (target) =>
    act(async () =>
      target.dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Escape' }))
    );
  const picked = () =>
    [...document.querySelectorAll('.session-row.multi-selected')].map((element) => element.dataset.sessionId);
  const menuItem = (label) =>
    [...document.querySelectorAll('[role^="menuitem"]')].find((item) => item.textContent === label);
  const choose = async (label) => {
    const item = menuItem(label);
    assert.ok(item, `${label} menu item`);
    await act(async () => item.click());
    await settle();
  };
  return { document, calls, scrollToRow, row, mouse, pressEscape, picked, menuItem, choose };
}

test('Ctrl+click picks rows without opening them, and the menu of a picked row archives them all', async (t) => {
  const list = await mountSidebar(t, catalog(5));
  await list.mouse('click', 's-1', { ctrlKey: true });
  await list.mouse('click', 's-3', { ctrlKey: true });
  assert.deepEqual(list.calls, [], 'a Ctrl+click opens no session');
  assert.deepEqual(list.picked(), ['s-1', 's-3']);

  await list.mouse('contextmenu', 's-3');
  assert.equal(list.document.querySelector('.dock-scm-context-heading')?.textContent, '2 selected');
  assert.equal(list.menuItem('Rename'), undefined, 'the menu belongs to the selection, not to one row');
  await list.choose('Archive');
  assert.deepEqual(list.calls, ['archive:s-1:true', 'archive:s-3:true']);
  assert.deepEqual(list.picked(), [], 'the action ends the selection');
});

test('Shift+click takes every row from the last clicked one, unmounted rows included, and Delete confirms first', async (t) => {
  // The open session reveals Recent down to s-100.
  const list = await mountSidebar(t, catalog(320), { kind: 'session', id: 's-100' });
  await list.mouse('click', 's-2', { ctrlKey: true });
  await list.scrollToRow(80);
  assert.equal(list.row('s-40'), null, 'the rows between are outside the mounted window');
  await list.mouse('click', 's-90', { shiftKey: true });

  await list.mouse('contextmenu', 's-90');
  assert.equal(list.document.querySelector('.dock-scm-context-heading')?.textContent, '89 selected');
  await list.choose('Delete');
  assert.deepEqual(list.calls, [], 'Delete alone removes nothing');
  await list.choose('Confirm delete');
  assert.deepEqual(
    list.calls,
    Array.from({ length: 89 }, (_, i) => `delete:s-${i + 2}`)
  );
});

test('a right-click outside the selection, a plain click and Escape each end it', async (t) => {
  const list = await mountSidebar(t, catalog(5));
  await list.mouse('click', 's-0', { ctrlKey: true });
  await list.mouse('click', 's-2', { shiftKey: true });
  assert.deepEqual(list.picked(), ['s-0', 's-1', 's-2']);
  await list.mouse('contextmenu', 's-4');
  assert.ok(list.menuItem('Rename'), 'a row outside the selection opens its own menu');
  assert.deepEqual(list.picked(), []);
  await list.pressEscape(list.document);

  await list.mouse('click', 's-1', { ctrlKey: true });
  await list.mouse('click', 's-3');
  assert.deepEqual(list.calls, ['open:s-3'], 'a plain click opens its session');
  assert.deepEqual(list.picked(), []);

  // The plain click is where the next range starts.
  await list.mouse('click', 's-1', { shiftKey: true });
  assert.deepEqual(list.picked(), ['s-1', 's-2', 's-3']);
  await list.pressEscape(list.row('s-1').querySelector('.session-row-main'));
  assert.deepEqual(list.picked(), []);
  assert.deepEqual(list.calls, ['open:s-3']);
});
