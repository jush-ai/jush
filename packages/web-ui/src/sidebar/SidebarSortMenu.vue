<script setup lang="ts">
import { inject } from 'vue'
import Menu from '../ui/Menu.vue'
import MenuItem from '../ui/MenuItem.vue'
import { menuRootKey } from '../ui/menu-context'
import { t } from './locales/text'
import type { SidebarSort } from './group-conversations'

/**
 * Sort By's submenu on a group's label, with a check on the group's sort, as
 * Reminders' Sort By offers Manual beside its orders. A choice closes the menu,
 * as a macOS menu's does.
 */
const props = defineProps<{
  sort: SidebarSort
}>()

const emit = defineEmits<{
  choose: [sort: SidebarSort]
}>()

const menuRoot = inject(menuRootKey, null)

function choose(sort: SidebarSort): void {
  menuRoot?.dismiss()
  if (sort !== props.sort) {
    emit('choose', sort)
  }
}
</script>

<template>
  <Menu class="min-w-44">
    <MenuItem
      :label="t('groupMenu.sortManual')"
      choice
      :is-selected="sort === 'manual'"
      @select="choose('manual')"
    />
    <MenuItem
      :label="t('groupMenu.sortRecent')"
      choice
      :is-selected="sort === 'recent'"
      @select="choose('recent')"
    />
  </Menu>
</template>
