<script setup lang="ts">
import { computed } from 'vue'
import Button from '@jush-agent/web-ui/ui/Button.vue'
import Dialog from '@jush-agent/web-ui/ui/Dialog.vue'
import { t as uiText } from '../locales/text'
import type { OverlayStore } from '../overlay/overlayStore'
import { t } from './locales/text'

export type PoolSwitchDialogMode = 'enable' | 'switch' | 'leave'

/**
 * Confirmation dialog for all human-initiated project Worker Pool transitions:
 * enabling pool mode, switching between two pool workflows, or leaving pool mode.
 */
const props = defineProps<{
  isOpen: boolean
  overlayStore: OverlayStore
  mode: PoolSwitchDialogMode
  projectName: string
  /** Current pool workflow display name (for `switch` and `leave`). */
  currentWorkflowName?: string
  /** Target pool workflow display name (for `enable` and `switch`). */
  targetWorkflowName?: string
  /** Non-pool choice name when leaving from a conversation's Workflow menu. */
  initiatingChoiceLabel?: string
  /** Running per-conversation subagents that will be stopped when entering pool mode. */
  runningSubagentCount?: number
  /** Running pool workers that will be interrupted when switching or leaving pool mode. */
  runningPoolCount?: number
  /** Disables buttons and shows a spinner while the transition request is in flight. */
  busy?: boolean
}>()

const emit = defineEmits<{
  close: []
  confirm: []
}>()

const title = computed(() => {
  if (props.mode === 'enable') {
    return t('poolSwitch.enableTitle', { project: props.projectName })
  }
  if (props.mode === 'switch') {
    return t('poolSwitch.switchTitle', {
      project: props.projectName,
      workflow: props.targetWorkflowName ?? '',
    })
  }
  return t('poolSwitch.leaveTitle', { project: props.projectName })
})

const body = computed(() => {
  if (props.mode === 'enable') {
    return t('poolSwitch.enableBody', {
      project: props.projectName,
      workflow: props.targetWorkflowName ?? '',
    })
  }
  if (props.mode === 'switch') {
    return t('poolSwitch.switchBody', {
      project: props.projectName,
      current: props.currentWorkflowName ?? '',
      workflow: props.targetWorkflowName ?? '',
    })
  }
  if (props.initiatingChoiceLabel) {
    return t('poolSwitch.leaveBodyWithInitiating', {
      project: props.projectName,
      choice: props.initiatingChoiceLabel,
    })
  }
  return t('poolSwitch.leaveBodyAll', { project: props.projectName })
})

const warning = computed(() => {
  if (props.mode === 'enable' && (props.runningSubagentCount ?? 0) > 0) {
    const count = props.runningSubagentCount!
    return t('poolSwitch.enableSubagentsWarning', { count }, count)
  }
  if (props.mode === 'switch' && (props.runningPoolCount ?? 0) > 0) {
    const count = props.runningPoolCount!
    return t('poolSwitch.switchRunningWarning', { count }, count)
  }
  if (props.mode === 'leave' && (props.runningPoolCount ?? 0) > 0) {
    const count = props.runningPoolCount!
    return t('poolSwitch.leaveRunningWarning', { count }, count)
  }
  return null
})

const actionLabel = computed(() => {
  if (props.mode === 'enable') return t('poolSwitch.enableAction')
  if (props.mode === 'switch') return t('poolSwitch.switchAction')
  return t('poolSwitch.leaveAction')
})

const actionVariant = computed<'primary' | 'danger'>(() =>
  (props.mode === 'leave' || props.mode === 'switch') && (props.runningPoolCount ?? 0) > 0
    ? 'danger'
    : 'primary',
)
</script>

<template>
  <Dialog
    :is-open="isOpen"
    :overlay-store="overlayStore"
    :label="title"
    @close="!busy && emit('close')"
  >
    <div class="flex flex-col gap-3 px-5 pt-5">
      <header class="select-none pr-10">
        <h3 class="text-[15px] font-medium text-fg-emphasis">{{ title }}</h3>
        <p class="mt-1.5 text-explanation leading-5 text-fg-muted">
          {{ body }}
        </p>
        <p
          v-if="warning"
          class="mt-2 text-explanation leading-5 text-on-warning"
        >
          {{ warning }}
        </p>
      </header>
    </div>
    <template #footer>
      <template v-if="actionVariant === 'danger'">
        <!-- Cancel is the default, last: Return and the opening focus never interrupt running workers. -->
        <Button variant="danger" :loading="busy" @click="emit('confirm')">
          {{ actionLabel }}
        </Button>
        <Button variant="primary" :disabled="busy" @click="emit('close')">
          {{ uiText('common.cancel') }}
        </Button>
      </template>
      <template v-else>
        <Button :disabled="busy" @click="emit('close')">{{ uiText('common.cancel') }}</Button>
        <Button variant="primary" :loading="busy" @click="emit('confirm')">
          {{ actionLabel }}
        </Button>
      </template>
    </template>
  </Dialog>
</template>
