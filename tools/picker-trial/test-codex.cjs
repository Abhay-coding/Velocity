const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const {spawn}=require('node:child_process');
const {prepare,dir,sample,enabled}=require('./workspace.cjs');
prepare();
const home=fs.mkdtempSync(path.join(path.dirname(dir),'codex-'));
const manual=process.argv.includes('--manual');
const active=enabled();
const config=['[mcp_servers.velocity]', 'command = '+JSON.stringify(process.execPath),
  'args = '+JSON.stringify([path.join(__dirname,'codex.cjs'),...(manual?[]:['--fixture'])]),
  'tool_timeout_sec = 180','[mcp_servers.velocity.env]','VELOCITY_TRIAL_OFF = "1"'];
if(active||!process.env.VELOCITY_TRIAL_OFF)config.pop();
fs.writeFileSync(path.join(home,'config.toml'),config.join('\n'));
const app=spawn('codex.exe',['app-server'],{cwd:dir,env:{...process.env,CODEX_HOME:home},windowsHide:true,stdio:['pipe','pipe','inherit']});
let seq=0;
const pending=new Map();
require('node:readline').createInterface({input:app.stdout}).on('line',line=>{
  const msg=JSON.parse(line);
  if(msg.id!=null&&pending.has(msg.id)) {
    pending.get(msg.id)(msg); pending.delete(msg.id);
  }
});
function call(method,params){
  const id=++seq;
  return new Promise((resolve,reject)=>{
    const timer=setTimeout(()=>reject(Error('Timeout '+method)),manual?185000:45000);
    pending.set(id,m=>{clearTimeout(timer);if(m.error)reject(Error(JSON.stringify(m.error)));else resolve(m.result)});
    app.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n');
  });
}
(async()=>{
  const init=await call('initialize',{clientInfo:{name:'velocity_picker_trial',version:'0.1.0'},capabilities:{experimentalApi:true}});
  console.log('App server initialized',init.userAgent?.split(' ')[0]);
  app.stdin.write('{"jsonrpc":"2.0","method":"initialized"}\n');
  const {thread}=await call('thread/start',{cwd:dir,ephemeral:true,sandbox:'read-only',approvalPolicy:'never'});
  const servers=await call('mcpServerStatus/list',{threadId:thread.id});
  assert(servers.data.some(s=>s.name==='velocity'&&s.tools.choose_file),'Velocity tool missing');
  const out=await call('mcpServer/tool/call',{threadId:thread.id,server:'velocity',tool:'choose_file',arguments:{}});
  assert(!out.isError,JSON.stringify(out.content));
  if (!manual) assert.equal(out.content[0].text,active?sample:'disabled');
  console.log('Codex tool returned',out.content[0].text);
})().catch(e=>{console.error(e);process.exitCode=1}).finally(()=>app.stdin.end());
