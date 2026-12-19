<script setup lang="ts">
import { t } from './locales/text'
import { computed, onBeforeUnmount, provide, ref, watch } from 'vue'
import { useEventListener } from '@vueuse/core'
import { useEscapeClose } from '../composables/useEscapeClose'
import { PanelLeft } from '@lucide/vue'
import IconButton from '../ui/IconButton.vue'
import ResizeHandle from '../ui/ResizeHandle.vue'
import { clampSize } from '../ui/resize-handle'
import { SCREEN_EDGE_PX, usePhone } from '../ui/phone'
import { createFingerDrag, takesMove } from '../ui/finger-drag'
import { useBackClose } from '../overlay/back-close'
import { appOverlayStore } from '../overlay/appOverlay'
import { SIDEBAR_WIDTH } from './sidebar-width'
import { sidebarDrawerKey } from './sidebar-drawer'

/**
 * The app frame: the sidebar and the main pane, with a divider sizing the
 * sidebar. The sidebar keeps a px width, which the host keeps (v-model) and
 * hears `resizeEnd` for when it has settled, the moment to persist it.
 *
 * Each pane is a region (`data-region`, `ui/region.ts`): a menu opened from a
 * trigger in it grows toward its inside.
 *
 * On a computer the sidebar collapses (`collapsed`, v-model, which the host keeps in
 * the browser): it slides out to the left over 200 ms while the main pane widens with
 * it, and back in the same way, at once with reduced motion. A collapsed sidebar is
 * inert, and its divider is gone. The host's `sidebar` shortcut flips `collapsed`;
 * the buttons that do are `SidebarToggle.vue`'s, reaching the frame through
 * `sidebar-drawer.ts`.
 *
 * On a phone (`ui/phone.ts`) one pane shows at a time:
 *
 * - The sidebar and the main pane slide as one strip: the sidebar, 85% of the
 *   screen and at most 320 px, comes in from the left as it pushes the pane
 *   aside, whose edge stays in view under a scrim. A tap on the scrim brings
 *   the pane back, as do a swipe left on it or on the sidebar, Escape and Back.
 *
 *       closed             a swipe right            open
 *       ┌────────┐      ┌─────┬──────┐      ┌─────────┬──┐
 *       │  main  │  ──▶ │ side│ main │  ──▶ │ sidebar │▒▒│
 *       └────────┘      └─────┴──────┘      └─────────┴──┘
 *
 * - A swipe right anywhere on the main pane opens it, unless what is under the
 *   finger takes the move itself (`takesMove`): what the finger touched moves
 *   with it. At the screen's left edge (`SCREEN_EDGE_PX`), whose touch
 *   scrolls nothing, it always opens.
 * - Every swipe follows the finger and settles by one rule (`finger-drag.ts`).
 * - The pane gives up the focus as soon as the sidebar comes in, by a swipe or
 *   a button, so the on-screen keyboard goes down with it, as a native app's
 *   does, and comes back only when the user taps a field again.
 * - The frame shows one top bar there: a page with its own puts the sidebar's
 *   button in it (`useSidebarDrawer`), and the frame's own, the button and
 *   `label`, shows only while none does.
 *
 * The main pane stacks what it holds within itself (`isolate`): a page's own
 * layers, such as the conversation's dock over its transcript, stay under the
 * drawer and its scrim, whatever their z-index.
 */
const props = withDefaults(defineProps<{
  label?: string
  /** The keys of the `sidebar` action, shown in the collapse button's tip. */
  toggleShortcut?: string
}>(), { label: 'Jush' })
const emit = defineEmits<{
  resizeEnd: [width: number]
}>()
const open = defineModel<boolean>('open', { default: false })
const collapsed = defineModel<boolean>('collapsed', { default: false })
const width = defineModel<number>('width', { default: SIDEBAR_WIDTH.default })
// A stored width outside today's bounds is shown at the bound, not rewritten.
const shownWidth = computed(() => clampSize(width.value, SIDEBAR_WIDTH))

const frame = ref<HTMLElement | null>(null)
/** The main pane, where a swipe right opens the sidebar on a phone. */
const pane = ref<HTMLElement | null>(null)

const phone = usePhone()
/** Whether the sidebar is out of the way on a computer, which a phone never is: its drawer is `open`. */
const hidden = computed(() => collapsed.value && !phone.value)

/** The pages that show their own top bar on a phone, which hides the frame's. */
const barOwners = ref(0)
provide(sidebarDrawerKey, {
  open: () => {
    open.value = true
  },
  claimBar: () => {
    barOwners.value += 1
    return () => {
      barOwners.value -= 1
    }
  },
  collapsed: () => collapsed.value,
  toggle: () => {
    collapsed.value = !collapsed.value
  },
  shortcut: () => props.toggleShortcut,
})

// The drawer is a layer Back closes.
useBackClose(() => open.value, () => {
  open.value = false
}, () => phone.value)

// Escape closes the drawer once no menu or dialog over it takes the key first.
useEscapeClose(() => open.value && phone.value && !appOverlayStore.hasExclusive(), () => {
  open.value = false
})

