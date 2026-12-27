/**
 * The phones the user's connected devices reach, as Settings › Simulators
 * shows them. adb on each device keeps its list, so each is read when the page
 * shows, when its device connects, and after a phone was disconnected.
 */
import { computed, onScopeDispose, reactive, watch, type ComputedRef } from 'vue'
import type { PageContext } from '@jush-ai/plugin-sdk'
import { MobileError } from './devices'
import {
  disconnectResultSchema,
  phonesSchema,
  type DisconnectPhone,
  type PhonesOn,
  type Simulator,
} from './generated/plugin'

/** One of the user's connected devices and the phones its adb knows. */
export interface DevicePhones {
  id: string
  name: string
  phones: readonly Simulator[] | 'loading' | 'failed'
  /** Why they could not be read, in the page's words. */
  failure?: string
}

export interface UserPhones {
  devices: ComputedRef<DevicePhones[]>
  /** Reads the phones of `device` again. */
  read(device: string): Promise<void>
  /** Disconnects `phone` from `device`; settles once the list is without it. */
  disconnect(device: string, phone: string): Promise<void>
}

export function useUserPhones(page: PageContext): UserPhones {
  const shown = new AbortController()
  onScopeDispose(() => shown.abort())
  const read = reactive(new Map<string, Pick<DevicePhones, 'phones' | 'failure'>>())
  /** Each device's newest read, whose answer alone counts. */
  const newest = new Map<string, number>()
  const online = computed(() => page.devices.list().filter((device) => device.state === 'online'))

  async function readPhones(device: string): Promise<void> {
    const number = (newest.get(device) ?? 0) + 1
    newest.set(device, number)
    let answer: Pick<DevicePhones, 'phones' | 'failure'>
    try {
      const { phones } = await page.plugin.call('phones', { on: device } satisfies PhonesOn, phonesSchema, { signal: shown.signal })
      answer = { phones }
    } catch (error) {
      answer = { phones: 'failed', failure: MobileError.of(error).message }
    }
    if (newest.get(device) === number && !shown.signal.aborted) {
      read.set(device, answer)
    }
  }

  watch(() => online.value.map((device) => device.id), (now, before = []) => {
    for (const device of now) {
      if (!before.includes(device)) {
        void readPhones(device)
      }
    }
  }, { immediate: true })

  return {
    devices: computed(() => online.value.map(({ id, name }) => ({ id, name, ...(read.get(id) ?? { phones: 'loading' }) }))),
    read: readPhones,
    disconnect: async (device, phone) => {
      await page.plugin.call('disconnect_phone', { on: device, phone } satisfies DisconnectPhone, disconnectResultSchema)
      await readPhones(device)
    },
  }
}
