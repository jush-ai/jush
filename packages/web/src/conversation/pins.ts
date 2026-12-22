import { computed, shallowRef, watch, type ComputedRef } from 'vue'
import { reportError } from '@jush-agent/web-ui/infra/errors'
import { PluginCallError, type StateFeed } from '@jush-agent/web-ui/plugins/page'
import { PLUGIN, pinsStateSchema, type PinnedDocument, type UnpinDocument } from '@jush-agent/plugin-pins'
import { callPlugin } from '../plugins/host'
import { usePluginStates } from '../plugins/states'
import { useProduct } from '../state/product'
import { t } from './locales/text'

/** The documents the shown conversation's main agent pinned. */
export interface PinnedDocuments {
  pins: ComputedRef<PinnedDocument[]>
  /**
   * Unpins the document `id`, which the agent learns before its next request;
   * the chip leaves with the plugin's next state.
   */
  unpin(id: number): Promise<void>
}

/**
 * The pinned documents of the conversation `shown` names: the pins plugin's
 * conversation state, which comes with the conversation's metadata.
 */
export function usePinnedDocuments(shown: () => string | null): PinnedDocuments {
  const states = usePluginStates()
  const product = useProduct()
  const feed = shallowRef<StateFeed | null>(null)
  watch(shown, (conversation, _, onCleanup) => {
    const followed = conversation === null ? null : states.follow(PLUGIN, conversation)
    feed.value = followed
    onCleanup(() => followed?.stop())
  }, { immediate: true })
  // A device renamed since the state was read has its name now; one no longer
  // the user's keeps the name it had.
  const pins = computed(() => (pinsStateSchema.safeParse(feed.value?.value()).data?.pins ?? []).map((pin) => ({
    ...pin,
    device: product.snapshot?.devices?.find((device) => device.id === pin.deviceId)?.name ?? pin.device,
  })))

  async function unpin(id: number): Promise<void> {
    const conversation = shown()
    if (conversation === null) {
      return
    }
    const params: UnpinDocument = { id }
    try {
      await callPlugin(PLUGIN, 'unpin', params, { conversation, device: null })
    } catch (error) {
      // A conversation another page deleted meanwhile has nothing to unpin.
      if (!(error instanceof PluginCallError && error.reason === 'conversation_not_found')) {
        reportError(t('failures.unpin'), error, { site: 'failures.unpin', userVisible: true })
      }
    }
  }

  return { pins, unpin }
}
