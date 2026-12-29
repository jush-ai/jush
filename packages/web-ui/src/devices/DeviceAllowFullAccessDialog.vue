<script setup lang="ts">
import { t } from './locales/text'
import type { OverlayStore } from '../overlay/overlayStore'
import ConfirmDialog from '../ui/ConfirmDialog.vue'
import type { Action, Operation } from '../ui/operations'

/**
 * The confirmation before a restricted paired device is promoted to full
 * access: commands on it gain account, credential, and cross-device reach.
 */
defineProps<{
  isOpen: boolean
  overlayStore: OverlayStore
  /** The device's name. */
  device: string
  onConfirm?: Action
  operation?: Operation
}>()
const emit = defineEmits<{
  close: []
}>()
</script>

<template>
  <ConfirmDialog
    :is-open="isOpen"
    :overlay-store="overlayStore"
    :title="t('allowFull.title', { device })"
    :action="t('allowFull.action')"
    :operation="operation"
    @close="emit('close')"
    @confirm="onConfirm?.()"
  >
    <p>
      {{ t('allowFull.body') }}
    </p>
  </ConfirmDialog>
</template>
