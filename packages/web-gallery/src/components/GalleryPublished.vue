<script setup lang="ts">
import { ref } from 'vue'
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'
import SettingsPublished from '@jush-ai/web-ui/settings/SettingsPublished.vue'
import type { PublishedVersion, SettingsPublication } from '@jush-ai/web-ui/settings/published'
import { slow } from '../fixtures/slow'

/** Settings › Published over versions kept here; a timer stands in for the server. */
const MINUTE = 60_000
const ago = (minutes: number) => new Date(Date.now() - minutes * MINUTE).toISOString()

const versions = ref<Record<string, PublishedVersion[]>>({
  news: [
    { number: 3, publishedAt: ago(5), restores: null, files: 1, size: 4_312 },
    { number: 2, publishedAt: ago(24 * 60), restores: null, files: 1, size: 4_117 },
    { number: 1, publishedAt: ago(48 * 60), restores: null, files: 1, size: 3_980 },
  ],
  orders: [{ number: 1, publishedAt: ago(26 * 60), restores: null, files: 14, size: 812_000 }],
})
const publications = ref<SettingsPublication[]>([
  { id: 'news', name: 'news', url: 'https://jush.example/p/news-Jq3vX8mT2kLw9RbN4cYz7e/feed.xml', current: versions.value['news']![0]! },
  { id: 'orders', name: 'orders', url: 'https://jush.example/p/orders-h5KpW2sVd8QfG7uMx3aZ9t/', current: versions.value['orders']![0]! },
])

async function readVersions(id: string): Promise<PublishedVersion[]> {
  await slow()
  return versions.value[id] ?? []
}

async function restore(id: string, number: number): Promise<void> {
  await slow()
  const known = versions.value[id] ?? []
  const old = known.find((version) => version.number === number)
  if (!old || !known[0])
    return
  const current = { ...old, number: known[0].number + 1, publishedAt: new Date().toISOString(), restores: number }
  versions.value[id] = [current, ...known]
  publications.value = publications.value.map((publication) => (publication.id === id ? { ...publication, current } : publication))
}

let resets = 0
async function reset(id: string): Promise<void> {
  await slow()
  resets += 1
  const key = `Rn6bY4tPz1WcE8sHq5Jd${String(resets).padStart(2, '0')}`
  publications.value = publications.value.map((publication) => publication.id === id
    ? { ...publication, url: publication.url.replace(/-[^/-]+\//, `-${key}/`) }
    : publication)
}

async function remove(id: string): Promise<void> {
  await slow()
  publications.value = publications.value.filter((publication) => publication.id !== id)
}
</script>

<template>
  <SettingsPublished
    :publications="publications"
    load="ready"
    :overlay-store="appOverlayStore"
    :read-versions="readVersions"
    :on-restore="restore"
    :on-reset="reset"
    :on-remove="remove"
    @retry="() => {}"
  />
</template>
