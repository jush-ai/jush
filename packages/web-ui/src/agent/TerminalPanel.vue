<script setup lang="ts">
import { t } from './locales/text'
import { watch } from 'vue'
import { SquareTerminal } from '@lucide/vue'
import RegionStatus from '../ui/RegionStatus.vue'
import TerminalView from './TerminalView.vue'
import type { CommandScreen } from './command-windows'

// Both windows share this owner. Teleport moves the same terminal, with
// its scrollback and reading position, when its command changes kind.
const props = defineProps<{
  screens: readonly CommandScreen[]
}>()

const emit = defineEmits<{
  /** Read the output of the ended command `id`. */
  read: [id: string]
}>()

watch(() => props.screens.flatMap(({ active }) => active?.outputRead?.state === 'unread' ? [active.id] : []), (unread, before) => {
  for (const id of unread) {
    if (!before?.includes(id))
      emit('read', id)
  }
}, { immediate: true })
</script>

<template>
  <Teleport v-for="{ active, kind, target } in screens" :key="active?.id ?? kind" :to="target">
    <RegionStatus
      v-if="active?.outputRead"
      class="h-full"
      :status="active.outputRead.state === 'failed' ? 'failed' : 'loading'"
      :label="active.outputRead.state === 'failed' ? t('terminals.outputUnavailable') : t('terminals.outputLoading')"
      :loading-label="t('terminals.outputLoading')"
      :detail="active.outputRead.state === 'failed' ? active.outputRead.message : null"
      :on-retry="() => emit('read', active!.id)"
    />
    <RegionStatus
      v-else-if="active?.notStored"
      class="h-full"
      status="note"
      :icon="SquareTerminal"
      :label="t('terminals.outputNotStored', { reason: active.notStored })"
    />
    <TerminalView v-else-if="active" :key="active.id" :terminal="active" />
    <RegionStatus v-else class="h-full" status="note" :icon="SquareTerminal" :label="t('terminals.none')" />
  </Teleport>
</template>
