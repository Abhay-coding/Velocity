const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const assert = require('node:assert/strict');
const {chromium} = require('playwright');
const {prepare, dir, sample, enabled} = require('./workspace.cjs');

async function run() {
  prepare();
  assert(enabled(), 'Run this test with the real Velocity folder preference enabled');
  const tmp = fs.mkdtempSync(path.join(path.dirname(dir),'ext-'));
  const ext = path.join(tmp,'extension');
  fs.cpSync(path.join(__dirname,'extension'),ext,{recursive:true});
  const manifest = path.join(ext,'manifest.json');
  const data = JSON.parse(fs.readFileSync(manifest));
  data.host_permissions = ['http://127.0.0.1/*'];
  fs.writeFileSync(manifest,JSON.stringify(data));
  const server = http.createServer((req,res) => {
    res.setHeader('Content-Type','text/html');
    res.end('<title>Local Velocity test</title><input type=file onchange="document.title=\'selected\'" oncancel="document.title=\'cancelled\'">');
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  try {
    for (const mode of ['on','cancel','off']) {
      const env = {...process.env,VELOCITY_FIXTURE_ROW:'1'};
      delete env.VELOCITY_FIXTURE_CANCEL;
      if(mode==='off') env.VELOCITY_TRIAL_OFF='1';
      if(mode==='cancel') env.VELOCITY_FIXTURE_CANCEL='1';
      const ctx = await chromium.launchPersistentContext(path.join(tmp,mode),{
        channel:'chromium', headless:false, env,
        args:['--disable-extensions-except='+ext,'--load-extension='+ext]
      });
      try {
        const page = ctx.pages()[0];
        await page.goto('http://127.0.0.1:'+server.address().port);
        await page.bringToFront();
        const worker = ctx.serviceWorkers()[0] || await ctx.waitForEvent('serviceworker',{timeout:5000});
        const actual = await worker.evaluate(async () => {
          const [tab] = await chrome.tabs.query({active:true,lastFocusedWindow:true});
          await enable(tab);
          return (await chrome.runtime.sendNativeMessage('com.velocity.workspace_trial',{op:'mode'})).enabled;
        });
        if (mode==='cancel') await page.reload();
        assert.equal(actual,mode!=='off');
        await page.waitForTimeout(800);
        await page.locator('input').click({timeout:4000});
        if(mode==='off') {
          await page.waitForTimeout(1700);
          console.log('OFF native control - check foreground trace');
        } else {
          await page.waitForFunction(expected=>document.title===expected, mode==='on'?'selected':'cancelled',{timeout:12000});
          const file = await page.locator('input').evaluate(async el=>{
            const f=el.files[0];
            return f ? [f.name,await f.text()] : null;
          });
          assert.deepEqual(file,mode==='on'?[path.basename(sample),fs.readFileSync(sample,'utf8')]:null);
          console.log(mode,'passed');
        }
      } finally {await ctx.close();}
    }
  } finally {server.close();}
}
run().catch(e=>{console.error(e);process.exitCode=1;});
