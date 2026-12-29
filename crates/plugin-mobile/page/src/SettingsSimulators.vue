<script setup lang="ts">
import {
  Button,
  RegionStatus,
  SettingsGroup,
  SettingsPage,
  SettingsRow,
  Switch,
  type Action,
  type PageContext,
} from '@jush-agent/plugin-sdk'
import type { DevicePhones } from './phones'
import type { Simulator } from './generated/plugin'
import { t } from './locales/text'

/**
 * Settings › Simulators: whether the agent's input goes in as a person gives
 * it, and the phones each connected device of the user's reaches, a group for
 * each device, whose Connect a Phone… opens the dialog that adds one.
 */
defineProps<{
  humanInput: boolean
  /** The user's connected devices, each with its phones. */
  devices: readonly DevicePhones[]
  /** The page's operation of a method on what a key names (`PageContext.operation`), which its control shows working. */
  operation?: PageContext['operation']
  /** Turns human input on or off; the switch works until it settles. */
  onSetHumanInput?: Action<[enabled: boolean]>
  /** Opens the dialog that connects a phone to a device. */
  onConnect?: (device: string) => void
  /** Disconnects the phone of an adb serial from a device; the button works until it settles. */
  onDisconnect?: Action<[device: string, phone: string]>
  /** Reads a device's phones again. */
  onRetry?: Action<[device: string]>
}>()

/** A phone in one line: its system, its adb serial where the name is not it, and what is wrong with it. */
function detail(phone: Simulator): string {
  const trouble = phone.link?.trouble
  return [phone.os, phone.nativeId === phone.name ? '' : phone.nativeId, trouble ? t(`settings.trouble.${trouble}`) : '']
    .filter((part) => part !== '')
    .join(' · ')
}
</script>

<template>
  <SettingsPage :title="t('window.name')">
    <SettingsGroup>
      <SettingsRow :label="t('settings.humanInput')" :description="t('settings.humanInputDescription')">
        <Switch
          :model-value="humanInput"
          size="sm"
          :aria-label="t('settings.humanInput')"
          :operation="operation?.('set_human_input', 'human-input')"
          @update:model-value="onSetHumanInput?.($event)"
        />
      </SettingsRow>
    </SettingsGroup>
    <SettingsGroup v-for="device in devices" :key="device.id" :title="t('settings.phonesOn', { device: device.name })">
      <template #actions>
        <Button size="sm" @click="onConnect?.(device.id)">{{ t('settings.connectPhone') }}</Button>
      </template>
      <RegionStatus v-if="device.phones === 'loading'" class="min-h-24" status="loading" :label="t('settings.loadingPhones')" />
      <RegionStatus
        v-else-if="device.phones === 'failed'"
        class="min-h-24"
        status="failed"
        :label="t('settings.phonesFailed')"
        :detail="device.failure"
        :loading-label="t('settings.loadingPhones')"
        :on-retry="() => onRetry?.(device.id)"
      />
      <template v-else>
        <SettingsRow v-for="phone in device.phones" :key="phone.nativeId" :label="phone.name" :description="detail(phone)">
          <!-- A phone on a cable goes by unplugging it. -->
          <Button
            v-if="phone.link?.network"
            size="sm"
            :operation="operation?.('disconnect_phone', `${device.id}/${phone.nativeId}`)"
            @click="onDisconnect?.(device.id, phone.nativeId)"
          >{{ t('settings.disconnect') }}</Button>
        </SettingsRow>
        <div v-if="device.phones.length === 0" class="select-none px-4 py-6 text-center text-[13px] text-fg-subtle">
          {{ t('settings.noPhones') }}
        </div>
      </template>
    </SettingsGroup>
  </SettingsPage>
</template>
