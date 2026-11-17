<script setup lang="ts">
import { t } from '../locales/text'
import LineCounts from '../../files/LineCounts.vue'
import { computed, ref, type ComponentPublicInstance } from 'vue'
import { baseName } from '@jush-agent/utils'
import FileIcon from '@jush-agent/web-ui/files/FileIcon.vue'
import CornerPlus from '../../ui/CornerPlus.vue'
import { useFitMore } from '../../ui/fit-more'
import { textWidth } from '../../ui/text-width'
import Tooltip from '../../ui/Tooltip.vue'
import { useIconPx } from '../../ui/icon-metrics'
import type { ChangeFile } from '../../files/changes'

/**
 * The files a tool call changed, as pills that wrap: icon, name, and the line
 * counts.
 *
 * - A new file carries a green plus at its icon's lower right corner, as a file
 *   added in an editor's tree does.
 * - A deleted file is struck through.
 * - A renamed file names its old path in the tooltip.
 *
 * The pills take one line. The files that do not fit fold into a last pill,
 * "+N Files", which shows them in place on the lines below and turns into Show
 * Less, which folds them back. The newest file always shows, its name cut to
 * leave the count its room.
 */
const props = withDefaults(
  defineProps<{
    files: ChangeFile[]
    /**
     * Which pills open their file's edit, all or each by its path; any
     * other only names its file.
     */
    selectable?: boolean | ((path: string) => boolean)
  }>(),
  { selectable: true },
)

const emit = defineEmits<{ select: [path: string] }>()
const icons = useIconPx()

function opens(path: string): boolean {
  return typeof props.selectable === 'function' ? props.selectable(path) : props.selectable
}

const container = ref<HTMLElement>()
/**
 * Each mounted pill by its path, which `measure` reads: by path, since a list
 * in a new order, as newest first makes it, moves the pills, and an array of
 * template refs keeps the order they mounted in.
 */
const pillEls = new Map<string, HTMLElement>()
type PillRef = (element: Element | ComponentPublicInstance | null) => void
/** One function for each path, so a render passes the same ref and Vue never unsets it in between. */
const pillRefs = new Map<string, PillRef>()
function pillRef(path: string): PillRef {
  let set = pillRefs.get(path)
  if (!set) {
    set = (element) => {
      if (element instanceof HTMLElement) {
        if (pillEls.get(path) !== element)
          pillEls.set(path, element)
      } else {
        pillEls.delete(path)
        pillRefs.delete(path)
      }
    }
    pillRefs.set(path, set)
  }
  return set
}

/** What the last pill says for the files that do not fit, "+3 Files". */
function moreLabel(count: number): string {
  return t('transcript.moreFiles', { count }, count)
}

/**
 * The "+N Files" button's width beside its text: its side paddings (`px-2`).
 */
const MORE_PADDING_PX = 16
/**
 * Lower bound on a pill's rendered width (side padding, icon, gap, and at
 * least one glyph), used to cap how many candidate pills mount during single-
 * line fitting instead of mounting thousands of hidden pills.
 */
const MIN_PILL_PX = 36
/** Assumed container width before mount so initial render stays bounded. */
const INITIAL_ROOM_PX = 800

/**
 * The width the first pill may take beside the "+N Files" button for the
 * rest, as the last measure found it.
 */
const firstRoom = ref(0)

/** How many pills fit on the line with the "+N Files" button after them. */
const fitCount = useFitMore({
  items: () => props.files,
  box: () => container.value,
  limit: () => Math.ceil((container.value?.clientWidth || INITIAL_ROOM_PX) / MIN_PILL_PX) + 1,
  measure: (count) => {
    const box = container.value
    const total = props.files.length
    const limit = Math.min(count, total)
    if (!box || limit === 0)
      return null
    const pills: HTMLElement[] = []
    for (let i = 0; i < limit; i += 1) {
      const pill = pillEls.get(props.files[i]!.path)
      if (!pill)
        return null
      pills.push(pill)
    }
    const first = pills[0]!
    const style = getComputedStyle(box)
    const room = box.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
    if (room <= 0) {
      firstRoom.value = 0
      return { room: 0, widths: [], total, gap: 0, countWidth: () => 0 }
    }
    const font = getComputedStyle(first).font
    const gap = parseFloat(style.columnGap)
    const countWidth = (rest: number) => Math.ceil(textWidth(moreLabel(rest), font)) + MORE_PADDING_PX
    firstRoom.value = room - gap - countWidth(total - 1)
    return {
      room,
      // A pill wider than the line shrinks to it, truncating its name.
      widths: pills.map((pill) => Math.max(0, Math.min(pill.offsetWidth, room))),
      total,
      gap,
      countWidth,
    }
  },
})