/** The sidebar's share of a phone's width, and the most it takes. */
const DRAWER_SHARE = 0.85
const DRAWER_MAX_PX = 320
/** The sidebar's width on a phone: 85% of the screen, at most 320 px. */
const DRAWER_WIDTH = `min(${DRAWER_SHARE * 100}vw, ${DRAWER_MAX_PX}px)`

/** The sidebar's width on a phone in px, which a swipe measures itself against: known before it shows. */
function drawerWidth(): number {
  return Math.min(window.innerWidth * DRAWER_SHARE, DRAWER_MAX_PX)
}

/**
 * How far a swipe has pulled the sidebar left of its open place, in px, while
 * a finger holds it; null at rest. A swipe that opens it starts it a whole
 * width away.
 */
const drawerPull = ref<number | null>(null)
/** Whether a finger holds the strip now, which then follows it without easing. */
const pulling = computed(() => drawerPull.value !== null)
/** Whether the sidebar is in view on a phone, open or held by a finger. */
const shown = computed(() => open.value || pulling.value)

/**
 * The px of the sidebar in view on a phone, which the sidebar, the main pane
 * and the scrim all stand by: its width open, 0 closed, and the finger's
 * travel during a swipe.
 */
const reveal = computed(() => {
  if (drawerPull.value !== null)
    return `${Math.max(0, drawerWidth() - drawerPull.value)}px`
  return open.value ? 'var(--drawer-width)' : '0px'
})
/** How dark the scrim is, from 1 with the sidebar open to 0 with it gone. */
const scrimShade = computed(() => {
  if (drawerPull.value !== null)
    return Math.max(0, 1 - drawerPull.value / drawerWidth())
  return open.value ? 1 : 0
})

/**
 * Takes the focus out of the main pane, which lowers a phone's on-screen
 * keyboard: a field the drawer covers keeps no keyboard up, and the pane
 * coming back brings none.
 */
function leavePane(): void {
  const focused = document.activeElement
  if (focused instanceof HTMLElement && pane.value?.contains(focused))
    focused.blur()
}

watch(open, (isOpen) => {
  if (isOpen && phone.value)
    leavePane()
})

/** A swipe left on the open sidebar or on the pane's edge beside it, which brings the pane back. */
const drawerOut = createFingerDrag({
  way: -1,
  size: drawerWidth,
  hold: () => {
    drawerPull.value = 0
  },
  follow: (moved) => {
    drawerPull.value = moved
  },
  settle: (goes) => {
    // The strip goes on from where the finger left it, to either place.
    drawerPull.value = null
    if (goes)
      open.value = false
  },
})

/** A swipe right on the main pane, which pushes it aside for the sidebar. */
const drawerIn = createFingerDrag({
  way: 1,
  size: drawerWidth,
  hold: () => {
    drawerPull.value = drawerWidth()
    leavePane()
  },
  follow: (moved) => {
    drawerPull.value = Math.max(0, drawerWidth() - moved)
  },
  settle: (goes) => {
    drawerPull.value = null
    if (goes)
      open.value = true
  },
  // A long press's menu, or the text it selected, keeps the finger's move.
  allows: () => !appOverlayStore.hasExclusive() && (window.getSelection()?.isCollapsed ?? true),
})

const drags = [drawerOut, drawerIn]
onBeforeUnmount(() => {
  for (const drag of drags)
    drag.dispose()
})

/**
 * A finger down anywhere on the frame: on a phone, with the sidebar closed,
 * one on the main pane may push it aside (`drawerIn`). A second finger takes
 * any drag under way from the first.
 */
function frameTouchStart(event: TouchEvent): void {
  if (event.touches.length !== 1) {
    for (const drag of drags)
      drag.cancel()
    return
  }
  const x = event.touches[0]?.clientX
  const target = event.target
  if (!phone.value || open.value || x === undefined || !(target instanceof Element) || !pane.value?.contains(target))
    return
  if (x <= SCREEN_EDGE_PX || !takesMove(target, 1, pane.value))
    drawerIn.start(event)
}

/** A finger down on the sidebar or the scrim: on a phone, a swipe left closes the sidebar. */
function drawerTouchStart(event: TouchEvent): void {
  if (phone.value)
    drawerOut.start(event)
}

useEventListener(frame, 'touchstart', frameTouchStart, { passive: true })
</script>

