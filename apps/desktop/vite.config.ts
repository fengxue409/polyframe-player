import { fileURLToPath } from 'node:url'
import vue from '@vitejs/plugin-vue'
import { defineConfig } from 'vite'
import pkg from './package.json' with { type: 'json' }

const fromRoot = (path: string) => fileURLToPath(new URL(path, import.meta.url))

export default defineConfig({
  root: fromRoot('./src/renderer'),
  plugins: [vue()],
  define: { __APP_VERSION__: JSON.stringify(pkg.version) },
  resolve: { alias: { '@': fromRoot('./src/renderer/src') } },
  server: { host: '127.0.0.1', port: 1420, strictPort: true },
  clearScreen: false,
  build: {
    outDir: fromRoot('./dist'),
    emptyOutDir: true,
    rollupOptions: {
      input: {
        index: fromRoot('./src/renderer/index.html'),
        overlay: fromRoot('./src/renderer/overlay.html'),
        mini: fromRoot('./src/renderer/mini.html')
      }
    }
  }
})
