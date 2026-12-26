<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { LiveActivityOverlay, LiveNote, RegionStatus, downloadProgress, observeSettledSize } from '@jush-ai/plugin-sdk'
import type { TaskSession } from './session'
import { t } from '../locales/text'

/**
 * The picture Skydive gets, whole and never larger than its own pixels, with
 * a ring where Skydive last acted. It takes no input.
 */
const props = defineProps<{
  session: TaskSession
  shown: boolean
}>()

/** This view, by which the session knows whether anyone looks. */
const self = {}
const area = ref<HTMLElement | null>(null)
const host = ref<HTMLElement | null>(null)
const size = ref({ width: 0, height: 0 })
const state = computed(() => props.session.state)

/** Where the picture lies in the area, in CSS pixels; none while there is none to show. */
const placement = computed(() => {
  const picture = state.value.picture
  const { width: across, height: down } = size.value
  if (!picture || state.value.failed || state.value.gone || across === 0 || down === 0) {
    return null
  }
  const scale = Math.min(across / picture.pictureWidth, down / picture.pictureHeight, 1)
  const width = Math.round(picture.pictureWidth * scale)
  const height = Math.round(picture.pictureHeight * scale)
  return { left: Math.round((across - width) / 2), top: Math.round((down - height) / 2), width, height, scale }
})
const mark = computed(() => {
  const point = state.value.activity.point
  const at = placement.value
  return point && at ? { x: at.left + point.x * at.scale, y: at.top + point.y * at.scale } : null
})

const progress = computed(() => downloadProgress(props.session.api.downloading()))
/** What the view waits for, while it shows no picture. */
const waiting = computed(() => {
  if (state.value.picture) {
    return null
  }
  if (state.value.connection !== 'live') {
    return progress.value ? t('region.downloading') : t('region.connecting')
  }
  // A task that stopped before its screen showed, or whose files are gone, has none.
  return state.value.task?.state === 'working' || state.value.task?.picture ? t('region.screen') : null
})
const note = computed(() => {
  if (!state.value.picture) {
    return null
  }
  return props.session.stream.reconnecting ? t('region.connecting') : state.value.connection === 'stalled' ? t('region.waiting') : null
})

watch(() => props.shown, (shown) => props.session.stream.showIn(self, shown), { immediate: true })

/** The device pixels the area has, which the device codes no more than. */
let room: { width: number; height: number } | null = null
let observer: ResizeObserver | null = null
let stopSizing: (() => void) | null = null

/** Where this web browser shows live pictures, the canvas goes in and the device is asked for them. */
function show(): void {
  if (!props.session.pictures.value || !host.value) {
    return
  }
  host.value.append(props.session.stream.canvas)
  if (room) {
    props.session.stream.showsAt(room.width, room.height)
  }
}
watch(props.session.pictures, show)

onMounted(() => {
  show()
  if (!area.value) {
    return
  }
  observer = new ResizeObserver(([entry]) => {
    // A hidden tab's area, which has no size, keeps the size it had.
    if (entry && entry.contentRect.width > 0 && entry.contentRect.height > 0) {
      size.value = { width: entry.contentRect.width, height: entry.contentRect.height }
    }
  })
  observer.observe(area.value)
  stopSizing = observeSettledSize(area.value, ({ width, height }) => {
    if (width > 0 && height > 0) {
      room = { width: width * window.devicePixelRatio, height: height * window.devicePixelRatio }
      show()
    }
  })
})
onBeforeUnmount(() => {
  observer?.disconnect()
  stopSizing?.()
  props.session.stream.showIn(self, false)
  // The canvas is the session's, and outlives this view.
  host.value?.replaceChildren()
})
</script>

<template>
  <div ref="area" class="relative min-h-0 flex-1 overflow-hidden bg-sunken">
    <div
      ref="host"
      class="absolute [&>canvas]:block [&>canvas]:size-full"
      :style="placement ? { left: `${placement.left}px`, top: `${placement.top}px`, width: `${placement.width}px`, height: `${placement.height}px` } : { visibility: 'hidden' }"
    />
    <LiveActivityOverlay :active="state.activity.active" :mark="mark" />
    <RegionStatus v-if="session.pictures.value === false" class="absolute inset-0" status="note" :label="t('region.unsupported')" />
    <RegionStatus v-else-if="state.gone" class="absolute inset-0" status="note" :label="t('reasons.task_not_found')" />
    <RegionStatus v-else-if="state.failed" class="absolute inset-0" status="failed" :label="t('region.couldntShow')" :detail="t('reasons.picture_failed')" />
    <RegionStatus v-else-if="waiting" class="absolute inset-0" status="loading" :label="waiting" :progress="progress" />
    <LiveNote v-if="note" :label="note" class="bottom-0" />
  </div>
</template>
