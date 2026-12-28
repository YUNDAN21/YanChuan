import type { ChatContextUsage } from '../../protocol/types';

export const usageWarningThreshold = 80;

export type UsageLevel = 'normal' | 'warning' | 'over';

export const chatQuickQuestions = [
  '整理会议结论，标出原文时间',
  '列出待办事项、负责人和期限',
  '对比各位发言人的观点和分歧',
  '汇总关键数据和风险',
] as const;

export function numberText(value: number, digits = 0) {
  const options = { minimumFractionDigits: digits, maximumFractionDigits: digits, roundingMode: 'halfEven' };
  return value.toLocaleString('zh-CN', options);
}

export function usagePercent(usage: ChatContextUsage) {
  return usage.context_tokens > 0 ? Math.max(0, Math.min(100, 100 * usage.total_tokens / usage.context_tokens)) : 0;
}

export function usageLevel(usage?: ChatContextUsage): UsageLevel {
  if (!usage) return 'normal';
  if (usage.over_budget) return 'over';
  return usagePercent(usage) >= usageWarningThreshold ? 'warning' : 'normal';
}

export function usageDescription(usage: ChatContextUsage) {
  const n = (value = 0) => numberText(value);
  const level = usageLevel(usage);
  const lines = [
    `上下文预计占用：${n(usage.total_tokens)} / ${n(usage.context_tokens)} token（${numberText(usagePercent(usage), 1)}%）`,
    `输入约 ${n(usage.estimated_tokens)}，预留回答 ${n(usage.reserved_tokens)}`,
    `${usage.retrieval_mode ? '会议索引' : '会议原文'}约 ${n(usage.meeting_tokens)}，聊天约 ${n(usage.history_tokens)}，问题约 ${n(usage.question_tokens)}`,
  ];
  if (usage.retrieval_mode) lines.push(`原文约 ${n(usage.source_tokens)}（仅加载相关内容），查阅原文预留 ${n(usage.tool_tokens)}`);
  else if (usage.source_tokens) lines.push(`完整原文约 ${n(usage.source_tokens)}，本次提交全文`);
  lines.push(level === 'over'
    ? '已超出上限，可压缩聊天历史或调整容量'
    : level === 'warning'
      ? '接近上下文上限，可压缩聊天历史或调整容量'
      : '点击管理聊天压缩和容量');
  return lines.join('\n');
}
