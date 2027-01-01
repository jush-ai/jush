import { randomUUID } from 'node:crypto'
import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { defineConfig, type Plugin, type PreviewServer } from 'vite'
import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'

/**
 * Names each build of the web app: the page carries the id as
 * `import.meta.env.JUSH_WEB_BUILD`, and `build.json` beside it tells the
 * backend that serves it. Vite's development server serves sources, which name
 * no build. Each build gets a new random id, so a rebuild of the same sources is
 * another build: comparing ids needs no version scheme, and a needless reload
 * costs a moment.
 */
function webBuild(): Plugin {
  const build = randomUUID()
  return {
    name: 'jush-web-build',
    apply: 'build',
    config: () => ({ define: { 'import.meta.env.JUSH_WEB_BUILD': JSON.stringify(build) } }),
    // The app's page names its build too, so the service worker keeps it
    // under that build.
    transformIndexHtml: (html, context) =>
      context.filename.endsWith('/index.html')
        ? html.replace('</head>', `  <meta name="jush-build" content="${build}" />\n  </head>`)
        : html,
    generateBundle() {
      this.emitFile({ type: 'asset', fileName: 'build.json', source: JSON.stringify({ build }) })
    },
  }
}

/**
 * The Jush version the page shows at Settings › About: the build version, as
 * the server's programs have it (`jush_shared_artifacts::build_version`): the
 * one `JUSH_BUILD_VERSION` holds, else the `Cargo.toml` version of this
 * checkout.
 */
function buildVersion(): string {
  const stamped = process.env.JUSH_BUILD_VERSION
  if (stamped)
    return stamped
  const manifest = readFileSync(resolve(import.meta.dirname, '../../Cargo.toml'), 'utf8')
  // The `version` line of the `[workspace.package]` table.
  const version = /^\[workspace\.package\]$[^[]*?^version = "([^"]+)"$/m.exec(manifest)?.[1]
  if (!version)
    throw new Error('Cargo.toml names no version in [workspace.package]')
  return version
}

/**
 * The page's one service worker (`packages/web/src/direct/raw-bridge.ts`), served from the root so that its scope is the whole origin:
 * the development server transforms it on request, and the build emits it
 * beside the page under its fixed name.
 */
function serviceWorker(): Plugin {
  const source = resolve(import.meta.dirname, 'src/offline/service-worker.ts')
  const url = '/service-worker.js'
  let building = false
  return {
    name: 'jush-service-worker',
    configResolved(config) {
      building = config.command === 'build'
    },
    configureServer(server) {
      server.middlewares.use(url, (_request, response, next) => {
        server
          .transformRequest('/src/offline/service-worker.ts')
          .then((result) => {
            if (!result) {
              next()
              return
            }
            response.setHeader('content-type', 'text/javascript')
            response.setHeader('cache-control', 'no-cache')
            response.end(result.code)
          })
          .catch(next)
      })
    },
    buildStart() {
      if (!building)
        return
      this.emitFile({ type: 'chunk', id: source, fileName: url.slice(1) })
    },
  }
}

/**
 * Jush's Apple touch icon, which `index.html` and the manifest name at
 * `/icons/apple-touch-icon.png`: the app icon `web-ui` keeps, its one
 * source, served there by the development server and emitted there by the
 * build.
 */
function appleTouchIcon(): Plugin {
  const source = resolve(import.meta.dirname, '../web-ui/src/assets/app-icon.png')
  const fileName = 'icons/apple-touch-icon.png'
  return {
    name: 'jush-apple-touch-icon',
    configureServer(server) {
      server.middlewares.use(`/${fileName}`, (_request, response) => {
        response.setHeader('content-type', 'image/png')
        response.end(readFileSync(source))
      })
    },
    generateBundle() {
      this.emitFile({ type: 'asset', fileName, source: readFileSync(source) })
    },
  }
}

/**
 * Keeps the page's hot-update socket on the development server itself,
 * even for a page loaded through a forwarder in front of it, as `bun browse`
 * loads it (`browse.md` § The slot's servers): Vite reloads a page whose
 * hot-update socket closed once the server answers again, so a restart of
 * the forwarder would otherwise reload the page and lose what was typed in
 * it. The port is the one the server listens on, `--port` included.
 */
