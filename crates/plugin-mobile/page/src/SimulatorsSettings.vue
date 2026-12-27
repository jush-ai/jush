<script setup lang="ts">
import { z } from 'zod'
import { usePage } from '@jush-ai/plugin-sdk'
import SettingsSimulators from './SettingsSimulators.vue'
import { mobileSettingsSchema, type SetHumanInput } from './generated/plugin'
import { MobileError } from './devices'
import { useUserPhones } from './phones'
import { t } from './locales/text'

/** The simulators plugin's settings section over the plugin's state and its methods. */
const page = usePage()
const plugin = page.plugin
const state = plugin.state(mobileSettingsSchema)
const phones = useUserPhones(page)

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
    @disconnect="disconnect"
    @retry="phones.read"
  />
</template>
