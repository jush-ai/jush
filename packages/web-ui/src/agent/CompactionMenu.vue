<script setup lang="ts">
import { computed } from 'vue'
import type { CompactionMethod } from '@jush-ai/protocol'
import { t } from '../locales/text'
import type { OverlayStore } from '../overlay/overlayStore'
import Dropdown from '../ui/Dropdown.vue'
import Menu from '../ui/Menu.vue'
import MenuDivider from '../ui/MenuDivider.vue'
import MenuItem from '../ui/MenuItem.vue'

/** Settings chooses the default. A conversation can follow it or keep its own choice. */
const props = defineProps<{
  overlayStore: OverlayStore
  method: CompactionMethod | null
  defaultMethod?: CompactionMethod
  saving?: boolean
}>()
const emit = defineEmits<{
  select: [method: CompactionMethod]
  followDefault: []
}>()
const methods: readonly CompactionMethod[] = ['summary', 'history']
const label = (method: CompactionMethod) => t(`settings.agent.compaction.${method}`)
const inherited = computed(() => props.defaultMethod
  ? t('settings.agent.compaction.default', { method: label(props.defaultMethod) })
  : null)
</script>

<template>
  <Dropdown
    :overlay-store="overlayStore"
    :variant="defaultMethod ? 'ghost' : 'default'"
    :trigger-label="t('settings.agent.compaction.label')"
    :disabled="saving"
    size="sm"
    width="shrink"
  >
    <template #trigger>
      <span v-if="defaultMethod" class="truncate">{{ method ? label(method) : inherited }}</span>
      <!-- The description in Settings wraps at the same width for either choice. -->
      <span v-else class="grid min-w-0 text-left">
        <span
          v-for="option in methods"
          :key="option"
          class="col-start-1 row-start-1 truncate"
          :class="{ invisible: option !== method }"
          :aria-hidden="option !== method"
        >{{ label(option) }}</span>
      </span>
    </template>
    <template #content="{ close }">
      <Menu>
        <template v-if="inherited">
          <MenuItem
            :label="inherited"
            choice
            :is-selected="method === null"
            @select="emit('followDefault'); close()"
          />
          <MenuDivider />
        </template>
        <MenuItem
          v-for="option in methods"
          :key="option"
          :label="label(option)"
          choice
          :is-selected="method === option"
          @select="emit('select', option); close()"
        />
      </Menu>
    </template>
  </Dropdown>
</template>
