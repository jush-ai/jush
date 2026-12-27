<script setup lang="ts">
import { usePage } from '@jush-ai/plugin-sdk'
import SettingsSimulators from './SettingsSimulators.vue'
import { MobileError } from './devices'
import { useUserPhones } from './phones'
import { t } from './locales/text'

/** The simulators plugin's settings section over the plugin's methods. */
const page = usePage()
const phones = useUserPhones(page)

function disconnect(device: string, phone: string): Promise<void> {
  return phones.disconnect(device, phone).catch((error: unknown) => page.errors.report(t('failures.disconnectPhone'), MobileError.of(error)))
}
</script>

<template>
  <SettingsSimulators
    :devices="phones.devices.value"
    :operation="page.operation"
    @disconnect="disconnect"
    @retry="phones.read"
  />
</template>
