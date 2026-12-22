import { computed } from 'vue'
import { defineStore } from 'pinia'
import { PLUGIN, instructionsStateSchema, type InstructionsState, type SaveInstructions } from '@jush-agent/plugin-instructions'
import { callPlugin } from '../plugins/host'
import { useProduct } from '../state/product'

/**
 * The user's personal instructions as the Instructions section saves them: the
 * instructions plugin's user state, which the product state carries. A save
 * goes into the product state at once; the channel brings the same to every
 * other page.
 */
export const useInstructionSettings = defineStore('instruction-settings', () => {
  const product = useProduct()
  /** The instructions, empty for none; null until the product state was read. */
  const text = computed(() => instructionsStateSchema.safeParse(product.snapshot?.pluginStates?.[PLUGIN]).data?.text ?? null)

  /** Saves `next`; a failure reaches the section, which shows it. */
  async function save(next: string): Promise<void> {
    const at = product.sent()
    const params: SaveInstructions = { text: next }
    await callPlugin(PLUGIN, 'save', params, null)
    const state: InstructionsState = { text: next.trim() === '' ? '' : next }
    product.answered(at, { type: 'plugin', plugin: PLUGIN, state })
  }

  return { text, save }
})
