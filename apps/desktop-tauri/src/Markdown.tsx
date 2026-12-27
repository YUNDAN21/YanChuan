import MarkdownIt from 'markdown-it';
import katex from 'katex';
import { openUrl } from '@tauri-apps/plugin-opener';
import { useMemo, useRef } from 'react';
import { isTauri } from './bridge';
import { installTimestampRule } from './features/playback/timestamp';
import 'katex/dist/katex.min.css';

export const formulaCopy = (latex: string, display: boolean) => display ? '$$\n' + latex.trim() + '\n$$' : '$' + latex.trim() + '$';
// Code, escaped backslashes and unclosed math stay literal, as in WinUI.
export function normalizeMath(source: string, clipboard = false): string {
  let output = '', index = 0, fence = '', fenceLength = 0;
  while (index < source.length) {
    if (index === 0 || source[index - 1] === '\n') {
      const end = source.indexOf('\n', index), limit = end < 0 ? source.length : end;
      const line = source.slice(index, limit);
      const match = /^ {0,3}(\x60{3,}|~{3,})(.*)$/.exec(line);
      if (match) {
        const marker = match[1];
        if (!fence && clipboard && /^(math|latex|tex)$/.test(match[2].trim())) {
          const remainder = source.slice(limit + 1);
          const close = new RegExp('^ {0,3}' + marker[0] + '{' + marker.length + ',} *\\r?$', 'm').exec(remainder);
          if (close) { output += formulaCopy(remainder.slice(0, close.index), true); index = limit + 1 + close.index + close[0].length; continue; }
        }
        if (!fence) { fence = marker[0]; fenceLength = marker.length; }
        else if (marker[0] === fence && marker.length >= fenceLength && !match[2].trim()) fence = '';
        output += line; index = limit; if (source[index] === '\n') output += source[index++]; continue;
      }
      if (fence) { output += line; index = limit; if (source[index] === '\n') output += source[index++]; continue; }
    }
    if (source.charCodeAt(index) === 96) {
      const start = index; while (source.charCodeAt(index) === 96) index++;
      const marker = source.slice(start, index), close = source.indexOf(marker, index);
      if (close >= 0) { output += source.slice(start, close + marker.length); index = close + marker.length; }
      else output += marker;
      continue;
    }
    if (source[index] === '\\' && source[index + 1] === '\\') { output += '\\\\'; index += 2; continue; }
    if (source[index] === '\\' && ['(', '['].includes(source[index + 1])) {
      const display = source[index + 1] === '[';
      const close = source.indexOf(display ? '\\]' : '\\)', index + 2);
      if (close >= 0) { output += (display ? '\n' : '') + formulaCopy(source.slice(index + 2, close), display) + (display ? '\n' : ''); index = close + 2; continue; }
    }
    if (clipboard && source[index] === '$' && source[index - 1] !== '\\') {
      const display = source[index + 1] === '$', marker = display ? '$$' : '$';
      const close = mathEnd(source, index + marker.length, marker);
      if (close >= 0) { output += formulaCopy(source.slice(index + marker.length, close), display); index = close + marker.length; continue; }
    }
    output += source[index++];
  }
  return output;
}
export const formatClipboard = (source: string) => normalizeMath(source, true);
function mathEnd(source: string, from: number, marker: string) {
  for (let index = from; index < source.length; index++) {
    if (source[index] === '\\') { index++; continue; }
    if (source.startsWith(marker, index)) return index;
    if (marker === '$' && source[index] === '\n') return -1;
  }
  return -1;
}
const md = new MarkdownIt({ html: false, linkify: true, typographer: false });
function formula(source: string, display: boolean) {
  const copy = formulaCopy(source, display);
  let html = md.utils.escapeHtml(copy);
  if (source.trim() && source.length <= 12000) {
    try { html = katex.renderToString(source, { displayMode: display, throwOnError: true, trust: false, maxExpand: 1000, output: 'htmlAndMathml' }); }
    catch { /* Unsupported formulas remain selectable LaTeX. */ }
  }
  return '<span class="formula' + (display ? ' display' : '') + '" data-copy="' + md.utils.escapeHtml(copy) + '" title="' + md.utils.escapeHtml(source) + '">' + html + '</span>';
}
md.inline.ruler.before('escape', 'math', (state, silent) => {
  const start = state.pos;
  if (state.src[start] !== '$' || state.src[start + 1] === '$') return false;
  const end = mathEnd(state.src, start + 1, '$');
  if (end <= start + 1) return false;
  if (!silent) { const token = state.push('math', '', 0); token.content = state.src.slice(start + 1, end); }
  state.pos = end + 1; return true;
});
md.renderer.rules.math = (tokens, index) => formula(tokens[index].content, false);
md.block.ruler.before('fence', 'math_block', (state, start, end, silent) => {
  const first = state.src.slice(state.bMarks[start] + state.tShift[start], state.eMarks[start]).trim();
  if (!first.startsWith('$$')) return false;
  const content: string[] = []; let tail = first.slice(2), line = start;
  if (tail.endsWith('$$') && tail.length >= 2) content.push(tail.slice(0, -2));
  else {
    if (tail) content.push(tail);
    for (line = start + 1; line < end; line++) {
      tail = state.src.slice(state.bMarks[line] + state.tShift[line], state.eMarks[line]);
      if (tail.trimEnd().endsWith('$$')) { content.push(tail.trimEnd().slice(0, -2)); break; }
      content.push(tail);
    }
    if (line >= end) return false;
  }
  if (silent) return true;
  const token = state.push('math_block', '', 0); token.block = true; token.content = content.join('\n'); token.map = [start, line + 1]; state.line = line + 1; return true;
}, { alt: ['paragraph', 'reference', 'blockquote', 'list'] });
md.renderer.rules.math_block = (tokens, index) => formula(tokens[index].content, true) + '\n';
const fenceRenderer = md.renderer.rules.fence!;
md.renderer.rules.fence = (tokens, index, ...rest) => /^(math|latex|tex)$/.test(tokens[index].info.trim()) ? formula(tokens[index].content, true) + '\n' : fenceRenderer(tokens, index, ...rest);
md.renderer.rules.image = (tokens, index) => md.utils.escapeHtml(tokens[index].content);
md.core.ruler.after('inline', 'task-list', state => {
  state.tokens.forEach((token, index) => {
    if (token.type !== 'inline' || state.tokens[index - 2]?.type !== 'list_item_open') return;
    const first = token.children?.[0];
    if (first?.type === 'text' && /^\[[ xX]\] /.test(first.content)) first.content = (first.content[1] === ' ' ? '☐ ' : '☑ ') + first.content.slice(4);
  });
});
installTimestampRule(md, 'task-list');
md.renderer.rules.link_open = (tokens, index, options, _env, renderer) => {
  const token = tokens[index];
  if (!/^(https?:|mailto:)/i.test(String(token.attrGet('href') ?? ''))) token.attrSet('href', '');
  token.attrSet('rel', 'noreferrer noopener');
  return renderer.renderToken(tokens, index, options);
};
export const renderMarkdown = (source: string, interactiveTimestamps = false) =>
  md.render(normalizeMath(source), { interactiveTimestamps });

