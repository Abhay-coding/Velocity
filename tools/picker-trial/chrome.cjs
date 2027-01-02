// A dedicated Chrome session, never a connection to an existing personal profile.
const { chromium } = require('playwright');
const { enabled, pick, prepare, sample, dir } = require('./workspace.cjs');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');

async function run() {
  const manual = process.argv[2] === '--manual';
  const site = manual && process.argv[3] ? new URL(process.argv[3]) : null;
  if (site && (site.protocol !== 'https:' || site.username || site.password)) {
    throw Error('Use one HTTPS site without embedded credentials.');
  }
  const root = site && process.argv[4] ? fs.realpathSync(process.argv[4]) : dir;
  prepare();
  if (!fs.statSync(root).isDirectory()) throw Error('Choose a trial directory');
  const browser = await chromium.launch({ channel: 'chrome', headless: false });
  try {
    const page = await browser.newPage();
    const active = enabled();
    const cancel = !manual && !!process.env.VELOCITY_FIXTURE_CANCEL;
    let count = 0;
    let pending = false;
    const result = new Promise((resolve, reject) => {
      page.once('close', () => resolve(null));
      if (!active) return;

      page.on('filechooser', async chooser => {
        if (pending) return;
        pending = true;
        try {
          const valid = async () => chooser.page() === page &&
            await chooser.element().ownerFrame() === page.mainFrame() &&
            (site ? new URL(page.url()).origin === site.origin : page.url() === 'about:blank');
          if (!await valid() || !enabled()) throw Error('Inactive or unexpected upload target');
          count++;
          const file = await pick('Chrome', !manual, root, site?.origin);
          if (file && enabled() && await valid()) {
            await chooser.setFiles(file);
            resolve(file);
          } else resolve(null);
        } catch (error) { reject(error); }
      });
    });
    if (site) await page.goto(site.href, { waitUntil: 'domcontentloaded' });
    else await page.setContent('<title>Velocity • Local selection test</title><h1>Local attachment</h1><input type="file"><p>Test fixture only. This page has no upload endpoint.</p>');
    const input = page.locator('input');
    if (!active) {
      assert.equal(page.listenerCount('filechooser'), 0);
      console.log('OFF: no chooser listener registered');
      if (manual) await result;
      return;
    }
    if (!manual) await input.click();
    else console.log('Choose a file in Velocity. Select and press Enter to give it to the requesting page. Esc cancels.');
    const file = await result;
    if (manual && page.isClosed()) return;
    assert.equal(count, 1);
    if (cancel) {
      assert.equal(file, null);
      assert.equal(await input.evaluate(el => el.files.length), 0);
    } else if (!manual) assert.equal(file, sample);
    if (file && !site) {
      const selected = await input.evaluate(el => el.files[0]?.name);
      assert.equal(selected, path.basename(file));
      console.log('Chrome received', selected);
    }
    if (!file) console.log('Cancelled');
    if (manual && !page.isClosed()) {
      page.removeAllListeners('filechooser');
      await page.waitForEvent('close', { timeout: 0 });
    }
  } finally { await browser.close(); }
}
run().catch(error => { console.error(error); process.exitCode = 1; });
