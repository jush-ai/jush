import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { defineConfig, type Plugin } from 'vite'
import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'

/** The package's types, written by hand (`src/jush-web-components.d.ts`), beside its module. */
function types(): Plugin {
  const fileName = 'jush-web-components.d.ts'
  return {
    name: 'jush-web-components-types',
    generateBundle() {
      this.emitFile({ type: 'asset', fileName, source: readFileSync(resolve(import.meta.dirname, 'src', fileName)) })
    },
  }
}

/** One module and one stylesheet, with what they load later beside them. */
export default defineConfig({
  // A library build leaves `process.env.NODE_ENV` to the bundler that takes
  // it; the element's module runs in the browser as it is.
  define: { 'process.env.NODE_ENV': JSON.stringify('production') },
  resolve: { alias: { '@jush-agent/web-ui': resolve(import.meta.dirname, '../web-ui/src') } },
  plugins: [vue(), tailwindcss(), types()],
  build: {
    license: { fileName: '.vite/license.json' },
    lib: {
      entry: resolve(import.meta.dirname, 'src/index.ts'),
      formats: ['es'],
      fileName: 'jush-web-components',
      cssFileName: 'jush-web-components',
    },
  },
})
