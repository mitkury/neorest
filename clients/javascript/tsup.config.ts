import { defineConfig } from 'tsup'

export default defineConfig([
  // Client for Node.js consumers
  {
    entry: {
      'index': 'src/index.ts',
    },
    format: ['esm', 'cjs'],
    dts: true,
    splitting: false,
    sourcemap: true,
    clean: true,
    treeshake: true,
    outDir: 'dist',
    target: 'node20',
    platform: 'node',
    outExtension({ format }) {
      return {
        js: format === 'esm' ? '.mjs' : '.cjs',
      }
    },
  },
  // Browser build
  {
    entry: {
      'index.browser': 'src/index.ts',
    },
    format: ['esm', 'cjs'],
    dts: false,
    splitting: false,
    sourcemap: true,
    clean: false,
    treeshake: true,
    outDir: 'dist',
    target: 'es2020',
    platform: 'browser',
  },
])
