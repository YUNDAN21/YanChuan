import type { ModelDownload } from '../protocol/types';

export function downloadProgress(download: ModelDownload) {
  const total = download.total ?? 0;
  if (download.state === 'downloading' && total <= 0) return undefined;
  if (total > 0) return Math.min(100, Math.max(0, 100 * (download.current ?? 0) / total));
  return download.state === 'completed' ? 100 : 0;
}

function size(bytes: number) {
  if (bytes > 0 && bytes < 1_000_000) return (bytes / 1000).toFixed(1) + ' KB';
  return (bytes / 1_000_000).toFixed(1) + ' MB';
}

export function TaskProgress({ label, percent, detail, name }: {
  label: string; percent?: number | null; detail?: string; name: string;
}) {
  const value = percent == null ? undefined : Math.min(100, Math.max(0, percent));
  return <div className="task-progress">
    <div className="task-progress-line">
      <span role="status">{label}</span>
      {detail && <span className="task-progress-detail">{detail}</span>}
      {value !== undefined && <strong>{Math.floor(value * 10) / 10}%</strong>}
    </div>
    <progress aria-label={name} max={100} value={value} />
  </div>;
}

export function DownloadProgress({ download }: { download: ModelDownload }) {
  const { target, current, total, message } = download;
  const title = target === 'speakers' ? '声纹识别模型' : '语音识别模型';
  const measured = current != null && total != null && total > 0;
  const label = measured ? message || title : message || '正在准备下载…';
  return <TaskProgress name={title + '下载进度'}
    label={target === 'speakers' ? '声纹识别模型 · ' + label : label}
    detail={measured ? size(current) + ' / ' + size(total) : undefined}
    percent={downloadProgress(download)} />;
}
