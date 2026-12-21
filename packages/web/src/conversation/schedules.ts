import { computed } from 'vue'
import { defineStore } from 'pinia'
import { PLUGIN, schedulesStateSchema, type ConversationSchedule } from '@jush-agent/plugin-schedules'
import type { PageState } from '@jush-agent/protocol'
import { useProduct } from '../state/product'

export { PLUGIN as SCHEDULES }

/**
 * Every conversation's schedules by the conversation's id, newest first, as
 * the schedules plugin's user state in `state` holds them; none before it is
 * read.
 */
export function schedulesOf(state: PageState | null | undefined): Readonly<Record<string, ConversationSchedule[]>> {
  const read = schedulesStateSchema.safeParse(state?.pluginStates?.[PLUGIN])
  return read.success ? read.data.conversations : {}
}

/** `state` with the schedules of the conversation `id` as `change` leaves them. */
export function withSchedules(
  state: PageState,
  id: string,
  change: (schedules: ConversationSchedule[]) => ConversationSchedule[],
): PageState {
  const conversations = { ...schedulesOf(state) }
  const changed = change(conversations[id] ?? [])
  if (changed.length > 0) {
    conversations[id] = changed
  } else {
    delete conversations[id]
  }
  return { ...state, pluginStates: { ...state.pluginStates, [PLUGIN]: { conversations } } }
}

/**
 * The schedules that wake each conversation, which the sidebar marks and a
 * conversation's Schedules menu lists: the schedules plugin's user state,
 * which the product state carries.
 */
export const useSchedules = defineStore('schedules', () => {
  const product = useProduct()
  const byConversation = computed(() => schedulesOf(product.snapshot))
  /** The schedules of the conversation `id`; none for one without. */
  function of(id: string): readonly ConversationSchedule[] {
    return byConversation.value[id] ?? []
  }
  return { of }
})
