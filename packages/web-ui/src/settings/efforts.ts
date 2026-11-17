import { upperFirst } from '@jush-agent/utils'
import { t } from './locales/text'

/** A reasoning effort as the page names it, in the page's language; one a catalogue does not know shows as its id. */
export function effortLabel(effort: string): string {
  switch (effort) {
    case 'minimal':
      return t('efforts.minimal')
    case 'low':
      return t('efforts.low')
    case 'medium':
      return t('efforts.medium')
    case 'high':
      return t('efforts.high')
    case 'xhigh':
      return t('efforts.xhigh')
    case 'max':
      return t('efforts.max')
    case 'persistent':
      return t('efforts.persistent')
    default:
      return upperFirst(effort)
  }
}