export function selectedText(selection: Selection): string {
  const range = selection.getRangeAt(0).cloneRange();
  for (const edge of ['start', 'end'] as const) {
    const node = edge === 'start' ? range.startContainer : range.endContainer;
    const formula = (node instanceof Element ? node : node.parentElement)?.closest('.formula');
    if (formula) { if (edge === 'start') range.setStartBefore(formula); else range.setEndAfter(formula); }
  }
  const fragment = range.cloneContents();
  function serialize(node: Node): string {
    if (node.nodeType === Node.TEXT_NODE) return node.textContent === '\n' ? '' : node.textContent ?? '';
    if (!(node instanceof Element)) return Array.from(node.childNodes).map(serialize).join('');
    if (node.matches('.formula')) return (node as HTMLElement).dataset.copy ?? '';
    if (node.tagName === 'BR') return '\n';
    if (node.tagName === 'PRE') return (node.textContent ?? '') + '\n';
    if (node.tagName === 'TR') return Array.from(node.children).map(serialize).join('    │    ') + '\n';
    const text = Array.from(node.childNodes).map(serialize).join('');
    if (node.tagName === 'LI') {
      const parent = node.parentElement;
      const marker = parent?.tagName === 'OL' ? String(Array.from(parent.children).indexOf(node) + Number(parent.getAttribute('start') ?? 1)) + '.  ' : '•  ';
      return (/^[☑☐]/.test(text) ? '' : marker) + text.replace(/\n+$/, '') + '\n';
    }
    return /^(P|H[1-6])$/.test(node.tagName) ? text + '\n' : text;
  }
  return serialize(fragment).replace(/\n+$/, '');
}
export function Markdown({ text, onError, onSeekTime }: {
  text: string;
  onError?: (error: unknown) => void;
  onSeekTime?: (seconds: number) => void;
}) {
  const interactive = Boolean(onSeekTime);
  const html = useMemo(() => renderMarkdown(text, interactive), [text, interactive]);
  const container = useRef<HTMLDivElement>(null);
  return <div ref={container} className="markdown" tabIndex={0} dangerouslySetInnerHTML={{ __html: html }} onKeyDown={event => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'a') {
      event.preventDefault(); const range = document.createRange(); range.selectNodeContents(container.current!); const selection = getSelection(); selection?.removeAllRanges(); selection?.addRange(range);
    }
  }} onClick={event => {
    const timestamp = (event.target as Element).closest<HTMLButtonElement>('button.timestamp-button[data-timestamp-seconds]');
    if (timestamp && onSeekTime) {
      if (event.detail > 0 && window.getSelection()?.isCollapsed === false) return;
      const seconds = Number(timestamp.dataset.timestampSeconds);
      if (Number.isFinite(seconds)) {
        event.preventDefault();
        onSeekTime(seconds);
      }
      return;
    }
    const target = (event.target as Element).closest('a');
    if (target) {
      event.preventDefault(); const href = target.getAttribute('href') ?? '';
      if (/^(https?:|mailto:)/i.test(href)) {
        if (isTauri) void openUrl(href).catch(onError);
        else if (import.meta.env.DEV) window.open(href, '_blank', 'noopener,noreferrer');
      }
    }
  }} onCopy={event => {
    const selection = getSelection(); if (!selection?.rangeCount || selection.isCollapsed) return;
    event.preventDefault(); event.clipboardData.setData('text/plain', selectedText(selection));
  }} />;
}
