import { computed, shallowRef, watch } from 'vue'
import { EMPTY_TRANSCRIPT, windowOf } from '@jush-agent/conversation-client'
import type { PersistedScrollState } from '../composables/useBlockVirtualizer'
import { sameEnd } from '../composables/scroll-bottom'
import { keptComputed } from '../infra/keep-same'
import { shownWindow, transcriptEnd, windowEdges, type TranscriptReveal } from './history'
import type { ConversationState } from './types'

/** Reads the page around a search result or a saved place, in the root (null) or a child. */
export type PageReader = (node: string | null, block: string, options: { restore: boolean }) => Promise<void>

/** The history window a list shows. Choose it before the list places its rows. */
export function useTranscriptWindow(
  host: { reveal?: TranscriptReveal | null; readAround?: PageReader },
  view: {
    agent: () => Pick<ConversationState, 'id' | 'history' | 'shownAt'> | null
    node: () => string | null
    ready: () => boolean
    scroll: () => PersistedScrollState | null | undefined
    show: (block: string | null) => void
    revealed: () => void
  },
) {
  const history = computed(() => view.agent()?.history ?? EMPTY_TRANSCRIPT)
  const shown = computed(() => shownWindow(history.value, view.agent()?.shownAt ?? null))
  const shownEdges = keptComputed(() => windowEdges(history.value, shown.value))
  const reveal = computed(() => host.reveal?.node === view.node() ? host.reveal : null)
  const openingPage = shallowRef<Promise<void> | null>(null)

  // A search can replace the opening choice while a page is on its way.
  // Never show the end between the two or restore when the search clears.
  watch(
    [() => view.ready() ? view.agent()?.id : null, reveal],
    ([id, target], [previous], onCleanup) => {
      const opening = id !== previous || openingPage.value !== null
      openingPage.value = null
      if (!id || !host.readAround || (!target && id === previous))
        return
      const scroll = view.scroll()
      const block = target?.blockId ?? scroll?.anchor?.source?.block
      if (!block)
        return
      const held = windowOf(history.value, block)
      if (!target) {
        if (!sameEnd(scroll?.end, transcriptEnd(history.value))) {
          if (!shownEdges.value.atEnd)
            view.show(null)
          return
        }
        if (held) {
          // Even a complete copy can split when a reset bounds the history.
          if (view.agent()?.shownAt !== block)
            view.show(block)
          return
        }
        if (shownEdges.value.atStart && shownEdges.value.atEnd)
          return
      }
      const read = host.readAround(view.node(), block, { restore: !target })
      // A list already in view stays mounted: it may be waiting to mark a
      // comment inside the block, not the block itself.
      if (opening && !held)
        openingPage.value = read
      let current = true
      onCleanup(() => { current = false })
      void read.catch(() => {
        if (!current)
          return
        // A rewrite may have removed the block. Release the search so that
        // the list can page again, and let an opening use the latest page.
        if (target)
          view.revealed()
        if (openingPage.value === read)
          view.show(null)
      }).finally(() => {
        if (openingPage.value === read)
          openingPage.value = null
      })
    },
    { immediate: true },
  )
  return { shown, shownEdges, reveal, openingPage }
}
