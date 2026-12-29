<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import {
  Button,
  Dialog,
  InlineError,
  QrCode,
  Segmented,
  SettingsRow,
  TextInput,
  type OverlayStore,
} from '@jush-agent/plugin-sdk'
import { MobileError } from './devices'
import type { PhoneConnector } from './phones'
import { t } from './locales/text'

/**
 * Connect a Phone: connects an Android phone to one of the user's devices, in
 * one of three ways.
 *
 * - QR Code: the phone scans what the dialog shows, a name and a password made
 *   anew each time. The phone then announces itself by the name, which the
 *   device waits for while the code is on the screen.
 * - Pairing Code: the address and the six digits the phone shows.
 * - Address: for a phone that is paired already, or listens on port 5555. The
 *   dialog turns to it by itself after a pairing whose phone the device did not
 *   find on the network.
 *
 * It closes once the phone is connected. A failure is said under the way it
 * happened in, which keeps what was typed.
 */
const props = defineProps<{
  isOpen: boolean
  overlayStore: OverlayStore
  /** The name of the device the phone is connected to. */
  device: string
  connector: PhoneConnector
}>()
const emit = defineEmits<{ close: [] }>()

type Way = 'scan' | 'code' | 'address'
const way = ref<Way>('scan')
const ways = computed(() => [
  { value: 'scan' as const, label: t('connect.qrCode') },
  { value: 'code' as const, label: t('connect.pairingCode') },
  { value: 'address' as const, label: t('connect.address') },
])
const address = ref('')
const code = ref('')
/** The phone was paired and is yet to be connected by its address. */
const paired = ref(false)
const working = ref(false)
const failure = ref<string | null>(null)

/** What the QR code on the screen says; none before the first. */
const shown = ref<{ name: string; password: string } | null>(null)
/** In the form a phone's Wireless debugging reads, which is a Wi-Fi network's with a type of adb's own. */
const qrText = computed(() => shown.value && `WIFI:T:ADB;S:${shown.value.name};P:${shown.value.password};;`)
/** The wait for the phone that reads the code; aborting it ends the device's. */
let waiting: AbortController | null = null

/** `bytes` random bytes in hexadecimal, which need no escape in the code. */
function random(bytes: number): string {
  return [...crypto.getRandomValues(new Uint8Array(bytes))].map((byte) => byte.toString(16).padStart(2, '0')).join('')
}

function stopScan(): void {
  waiting?.abort()
  waiting = null
}

/** Shows a new code, and waits until a phone read it. */
async function scan(): Promise<void> {
  stopScan()
  failure.value = null
  const mine = new AbortController()
  waiting = mine
  const { name, password } = shown.value = { name: `jush-${random(4)}`, password: random(8) }
  try {
    for (;;) {
      const answer = await props.connector.scan(name, password, mine.signal)
      if (mine.signal.aborted) {
        return
      }
      if (answer.paired) {
        waiting = null
        finish(answer.phone !== undefined)
        return
      }
    }
  } catch (error) {
    if (!mine.signal.aborted) {
      waiting = null
      const { reason, message } = MobileError.of(error)
      // The reason's own words are of the six digits a phone shows.
      failure.value = reason === 'pairing_failed' ? t('connect.scanFailed') : message
    }
  }
}

/** The phone is connected, or paired and not found on the network. */
function finish(connected: boolean): void {
  if (connected) {
    emit('close')
    return
  }
  paired.value = true
  address.value = ''
  way.value = 'address'
}

watch(() => props.isOpen, (open) => {
  if (open) {
    way.value = 'scan'
    address.value = ''
    code.value = ''
    paired.value = false
  }
})
watch([() => props.isOpen, way], ([open, chosen]) => {
  failure.value = null
  if (open && chosen === 'scan') {
    void scan()
  } else {
    stopScan()
  }
}, { immediate: true })
// What was typed anew is a new attempt: what was wrong with the last no longer applies.
watch([address, code], () => {
  failure.value = null
})
onBeforeUnmount(stopScan)

