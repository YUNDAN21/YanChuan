import { createServer } from '../../node_modules/vite/dist/node/index.js';
// SSR checks exercise projections without a WebView, device or recognition model.
const server = await createServer({ configFile: false, server: { middlewareMode: true, ws: false }, appType: 'custom' });
try {
  const { runChecks } = await server.ssrLoadModule('/src/dev/checks.ts');
  console.log(JSON.stringify({ success: true, checks: await runChecks() }, null, 2));
} finally {
  await server.close();
}
