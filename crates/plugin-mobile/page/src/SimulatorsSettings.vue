<script setup lang="ts">
import { ref } from 'vue'
import { z } from 'zod'
import { usePage } from '@jush-agent/plugin-sdk'
import ConnectPhoneDialog from './ConnectPhoneDialog.vue'
import SettingsSimulators from './SettingsSimulators.vue'
import { mobileSettingsSchema, type SetHumanInput } from './generated/plugin'
import { MobileError } from './devices'
import { useUserPhones, type PhoneConnector } from './phones'
import { t } from './locales/text'

/** The simulators plugin's settings section over the plugin's state and its methods. */
const page = usePage()
const plugin = page.plugin
const state = plugin.state(mobileSettingsSchema)
const phones = useUserPhones(page)

/** The device a phone is connected to, which the dialog keeps naming while it closes. */
const target = ref<{ name: string; connector: PhoneConnector } | null>(null)
const connecting = ref(false)
function connect(id: string): void {
  const device = phones.devices.value.find((each) => each.id === id)
  if (device) {
    target.value = { name: device.name, connector: phones.connector(id) }
    connecting.value = true
  }
}

function setHumanInput(enabled: boolean): Promise<void> {
  return plugin.call('set_human_input', { enabled } satisfies SetHumanInput, z.null()).then(
    () => {},
    (error: unknown) => page.errors.report(t('failures.setHumanInput'), error),
  )
}

function disconnect(device: string, phone: string): Promise<void> {
  return phones.disconnect(device, phone).catch((error: unknown) => page.errors.report(t('failures.disconnectPhone'), MobileError.of(error)))
}
</script>

<template>
  <SettingsSimulators
    :human-input="state?.humanInput ?? false"
    :devices="phones.devices.value"
    :operation="page.operation"
    @set-human-input="setHumanInput"
    @connect="connect"
    @disconnect="disconnect"
    @retry="phones.read"
  />
  <ConnectPhoneDialog
    v-if="target"
    :is-open="connecting"
    :overlay-store="page.overlays"
    :device="target.name"
    :connector="target.connector"
    @close="connecting = false"
  />
</template>
