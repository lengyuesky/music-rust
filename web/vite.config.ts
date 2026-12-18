import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  base: '/web/',
  plugins: [vue()],
  esbuild: { legalComments: 'none' },
  build: {
    sourcemap: false,
    target: 'es2022',
    cssMinify: 'esbuild',
    rollupOptions: { output: {
      entryFileNames: 'assets/[name]-[hash].js',
      chunkFileNames: 'assets/[name]-[hash].js',
      assetFileNames: 'assets/[name]-[hash][extname]',
      manualChunks(id) {
        if (/\/node_modules\/(?:@vue\/|vue\/|vue-router\/)/.test(id)) return 'framework'
        if (/\/node_modules\/(?:@css-render\/|css-render\/|vueuc\/|vooks\/|treemate\/|evtd\/)/.test(id)) return 'ui-core'
      },
    } },
  },
  test: { environment: 'node', include: ['tests/**/*.test.ts'], maxWorkers: 1 },
})