function directHotUpdates(): Plugin {
  return {
    name: 'jush-direct-hot-updates',
    apply: 'serve',
    config: (config) => ({ server: { hmr: { clientPort: config.server?.port } } }),
  }
}

/**
 * The shared page's own entry: the build emits `share.html` beside
 * `index.html`, which the backend serves at `/s/:token`. Both development
 * and preview must select it before Vite falls back to the signed-in app.
 */
function sharedPage(): Plugin {
  function install({ middlewares }: Pick<PreviewServer, 'middlewares'>): void {
    middlewares.use((request, _response, next) => {
      if (request.url && /^\/s\/[^/?#]+\/?(?:[?#]|$)/.test(request.url)) {
        request.url = '/share.html'
      }
      next()
    })
  }
  return {
    name: 'jush-shared-page',
    apply: 'serve',
    configureServer: install,
    configurePreviewServer(server) {
      // Vite skips its missing-build check when a plugin serves preview.
      const { root, build } = server.config
      if (!existsSync(resolve(root, build.outDir))) {
        throw new Error(`Build the web app before previewing it. No output directory: ${build.outDir}`)
      }
      install(server)
    },
  }
}

export default defineConfig({
  plugins: [vue(), tailwindcss(), webBuild(), serviceWorker(), appleTouchIcon(), directHotUpdates(), sharedPage()],
  // The repository's `.env` carries the local development account
  // (`JUSH_DEV_EMAIL`, `JUSH_DEV_PASSWORD`); the sign-in page fills it in
  // during development only.
  envDir: resolve(import.meta.dirname, '../..'),
  envPrefix: ['VITE_', 'JUSH_DEV_'],
  define: { 'import.meta.env.JUSH_VERSION': JSON.stringify(buildVersion()) },
  build: {
    // The npm packages the bundle holds, each with its license and the
    // text of its license file, from the bundle's own module graph:
    // `xtask notices` reads it (`crates/xtask/src/notices.rs`).
    license: { fileName: '.vite/license.json' },
    rollupOptions: {
      input: {
        index: resolve(import.meta.dirname, 'index.html'),
        share: resolve(import.meta.dirname, 'share.html'),
      },
    },
  },
  resolve: {
    alias: {
      '@': resolve(import.meta.dirname, 'src'),
      '@jush-ai/web-ui': resolve(import.meta.dirname, '../web-ui/src'),
    },
  },
  // Match the backend's same-origin assets. Vite's CORS middleware adds
  // Vary: Origin, so a module request with Origin misses the copy the
  // service worker cached without that header on the first visit.
  preview: { cors: false },
  server: {
    host: '127.0.0.1',
    port: 18934,
    strictPort: true,
    proxy: {
      // The proxy keeps the page's Host, which the page's Origin names: that
      // is how the backend knows this page for the product's and lets it act
      // (`crates/backend-http/src/gate.rs`).
      '/api': {
        target: process.env.JUSH_BACKEND_URL ?? 'http://127.0.0.1:3271',
        ws: true,
        configure(proxy) {
          // pipe() forwards an end, not an interrupted body. Propagate a
          // cut to the reader as a cut, never as a successful short file.
          proxy.on('proxyRes', (upstream, _request, response) => {
            upstream.once?.('close', () => {
              if (!upstream.complete)
                response.destroy()
            })
          })
          // The fetch proxy emits headers alone, then reports a failed
          // body here. Vite handles errors before the headers and upgrades.
          proxy.on('error', (_error, _request, response) => {
            if ('headersSent' in response && response.headersSent && !response.writableEnded)
              response.destroy()
          })
        },
      },
      // A schedule's URL, which other systems call.
      '/hooks': {
        target: process.env.JUSH_BACKEND_URL ?? 'http://127.0.0.1:3271',
      },
      // Published files, which share the app's origin on a server. A pattern,
      // since a plain `/p` is also the start of the app's other paths.
      '^/p/': {
        target: process.env.JUSH_BACKEND_URL ?? 'http://127.0.0.1:3271',
      },
    },
  },
})
