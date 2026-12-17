import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// `npm run dev` talks to a Hydrai running on :7733.
const target = process.env.HYDRAI_URL || 'http://127.0.0.1:7733';

export default defineConfig({
  plugins: [svelte()],
  server: {
    port: 5173,
    proxy: { '/api': target, '/v1': target, '/healthz': target },
  },
  build: {
    outDir: 'dist',
    assetsInlineLimit: 0, // no inline data: scripts, so the strict CSP holds
    chunkSizeWarningLimit: 300,
  },
});
