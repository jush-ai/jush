import { showToast } from '@jush-ai/web-ui/infra/toast'
import type { HeadlineText } from '@jush-ai/web-ui/ui/ui-text'

/**
 * What the product would do with a device or another page, said in a neutral
 * toast: a specimen's answer to a control whose effect lies outside it, since
 * every control in the gallery responds when used (`AGENTS.md`).
 */
export function productWould(title: HeadlineText): void {
  showToast({ title, tone: 'neutral' })
}

/** A fixed specimen whose commands belong to another view. */
export function changeCommandKind(_id: string, service: boolean): void {
  productWould(service ? 'Convert to Service' : 'Convert to Background Command')
}
