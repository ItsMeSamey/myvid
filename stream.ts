// Reuse the existing tested restream transport on this machine.
import { startAutoZipServer } from "../../js/restream/common/zipstream.ts";
import { startRestreamServer } from "../../js/restream/common/restream.ts";
import { createServer } from "node:http";
import { createReadStream, statSync } from "node:fs";
import { basename } from "node:path";
import { progressive } from "./progressive.ts";
const forward = process.argv[2] === "forward";
const servers: {close:()=>unknown}[] = [];
let emitted=0;
const emit = (value:Record<string,unknown>) => {if(value.url)emitted++;console.log(JSON.stringify(value));};
const zip = (name:string) => name.split(/[?#]/)[0].toLowerCase().endsWith(".zip");
const media = (name:string) => /\.(mkv|mp4|webm|avi|mov|m4v|ts|mpg|mpeg|mp3|flac|m4a|ogg|wav|wmv|vob|srt|ass|ssa|vtt)$/i.test(name);
async function local(path:string):Promise<string>{
 const size=statSync(path).size;
 const server=createServer((req,res)=>{
  const m=/^bytes=(\d+)-(\d*)$/.exec(req.headers.range??"");
  const start=m?Number(m[1]):0,end=m&&m[2]?Math.min(Number(m[2]),size-1):size-1;
  if(start>=size||end<start){res.writeHead(416,{"Content-Range":`bytes */${size}`});res.end();return}
  res.writeHead(m?206:200,{"Accept-Ranges":"bytes","Content-Length":end-start+1,...(m?{"Content-Range":`bytes ${start}-${end}/${size}`}:{})});
  if(req.method==="HEAD"){res.end();return}
  const stream=createReadStream(path,{start,end});res.on("close",()=>stream.destroy());stream.on("error",()=>res.destroy());stream.pipe(res);
 });
 await new Promise<void>(r=>server.listen(0,"127.0.0.1",r));servers.push(server);
 return `http://127.0.0.1:${(server.address() as any).port}/${encodeURIComponent(basename(path))}`;
}
async function inspect(source:string){
 try{
  const r=await fetch(source,{method:"HEAD",redirect:"follow",headers:{"accept-encoding":"identity"},signal:AbortSignal.timeout(1500)});
  const length=Number(r.headers.get("content-length"));
  const disposition=r.headers.get("content-disposition")??"";
  const archive=/application\/(?:zip|x-zip-compressed)/i.test(r.headers.get("content-type")??"")||/\.zip["; ]*$/i.test(disposition);
  return {forward:!r.ok||r.headers.get("accept-ranges")?.trim().toLowerCase()!=="bytes",size:r.ok&&Number.isSafeInteger(length)&&length>0?length:0,archive};
 }catch{return {forward:true,size:0,archive:false}}
}
async function resolve(source:string,name=source,depth=0){
 if(depth>8)throw Error("Archive nesting exceeds 8 levels");
 const remote=/^https?:\/\//i.test(source);
 const info=remote&&depth===0&&!/\.(m3u8|mpd)(?:[?#]|$)/i.test(source)?await inspect(source):{forward:false,size:0,archive:false};
 if(zip(name)||info.archive){
  let url=new URL(remote?source:await local(source));
  if(remote&&info.size&&(forward||info.forward)){
   const cache=await progressive(source,name,info.size);servers.push(cache.server);url=new URL(cache.url);
  }
  const running=await startAutoZipServer({archiveUrl:url,archiveName:info.archive&&!zip(name)?"source.zip":name,host:"127.0.0.1",port:0});servers.push(running.server);
  const seen=new Set<string>(), paired=new Set<string>(), playable=new Map<string,string>();
  const isSub=(n:string)=>/\.(srt|ass|ssa|vtt)$/i.test(n);
  const stem=(n:string)=>n.replace(/\.[^.]+$/,"").toLowerCase();
  async function scan(){
   for(const f of [...running.files].sort((a,b)=>a.name.localeCompare(b.name,undefined,{numeric:true}))){
    if(seen.has(f.url))continue;
    const needsSeek=/\.(mp4|mov|m4v|m4a)$/i.test(f.name);
    if(needsSeek&&running.streaming&&!f.complete)continue;
    seen.add(f.url);
    if(zip(f.name)){try{await resolve(f.url,f.name,depth+1)}catch(e){emit({error:String(e)})}}
    else if(media(f.name)&&!isSub(f.name)){
     let url=f.url;
     if(needsSeek&&!running.streaming&&f.method===8&&f.size!==null&&f.size>0){
      const cache=await progressive(f.url,f.name,f.size);servers.push(cache.server);url=cache.url;
     }
     playable.set(f.url,url);emit({url,name:f.name});
    }
   }
   for(const f of running.files.filter(f=>media(f.name)&&!isSub(f.name))){
    for(const sub of running.files.filter(s=>isSub(s.name)&&(stem(s.name)===stem(f.name)||stem(s.name).startsWith(stem(f.name)+".")))){
     const url=playable.get(f.url);if(!url)continue;const key=url+"\n"+sub.url;if(!paired.has(key)){paired.add(key);emit({media:url,sub:sub.url});}
    }
   }
  }
  if(running.streaming){let done=false;let failure:unknown;running.done.then(()=>done=true,e=>{failure=e;done=true});while(!done){await scan();await Bun.sleep(150)}if(failure)throw failure}
  await scan();
 }else if(remote&&! /\.(m3u8|mpd)(?:[?#]|$)/i.test(source) && (forward||info.forward)){
  if(info.size){
   const cache=await progressive(source,name,info.size);servers.push(cache.server);emit({url:cache.url,name:source});return;
  }
  const running=await startRestreamServer({sourceUrl:new URL(source),host:"127.0.0.1",port:0,idleBytesPerSecond:1024,idleTickMs:250});servers.push(running.server);emit({url:running.localUrl,name:source});
 }else emit({url:source,name:source,direct:true});
}
for(const source of process.argv.slice(3)){try{await resolve(source)}catch(e){emit({error:String(e)})}}
process.on("SIGTERM",()=>{for(const s of servers)s.close();process.exit(0)});
if(emitted===0)emit({error:"No playable media found."});
if(servers.length===0)emit({done:true});else setInterval(()=>{},60000);
