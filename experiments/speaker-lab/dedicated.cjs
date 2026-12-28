// Optional experiment only. No model or native dependency is shipped with YanChuan.
const path=require("node:path");
const root=process.env.LAB_MODELS||path.join(__dirname,"models");
const {OfflineSpeakerDiarization}=require(path.join(root,"sherpa-onnx-node","non-streaming-speaker-diarization.js"));
module.exports=function(){
 const engine=new OfflineSpeakerDiarization({
  segmentation:{pyannote:{model:path.join(root,"sherpa-onnx-pyannote-segmentation-3-0","model.onnx"),windowShiftRatio:0.5},numThreads:3,provider:"cpu",debug:false},
  embedding:{model:path.join(root,"eres2net.onnx"),numThreads:3,provider:"cpu",debug:false},
  clustering:{numClusters:-1,threshold:0.5},minDurationOn:0.18,minDurationOff:0.25
 });
 if(engine.sampleRate!==16000)throw Error("Expected 16 kHz");
 return samples=>engine.process(samples).map(({start,end,speaker})=>({start,end,speaker:speaker+1})).sort((a,b)=>a.start-b.start)
}