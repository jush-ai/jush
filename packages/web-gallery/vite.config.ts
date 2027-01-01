import { readFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { defineConfig, type Plugin } from 'vite'
import { PREVIEW_SIZES } from '../protocol/src/generated/tables'
import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'

/** The widget plugin's files, which the backend serves from its binary. */
const WIDGET_FILES = resolve(import.meta.dirname, '../../crates/plugin-widget/plugin/vendor')

/**
 * The backend's widget routes a gallery widget's frame reaches, answered as
 * the backend answers them: a widget's document, a reply's or one a
 * document's block holds, from the generated specimens, and the plugin's
 * files its document loads by a root-relative address, which a blob URL's
 * document could not resolve. Only the development server answers them: the
 * gallery is never built to be served.
 */
function widgetRoutes(): Plugin {
  return {
    name: 'gallery-widget-routes',
    configureServer(server) {
      server.middlewares.use(async (request, response, next) => {
        const path = request.url?.split('?')[0] ?? ''
        const file = /^\/api\/plugins\/widget\/files\/([\w-]+(?:\.[\w-]+)*\.js)$/.exec(path)
        const block = /^\/api\/plugins\/widget\/(?:blocks|sources)\/widget\/(\w+)$/.exec(path)
        if (!file && !block)
          return next()
        const answer = file
          ? await readFile(resolve(WIDGET_FILES, file[1])).then(
            (bytes) => ({ type: 'text/javascript; charset=utf-8', bytes }),
            () => undefined,
          )
          : await server.ssrLoadModule('/src/generated/widgets.ts').then(({ GALLERY_WIDGETS }) => {
            const document: string | undefined = GALLERY_WIDGETS[block![1]]?.document
            return document === undefined ? undefined : { type: 'text/html; charset=utf-8', bytes: document }
          })
        if (!answer) {
          response.statusCode = 404
          return response.end()
        }
        response.setHeader('Content-Type', answer.type)
        response.setHeader('Access-Control-Allow-Origin', '*')
        response.end(answer.bytes)
      })
    },
  }
}

/** Return real scaled pictures, including for old records with no size. */
function picturePreviews(): Plugin {
  return {
    name: 'gallery-picture-previews',
    configureServer(server) {
      server.middlewares.use(async (request, response, next) => {
        const url = new URL(request.url ?? '', 'http://localhost')
        const file = /^\/fixtures\/preview\/([\w-]+\.png)$/.exec(url.pathname)?.[1]
        const side = PREVIEW_SIZES.find(([name]) => name === url.searchParams.get('thumb'))?.[1]
        if (!file || !side)
          return next()
        const source = Bun.file(resolve(import.meta.dirname, 'public/fixtures/preview', file))
        if (!await source.exists())
          return next()
        const image = new Bun.Image(source)
        const { width, height } = await image.metadata()
        const scale = Math.min(1, side / Math.max(width, height))
        const bytes = await image.resize(Math.round(width * scale), Math.round(height * scale)).webp().bytes()
        response.setHeader('Content-Type', 'image/webp')
        response.setHeader('X-Jush-Source-Size', `${width}x${height}`)
        response.end(bytes)
      })
    },
  }
}

export default defineConfig({
  plugins: [vue(), tailwindcss(), widgetRoutes(), picturePreviews()],
  resolve: {
    alias: {
      '@': resolve(import.meta.dirname, 'src'),
      '@jush-ai/web-ui': resolve(import.meta.dirname, '../web-ui/src'),
    },
  },
  server: {
    host: '127.0.0.1',
    port: 18933,
    strictPort: true,
  },
})