<template>
  <div
    ref="frame"
    class="flex h-full bg-surface-base text-fg phone:overflow-clip"
    :style="phone ? { '--drawer-width': DRAWER_WIDTH, '--reveal': reveal } : undefined"
  >
    <!-- On a phone the scrim covers the main pane's edge beside the open sidebar, and moves with it. -->
    <div
      v-if="phone"
      class="frame-scrim fixed inset-0 z-30 bg-black/50"
      :style="{ '--scrim-shade': scrimShade }"
      :data-shown="shown ? '' : undefined"
      :data-pulled="pulling ? '' : undefined"
      @click="open = false"
      @touchstart.passive="drawerTouchStart"
    />
    <div
      data-region
      data-sidebar
      class="h-full shrink-0"
      :class="phone ? 'frame-drawer fixed inset-y-0 left-0 z-40 bg-surface-base pt-[var(--safe-top)] pb-[var(--safe-bottom)]' : 'frame-sidebar overflow-hidden'"
      :style="{
        '--sidebar-width': phone ? 'var(--drawer-width)' : `${shownWidth}px`,
        '--sidebar-shown': hidden ? 0 : 1,
      }"
      :data-shown="shown ? '' : undefined"
      :data-pulled="pulling ? '' : undefined"
      :inert="hidden || (phone && !shown)"
      @touchstart.passive="drawerTouchStart"
    >
      <!-- On a computer the sidebar keeps its width and slides out of the wrapper, which narrows to nothing. -->
      <div class="frame-sidebar-slide h-full">
        <slot name="sidebar" />
      </div>
    </div>
    <ResizeHandle
      v-show="!hidden"
      v-model="width"
      class="hidden md:block"
      :min="SIDEBAR_WIDTH.min"
      :max="SIDEBAR_WIDTH.max"
      :default-value="SIDEBAR_WIDTH.default"
      :label="t('layout.sidebarWidth')"
      @commit="emit('resizeEnd', $event)"
    />
    <!-- On a phone the pane is the conversation's surface from the first frame, its top bar too, which stands
         behind the status bar: a page that has not drawn its own yet shows no band of the base surface. -->
    <main
      ref="pane"
      data-region
      class="isolate flex min-w-0 flex-1 flex-col overflow-hidden phone:bg-surface"
      :class="{ 'frame-pane': phone }"
      :data-shown="shown ? '' : undefined"
      :data-pulled="pulling ? '' : undefined"
    >
      <!-- The frame's own top bar, while no page shows its own (`useSidebarDrawer`). -->
      <div
        v-if="phone && barOwners === 0"
        class="flex h-[calc(2.75rem+var(--safe-top))] shrink-0 select-none items-center px-1.5 pt-[var(--safe-top)]"
      >
        <IconButton
          :icon="PanelLeft"
          variant="ghost"
          :aria-label="t('layout.openSidebar')"
          @click="open = true"
        />
        <span class="px-2 text-chrome text-fg-muted">{{ label }}</span>
      </div>
      <slot />
    </main>
    <slot name="dialogs" />
  </div>
</template>

<style scoped>
/* One number, 1 shown to 0 collapsed, eases the wrapper's width and the sidebar's slide together. */
@property --sidebar-shown {
  syntax: '<number>';
  inherits: true;
  initial-value: 1;
}

.frame-sidebar {
  width: calc(var(--sidebar-width) * var(--sidebar-shown));
  transition: --sidebar-shown 200ms ease-out;
}

.frame-sidebar-slide {
  width: var(--sidebar-width);
}

.frame-sidebar .frame-sidebar-slide {
  translate: calc((1 - var(--sidebar-shown)) * -100%) 0;
}

/*
 * On a phone the sidebar, the main pane and the scrim stand by one number,
 * `--reveal`, the px of the sidebar in view. A closed sidebar hides once it
 * has slid out, and the pane at rest stands untransformed, so what it lays
 * out as fixed stays the screen's.
 */
.frame-drawer {
  --status-dot-iterations: infinite;
  translate: calc(var(--reveal) - 100%) 0;
  transition:
    translate 300ms cubic-bezier(0.32, 0.72, 0, 1),
    visibility 0s 300ms,
    --status-dot-iterations 0s 300ms,
    --conversation-dot-scale 0s 300ms;
}

/* Visibility alone leaves running dots animating and WebKit merging touch
   regions for every scaled dot as the transcript changes. Stop both only
   when the drawer has slid out. */
@supports (transition-behavior: allow-discrete) {
  .frame-drawer:not([data-shown]) {
    --status-dot-iterations: 0;
    --conversation-dot-scale: none;
    transition-behavior: allow-discrete;
  }
}

.frame-pane[data-shown] {
  translate: var(--reveal) 0;
}

.frame-pane {
  transition: translate 300ms cubic-bezier(0.32, 0.72, 0, 1);
}

/* The scrim darkens as the sidebar comes in. */
.frame-scrim {
  translate: var(--reveal) 0;
  opacity: var(--scrim-shade);
  transition: translate 300ms cubic-bezier(0.32, 0.72, 0, 1), opacity 300ms cubic-bezier(0.32, 0.72, 0, 1), visibility 0s 300ms;
}

.frame-drawer:not([data-shown]),
.frame-scrim:not([data-shown]) {
  visibility: hidden;
}

/* A scrim on its way out lets the pane's touches through at once. */
.frame-scrim:not([data-shown]) {
  pointer-events: none;
}

.frame-drawer[data-shown],
.frame-scrim[data-shown] {
  transition-delay: 0s;
}

.frame-drawer[data-pulled],
.frame-pane[data-pulled],
.frame-scrim[data-pulled] {
  transition: none;
}

@media (prefers-reduced-motion: reduce) {
  .frame-sidebar,
  .frame-drawer,
  .frame-pane,
  .frame-scrim {
    transition: none;
  }
}
</style>
