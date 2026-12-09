<script setup lang="ts">
import { computed, h } from 'vue'
import IndeterminateSpinner from '../ui/IndeterminateSpinner.vue'
import Menu from '../ui/Menu.vue'
import MenuItem from '../ui/MenuItem.vue'
import FileIcon from './FileIcon.vue'
import { driveIcon } from './file-icons'
import type { FileBrowserDrive, FileBrowserEntry, FileBrowserSource } from './types'
import { isHiddenName, joinPath, samePath } from './paths'
import { DEFAULT_SORT, sortDrives, sortEntries } from './file-browser-state'
import { failureShown } from './file-cache'
import { t } from './locales/text'
import { useShowing } from './showing'

/**
 * One directory (or the Windows drives list when `path` is `null`) as a menu:
 * directories first, each directory or drive opening its own entries as a
 * submenu, so a breadcrumb can offer the files beside the one shown and
 * everything under them.
 *
 * Choosing a file reports it; a directory or drive only unfolds. The listing
 * shows while the menu does, as the source keeps it.
 */
const props = defineProps<{
  source: Pick<FileBrowserSource, 'showListing'> & Partial<Pick<FileBrowserSource, 'showDrives'>>
  /** The directory listed, or `null` for the Windows drives list. */
  path: string | null
  /** The entry on the way to what is shown, marked as current. */
  current?: string | null
}>()

const emit = defineEmits<{
  pick: [path: string]
}>()

const listingShown = useShowing(
  () => props.source,
  () => props.path ?? undefined,
  (source, path) => source.showListing(path),
)
const drivesShown = useShowing(
  () => props.source,
  () => (props.path === null ? 'drives' : undefined),
  (source) => source.showDrives?.(),
)

const isDrives = computed(() => props.path === null)
const activeEntry = computed(() => (isDrives.value ? drivesShown.entry.value : listingShown.entry.value))
// A menu has no sort controls: folders first, then names (or drives in letter order).
const entries = computed(() => sortEntries(listingShown.entry.value?.value ?? [], DEFAULT_SORT))
const drives = computed(() => sortDrives(drivesShown.entry.value?.value ?? [], { key: null, direction: 'asc' }))
const loading = computed(() => activeEntry.value?.answer == null && activeEntry.value?.failure == null)
const failure = computed(() => failureShown(activeEntry.value))

function iconFor(entry: FileBrowserEntry) {
  return () => h(FileIcon, { name: entry.name, isDirectory: entry.isDirectory, size: 16 })
}

function driveIconFor(drive: FileBrowserDrive) {
  return () => h(FileIcon, { name: drive.path, isDirectory: true, glyph: driveIcon(drive.kind), size: 16 })
}

function pathOf(entry: FileBrowserEntry): string {
  return joinPath(props.path ?? '/', entry.name)
}

function isCurrentPath(target: string): boolean {
  return props.current != null && samePath(props.current, target)
}
</script>

<template>
  <Menu>
    <div v-if="loading" class="flex h-7 items-center justify-center text-fg-faint">
      <IndeterminateSpinner :size="12" :stroke-width="1.5" />
    </div>
    <MenuItem
      v-else-if="failure"
      :label="failure.kind === 'permission' ? t('directoryMenu.noAccess') : t('directoryMenu.unavailable')"
      :note="failure.message"
      disabled
    />
    <template v-else-if="isDrives">
      <MenuItem v-if="drives.length === 0" :label="t('directoryMenu.empty')" disabled />
      <MenuItem
        v-for="drive in drives"
        :key="drive.path"
        :icon="driveIconFor(drive)"
        :label="drive.path"
        :class="isCurrentPath(drive.path) ? 'text-fg-emphasis' : ''"
      >
        <span class="flex min-w-0 items-baseline gap-2">
          <span class="truncate">{{ drive.path }}</span>
          <span v-if="drive.label" class="truncate text-detail text-fg-subtle">{{ drive.label }}</span>
        </span>
        <template #submenu>
          <DirectoryMenu
            :source="source"
            :path="drive.path"
            :current="current"
            @pick="emit('pick', $event)"
          />
        </template>
      </MenuItem>
    </template>
    <MenuItem v-else-if="entries.length === 0" :label="t('directoryMenu.empty')" disabled />
    <template v-else>
      <MenuItem
        v-for="entry in entries"
        :key="entry.name"
        :icon="iconFor(entry)"
        :label="entry.name"
        :faded="isHiddenName(entry.name)"
        :class="isCurrentPath(pathOf(entry)) ? 'text-fg-emphasis' : ''"
        @select="entry.isDirectory ? undefined : emit('pick', pathOf(entry))"
      >
        <template v-if="entry.isDirectory" #submenu>
          <DirectoryMenu
            :source="source"
            :path="pathOf(entry)"
            :current="current"
            @pick="emit('pick', $event)"
          />
        </template>
      </MenuItem>
    </template>
  </Menu>
</template>
