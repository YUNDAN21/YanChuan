const fs=require('fs');
const start=performance.now();
const bytes=fs.readFileSync(process.argv[2]);
if(bytes.readUInt32LE(24)!==16000||bytes.readUInt16LE(22)!==1||bytes.readUInt16LE(34)!==16)throw Error('PCM input');
let i=12;
while(i+8<=bytes.length&&bytes.toString('ascii',i,i+4)!=='data'){
 const n=bytes.readUInt32LE(i+4);i+=8+n+(n%2)
}
if(i+8>bytes.length)throw Error('Missing audio');
const raw=new Int16Array(bytes.buffer,bytes.byteOffset+i+8,Math.min(bytes.length-i-8,bytes.readUInt32LE(i+4))/2);
const samples=new Float32Array(raw.length);
for(let j=0;j<samples.length;j++)samples[j]=raw[j]/32768;
const model=require('./dedicated.cjs')();
const rows=model(samples);
console.log(JSON.stringify({rows,ms:performance.now()-start,mb:process.resourceUsage().maxRSS/1024}));