// Chrome with its own empty profile and a local page without an upload target. Playwright only clicks:
// no file chooser listener is registered, so Chrome opens the real Windows dialog and the catcher has to take it.
const { chromium } = require('playwright');
const { spawn } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const dir = path.resolve(__dirname, '../../target/verification/catch');
const exe = path.resolve(__dirname, '../..', process.env.VELOCITY_TRIAL_EXE || 'target/debug/velocity-ui.exe');

(async () => {
  const auto = process.argv[2] || 'pick', delay = process.argv[3] || '0';
  const server = await chromium.launchServer({ channel: 'chrome', headless: false, args: ['--window-position=150,60', '--window-size=1100,680'] });
  const browser = await chromium.connect(server.wsEndpoint());
  let velocity, film, reserve;
  try {
    const page = await (await browser.newContext({ viewport: null })).newPage();
    await page.setContent('<title>Velocity trial page</title><body style="margin:0;height:100vh;background:#f0f"><input type="file" style="opacity:0;position:fixed;left:0;top:0;width:200px;height:60px">');
    await page.bringToFront();
    reserve = spawn(path.join(dir, 'trial-host.exe'), ['reserve', String(server.process().pid)]);
    // The process number of this Chrome only. Other Chrome windows keep the Windows dialog.
    const log = [];
    velocity = spawn(exe, ['--temporary-folder', path.join(dir, 'files')], { env: { ...process.env, VELOCITY_TRIAL_CATCH: String(server.process().pid), VELOCITY_TRIAL_AUTO: auto, VELOCITY_TRIAL_DELAY: delay } });
    velocity.stderr.on('data', data => log.push(...String(data).split(/\r?\n/).filter(line => line.startsWith('TRIAL'))));
    for (let i = 0; i < 150 && !log.some(line => line.includes('listening=true')); i++) await page.waitForTimeout(100);
    await page.waitForTimeout(600);
    await page.bringToFront();
    const at = await page.evaluate(() => { const r = devicePixelRatio, side = (outerWidth - innerWidth) / 2; return [screenX + side, screenY + outerHeight - innerHeight - side, innerWidth, innerHeight].map(n => Math.round(n * r)); });
    at[0] += 20; at[1] += 20; at[2] -= 40; at[3] -= 40;
    film = spawn(path.join(dir, 'trial-host.exe'), ['watch', delay === '0' ? '3' : '1.6', path.join(dir, 'flash-chrome.png'), ...at.map(String), 'Velocity trial page - Google Chrome']);
    film.stdout.on('data', data => console.log(String(data).trim()));
    await page.waitForTimeout(450);
    const start = Date.now();
    await page.mouse.click(50, 30);
    const done = await page.waitForFunction(() => document.querySelector('input').files.length, null, { timeout: 7000 }).then(() => true, () => false);
    const got = await page.evaluate(async () => { const f = document.querySelector('input').files[0]; return f && f.name + ' "' + await f.text() + '"'; });
    console.log('CHROME received=' + (done ? got : 'nothing') + ' after_ms=' + (Date.now() - start));
    console.log(log.join('\n'));
  } finally {
    if (velocity) velocity.kill();
    if (reserve) reserve.kill();
    await browser.close(); await server.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