const filled = computed(() => address.value !== '' && (way.value === 'address' || code.value.trim() !== ''))

/** What is wrong with what was typed, before the device is asked. */
function mistyped(digits: string): string | null {
  // The pairing's port changes each time, so an address without one names none.
  const wellFormed = way.value === 'code' ? /^[\w.-]+:\d{1,5}$/ : /^[\w.-]+(:\d{1,5})?$/
  if (!wellFormed.test(address.value)) {
    return t('connect.badAddress')
  }
  return way.value === 'code' && !/^\d{6}$/.test(digits) ? t('connect.badCode') : null
}

async function submit(): Promise<void> {
  if (!filled.value || working.value) {
    return
  }
  const digits = code.value.replace(/\s/g, '')
  failure.value = mistyped(digits)
  if (failure.value !== null) {
    return
  }
  working.value = true
  try {
    if (way.value === 'code') {
      const { phone } = await props.connector.pair(address.value, digits)
      finish(phone !== undefined)
    } else {
      await props.connector.connect(address.value)
      finish(true)
    }
  } catch (error) {
    failure.value = MobileError.of(error).message
  } finally {
    working.value = false
  }
}
</script>

<template>
  <Dialog :is-open="isOpen" :overlay-store="overlayStore" :label="t('connect.title', { device })" stack @close="emit('close')">
    <div class="flex flex-col gap-4 px-5 pt-5">
      <header class="select-none pr-10">
        <h3 class="text-[15px] font-medium text-fg-emphasis">{{ t('connect.title', { device }) }}</h3>
      </header>
      <Segmented v-model="way" class="self-start" size="sm" exact :disabled="working" :options="ways" :aria-label="t('connect.way')" />
      <!-- As tall in every way as the QR code's, so nothing moves from one to another. -->
      <div class="flex min-h-76 flex-col gap-4">
        <template v-if="way === 'scan'">
          <p class="select-none text-explanation leading-5 text-fg-muted">{{ t('connect.qrCodeHint', { device }) }}</p>
          <div class="flex flex-col items-center gap-3">
            <QrCode v-if="qrText" :text="qrText" :class="{ 'opacity-15': failure !== null }" :aria-label="t('connect.qrCode')" />
            <p v-if="failure === null" class="select-none text-explanation leading-5 text-fg-muted" role="status">{{ t('connect.waiting') }}</p>
            <InlineError v-else :message="failure" />
          </div>
        </template>
        <template v-else>
          <p class="select-none text-explanation leading-5 text-fg-muted">
            {{ way === 'code' ? t('connect.pairingCodeHint') : paired ? t('connect.pairedHint', { device }) : t('connect.addressHint') }}
          </p>
          <div class="settings-card @container overflow-hidden rounded-xl border border-line bg-surface-float">
            <SettingsRow :label="t('connect.addressField')">
              <TextInput
                :key="way"
                v-model="address"
                focused
                trim
                class="w-52 max-w-full"
                :placeholder="way === 'code' ? '192.0.2.10:37123' : '192.0.2.10:5555'"
                :aria-label="t('connect.addressField')"
                :disabled="working"
              />
            </SettingsRow>
            <SettingsRow v-if="way === 'code'" :label="t('connect.pairingCode')">
              <TextInput
                v-model="code"
                literal
                inputmode="numeric"
                autocomplete="off"
                class="w-52 max-w-full"
                placeholder="482915"
                :aria-label="t('connect.pairingCode')"
                :disabled="working"
              />
            </SettingsRow>
          </div>
          <InlineError v-if="failure !== null" :message="failure" />
        </template>
      </div>
    </div>
    <template #footer>
      <Button @click="emit('close')">{{ t('connect.cancel') }}</Button>
      <Button v-if="way !== 'scan'" variant="primary" :disabled="!filled" :loading="working" @click="submit">{{ t('connect.connect') }}</Button>
      <Button v-else-if="failure !== null" variant="primary" @click="scan">{{ t('connect.retry') }}</Button>
    </template>
  </Dialog>
</template>
