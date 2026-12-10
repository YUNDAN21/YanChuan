declare module 'katex' {
  const katex: { renderToString(source: string, options: { displayMode: boolean; throwOnError: boolean; trust: boolean; maxExpand?: number; output: string }): string };
  export default katex;
}
