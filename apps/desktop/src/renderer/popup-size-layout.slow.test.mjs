import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import puppeteer from 'puppeteer-core';
import { launchPuppeteerBrowser } from '../../../../src/runtime/shared/browser-launch.mjs';

// The page dialogs in real renderer CSS, headless Chrome: the usage dialog as
// the app mounts it, and the frames of Settings and Context in their layers.

// esbuild cannot code-split an `iife` bundle and would inline the lazy chunks;
// external dynamic imports match the graph Vite loads.
const lazyChunkBoundary = {
  name: 'lazy-chunk-boundary',
  setup(pluginBuild) {
    pluginBuild.onResolve({ filter: /.*/ }, (args) =>
      args.kind === 'dynamic-import' ? { path: args.path, external: true } : null
    );
  },
};

const VIEWPORT = { width: 2000, height: 1400 };
// What the layer leaves a dialog: 16px at each side, and above and below the
// margin `clamp(16px, 6vh, 72px)` (17-settings.css), 72px at this height.
const ROOM = { width: VIEWPORT.width - 32, height: VIEWPORT.height - 2 * 72 };

test('the popup window size scales Settings, Usage and Context up to what the window leaves', async (t) => {
  const resolveDir = fileURLToPath(new URL('.', import.meta.url));
  const [bundle, styles] = await Promise.all([
    build({
      stdin: {
        resolveDir,
        loader: 'tsx',
        contents: `
          import "./process-shim";
          import { createRoot } from "react-dom/client";
          import { CommandSurface } from "./CommandSurface";
          import { installPopupSize, setPopupSize } from "./popup-size-preference";

          installPopupSize();
          window.setPopupSize = setPopupSize;
          const now = Date.now();
          const request = {
            id: "r1", ts: now, provider: "openai", model: "gpt-5.6", sessionTitle: "Dev session",
            effort: "high", account: "acct-work", accountLabel: "Work",
            input: 1000, cacheRead: 0, cacheWrite: 0, output: 500, tokens: 1500,
            costUsd: 0.04, durationMs: 6000, status: "completed",
          };
          const api = {
            invokeCapability: async ({ capability }) => ({
              value: capability === "getUsageRequests"
                ? { requests: [request], models: [], period: { view: "hour" }, generatedAt: now }
                : { totals: {}, providers: [], period: {} },
            }),
          };
          window.mixdogDesktop = api;
          createRoot(document.getElementById("root")).render(
            <CommandSurface surface="stats" open onClose={() => {}} api={api} />
          );
        `,
      },
      bundle: true,
      write: false,
      logLevel: 'error',
      outfile: 'popup-size-layout.js',
      format: 'iife',
      jsx: 'automatic',
      define: {
        'process.env.NODE_ENV': '"production"',
        'import.meta.url': '"http://mixdog.test/assets/index.js"',
      },
      plugins: [lazyChunkBoundary],
    }),
    build({
      stdin: {
        resolveDir,
        loader: 'css',
        contents: '@import "./font-faces.css"; @import "./ui/tokens.css"; @import "./desktop.css";',
      },
      outfile: 'popup-size-layout.css',
      bundle: true,
      write: false,
      logLevel: 'error',
      loader: { '.woff': 'dataurl', '.woff2': 'dataurl', '.ttf': 'dataurl', '.svg': 'dataurl' },
    }),
  ]);
  const browser = await launchPuppeteerBrowser(puppeteer, {
    ...(process.env.CHROME_PATH ? { executablePath: process.env.CHROME_PATH } : { channel: 'chrome' }),
    headless: true,
  });
  t.after(() => browser.close());
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.setViewport(VIEWPORT);
  await page.setContent(
    `<!doctype html><html><head></head><body><div id="root"></div>
      <div class="mixdog-settings-layer"><section id="settings" class="mixdog-settings mixdog-settings-v2"></section></div>
      <div class="mixdog-settings-layer"><section id="context" class="mixdog-settings command-surface" data-surface="context"></section></div>
    </body></html>`
  );
  await page.addStyleTag({ content: styles.outputFiles[0].text });
  for (const file of bundle.outputFiles.filter((file) => file.path.endsWith('.css'))) {
    await page.addStyleTag({ content: file.text });
  }
  await page.addScriptTag({ content: bundle.outputFiles.find((file) => file.path.endsWith('.js')).text });

  // The request log: the widest table of the three dialogs.
  await page.waitForSelector('.command-surface[data-surface="stats"] [role="tab"]');
  await page.$$eval('.command-surface[data-surface="stats"] [role="tab"]', (tabs) => tabs.at(-1).click());
  await page.waitForSelector('.request-log-table tbody .request-log-time');

  // Layout sizes: the dialog's entrance animation scales only its painting.
  const measure = () =>
    page.evaluate(() => {
      const size = (selector) => {
        const node = document.querySelector(selector);
        return { width: node.offsetWidth, height: node.offsetHeight };
      };
      const shell = document.querySelector('.request-log .usage-table-shell');
      return {
        settings: size('#settings'),
        context: size('#context'),
        usage: size('.command-surface[data-surface="stats"]'),
        // The table against its card: a cell's own text is not the columns' width.
        requestLogOverflow: shell.querySelector('table').offsetWidth - shell.clientWidth,
      };
    });

  const base = await measure();
  assert.deepEqual(base.settings, { width: 980, height: 760 }, 'Settings at its own size');
  assert.deepEqual(base.context, { width: 920, height: 760 }, 'Context at its own size');
  assert.equal(base.usage.height, 760, 'Usage at its own height');
  assert.ok(
    base.requestLogOverflow <= 0,
    `the request log's columns fit the usage dialog without a sideways scroll (${base.requestLogOverflow}px over)`
  );

  for (const percent of [150, 200]) {
    await page.evaluate((value) => window.setPopupSize(value), percent);
    const scaled = await measure();
    const expected = (own) => ({
      width: Math.min(Math.round((own.width * percent) / 100), ROOM.width),
      height: Math.min(Math.round((own.height * percent) / 100), ROOM.height),
    });
    for (const name of ['settings', 'context', 'usage']) {
      assert.deepEqual(scaled[name], expected(base[name]), `${name} at ${percent}%`);
    }
  }

  await page.evaluate(() => window.setPopupSize(100));
  const { requestLogOverflow, ...restored } = await measure();
  assert.deepEqual(
    restored,
    { settings: base.settings, context: base.context, usage: base.usage },
    'back at 100% every dialog has its own size again'
  );

  // At a 1440px viewport at 100%, the request log must still fit its container
  // without sideways scroll, and the narrow effort header must fit its column
  // in English and all 11 locale catalogs.
  await page.setViewport({ width: 1440, height: 900 });
  const laptop = await measure();
  assert.ok(
    laptop.requestLogOverflow <= 0,
    `at a 1440px viewport the request log fits its container without a sideways scroll (${laptop.requestLogOverflow}px over)`
  );
  const localesDir = new URL('./locales/', import.meta.url);
  const effortLabels = [
    ['en', 'Effort'],
    ...readdirSync(localesDir)
      .filter((name) => name.endsWith('.json'))
      .sort()
      .map((name) => {
        const catalog = JSON.parse(readFileSync(new URL(name, localesDir), 'utf8'));
        return [name.slice(0, -5), catalog['Request log: Effort']];
      }),
  ];
  const headerOverflows = await page.evaluate((labels) => {
    const th = document.querySelector('.request-log-table thead th.request-log-effort');
    const original = th.textContent;
    const results = [];
    for (const [locale, label] of labels) {
      th.textContent = label;
      const range = document.createRange();
      range.selectNodeContents(th);
      const textRight = range.getBoundingClientRect().right;
      const cellRight = th.getBoundingClientRect().right;
      results.push({
        locale,
        label,
        scrollOverflow: th.scrollWidth - th.clientWidth,
        textOverflow: Math.ceil(textRight - cellRight),
      });
    }
    th.textContent = original;
    return results;
  }, effortLabels);
  for (const entry of headerOverflows) {
    assert.ok(
      entry.scrollOverflow <= 0 && entry.textOverflow <= 0,
      `effort header ${entry.locale} ("${entry.label}") overflows its column (scroll=${entry.scrollOverflow}px, text=${entry.textOverflow}px)`
    );
  }
  assert.deepEqual(errors, [], 'no renderer errors');
});
