<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { Bot, History, RotateCw } from '@lucide/vue'
import { appOverlayStore } from '../overlay/appOverlay'
import Button from '../ui/Button.vue'
import Dropdown from '../ui/Dropdown.vue'
import HighlightText from '../ui/HighlightText.vue'
import IconButton from '../ui/IconButton.vue'
import IndeterminateSpinner from '../ui/IndeterminateSpinner.vue'
import Menu from '../ui/Menu.vue'
import Tag from '../ui/Tag.vue'
import Tooltip from '../ui/Tooltip.vue'
import { formatAge } from '../ui/dates'
import { ICON_PX } from '../ui/icon-metrics'
import { usePhone } from '../ui/phone'
import { t } from './locales/text'
import type { SidebarPoolHistoryEntry } from './types'

/**
 * Searchable popover listing finished workers of a project's active Worker Pool,
 * newest ended first. History is loaded lazily when opened so the main sidebar
 * state stays lightweight.
 */
const props = defineProps<{
  projectId: string
  workflowId?: string
  activeId: string | null
  loadHistory?: (projectId: string) => Promise<SidebarPoolHistoryEntry[]>
}>()

const emit = defineEmits<{
  select: [conversationId: string]
}>()

const phone = usePhone()
const dropdown = ref<InstanceType<typeof Dropdown>>()
const isOpen = ref(false)
const loading = ref(false)
const failed = ref(false)
const entries = ref<SidebarPoolHistoryEntry[]>([])
const openedAt = ref(Date.now())
let requestSeq = 0

async function refresh(): Promise<void> {
  if (!props.loadHistory) {
    entries.value = []
    failed.value = false
    loading.value = false
    return
  }
  const seq = ++requestSeq
  loading.value = true
  failed.value = false
  openedAt.value = Date.now()
  try {
    const loaded = await props.loadHistory(props.projectId)
    if (seq === requestSeq) {
      entries.value = loaded
    }
  } catch {
    if (seq === requestSeq) {
      entries.value = []
      failed.value = true
    }
  } finally {
    if (seq === requestSeq) {
      loading.value = false
    }
  }
}

watch(
  [() => props.projectId, () => props.workflowId],
  () => {
    requestSeq += 1
    entries.value = []
    failed.value = false
    loading.value = false
    if (isOpen.value) {
      void refresh()
    }
  },
)

watch(isOpen, (open) => {
  if (open) {
    void refresh()
  }
})

const items = computed(() => {
  const now = openedAt.value
  return entries.value.map((entry) => ({
    id: entry.conversationId,
    number: entry.number,
    label: `#${entry.number} ${entry.title}`,
    title: entry.title,
    icon: Bot,
    value: formatAge(entry.endedAt, now),
    profile: entry.profile,
    outcome: entry.outcome,
  }))
})

function select(conversationId: string, close: () => void): void {
  emit('select', conversationId)
  close()
}

defineExpose({
  open: () => dropdown.value?.open(),
  close: () => dropdown.value?.close(),
})
</script>

<template>
  <Dropdown
    ref="dropdown"
    v-model:open="isOpen"
    :overlay-store="appOverlayStore"
    :offset="6"
  >
    <template #trigger="{ isOpen: opened }">
      <Tooltip :content="t('pool.history')" placement="right">
        <IconButton
          :icon="History"
          :size="phone ? 'lg' : 'xs'"
          :icon-size="phone ? ICON_PX.in32 : ICON_PX.in24"
          variant="ghost"
          :pressed="opened"
          :aria-label="t('pool.history')"
        />
      </Tooltip>
    </template>
    <template #content="{ close }">
      <div
        v-if="loading && entries.length === 0"
        class="flex w-80 items-center justify-center gap-2 px-3 py-6 text-chrome text-fg-muted"
      >
        <IndeterminateSpinner :size="14" />
        <span>{{ t('pool.loadingHistory') }}</span>
      </div>
      <div
        v-else-if="failed && entries.length === 0"
        class="flex w-80 flex-col items-center gap-2 px-3 py-6 text-center text-chrome text-fg-muted"
      >
        <span>{{ t('pool.failedHistory') }}</span>
        <Button size="sm" :icon="RotateCw" @click="void refresh()">{{ t('pool.retryHistory') }}</Button>
      </div>
      <Menu
        v-else
        class="w-80"
        filterable
        :filter-placeholder="t('pool.searchHistory')"
        :empty-text="t('pool.noHistory')"
        :items="items"
        :selected-id="activeId ?? undefined"
        :item-height="28"
        @select="select($event, close)"
      >
        <template #item="{ item, query }">
          <span class="flex min-w-0 flex-1 items-center gap-1.5">
            <span class="shrink-0 text-[11px] tabular-nums text-fg-subtle">#{{ item.number }}</span>
            <span class="min-w-0 truncate"><HighlightText :text="item.title" :query="query" /></span>
            <Tag v-if="item.profile" class="shrink-0">{{ item.profile }}</Tag>
            <Tag v-if="item.outcome === 'error'" tone="danger" class="shrink-0">{{ t('pool.outcomeError') }}</Tag>
            <Tag v-else-if="item.outcome === 'aborted'" class="shrink-0">{{ t('pool.outcomeAborted') }}</Tag>
          </span>
        </template>
      </Menu>
    </template>
  </Dropdown>
</template>
