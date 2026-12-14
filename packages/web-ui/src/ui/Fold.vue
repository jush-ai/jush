<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { beginRowHeightMotion } from '../composables/row-motion'
import { FOLD_MS } from './fold'
import { prefersReducedMotion } from './stream-reveal'

/**
 * A panel that opens and closes by height. The content mounts when the panel
 * first opens, as a closed `<details>` costs nothing, and then stays mounted
 * so the close can animate; `open` is the only state.
 */
const props = defineProps<{
  open: boolean
}>()

const opened = ref(props.open)
/**
 * Whether the panel is drawn open.
 *
 * A first open mounts the content closed and has the browser lay it out so before
 * opening it. Content that appears in the same style change that grows its row gives
 * the transition nothing to grow from, and the panel jumped open instead.
 */
const expanded = ref(props.open)
const root = useTemplateRef<HTMLElement>('root')

let endMotion: (() => void) | null = null
let motionTimer: ReturnType<typeof setTimeout> | null = null

function stopMotion(): void {
  if (motionTimer !== null) {
    clearTimeout(motionTimer)
    motionTimer = null
  }
  endMotion?.()
  endMotion = null
}

function startMotion(): void {
  stopMotion()
  if (prefersReducedMotion())
    return
  endMotion = beginRowHeightMotion(root.value)
  // Fallback when no CSS transition runs (such as empty or hidden content).
  motionTimer = setTimeout(stopMotion, FOLD_MS + 50)
}

function setExpanded(next: boolean): void {
  if (expanded.value === next)
    return
  expanded.value = next
  startMotion()
}

function onTransitionDone(event: TransitionEvent): void {
  const el = root.value
  if (!el || event.target !== el || event.propertyName !== 'grid-template-rows')
    return
  if (!el.getAnimations?.().some((animation) => animation.playState === 'running'))
    stopMotion()
}

watch(() => props.open, async (open) => {
  if (!open || opened.value) {
    setExpanded(open)
    return
  }
  opened.value = true
  await nextTick()
  // Reading a layout value makes the browser compute the closed state now.
  void root.value?.offsetHeight
  setExpanded(props.open)
})

onBeforeUnmount(stopMotion)
</script>

<template>
  <div
    ref="root"
    class="fold"
    :class="expanded ? 'is-open' : ''"
    :style="{ '--fold-ms': `${FOLD_MS}ms` }"
    @transitionend="onTransitionDone"
    @transitioncancel="onTransitionDone"
  >
    <div class="fold-clip overflow-hidden" :inert="!open">
      <slot v-if="opened" />
    </div>
  </div>
</template>

<style scoped>
.fold {
  display: grid;
  grid-template-rows: 0fr;
  transition: grid-template-rows var(--fold-ms) ease;
}

.fold.is-open {
  grid-template-rows: 1fr;
}

.fold-clip {
  min-height: 0;
}

@media (prefers-reduced-motion: reduce) {
  .fold {
    transition: none;
  }
}
</style>
