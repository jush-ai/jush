/**
 * The phones the user's connected devices reach, as Settings › Simulators
 * shows them. adb on each device keeps its list, so each is read when the page
 * shows, when its device connects, and after a phone was connected or
 * disconnected.
 */
import { computed, onScopeDispose, reactive, watch, type ComputedRef } from 'vue'
import type { PageContext } from '@jush-agent/plugin-sdk'
import { MobileError } from './devices'
import {
  connectedPhoneSchema,
  disconnectResultSchema,
  pairResultSchema,
  phonesSchema,
  scanResultSchema,
  type ConnectPhone,
  type DisconnectPhone,
  type PairPhone,
  type PairResult,
  type PhonesOn,
  type ScanPhone,
  type ScanResult,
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

/** What connects a phone to one device; a phone that was connected is on the list once its call settles. */
export interface PhoneConnector {
  /** Waits a while for the phone that read the QR code of `name` and `password`. */
  scan(name: string, password: string, signal: AbortSignal): Promise<ScanResult>
  pair(address: string, code: string): Promise<PairResult>
  connect(address: string): Promise<void>
}

export interface UserPhones {
  devices: ComputedRef<DevicePhones[]>
  /** Reads the phones of `device` again. */
  read(device: string): Promise<void>
  /** What connects a phone to `device`. */
  connector(device: string): PhoneConnector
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

  /** `call`, and the list anew after it. A failure is told at once: adb may still list the phone, with why it cannot use it. */
  async function thenRead<T>(device: string, call: Promise<T>): Promise<T> {
    try {
      const answer = await call
      await readPhones(device)
      return answer
    } catch (error) {
      void readPhones(device)
      throw error
    }
  }

  return {
    devices: computed(() => online.value.map(({ id, name }) => ({ id, name, ...(read.get(id) ?? { phones: 'loading' }) }))),
    read: readPhones,
    connector: (on) => ({
      scan: async (name, password, signal) => {
        const answer = await page.plugin.call('scan_phone', { on, name, password } satisfies ScanPhone, scanResultSchema, { signal })
        if (answer.paired) {
          await readPhones(on)
        }
        return answer
      },
      pair: (address, code) => thenRead(on, page.plugin.call('pair_phone', { on, address, code } satisfies PairPhone, pairResultSchema)),
      connect: async (address) => {
        await thenRead(on, page.plugin.call('connect_phone', { on, address } satisfies ConnectPhone, connectedPhoneSchema))
      },
    }),
    disconnect: async (device, phone) => {
      await page.plugin.call('disconnect_phone', { on: device, phone } satisfies DisconnectPhone, disconnectResultSchema)
      await readPhones(device)
    },
  }
}
