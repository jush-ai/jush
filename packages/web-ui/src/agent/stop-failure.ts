import { reportError } from '../infra/errors'
import { t } from './locales/text'

/** A refused stop belongs to the page that asked, not to the agent's turn. */
export function reportStopFailure(error: unknown, conversation: string): void {
  reportError(t('stopFailed'), error, { site: 'stopFailed', conversation, userVisible: true })
}
