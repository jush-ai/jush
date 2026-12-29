<script setup lang="ts">
import { onScopeDispose, ref, shallowRef, watch } from 'vue'
import { HTML_SANDBOX } from '@jush-ai/protocol'
import { baseName } from '@jush-ai/utils'
import { usePaneReady } from '../agent/pane-ready'
import RegionStatus from '../ui/RegionStatus.vue'
import { t } from './locales/text'
import type { FileContents, HtmlPage } from './types'

/**
 * An HTML file as the page it describes, in a frame sandboxed with
 * `HTML_SANDBOX`: an opaque origin, so its scripts reach nothing of the
 * product's, and its stylesheets, scripts and images load from beside it.
 *
 * - It draws on white, as a web browser draws a page without a background,
 *   whatever the theme.
 * - Each new version of the file loads the page again.
 * - Where the page's URL cannot be had, it says so, with Retry.
 */
const props = defineProps<{
  path: string
  text: string
  /** The version of the file's text shown; a new one loads the page again. */
  version: string | null
  contents: FileContents & Required<Pick<FileContents, 'htmlPage'>>
}>()

type State =
  | { phase: 'loading' }
  | { phase: 'ready'; page: HtmlPage; key: number }
  | { phase: 'failed'; message: string; requestId: string | null }

const state = shallowRef<State>({ phase: 'loading' })
const frame = ref<HTMLIFrameElement>()
let asking: AbortController | undefined
let key = 0
onScopeDispose(() => asking?.abort())

async function load(): Promise<void> {
  asking?.abort()
  asking = new AbortController()
  const { signal } = asking
  const { path, text, version } = props
  try {
    const page = await props.contents.htmlPage(path, { text, version }, signal)
    if (!signal.aborted)
      state.value = { phase: 'ready', page, key: ++key }
  } catch (error) {
    if (signal.aborted)
      return
    const failure = error as { message?: string; requestId?: string | null }
    state.value = { phase: 'failed', message: failure.message ?? t('view.readFailedDetail'), requestId: failure.requestId ?? null }
  }
}

// The URL is asked for again for each version: a source may answer one that
// holds the text, and the token in the backend's lives only as long as its
// process. A new version keeps the page shown until its URL is in.
watch(() => props.path, () => {
  state.value = { phase: 'loading' }
})
watch(() => [props.path, props.version, props.contents.htmlPage], () => void load(), { immediate: true })
watch(frame, (element, _, cleanup) => {
  if (!element || state.value.phase !== 'ready')
    return
  const page = state.value.page
  if (!page.connect)
    return
  const connection = new AbortController()
  cleanup(() => connection.abort())
  page.connect(element, connection.signal, () => {
    if (!connection.signal.aborted && state.value.phase === 'ready' && state.value.page === page)
      state.value = { phase: 'failed', message: t('view.readFailedDetail'), requestId: null }
  })
}, { flush: 'post' })

usePaneReady(() => state.value.phase !== 'loading')
</script>

<template>
  <iframe
    v-if="state.phase === 'ready'"
    ref="frame"
    :key="state.key"
    class="block h-full w-full border-0 bg-white"
    :src="state.page.url"
    :sandbox="HTML_SANDBOX"
    :title="baseName(path)"
  />
  <RegionStatus
    v-else
    class="h-full"
    :status="state.phase"
    :label="state.phase === 'loading' ? t('reading') : t('view.readFailed')"
    :loading-label="t('reading')"
    :detail="state.phase === 'failed' ? state.message : null"
    :request-id="state.phase === 'failed' ? state.requestId : null"
    :on-retry="load"
  />
</template>
