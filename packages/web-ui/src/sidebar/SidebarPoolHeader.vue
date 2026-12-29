<script setup lang="ts">
import { ref } from 'vue'
import { TriangleAlert } from '@lucide/vue'
import FoldChevron from '@jush-agent/web-ui/ui/FoldChevron.vue'
import StatusDot from '@jush-agent/web-ui/ui/StatusDot.vue'
import Tooltip from '@jush-agent/web-ui/ui/Tooltip.vue'
import { vContextMenu, type ContextMenuDeclaration } from '@jush-agent/web-ui/ui/context-menu'
import { ICON_PX } from '@jush-agent/web-ui/ui/icon-metrics'
import { t } from './locales/text'
import PoolHistoryMenu from './PoolHistoryMenu.vue'
import type { SidebarPoolHistoryEntry, SidebarProjectPool } from './types'

/**
 * Pinned Worker Pool row under a project when a pool-enabled workflow is active.
 * Uses a left-aligned FoldChevron in the ConversationDot slot (so it reads as an
 * expandable child of the project rather than a sibling folder), a reserved-width
 * running dot + count slot so layout never shifts, and an inline History popover.
 */
defineProps<{
  projectId: string
  pool: SidebarProjectPool
  expanded: boolean
  focused: boolean
  activeId: string | null
  menu: (projectId: string) => ContextMenuDeclaration
  loadHistory?: (projectId: string) => Promise<SidebarPoolHistoryEntry[]>
}>()

const emit = defineEmits<{
  toggle: [projectId: string]
  selectHistory: [conversationId: string]
}>()

const historyMenu = ref<InstanceType<typeof PoolHistoryMenu>>()

defineExpose({
  openHistory: () => historyMenu.value?.open(),
})
</script>

<template>
  <div
    role="button"
    :aria-expanded="expanded"
    class="group/pool relative flex h-7 cursor-default select-none items-center gap-2 rounded-md pl-2.5 pr-1 text-chrome text-fg-body transition-colors duration-200 ease-out hover:bg-hover hover:text-fg phone:h-11 phone:gap-3 phone:rounded-lg phone:pl-3 phone:pr-0.5 phone:text-[16px]"
    :class="[focused ? 'focus-ring-shown' : '']"
    v-context-menu="menu(projectId)"
    @click="emit('toggle', projectId)"
  >
    <span class="flex size-3.5 shrink-0 items-center justify-center text-fg-subtle phone:size-4">
      <FoldChevron
        :open="expanded"
        :size="ICON_PX.in20"
      />
    </span>
    <span class="flex min-w-0 flex-1 items-center gap-1">
      <span class="min-w-0 truncate">{{ t('pool.title') }}</span>
      <Tooltip
        v-if="pool.unavailable"
        :content="pool.unavailable"
        tag="span"
        class="flex shrink-0 items-center text-on-warning"
      >
        <TriangleAlert :size="ICON_PX.in20" />
      </Tooltip>
    </span>
    <!-- Reserved-width status slot: keeps room for the running dot + count so
         starting or finishing workers never shifts the History button or label. -->
    <span class="flex shrink-0 items-center gap-1">
      <span
        class="inline-flex min-w-[2.25rem] items-center justify-end gap-1.5 text-[11px] tabular-nums text-fg-muted"
        :class="pool.runningCount > 0 ? 'opacity-100' : 'invisible'"
        :aria-label="pool.runningCount > 0 ? t('pool.running', { count: pool.runningCount }) : undefined"
      >
        <StatusDot
          tone="accent"
          :breathing="pool.working"
        />
        <span>{{ pool.runningCount > 0 ? pool.runningCount : 0 }}</span>
      </span>
      <span class="on-fill flex items-center" @click.stop>
        <PoolHistoryMenu
          ref="historyMenu"
          :project-id="projectId"
          :workflow-id="pool.workflowId"
          :active-id="activeId"
          :load-history="loadHistory"
          @select="emit('selectHistory', $event)"
        />
      </span>
    </span>
  </div>
</template>
