// Local proof only. The host never accepts a path supplied by a site or model.
const {execFile, execFileSync} = require('node:child_process');
const {promisify} = require('node:util');
const fs = require('node:fs');
const path = require('node:path');
const exe = path.resolve(__dirname,'../../target/debug/velocity-ui.exe');
const dir = path.resolve(__dirname,'../../target/verification/pre-dialog/files');
const sample = path.join(dir,'velocity-fixture.txt');

function enabled() {
  return execFileSync(exe,['--picker-enabled'],{encoding:'utf8',timeout:5000}).trim()==='VELOCITY_MODE=true';
}

async function pick(host,auto,root=dir,origin='') {
  if (!enabled()) return null;
  const env = {...process.env, VELOCITY_TRIAL_HOST:host, VELOCITY_TRIAL_ORIGIN:origin};
  delete env.VELOCITY_FIXTURE_ROW;
  if (auto) env.VELOCITY_FIXTURE_ROW='1';
  const {stdout,stderr}=await promisify(execFile)(exe,['--temporary-folder',root],
    {env,timeout:auto?30000:170000,encoding:'utf8'});
  if (auto && !stderr.includes('Verified live workspace')) throw Error('Workspace verification missing: '+stderr.slice(-500));
  const selection=stdout.split(/\r?\n/).find(s=>s.startsWith('VELOCITY_SELECTION='));
  if (!selection || !enabled()) return null;
  const file=JSON.parse(selection.slice('VELOCITY_SELECTION='.length));
  const relative=path.relative(fs.realpathSync(root),fs.realpathSync(file));
  if (path.isAbsolute(relative)||relative.startsWith('..')||!fs.statSync(file).isFile()||(auto&&file!==sample)) throw Error('Outside the fixture');
  return file;
}

function prepare() {
  fs.mkdirSync(dir,{recursive:true});
  if(!fs.existsSync(sample)) fs.writeFileSync(sample,'Velocity pre-dialog fixture',{flag:'wx'});
  if (fs.readFileSync(sample,'utf8')!=='Velocity pre-dialog fixture') throw Error('Unexpected fixture');
}
module.exports={enabled,pick,prepare,dir,sample};