/**
 * Whether the first pill alone does not fit beside the button, and shows with
 * its name cut to the room the button leaves.
 */
const squeezed = computed(() => fitCount.value === 0 && props.files.length > 1 && firstRoom.value > 0)
/** How many pills show while folded. */
const shownCount = computed(() => (squeezed.value ? 1 : fitCount.value))
/** How many files the line leaves out. */
const hidden = computed(() => props.files.length - shownCount.value)
/** "+N Files" put the files it counted in place. */
const expanded = ref(false)
/** Only the pills shown now (single line when folded, all when expanded), with selectability evaluated once each. */
const visiblePills = computed(() => {
  const shown = expanded.value ? props.files : props.files.slice(0, shownCount.value)
  return shown.map((file) => ({ file, open: opens(file.path) }))
})

/** Resolves any descendant of a pill to the pill element and its whole path (or rename arrow). */
function resolveTip(target: Element) {
  const pill = target.closest<HTMLElement>('[data-pill-index]')
  if (!pill || !container.value?.contains(pill))
    return null
  const entry = visiblePills.value[Number(pill.dataset.pillIndex)]
  if (!entry)
    return null
  const { file } = entry
  return {
    trigger: pill,
    content: file.from ? `${file.from} → ${file.path}` : file.path,
  }
}

const tipDelegate = computed(() => ({ container: container.value, resolve: resolveTip }))
</script>

<template>
  <div
    ref="container"
    class="flex min-w-0 flex-wrap items-center gap-1 phone:gap-2"
  >
    <component
      v-for="({ file, open }, index) in visiblePills"
      :key="file.path"
      :is="open ? 'button' : 'span'"
      :type="open ? 'button' : undefined"
      :data-pill-index="index"
      :ref="pillRef(file.path)"
      :style="squeezed && !expanded && index === 0 ? { maxWidth: `${firstRoom}px` } : undefined"
      class="file-pill group/pill inline-flex h-pill max-w-64 select-none items-center gap-1.5 rounded-full pl-1.5 pr-2 text-pill leading-4 phone:pl-2 phone:pr-2.5 text-fg-muted transition-colors duration-200 ease-out"
      :class="open ? 'btn [--shadow-btn:var(--shadow-pill)] hover:text-fg-body' : 'bg-btn shadow-[var(--shadow-pill)]'"
      @click="open && emit('select', file.path)"
    >
      <!--
        The pills stand under the row they belong to, quieter than it: the
        icon a step back too, never so faint it reads as unavailable.
      -->
      <span class="relative inline-flex shrink-0 opacity-80 transition-opacity duration-200 ease-out group-hover/pill:opacity-100">
        <FileIcon :name="baseName(file.path)" :is-directory="false" :size="icons.in20" />
        <CornerPlus v-if="file.kind === 'added'" :label="t('transcript.newFile')" />
      </span>
      <!--
        Name and counts use different fonts and sizes: align them on the
        baseline, not the box.
      -->
      <span class="inline-flex min-w-0 items-baseline gap-1.5">
        <span
          class="min-w-0 truncate"
          :class="file.kind === 'deleted' ? 'deleted-name' : ''"
        >{{ baseName(file.path) }}</span>
        <LineCounts :added="file.added" :removed="file.removed" />
      </span>
    </component>
    <button
      v-if="hidden > 0"
      type="button"
      :aria-expanded="expanded"
      class="file-pill btn inline-flex h-pill select-none items-center rounded-full px-2 text-pill leading-4 text-fg-muted transition-colors duration-200 ease-out [--shadow-btn:var(--shadow-pill)] hover:text-fg-body"
      @click="expanded = !expanded"
    >{{ expanded ? t('transcript.fewerFiles') : moreLabel(hidden) }}</button>
    <!-- One shared tip for every pill: the whole path, and where a renamed file came from. -->
    <Tooltip :delegate="tipDelegate" />
  </div>
</template>
