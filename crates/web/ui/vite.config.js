import { createHash } from 'node:crypto';
import { gzipSync } from 'node:zlib';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import { defineConfig } from 'vite';

// `npm run dev` passes /api on to the simulator (`--web 8080`).
const reader = process.env.READER ?? 'http://localhost:8080';

/**
 * Leaves in dist/ what the firmware holds: three files, compressed. The page
 * asks for the other two by their hash, so browsers can keep them for good.
 */
function compressed() {
  return {
    name: 'compressed',
    enforce: 'post',
    generateBundle(_, bundle) {
      const bytes = (f) => Buffer.from(f.type === 'chunk' ? f.code : f.source);
      const page = bundle['index.html'];
      for (const name of ['app.js', 'app.css']) {
        const hash = createHash('sha256').update(bytes(bundle[name])).digest('hex').slice(0, 10);
        page.source = String(page.source).replace(`/${name}"`, `/${name}?v=${hash}"`);
      }
      for (const [name, file] of Object.entries(bundle)) {
        delete bundle[name];
        this.emitFile({ type: 'asset', fileName: `${name}.gz`, source: gzipSync(bytes(file), { level: 9 }) });
      }
    },
  };
}

export default defineConfig({
  plugins: [svelte(), compressed()],
  build: {
    outDir: '../dist',
    emptyOutDir: true,
    modulePreload: false,
    reportCompressedSize: false,
    rolldownOptions: { output: { entryFileNames: 'app.js', assetFileNames: 'app[extname]' } },
  },
  server: {
    proxy: {
      '/api': {
        target: reader,
        changeOrigin: true,
        // The reader answers its own page only.
        configure: (proxy) => proxy.on('proxyReq', (req) => req.removeHeader('origin')),
      },
    },
  },
});
