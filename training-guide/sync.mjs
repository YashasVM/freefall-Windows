import {readFileSync,writeFileSync,mkdirSync,statSync} from "node:fs";
import {join} from "node:path";
import {execFileSync} from "node:child_process";
import {fileURLToPath} from "node:url";
import assert from "node:assert/strict";

function count(text){
 let n=0;
 for(const line of text.split("\n")){
  if(!line.trim())continue;
  let row;
  try{row=JSON.parse(line)}catch{continue}
  if(typeof row?.transcript==="string" && row.transcript.trim() && !row.transcript.includes("[redacted]") && row.interpretation && row.outcome)n++;
 }
 return n;
}
function optional(read,fallback){
 try{return read()}catch(e){if(e.code==="ENOENT")return fallback;throw e}
}
function sync(){
 const base=process.env.LOCALAPPDATA;
 const dir=join(base,"in.yash0.powerdive.windows","training");
 const cache=join(base,"FreefallGuideSync");
 mkdirSync(cache,{recursive:true});
 const file=join(cache,"count.json");
 const last=JSON.parse(optional(()=>readFileSync(file,"utf8"),"{}"));
 const summary=join(dir,"counts.json");
 const archived=optional(()=>JSON.parse(readFileSync(summary,"utf8")),null);
 const paths=archived?[summary]:["previous.jsonl","turns.jsonl"].map(name=>join(dir,name));
 const signature=()=>paths.map(p=>optional(()=>{const s=statSync(p);return s.size+"-"+s.mtimeMs},"missing")).join("/");
 const before=signature();
 if(before===last.signature && Date.now()-last.at<86400000)return;
 let total=archived?.count??0;
 if(!archived)for(const p of paths)total+=count(optional(()=>readFileSync(p,"utf8"),""));
 if(signature()!==before)throw Error("History changed while reading. Retry on next run.");
 const data={count:total,at:Date.now()};
 const payload=join(cache,"upload.json");
 writeFileSync(payload,JSON.stringify(data));
 execFileSync(process.execPath,[fileURLToPath(new URL("./node_modules/cf/bin/cf",import.meta.url)),"kv","keys","put","progress","--namespace-id","5fe35beb98e846e189f25c84f016685a","--file",payload],{windowsHide:true,timeout:60000,env:{...process.env,CLOUDFLARE_ACCOUNT_ID:"bb13c5aed893f0140aacff72cab0747b"}});
 writeFileSync(file,JSON.stringify({...data,signature:before}));
 console.log(total,"eligible records");
}
if(process.argv.includes("--test")){
 const row=transcript=>JSON.stringify({transcript,interpretation:"window",outcome:"done"});
 assert.equal(count(["",row("open"),row(" "),row("[redacted]"),row("two"),"{broken"].join("\n")),2);
}else sync();
