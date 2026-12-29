import { defineStore } from 'pinia'
import { effectScope, markRaw, reactive, watch, type EffectScope, type Raw } from 'vue'
import { Slot } from '@jush-agent/web-ui/infra/slot'
import type { PluginCallError, StateFeed } from '@jush-agent/web-ui/plugins/page'
import { apiRequest, readResponse } from '../api/client'
import { pluginStateAnswerSchema, type ConversationMetadata, type PageState } from '@jush-agent/protocol'
import { useConversations } from '../conversation/store'
import { useProduct } from '../state/product'
import { isNewer, type RunRevision } from '../state/revisions'
import { readFailure } from './errors'

/** What the page holds of one plugin's state of one conversation. */
interface Held {
  /** The revision of the state held; null while it holds none. */
  held: RunRevision | null
  /** Local changes replay over the last state read until the plugin answers. */
  state: Raw<Slot<unknown>>
  error: PluginCallError | null
  followers: number
  reading: boolean
  /** Another read was asked for while one was in flight. */
  again: boolean
}

/**
 * The plugins' conversation states, as a page reads them by revision: while
 * anything follows a plugin's state of a conversation, the page reads it
 * whenever the conversation's metadata carries a newer revision than the one it
 * holds, a count of another run of the backend included. A read that cannot
 * reach the backend waits for it in the HTTP client and shows no failure
 * (`packages/web-ui/src/plugins/page.ts`). What it read stays for the page's
 * lifetime, so following again shows it at once.
 */
export function conversationStates(
  snapshot: () => PageState | null,
  metadataOf: (conversation: string) => ConversationMetadata | null,
  metadataRunOf: (conversation: string) => string | null,
) {
  const held = reactive(new Map<string, Held>())
  /** Each followed state's watch, which outlives the scope of whoever follows first. */
  const watching = new Map<string, EffectScope>()

  function metadataRevision(plugin: string, conversation: string): RunRevision | null {
    const state = snapshot()
    const revision = metadataOf(conversation)?.pluginRevisions.find((entry) => entry.plugin === plugin)?.revision
    return state?.run !== undefined && revision !== undefined ? { run: metadataRunOf(conversation), revision } : null
  }

  function entryOf(key: string): Held {
    if (!held.has(key)) {
      held.set(key, { held: null, state: markRaw(new Slot<unknown>()), error: null, followers: 0, reading: false, again: false })
    }
    // The map's own (reactive) view of the entry, never the plain object it was made from.
    return held.get(key)!
  }

  /** One read at a time; an answer, of the run the page holds now, is taken only when it is newer than what is held. */
  async function read(entry: Held, plugin: string, conversation: string): Promise<void> {
    if (entry.reading) {
      entry.again = true
      return
    }
    const since = entry.state.now()
    entry.reading = true
    try {
      const path = `/conversations/${encodeURIComponent(conversation)}/plugins/${encodeURIComponent(plugin)}/state`
      const answer = await readResponse(await apiRequest(path), pluginStateAnswerSchema)
      const taken = { run: snapshot()?.run ?? null, revision: answer.revision }
      if (isNewer(taken, entry.held)) {
        entry.held = taken
        entry.state.replace(answer.state, { since })
      }
      entry.error = null
    } catch (error) {
      entry.error = readFailure(error)
    } finally {
      entry.reading = false
      if (entry.again) {
        entry.again = false
        void read(entry, plugin, conversation)
      }
    }
  }

  /**
   * Takes a state the backend sent along with the conversation's metadata (`heldStates`), as
   * if it had been read, in the backend's run the metadata was read in: a state that is not
   * newer than the one held is left.
   */
  function hold(plugin: string, conversation: string, revision: number, state: unknown): void {
    const entry = entryOf(`${conversation}\u0000${plugin}`)
    const taken = { run: metadataRunOf(conversation), revision }
    if (isNewer(taken, entry.held)) {
      entry.held = taken
      entry.state.replace(state)
      entry.error = null
    }
  }

  function shown(entry: Held | undefined): unknown {
    return entry?.held ? entry.state.shown.value : undefined
  }

  function change(plugin: string, conversation: string, apply: (state: unknown) => unknown) {
    return entryOf(`${conversation}\u0000${plugin}`).state.change(apply)
  }

  function follow(plugin: string, conversation: string): StateFeed {
    const key = `${conversation}\u0000${plugin}`
    const entry = entryOf(key)
    entry.followers += 1
    if (!watching.has(key)) {
      const scope = effectScope(true)
      scope.run(() =>
        watch(
          () => metadataRevision(plugin, conversation),
          (revision) => {
            if (revision !== null && isNewer(revision, entry.held)) {
              void read(entry, plugin, conversation)
            }
          },
          { immediate: true },
        ),
      )
      watching.set(key, scope)
    }
    let stopped = false
    return {
      value: () => shown(entry),
      error: () => entry.error,
      read: () => void read(entry, plugin, conversation),
      stop() {
        if (stopped) {
          return
        }
        stopped = true
        entry.followers -= 1
        if (entry.followers === 0) {
          watching.get(key)?.stop()
          watching.delete(key)
        }
      },
    }
  }

  /**
   * The state of `plugin` the page holds of the conversation, read
   * reactively: the last one read, or for a held state the one its metadata
   * brought; undefined before the first.
   */
  function heldState(plugin: string, conversation: string): unknown {
    return shown(held.get(`${conversation}\u0000${plugin}`))
  }

  return { follow, hold, held: heldState, change }
}

/**
 * The page's one set of plugin conversation states: the plugin pages follow
 * them through the host (`productPageHost`), and a conversation's metadata
 * brings the ones its plugins hold.
 */
export const usePluginStates = defineStore('plugin-states', () => {
  const product = useProduct()
  const conversations = useConversations()
  return conversationStates(
    () => product.snapshot,
    (conversation) => conversations.metadataOf(conversation),
    (conversation) => conversations.metadataRunOf(conversation),
  )
})
