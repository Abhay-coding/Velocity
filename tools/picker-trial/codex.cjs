// MCP stdio. Selection is explicit and returns only a local path.
const {pick,enabled}=require('./workspace.cjs');
const readline=require('node:readline');
const tool={name:'choose_file',description:'Ask the user to select a local file from the Velocity trial folder. Returns a path only.',inputSchema:{type:'object',properties:{},additionalProperties:false}};
async function serve() {
  for await(const line of readline.createInterface({input:process.stdin})) {
    const request=JSON.parse(line);
    const {id,method,params}=request;
    if(id===undefined) continue;
    const response={jsonrpc:'2.0',id};
    try {
      if(method==='initialize') response.result={protocolVersion:params.protocolVersion,serverInfo:{name:'velocity-trial',version:'0.1.0'},capabilities:{tools:{}}};
      else if(method==='ping') response.result={};
      else if(method==='resources/list') response.result={resources:[]};
      else if(method==='resources/templates/list') response.result={resourceTemplates:[]};
      else if(method==='tools/list') response.result={tools:[tool]};
      else if(method==='tools/call'&&params.name===tool.name&&Object.keys(params.arguments??{}).length===0){
        const result=enabled()?await pick('Codex',process.argv.includes('--fixture')):'disabled';
        response.result={content:[{type:'text',text:result??'cancelled'}]};
      } else response.error={code:-32601,message:'Unsupported method or arguments'};
    } catch {response.result={isError:true,content:[{type:'text',text:'Velocity selection failed'}]};}
    process.stdout.write(JSON.stringify(response)+'\n');
  }
}
serve().catch(e=>{console.error(e);process.exitCode=1});
