import { inject, provide, type InjectionKey } from 'vue'
import { isPhone } from '../../ui/phone'

/**
 * What Enter does in a message field on a phone, whose on-screen keyboard
 * has no Shift+Enter: start a new line, as Shift+Enter does on a computer,
 * or send. The user's preference; New line when unset. A computer's Enter
 * always sends.
 */
export type EnterOnPhone = 'new_line' | 'send'

export const DEFAULT_ENTER_ON_PHONE: EnterOnPhone = 'new_line'

const enterOnPhoneKey: InjectionKey<() => EnterOnPhone> = Symbol('enter-on-phone')

/** Offers the preference to the message editors below, read at each key. */
export function provideEnterOnPhone(source: () => EnterOnPhone): void {
  provide(enterOnPhoneKey, source)
}

/** The preference the host offers; New line where it offers none. */
export function useEnterOnPhone(): () => EnterOnPhone {
  return inject(enterOnPhoneKey, () => DEFAULT_ENTER_ON_PHONE)
}

/** Whether Enter outside code sends now: always on a computer, by `preference` on a phone. */
export function enterSends(preference: EnterOnPhone): boolean {
  return preference === 'send' || !isPhone()
}
