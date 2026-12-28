import license from '../../../../../LICENSE?raw';
import changelog from '../../../../../CHANGELOG.md?raw';
import { currentNotes } from './updates';
import { Markdown } from '../../Markdown';

export default function AboutDetails({ panel, version }: { panel: 'license' | 'guide' | 'changes'; version: string }) {
  if (panel === 'license') return <div className="about-reading">
    <strong>GNU 通用公共许可证第 3 版 · GPL-3.0-only</strong>
    <p>© 2026 YanChuan contributors。言川按本许可分发，不附带担保。</p>
    <p>第三方组件和模型遵循各自的许可。安装目录中的 THIRD-PARTY-UI-NOTICES.txt 和 THIRD-PARTY-RUST-NOTICES.txt 列出了前端和 Rust 依赖的许可声明。</p>
    <pre lang="en" tabIndex={0}>{license}</pre>
  </div>;
  if (panel === 'changes') {
    const notes = currentNotes(changelog, version);
    return <div className="about-reading">{notes
      ? <Markdown text={notes} />
      : <p>此版本没有单独的更新说明，可查看全部更新记录。</p>}</div>;
  }
  return <ol className="about-reading about-steps">
    <li><strong>下载识别模型</strong><p>在「设置 → 识别模型 → 管理识别模型」中选择模型和设备。首次使用可先选 0.6B，下载完成后点击「保存并使用」。</p></li>
    <li><strong>选择音源</strong><p>看视频选「系统声音」，现场访谈选「麦克风」。线上开会选「系统 + 麦克风」可同时记录双方。要在会后回听，请先到「音频设备」开启录音保存。</p></li>
    <li><strong>开始转写</strong><p>看视频时打开「实时字幕」并点击播放。开会时点击「开始录制」。已有文件可以点「导入录音」。</p></li>
    <li><strong>回听和整理</strong><p>点击转写正文定位录音，点击发言人标签更正归属。需要翻译、总结或问答时，在「设置 → AI 连接」中配置服务。</p></li>
  </ol>;
}
