import { createServer } from "node:http";
import { open, mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, basename } from "node:path";

// A seekable, growing disk cache for compressed entries whose container needs
// random access (e.g. MP4 with the index at EOF). Start only on the first GET.
export async function progressive(source:string,name:string,size:number){
 const dir=await mkdtemp(join(tmpdir(),"myvid-entry-"));
 const file=await open(join(dir,"entry"),"w+");
 let available=0,demand=0,started=false,done=false,error:unknown=null,closed=false;
 const controller=new AbortController();
 const ahead=32*1024*1024;
 async function produce(){
  for(let attempt=0;attempt<4&&!closed;attempt++){
  try{
   const response=await fetch(source,{signal:controller.signal});
   if(!response.ok||!response.body)throw Error("Archive entry download failed");
   const reader=response.body.getReader();
   let replay=0;
   const compare=Buffer.allocUnsafe(65536);
   try{
    while(!closed){
     const chunk=await reader.read();if(chunk.done)break;
     let offset=0;
     // A non-resumable origin may restart at byte zero. Verify its prefix
     // against the existing disk cache before appending any new bytes.
     while(replay<available&&offset<chunk.value.length){
      const n=Math.min(compare.length,available-replay,chunk.value.length-offset);
      const got=await file.read(compare,0,n,replay);
      if(got.bytesRead!==n||!compare.subarray(0,n).equals(Buffer.from(chunk.value.buffer,chunk.value.byteOffset+offset,n)))throw Error("Origin changed during retry");
      replay+=n;offset+=n;
     }
     while(offset<chunk.value.length&&!closed){
      const slow=available-demand>=ahead;
      const n=Math.min(chunk.value.length-offset,slow?256:65536);
      const result=await file.write(chunk.value,offset,n,available);
      if(result.bytesWritten<=0)throw Error("Cache write failed");
      offset+=result.bytesWritten;available+=result.bytesWritten;replay+=result.bytesWritten;
      if(available>size)throw Error("Archive entry exceeds declared size");
      if(slow)await Bun.sleep(250);
     }
    }
   }finally{reader.releaseLock()}
   if(!closed&&available!==size)throw Error("Archive entry ended early");
   done=true;return;
  }catch(e){if(closed)break;if(String(e).includes("Origin changed")||attempt===3){error=e;break}await Bun.sleep(250*(attempt+1));}
  }
  done=true;
 }
 const server=createServer(async(req,res)=>{
  try{
   if(req.method!=="GET"&&req.method!=="HEAD"){res.writeHead(405);res.end();return}
   let start=0,end=size-1;
   const range=req.headers.range;
   if(range){
    const m=/^bytes=(\d*)-(\d*)$/.exec(range);
    if(!m||(!m[1]&&!m[2])){res.writeHead(416,{"Content-Range":`bytes */${size}`});res.end();return}
    if(!m[1])start=Math.max(0,size-Number(m[2]));
    else{start=Number(m[1]);if(m[2])end=Math.min(end,Number(m[2]));}
   }
   if(!Number.isSafeInteger(start)||!Number.isSafeInteger(end)||start<0||start>=size||end<start){res.writeHead(416,{"Content-Range":`bytes */${size}`});res.end();return}
   res.writeHead(range?206:200,{"Accept-Ranges":"bytes","Content-Length":end-start+1,...(range?{"Content-Range":`bytes ${start}-${end}/${size}`}:{})});
   if(req.method==="HEAD"){res.end();return}
   demand=Math.max(demand,start);
   if(!started){started=true;void produce()}
   const buf=Buffer.allocUnsafe(65536);
   for(let pos=start;pos<=end&&!res.destroyed&&!closed;){
    if(error)throw error;
    if(pos>=available){if(done)throw Error("Cache ended early");await Bun.sleep(25);continue}
    const n=Math.min(buf.length,end-pos+1,available-pos);
    const {bytesRead}=await file.read(buf,0,n,pos);
    if(!bytesRead)throw Error("Cache read failed");
    pos+=bytesRead;demand=Math.max(demand,pos);
    // Copy only if Node retains the buffer after write; await completion before reuse.
    await new Promise<void>((resolve,reject)=>res.write(buf.subarray(0,bytesRead),e=>e?reject(e):resolve()));
   }
   if(!res.destroyed)res.end();
  }catch(e){if(!res.destroyed)res.destroy(e instanceof Error?e:undefined)}
 });
 await new Promise<void>((resolve,reject)=>{server.once("error",reject);server.listen(0,"127.0.0.1",resolve)});
 server.once("close",()=>{closed=true;controller.abort();void file.close()});
 return {server,url:`http://127.0.0.1:${(server.address() as any).port}/${encodeURIComponent(basename(name))}`};
}
