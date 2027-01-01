<script setup lang="ts">
import { ref, watch } from 'vue'
import { formatBytes } from '../files/format'
import type { OverlayStore } from '../overlay/overlayStore'
import AsyncRegion from '../ui/AsyncRegion.vue'
import Button from '../ui/Button.vue'
import Dialog from '../ui/Dialog.vue'
import RelativeTime from '../ui/RelativeTime.vue'
import { t } from './locales/text'
import type { PublishedVersion, SettingsPublication } from './published'

/**
 * The versions of a publication, newest first. Each but the one in use is
 * restored from its row, which publishes its files again as the newest.
 */
const props = defineProps<{
  isOpen: boolean
  overlayStore: OverlayStore
  publication: SettingsPublication
  readVersions: (id: string) => Promise<readonly PublishedVersion[]>
  onRestore?: (id: string, version: number) => Promise<void>
}>()
const emit = defineEmits<{ close: [] }>()

const versions = ref<readonly PublishedVersion[]>([])
const state = ref<'loading' | 'ready' | 'failed'>('loading')
let latest = 0

/** Reads the versions; the ones shown stay until the new ones are here. */
async function read(): Promise<void> {
  const reading = ++latest
  if (versions.value.length === 0)
    state.value = 'loading'
  try {
    const found = await props.readVersions(props.publication.id)
    if (reading !== latest)
      return
    versions.value = found
    state.value = 'ready'
  } catch {
    if (reading === latest)
      state.value = 'failed'
  }
}

// Opened, and again with each version published while it shows.
watch(
  () => [props.isOpen, props.publication.current.number] as const,
  ([shown]) => {
    if (shown)
      void read()
  },
  { immediate: true },
)
</script>

<template>
  <Dialog
    :is-open="isOpen"
    :overlay-store="overlayStore"
    :label="t('published.historyTitle', { name: publication.name })"
    @close="emit('close')"
  >
    <div class="flex flex-col gap-3 px-5 py-5">
      <h3 class="truncate pr-8 text-[15px] font-medium text-fg-emphasis">
        {{ t('published.historyTitle', { name: publication.name }) }}
      </h3>
      <AsyncRegion
        :state="state"
        :label="t('published.historyLoading')"
        :error="t('published.historyFailed')"
        :on-retry="read"
      >
        <ul class="flex flex-col">
          <li
            v-for="(version, index) in versions"
            :key="version.number"
            class="flex min-h-12 items-center gap-3 border-t border-line-subtle first:border-t-0"
          >
            <div class="min-w-0 flex-1">
              <div class="truncate text-setting text-fg">
                {{ t('published.version', { number: version.number }) }}
                <span v-if="version.restores !== null" class="text-fg-subtle">
                  · {{ t('published.restored', { number: version.restores }) }}
                </span>
              </div>
              <div class="truncate text-detail text-fg-subtle">
                <RelativeTime :timestamp="version.publishedAt" />
                · {{ t('published.files', { count: version.files }, version.files) }} · {{ formatBytes(version.size) }}
              </div>
            </div>
            <span v-if="index === 0" class="shrink-0 text-detail text-fg-subtle">
              {{ t('published.inUse') }}
            </span>
            <Button
              v-else
              size="sm"
              :operation="{ action: `restore:${version.number}`, target: `publication:${publication.id}`, group: 'restore' }"
              @click="onRestore?.(publication.id, version.number)"
            >
              {{ t('published.restore') }}
            </Button>
          </li>
        </ul>
      </AsyncRegion>
      <p class="text-detail text-fg-subtle">{{ t('published.kept') }}</p>
    </div>
  </Dialog>
</template>
