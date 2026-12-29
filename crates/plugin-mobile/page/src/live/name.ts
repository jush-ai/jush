import type { DefaultName } from '../generated/plugin'
import { t } from '../locales/text'

/**
 * A device's name as the page shows it: its own, or, for a virtual display
 * opened without one, its phone's with its number, in the user's language.
 */
export function shownName(device: { name: string; defaultName?: DefaultName }): string {
  return device.defaultName ? t('virtualDisplay.name', { ...device.defaultName }) : device.name
}
