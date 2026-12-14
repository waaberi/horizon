// Browser probes run in a fresh temporary profile. Serve just the supplied
// fixture files and shared WASI glue via Playwright, without opening a port.
import { readFileSync } from 'node:fs';
import { chromium } from 'playwright-core';

export async function withBrowser(files, run, options = {}, contextOptions = {}) {
  const browser = await chromium.launch({
    executablePath: process.env.CHROME_BINARY, args: ['--mute-audio'], ...options,
  });
  try {
    const context = await browser.newContext(contextOptions);
    if (!files.has('/')) files.set('/', ['text/html', '<!doctype html><title>Horizon test</title>']);
    for (const name of ['cache', 'files', 'worker', 'index', 'resources', 'network']) {
      const url = new URL(`../../web/browser/wasi/${name}.js`, import.meta.url);
      files.set(`/wasi/${name}.js`, ['text/javascript', readFileSync(url)]);
    }
    await context.route('**/*', route => {
      const file = files.get(new URL(route.request().url()).pathname);
      if (!file) return route.abort();
      return route.fulfill({
        contentType: file[0], body: file[1],
        headers: {
          'Cross-Origin-Opener-Policy': 'same-origin',
          'Cross-Origin-Embedder-Policy': 'require-corp',
          ...file[2],
        },
      });
    });
    const page = await context.newPage();
    page.on('console', message => console.log(message.text()));
    await page.goto('https://localhost/');
    await run(page);
  } finally {
    await browser.close();
  }
}
