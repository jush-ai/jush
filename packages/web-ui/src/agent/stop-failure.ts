import { reportError } from '../infra/errors'
import { shownToast, showToast } from '../infra/toast'
import { conversationTitle } from './conversation-title'
import { t } from './locales/text'

/** A refused stop belongs to the page that asked, not to the agent's turn. */
export function reportStopFailure(error: unknown, conversation: string): void {
  reportError(t('stopFailed'), error, { site: 'stopFailed', conversation, userVisible: true })
}

/** The stop took effect. A lost confirmation doesn't mean it failed. */
export function reportUnconfirmedStop(conversation: string, title: string | null): void {
  const key = `stopSave:${conversation}`
  if (!shownToast(key)) {
    showToast({
      key,
      tone: 'danger',
      title: t('stopSave.title'),
      message: () => t('stopSave.message', { title: conversationTitle(title) }),
    })
  }
}
