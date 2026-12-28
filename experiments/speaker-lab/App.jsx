import React,{useMemo,useRef,useState} from 'react';
import {createRoot} from 'react-dom/client';
import {invoke} from '@tauri-apps/api/core';
import {align,differences,modes} from './timing.mjs';
import {fixtures} from './fixtures';
const {examples,summary,terms,stats,meetings,files}=fixtures;
const native=!!window.__TAURI_INTERNALS__;
const names={A:'原始分段',B:'增强分段',C:'轻量聚类',D:'专用模型'};
const titles={overlap:'重叠发言',noise8:'强噪声',fast25:'快速交替',clean:'安静环境'};
const pal=['#217b76','#526bd1','#bd6b29','#9b56a3','#398ebe','#9c6138','#b34465','#527a32'];
const fmt=t=>Math.floor(t/60).toString().padStart(2,'0')+':'+(Math.max(0,t)%60).toFixed(1).padStart(4,'0');
const sec=t=> t<1000?Math.round(t)+' ms':(t/1000).toFixed(1)+' s';
function Timing({data,truth,length,cursor,jump,zoom}){
 const rows=useMemo(()=>align(data,truth),[data,truth]);
 const pos=Math.min(Math.max(cursor-zoom/2,0),Math.max(0,length-zoom));
 const w=Math.min(length,zoom);
 const x=t=>((t-pos)/w*100)+'%';
 function track(key,name,parts){
   const visible=parts.filter(r=>r.start<pos+w&&r.end>pos);
   const n=Math.max(1,...visible.map(r=>1+r.lane));
   return <div className="track" key={key}><strong><b>{key}</b>{name}</strong>
   <div className="lane" style={{height:Math.min(n,4)*26+5}} onClick={e=>{const a=e.currentTarget.getBoundingClientRect();jump(pos+w*(e.clientX-a.left)/a.width)}}>
   {visible.map((r,i)=><span key={i} title={fmt(r.start)+' – '+fmt(r.end)+'  '+(r.speaker?'组 '+r.speaker:'待确认')}
    style={{left:x(r.start),width:(r.end-r.start)/w*100+'%',top:3+26*Math.min(r.lane,3),background:r.aligned?pal[(r.aligned-1)%pal.length]:'#86929e'}}>{r.speaker?'组 '+r.speaker:'?'}</span>)}
   <i style={{left:x(cursor)}}/></div></div>
 }
 let last=[];
 const labels=(truth||[]).map(t=>{let lane=last.findIndex(e=>e<=t.start);if(lane<0)lane=last.length;last[lane]=t.end;return {...t,lane,speaker:t.voice+1,aligned:t.voice+1}});
 return <div><div className="ticks">{Array.from({length:6},(_,i)=><small key={i}>{fmt(pos+i*w/5)}</small>)}</div>
 {truth&&track('✓','合成标注',labels)}
 {modes.map(k=>track(k,names[k],rows[k]))}</div>
}
function Lab({visible}){
 const [item,setItem]=useState(fixtures.local||examples.overlap),[cursor,set]=useState(fixtures.local?557:2.3),[zoom,z]=useState(40);
 const [busy,run]=useState(''),[message,note]=useState(''),[playing,play]=useState(false);
 const sound=useRef(),cancel=useRef(false),session=useRef(0);
 const {data={},duration:length,truth,peaks}=item;
 const diff=useMemo(()=>differences(data,truth),[data,truth]);
 const pos=Math.min(Math.max(cursor-zoom/2,0),Math.max(0,length-zoom)),width=Math.min(zoom,length);
 function quiet(){session.current++;sound.current?.close().catch(()=>{});sound.current=null;play(false)}
 React.useEffect(()=>()=>quiet(),[]);
 React.useEffect(()=>{if(!visible)quiet()},[visible]);
 function jump(t){quiet();set(Math.max(0,Math.min(length,t)))}
 function change(next){quiet();setItem(next);set(Math.min(2.3,next.duration/2));z(40);note('')}
 async function analyze(action){
    if(playing||busy)return;
    if(item===fixtures.local&&action!=='pick'){note('请先选择对应的本机录音。');return}
    quiet();cancel.current=false;note('');run('读取音频');
    try{
      let source=item;
      if(action==='pick'||titles[item.name]){
        const a=await invoke('perform',{kind:action==='pick'?action:item.name});
        if(!a)return;
        if(action==='pick'){source={...a,data:{}};change(source)}
      }
      const tasks=action==='pick'||action==='all'?modes:[action];
      for(const [i,kind] of tasks.entries()){
        if(cancel.current)break;
        run((i+1)+' / '+tasks.length+'　'+(names[kind]||'本机转写'));
        try{
         const response=await invoke('perform',{kind});
         if(cancel.current)break;
         if(kind==='text')setItem(prev=>({...prev,transcript:response.rows}));
         else setItem(prev=>({...prev,data:{...prev.data,[kind]:response}}));
        }catch(e){note(String(e));if(cancel.current)break}
      }
    }catch(e){note(String(e))}finally{run('');if(cancel.current)note('已停止，保留已完成的对比结果。')}
 }
 async function listen(){
   if(busy)return;
   if(item===fixtures.local){note('请先选择对应的本机录音。');return}
   if(playing){quiet();return}
   const token=++session.current;const ctx=new AudioContext();sound.current=ctx;play(true);
   try{
    await ctx.resume();
    if(token!==session.current)return;
    if(titles[item.name])await invoke('perform',{kind:item.name});
    if(token!==session.current)return;
    const b=await invoke('clip',{start:cursor});
    if(token!==session.current)return;
    const raw=new Int16Array(b);if(!raw.length){quiet();return}
    const wave=ctx.createBuffer(1,raw.length,16000),v=wave.getChannelData(0);
    for(let i=0;i<v.length;i++)v[i]=raw[i]/32768;
    const src=ctx.createBufferSource();src.buffer=wave;src.connect(ctx.destination);
    src.onended=()=>{if(token===session.current)quiet()};src.start()
   }catch(e){quiet();note(String(e))}
 }
 const lines=(item.transcript||truth||[]).filter(t=>cursor>=t.start&&cursor<t.end);
 const overview=useMemo(()=>Array.from({length:500},(_,j)=>Math.max(0,...peaks.slice(Math.floor(j*peaks.length/500),Math.max(1,Math.ceil((j+1)*peaks.length/500))))),[peaks]);
 return <>
 <section className="toolbar"><div>{fixtures.local&&<button disabled={!!busy||playing} className={item===fixtures.local?'active':''} onClick={()=>{change(fixtures.local);set(557)}}>本机会议</button>}{Object.entries(titles).map(([key,t])=><button key={key} disabled={!!busy||playing} className={key===item.name?'active':''} onClick={()=>change(examples[key])}>{t}</button>)}</div>
 {native&&<div><button disabled={!!busy} onClick={()=>analyze('pick')}>＋ 选择本机录音</button>
 {busy?<button className="primary" onClick={()=>{cancel.current=true;invoke('cancel')}}>停止分析</button>:<button className="primary" onClick={()=>analyze('all')}>重新分析</button>}</div>}</section>
 <section className="card"><div className="line"><h2>{titles[item.name]||item.name}</h2>
 <div className="status">{busy||message||('时长 '+fmt(length)+'　·　'+diff.length+' 个差异位置')}</div></div>
 <div className="overview"><svg viewBox="0 0 1000 60" preserveAspectRatio="none">
 {overview.map((v,i)=><path stroke="#41948a" strokeWidth="1.5" key={i} d={'M'+2*i+' '+(30-28*Math.sqrt(v/32768))+'v'+56*Math.sqrt(v/32768)}/>)}</svg>
 <div style={{left:pos/length*100+'%',width:width/length*100+'%'}}/><i style={{left:cursor/length*100+'%'}}/>
 <input aria-label="定位音频" type="range" min="0" max={length} step=".01" value={cursor} onChange={e=>jump(+e.target.value)}/></div>
 <Timing {...{data,truth,length,cursor,jump,zoom}}/>
 <div className="line tools"><div><strong>{fmt(cursor)}</strong>　<button disabled={!diff.length} onClick={()=>jump(diff.findLast(t=>t<cursor-.05)??diff.at(-1))}>← 上一处差异</button>
 <button disabled={!diff.length} onClick={()=>jump(diff.find(t=>t>cursor+.05)??diff[0])}>下一处差异 →</button>
 {native&&<button disabled={!!busy} onClick={listen}>{playing?'停止播放':'▶ 试听 8 秒'}</button>}</div>
 <div>可视范围　{[10,40,120,length].map((n,i)=><button key={i} className={zoom===n?'active':''} onClick={()=>z(n)}>{i===3?'全程':n+'s'}</button>)}</div></div>
 <div className="quote"><small>{item.transcript?'本机转写':truth?'合成原稿':'本地文件'}</small>
 <div>{lines.map((t,i)=><p key={i}>{t.text||t.phrase}</p>)}{!lines.length&&(truth||item.transcript?'此处没有文字':native?'选择「生成转写」后，可在此查看本机识别的内容。':'仅显示本地计算的分段与分组，未嵌入原音、正文或姓名。')}</div>
 {native&&<button disabled={!!busy} onClick={()=>analyze('text')}>生成转写</button>}</div>
 </section>
 <div className="metrics">{modes.map(k=>{
  const o=data[k];return <section className="card" key={k}><div className="line"><h3>{k}　{names[k]}</h3>{native&&<button disabled={!!busy} onClick={()=>analyze(k)}>重跑</button>}</div>
  {o?<><strong className="metric">{new Set(o.rows.map(r=>r.speaker).filter(Boolean)).size}<small> 组　{ o.rows.length } 段</small></strong>
   <div className="line"><span>{sec(o.ms)}</span><span>{Math.round(o.mb)} MiB</span><span>待定 {o.rows.filter(r=>!r.speaker).length}</span></div></>:<p>等待分析</p>}</section>
 })}</div>
 <footer>同色表示时间重合最多的匹配组，编号沿用各自结果。分组数不代表人数。灰色为待确认，空白表示未输出该段。点击时间线可定位。</footer>
 </>
}
function Dashboard(){
 const [page,switchPage]=useState(0);
 return <><header><div className="brand">川</div><div><h1>说话人区分实验室</h1><small>言川　/　0.6.0　/　{native?'本机离线分析':'离线实验报告'}</small></div>
 <nav>{['时间线','词库核对','评测结果'].map((n,i)=><button className={page===i?'active':''} key={n} onClick={()=>switchPage(i)}>{n}</button>)}</nav></header>
 <main><div hidden={page!==0}><Lab visible={page===0}/></div>{page===1?<Terms/>:page===2?<Report/>:null}</main></>
}
function Terms(){
 const [group,set]=useState('with-conflict'),s=stats[group];
 return <section className="card"><h2>同一句话，哪些改动应该由人确认？</h2><p>场景词与保守提示同时启用时，正文保留初次读法。建议仅供核对。下表使用固定合成语音。</p>
 <div>{['with-conflict','with-target','without-conflict','without-target'].map((g,i)=><button key={g} className={g===group?'active':''} onClick={()=>set(g)}>{['有场景 · 干扰','有场景 · 目标','无场景 · 干扰','无场景 · 目标'][i]}</button>)}</div>
 <h3>{group.includes('conflict')?'错误引入目标词':'命中目标词'}　旧版 {s.prev}/{s.n}　候选正文 {s.auto}/{s.n}　建议 {s.suggestion}/{s.n}</h3>
 <table><thead><tr>{['合成参考','旧版场景词','候选版正文','提示建议'].map(s=><th key={s}>{s}</th>)}</tr></thead>
 <tbody>{terms.filter(t=>t.group===group).map((t,i)=><tr key={i}>{[t.truth,t.prev,t.final,t.suggestion||'—'].map((v,k)=><td key={k} className={v.includes(t.check)&&k?'accent':''}>{v}</td>)}</tr>)}</tbody></table></section>
}
function Report(){
 const [i,pick]=useState(-1);
 const source=i<0?summary:files[i];
 return <><section className="card"><div className="line"><h2>有标注的合成语音</h2><select value={i} onChange={e=>pick(+e.target.value)}><option value={-1}>全部 19 组</option>{files.map((f,i)=><option key={i} value={i}>{titles[f.name]||f.name}</option>)}</select></div>
 <table><thead><tr>{['方案','命中发言','DER ↓','合并','漏分','待定','错组','额外段','命中边界'].map(s=><th key={s}>{s}</th>)}</tr></thead><tbody>
 {[...modes,'liveA','liveB'].map(k=>{const r=source[k];return <tr key={k}>{[names[k]||'实时注入 '+k.at(-1),r.hits+'/'+r.n,r.der.toFixed(2)+'%',r.merged,r.missed,r.unknown,r.wrong,r.extras,r.boundaries].map((v,j)=><td key={j}>{v}</td>)}</tr>})}</tbody></table>
 <p>DER 按 10 毫秒计算，计入重叠和静音误报。A、B 文件切段包含静音，C、D 可输出空白，时长指标受此影响。边界容差为 ±0.5 秒。合成音色不代表真实会议准确率。</p></section>
 <section className="card"><h2>真实录音 · 只读统计</h2><p>两场会议没有人工标注。这里统计分段器输出，尚未剔除没有文字的窗口。时长仅含分组分析，无转写。D 使用独立进程和 CPU，包含模型加载。</p>
 <table><thead><tr>{['录音','方案','分组','段数','待定','短于 0.5 秒','用时','峰值内存'].map(x=><th key={x}>{x}</th>)}</tr></thead><tbody>
 {meetings.flat().map(r=><tr key={r.id+r.mode}>{[r.id+' · '+Math.round(r.length/60)+' 分',names[r.mode],r.groups,r.rows,r.unassigned,r.short,sec(r.ms),Math.round(r.mb)+' MiB'].map((v,i)=><td key={i}>{v}</td>)}</tr>)}</tbody></table></section></>
}
createRoot(document.getElementById('root')).render(<Dashboard/>);
if(native&&window.__VERIFY_SAMPLES__)setTimeout(async()=>{
 let ok=false;
 try{
   const sample=await invoke('perform',{kind:'clean'});
   if(!document.querySelector('h2')||!sample.duration)throw Error();
   for(const kind of modes){
     const result=await invoke('perform',{kind});
     if(!result.rows.length||!Number.isFinite(result.rows[0].start))throw Error();
   }
   ok=true;
 }finally{await invoke('verified',{ok})}
},500);
