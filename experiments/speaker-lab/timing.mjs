export const modes=['A','B','C','D'];
const intersects=(a,b)=>Math.max(0,Math.min(a.end,b.end)-Math.max(a.start,b.start));
export function align(data,truth){
 const ref=truth?.map(t=>({...t,speaker:t.voice+1}))||data.B?.rows||data.A?.rows||[];
 const result={};
 for(const k of modes){
  const rows=data[k]?.rows||[],pairs=new Map();let i=0;
  for(const r of rows){
   if(!r.speaker)continue;
   while(i<ref.length&&ref[i].end<=r.start)i++;
   for(let j=i;j<ref.length&&ref[j].start<r.end;j++){
    const t=ref[j];if(!t.speaker)continue;
    const id=r.speaker+'-'+t.speaker;
    pairs.set(id,{from:r.speaker,to:t.speaker,w:(pairs.get(id)?.w||0)+intersects(t,r)})
   }
  }
  const map=new Map(),used=new Set();
  for(const {from,to} of [...pairs.values()].sort((a,b)=>b.w-a.w)){
    if(!map.has(from)&&!used.has(to)){map.set(from,to);used.add(to)}
  }
  let laneEnds=[];
  result[k]=rows.map(r=>{
   let lane=laneEnds.findIndex(e=>e<=r.start+1e-6);if(lane<0)lane=laneEnds.length;laneEnds[lane]=r.end;
   return {...r,lane,aligned:!r.speaker?0:map.get(r.speaker)||100+r.speaker};
  });
 }
 return result;
}
export function differences(data,truth){
 const rows=align(data,truth);
 const list=modes.filter(k=>data[k]!=null).map(k=>rows[k]);
 if(list.length<2)return [];
 const events=[];
 list.forEach((a,i)=>a.forEach(x=>{events.push([x.start,i,1,x],[x.end,i,0,x])}));
 events.sort((a,b)=>a[0]-b[0]);
 const active=list.map(()=>new Set()),diff=[];
 for(let j=0;j<events.length;j++){
  const [t,i,on,row]=events[j];if(on)active[i].add(row);else active[i].delete(row);
  if(!events[j+1]||events[j+1][0]-t<.08)continue;
  const ids=active.map(s=>[...s].map(x=>x.aligned).sort().join(','));
  if(new Set(ids).size>1&&(!diff.length||t-diff.at(-1)>.65))diff.push(t)
 }
 return diff;
}
