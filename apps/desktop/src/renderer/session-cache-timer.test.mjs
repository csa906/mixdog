import assert from 'node:assert/strict';
import { test } from 'node:test';
import React, { act } from 'react';
import { installTestDom } from './test-support/test-dom.mjs';

const NOW = 1_800_000_000_000;

const sessionRow = (id, extra = {}) => ({
  id,
  title: `Session ${id}`,
  preview: '',
  updatedAt: NOW,
  activityAt: NOW,
  messageCount: 2,
  cwd: '',
  classification: 'task',
  projectPath: null,
  working: false,
  ...extra,
});

async function mountSidebar(t, sessions, initialProps = {}) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: NOW });
  const dom = installTestDom(t, { rootId: 'root', expose: ['HTMLElement', 'CustomEvent'] });
  dom.window.setInterval = globalThis.setInterval;
  dom.window.clearInterval = globalThis.clearInterval;
  const { SessionSidebar } = await import('./session-sidebar.tsx');
  const render = async (nextSessions, props = initialProps) => {
    await act(async () =>
      dom.root.render(
        React.createElement(SessionSidebar, {
          open: true,
          sessions: nextSessions,
          sessionsReady: true,
          selection: { kind: 'new' },
          onNewTask() {},
          onResumeSession() {},
          async onRenameSession() {},
          async onArchiveSession() {},
          async onFavoriteSession() {},
          async onDeleteSession() {},
          ...props,
        })
      )
    );
  };
  await render(sessions);
  return { ...dom, render };
}

test('formatCacheRemaining formats m:ss below one hour, compact hours/minutes above it, and hides expired values', async () => {
  const { formatCacheRemaining } = await import('./session-cache-timer.tsx');
  assert.equal(formatCacheRemaining(0), '');
  assert.equal(formatCacheRemaining(-5_000), '');
  assert.equal(formatCacheRemaining(Number.NaN), '');
  assert.equal(formatCacheRemaining(500), '0:01');
  assert.equal(formatCacheRemaining(65_000), '1:05');
  assert.equal(formatCacheRemaining(59 * 60_000 + 59_000), '59:59');
  assert.equal(formatCacheRemaining(59 * 60_000 + 59_999), '59:59');
  assert.equal(formatCacheRemaining(60 * 60_000), '1h');
  assert.equal(formatCacheRemaining(85 * 60_000), '1h 25m');
});

test('sidebar rows show a prompt-cache countdown only for non-archived future expiries with tooltip and label', async (t) => {
  const { document } = await mountSidebar(t, [
    sessionRow('short', { cacheExpiresAt: NOW + 4 * 60_000 + 5_000 }),
    sessionRow('long', { cacheExpiresAt: NOW + 85 * 60_000 }),
    sessionRow('past', { cacheExpiresAt: NOW - 1_000 }),
    sessionRow('absent'),
    sessionRow('archived', { archived: true, cacheExpiresAt: NOW + 5 * 60_000 }),
  ]);

  const timerOf = (id) => document.querySelector(`[data-session-id="${id}"] .session-row-cache`);

  const shortTimer = timerOf('short');
  assert.ok(shortTimer, 'future expiry under 1h renders countdown');
  assert.equal(shortTimer.textContent, '4:05');
  assert.equal(shortTimer.getAttribute('data-tooltip'), 'Prompt cache time left');
  assert.equal(shortTimer.getAttribute('aria-label'), 'Prompt cache: 4:05 left');

  const longTimer = timerOf('long');
  assert.ok(longTimer, 'future expiry over 1h renders compact hours/minutes');
  assert.equal(longTimer.textContent, '1h 25m');
  assert.equal(longTimer.getAttribute('data-tooltip'), 'Prompt cache time left');
  assert.equal(longTimer.getAttribute('aria-label'), 'Prompt cache: 1h 25m left');

  assert.equal(timerOf('past'), null, 'past expiry renders nothing');
  assert.equal(timerOf('absent'), null, 'absent cacheExpiresAt renders nothing');
  assert.equal(timerOf('archived'), null, 'archived row renders nothing');
});

test('countdown does not tick while the Sessions sidebar is closed or covered by another rail panel', async (t) => {
  const sessions = [sessionRow('hidden', { cacheExpiresAt: NOW + 5_000 })];
  const { document, render } = await mountSidebar(t, sessions, { open: false });
  const timer = () => document.querySelector('[data-session-id="hidden"] .session-row-cache');

  assert.equal(timer()?.textContent, '0:05');
  await act(async () => void t.mock.timers.tick(2_000));
  assert.equal(timer()?.textContent, '0:05', 'closed sidebar must not tick');

  await render(sessions, { open: true });
  assert.equal(timer()?.textContent, '0:03', 'reopening catches up immediately');

  await render(sessions, { open: true, panelActive: true });
  await act(async () => void t.mock.timers.tick(2_000));
  assert.equal(timer()?.textContent, '0:03', 'covered Sessions surface must not tick');

  await render(sessions, { open: true, panelActive: false });
  assert.equal(timer()?.textContent, '0:01', 'returning to Sessions catches up immediately');
});

test('countdown ticks once a second, disappears on expiry without re-rendering the row, and resumes on refresh', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: NOW });
  const dom = installTestDom(t, { rootId: 'root', expose: ['HTMLElement', 'CustomEvent'] });
  dom.window.setInterval = globalThis.setInterval;
  dom.window.clearInterval = globalThis.clearInterval;

  const { SessionSidebarRow } = await import('./session-sidebar-rows.tsx');
  let parentRenders = 0;
  function Harness({ session }) {
    parentRenders += 1;
    return React.createElement(SessionSidebarRow, {
      session,
      active: false,
      attention: '',
      rowKey: session.id,
      editingRowKey: '',
      sessionTitleDraft: '',
      sessionTitleInvalid: false,
      confirmingSessionId: '',
      deletingSessionId: '',
      onTitleDraftChange() {},
      onStartRename() {},
      onCancelRename() {},
      onCommitRename() {},
      onPrefetchSession() {},
      onResumeSession() {},
      onCloseEditor() {},
      onSetConfirming() {},
      onSetDeleting() {},
      onRequestDelete() {},
      async onArchiveSession() {},
      async onFavoriteSession() {},
      async onDeleteSession() {},
    });
  }

  const mountRow = async (session) => {
    await act(async () => dom.root.render(React.createElement(Harness, { session })));
  };

  await mountRow(sessionRow('ticking', { cacheExpiresAt: NOW + 3_000 }));
  const timer = () => dom.document.querySelector('[data-session-id="ticking"] .session-row-cache');
  const initialRenders = parentRenders;

  assert.equal(timer()?.textContent, '0:03');
  await act(async () => void t.mock.timers.tick(1_000));
  assert.equal(timer()?.textContent, '0:02');
  await act(async () => void t.mock.timers.tick(1_000));
  assert.equal(timer()?.textContent, '0:01');
  await act(async () => void t.mock.timers.tick(1_000));
  assert.equal(timer(), null, 'countdown disappears once expiry passes');
  assert.equal(parentRenders, initialRenders, 'ticking once a second does not re-render the row');

  await mountRow(sessionRow('ticking', { cacheExpiresAt: Date.now() + 125_000 }));
  assert.equal(timer()?.textContent, '2:05', 'a refreshed future expiry resumes the countdown');
});
