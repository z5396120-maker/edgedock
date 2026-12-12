import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  server: {
    port: 5173,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:3456',
        changeOrigin: true,
        // The backend only accepts requests from its own page; the dev server stands in for it.
        headers: { origin: 'http://127.0.0.1:3456' },
      },
    },
  },
});
