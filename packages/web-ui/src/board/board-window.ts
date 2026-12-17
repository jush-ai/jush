import { computed, type ComputedRef } from 'vue'
import { SquareKanban } from '@lucide/vue'
import type { OwnWindow } from '../windows/SessionWindows.vue'
import { t } from './locales/text'
import type { ConversationBoard } from './types'

/**
 * The conversation's Task Board window (`OwnWindow`) as the taskbar's rightmost
 * system button: shown while the active workflow enables a board or historical
 * rows remain, with the row count above zero and its icon alone at zero.
 */
export function useBoardWindow(board: () => ConversationBoard | null | undefined): ComputedRef<OwnWindow | null> {
  return computed<OwnWindow | null>(() => {
    const current = board()
    if (!current) {
      return null
    }
    const title = current.title?.trim() || t('name')
    return {
      id: 'board',
      icon: SquareKanban,
      name: title,
      count: current.rows.length,
      used: true,
      single: true,
      systemTail: true,
      anchors: true,
      // A multi-column table reads wider and shorter than a transcript or terminal log.
      corner: { width: 0.86, height: 0.56 },
      tabs: [{ id: 'board', title, closable: false }],
      current: 'board',
      select: () => {},
    }
  })
}
