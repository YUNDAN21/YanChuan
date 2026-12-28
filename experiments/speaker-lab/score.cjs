// Exact 10 ms frame score, including overlapped speech, with one mapping per recording.
function best(matrix,n){
 let dp=new Float64Array(1<<n);
 for(const row of matrix){
  const next=dp.slice();
  for(let k=0;k<n;k++)for(let j=0;j<dp.length;j++)if(!(j&1<<k))next[j|1<<k]=Math.max(next[j|1<<k],dp[j]+row[k]);
  dp=next
 }
 return Math.max(...dp)
}
function score(truth,rows){
 const ids=[...new Set(truth.map(t=>t.voice))],groups=[...new Set(rows.map(t=>t.speaker).filter(Boolean))];
 if(ids.length>10||!ids.length)throw Error("Only small labelled fixtures are supported");
 const weights=()=>groups.map(()=>ids.map(()=>0)),hit=weights(),time=weights();
 const overlap=(a,b)=>Math.max(0,Math.min(a.end,b.end)-Math.max(a.start,b.start));
 let merged=0,missed=0,unknown=0,used=new Set();
 const assigned=new Set();
 const matches=truth.map(t=>{
  const distance=row=>Math.abs(t.start-row.start)+Math.abs(t.end-row.end);
  const top=rows.reduce((a,b)=>{
   if(!a) return b;
   const more=overlap(t,b)-overlap(t,a);
   if(more) return more>0?b:a;
   const closer=distance(a)-distance(b);
   if(closer) return closer>0?b:a;
   return assigned.has(a)&&!assigned.has(b)?b:a;
  },null);
  if(top&&overlap(t,top)>0) assigned.add(top);
  return top;
 });
 for(const [i,t] of truth.entries()){
  const top=matches[i];
  if(!top||!overlap(t,top)){missed++;continue}
  used.add(top);
  if(overlap(t,top)<(t.end-t.start)*.5){missed++;continue}
  if(truth.some((o,j)=>i!==j&&matches[j]===top&&overlap(o,top)>(o.end-o.start)*.25)){merged++;continue}
  if(!top.speaker){unknown++;continue}
  hit[groups.indexOf(top.speaker)][ids.indexOf(t.voice)]++
 }
 const end=Math.max(...truth.map(t=>t.end),...rows.map(t=>t.end));
 let ref=0,fa=0,fn=0,both=0;
 for(let i=0;i<end*100;i++){
  const at=t=>t.start<=(i+.5)/100&&t.end>(i+.5)/100;
  const r=new Set(truth.filter(at).map(t=>t.voice)),h=new Set(rows.filter(at).map(t=>t.speaker).filter(Boolean));
  ref+=r.size;fa+=Math.max(0,h.size-r.size);fn+=Math.max(0,r.size-h.size);both+=Math.min(h.size,r.size);
  for(const k of h)for(const v of r)time[groups.indexOf(k)][ids.indexOf(v)]++;
 }
 const hits=best(hit,ids.length),confused=both-best(time,ids.length);
 const cuts=rows.slice(1).map(t=>t.start);let boundaries=0;
 for(let j=1;j<truth.length;j++){
  const at=truth[j].start, earliest=Math.min(at,truth[j-1].end);
  const k=cuts.findIndex(c=>c>=earliest-.5&&c<=at+.5);if(k>=0){cuts.splice(k,1);boundaries++}
 }
 return {n:truth.length,hits,merged,missed,unknown,wrong:truth.length-hits-merged-missed-unknown,extras:rows.length-used.size,groups:groups.length,rows:rows.length,ref,fa,fn,confused,der:100*(fa+fn+confused)/ref,boundaries,fp:cuts.length};
}
module.exports=score;
