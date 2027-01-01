<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { Ellipsis, ExternalLink, History, KeyRound, Trash2 } from '@lucide/vue'
import type { OverlayStore } from '../overlay/overlayStore'
import AsyncRegion from '../ui/AsyncRegion.vue'
import ConfirmDialog from '../ui/ConfirmDialog.vue'
import CopyButton from '../ui/CopyButton.vue'
import Dropdown from '../ui/Dropdown.vue'
import IconButton from '../ui/IconButton.vue'
import Menu from '../ui/Menu.vue'
import MenuDivider from '../ui/MenuDivider.vue'
import MenuItem from '../ui/MenuItem.vue'
import RelativeTime from '../ui/RelativeTime.vue'
import Tooltip from '../ui/Tooltip.vue'
import TruncatedText from '../ui/TruncatedText.vue'
import { t } from './locales/text'
import PublishedHistoryDialog from './PublishedHistoryDialog.vue'
import SettingsGroup from './SettingsGroup.vue'
import SettingsPage from './SettingsPage.vue'
import SettingsRow from './SettingsRow.vue'
import type { PublishedVersion, SettingsPublication } from './published'

/**
 * Settings › Published: the files agents published, each at an address that
 * stays while the files behind it change
 * (`crates/backend-user-shard/src/shard/publications.rs`).
 *
 * - An agent publishes, so nothing here adds one; the empty list says so.
 * - A row is a publication's name over its address, with the version in use,
 *   a button that copies the address, and a menu.
 * - Reset Address and Delete ask first: whoever has the old address loses it,
 *   and nothing brings it back.
 */
const props = defineProps<{
  load?: 'loading' | 'ready' | 'failed'
  publications: readonly SettingsPublication[]
  overlayStore: OverlayStore
  /** Reads a publication's versions, newest first. */
  readVersions: (id: string) => Promise<readonly PublishedVersion[]>
  /** Each settles once it is done, or its failure was told. */
  onRestore?: (id: string, version: number) => Promise<void>
  onReset?: (id: string) => Promise<void>
  onRemove?: (id: string) => Promise<void>
}>()
const emit = defineEmits<{ retry: [] }>()

/** The publication a dialog is about, kept while the dialog closes. */
const subject = ref<SettingsPublication | null>(null)
const open = ref<'history' | 'reset' | 'delete' | null>(null)
/** As the list has it now, since a restore changes it under the open history. */
const current = computed(() => props.publications.find((publication) => publication.id === subject.value?.id) ?? subject.value)

// Deleted on another page: its dialog has nothing left to act on.
watch(() => props.publications, (publications) => {
  if (!publications.some((publication) => publication.id === subject.value?.id))
    open.value = null
})

function show(dialog: 'history' | 'reset' | 'delete', publication: SettingsPublication): void {
  subject.value = publication
  open.value = dialog
}

/** Runs the question's action, then closes the question if it is still this one's. */
async function confirm(action: ((id: string) => Promise<void>) | undefined): Promise<void> {
  const id = subject.value?.id
  const asked = open.value
  if (!id)
    return
  await action?.(id)
  if (subject.value?.id === id && open.value === asked)
    open.value = null
}

function openPage(url: string): void {
  window.open(url, '_blank', 'noopener,noreferrer')
}
</script>

<template>
  <SettingsPage :title="t('published.title')" :description="t('published.description')">
    <AsyncRegion :state="load ?? 'ready'" :label="t('published.loading')" :on-retry="() => emit('retry')">
      <SettingsGroup>
        <p v-if="publications.length === 0" class="px-4 py-6 text-center text-explanation text-fg-muted">
          {{ t('published.none') }}
        </p>
        <SettingsRow
          v-for="publication in publications"
          :key="publication.id"
          :label="publication.name"
          :target="`publication:${publication.id}`"
        >
          <template #description>
            <TruncatedText class="block" :text="publication.url" />
          </template>
          <div class="flex items-center gap-2">
            <span class="whitespace-nowrap text-detail text-fg-subtle">
              {{ t('published.version', { number: publication.current.number }) }} ·
              <RelativeTime :timestamp="publication.current.publishedAt" />
            </span>
            <CopyButton :source="publication.url" :label="t('published.copy')" />
            <Dropdown :overlay-store="overlayStore" align="end">
              <template #trigger="{ isOpen: shown }">
                <Tooltip :content="t('published.more')">
                  <IconButton
                    size="sm"
                    :icon="Ellipsis"
                    variant="ghost"
                    :pressed="shown"
                    :aria-label="t('published.moreFor', { name: publication.name })"
                  />
                </Tooltip>
              </template>
              <template #content="{ close }">
                <Menu>
                  <MenuItem :icon="ExternalLink" :label="t('published.open')" @select="openPage(publication.url); close()" />
                  <MenuItem :icon="History" :label="t('published.history')" @select="show('history', publication); close()" />
                  <MenuItem :icon="KeyRound" :label="t('published.reset')" @select="show('reset', publication); close()" />
                  <MenuDivider />
                  <MenuItem :icon="Trash2" is-danger :label="t('published.delete')" @select="show('delete', publication); close()" />
                </Menu>
              </template>
            </Dropdown>
          </div>
        </SettingsRow>
      </SettingsGroup>
    </AsyncRegion>

    <PublishedHistoryDialog
      v-if="current"
      :key="current.id"
      :is-open="open === 'history'"
      :overlay-store="overlayStore"
      :publication="current"
      :read-versions="readVersions"
      :on-restore="onRestore"
      @close="open = null"
    />
    <ConfirmDialog
      v-if="subject"
      :is-open="open === 'reset'"
      :overlay-store="overlayStore"
      :title="t('published.resetTitle', { name: subject.name })"
      :action="t('published.resetAction')"
      :operation="{ action: 'reset', target: `publication:${subject.id}` }"
      :on-confirm="() => confirm(onReset)"
      @close="open = null"
    >
      {{ t('published.resetBody') }}
    </ConfirmDialog>
    <ConfirmDialog
      v-if="subject"
      :is-open="open === 'delete'"
      :overlay-store="overlayStore"
      :title="t('published.deleteTitle', { name: subject.name })"
      :action="t('published.deleteAction')"
      :operation="{ action: 'delete', target: `publication:${subject.id}` }"
      :on-confirm="() => confirm(onRemove)"
      @close="open = null"
    >
      {{ t('published.deleteBody') }}
    </ConfirmDialog>
  </SettingsPage>
</template>
