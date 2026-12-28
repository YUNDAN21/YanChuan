import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
// @ts-expect-error The scaffold intentionally does not depend on @types/node.
import process from 'node:process';
const host = process.env.TAURI_DEV_HOST;
export default defineConfig({
  plugins: [{
    name: 'katex-woff2-only',
    enforce: 'pre',
    transform(source, id) {
      if (id.replaceAll('\\', '/').endsWith('/katex/dist/katex.min.css')) {
        return source.replace(/,\s*url\([^)]*\.(?:woff|ttf)\)\s*format\([^)]*\)/g, '');
      }
    },
  }, react()],
  clearScreen: false,
  server: { port: 5174, strictPort: true, host: host || '127.0.0.1', watch: { ignored: ['**/src-tauri/**'] } },
});
