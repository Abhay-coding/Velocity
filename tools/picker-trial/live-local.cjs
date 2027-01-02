const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const {prepare,dir} = require('./workspace.cjs');
prepare();
const folder = fs.mkdtempSync(path.join(path.dirname(dir),'loopback-'));
const route = '/' + require('node:crypto').randomUUID();
const server = http.createServer((req,res) => {
  if(req.url !== route || req.method !== 'GET' || req.headers.host !== server.address().address+':'+server.address().port) {
    res.writeHead(404).end();
    return;
  }
  res.writeHead(200,{'Content-Type':'text/html','Cache-Control':'no-store',
    'Content-Security-Policy':"default-src 'none'; script-src 'unsafe-inline'; form-action 'none'; frame-ancestors 'none'"});
  res.end(`<!doctype html><title>Velocity local check</title>
    <h1>Velocity local check</h1><p>No uploads. Select velocity-fixture.txt or cancel.</p>
    <label>Single file <input type=file></label>
    <label>Multiple files <input type=file multiple></label>
    <label>Folder <input type=file webkitdirectory></label>
    <p id=result>Waiting</p>
    <script>
    const result=document.getElementById('result');
    document.addEventListener('click',e=>{
      if(e.target.type!=='file')return;
      result.textContent=e.defaultPrevented?'Click intercepted':'Browser default';
    });
    document.addEventListener('cancel',()=>result.textContent+=' - cancelled');
    document.addEventListener('change', async e=>{
      const f=e.target.files[0];
      result.textContent+=f?.name==='velocity-fixture.txt' && f.size===27 && await f.text()==='Velocity pre-dialog fixture'?' - verified fixture':' - unexpected selection';
    });
    </script>`);
});
server.listen(0,'127.0.0.1',()=>{
  const url='http://127.0.0.1:'+server.address().port+route;
  const source=path.join(__dirname,'extension');
  const manifest=JSON.parse(fs.readFileSync(path.join(source,'manifest.json')));
  delete manifest.optional_host_permissions;
  delete manifest.action;
  manifest.permissions=['nativeMessaging'];
  manifest.content_scripts=[{matches:['http://127.0.0.1/'+route.slice(1)],js:['input.js'],run_at:'document_start'}];
  fs.writeFileSync(path.join(folder,'manifest.json'),JSON.stringify(manifest,null,2));
  const worker=fs.readFileSync(path.join(source,'worker.js'),'utf8');
  fs.writeFileSync(path.join(folder,'worker.js'),worker.slice(worker.indexOf('chrome.runtime.onConnect')).replace('if (!tab','if (port.sender.url !== '+JSON.stringify(url)+' || !tab'));
  fs.copyFileSync(path.join(source,'input.js'),path.join(folder,'input.js'));
  console.log(url,folder);
});
setTimeout(()=>server.close(),1200000);

