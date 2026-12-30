<script setup lang="ts">
import { t } from './locales/text'
import { computed } from 'vue'
import { AlarmClock, Archive, Pin, PinOff, Square } from '@lucide/vue'
import WorktreeIcon from '@jush-ai/web-ui/ui/WorktreeIcon.vue'
import IconButton from '@jush-ai/web-ui/ui/IconButton.vue'
import Tooltip from '@jush-ai/web-ui/ui/Tooltip.vue'
import TitleInput from '@jush-ai/web-ui/ui/TitleInput.vue'
import { ICON_PX } from '@jush-ai/web-ui/ui/icon-metrics'
import { usePhone } from '@jush-ai/web-ui/ui/phone'
import { vContextMenu, type ContextMenuDeclaration } from '@jush-ai/web-ui/ui/context-menu'
import type { SidebarConversation } from './types'
import ConversationDot from './ConversationDot.vue'
import DeviceMark from './DeviceMark.vue'
import { t as scheduleText } from '../schedules/locales/text'
import { t as deviceText } from '../targets/locales/text'
import { conversationTitle } from '../agent/conversation-title'
import { isRunning } from '../agent/conversation-status'

const props = defineProps<{
  conversation: SidebarConversation
  isOpen: (id: string) => boolean
  isSelected: (id: string) => boolean
  isFocused: (id: string) => boolean
  /** The row's menu is showing, so it stays lit and its actions stay out. */
  menuOpen: boolean
  renaming: boolean
  /** The menu of the conversation by its id. */
  menu: (id: string) => ContextMenuDeclaration
}>()

// Each event names the row's conversation, so the list binds the same
// handler to every row, and a row whose props stay as they were is not drawn
// again when the list is.
const emit = defineEmits<{
  click: [id: string, event: MouseEvent]
  archive: [id: string]
  /** A double-click on the title: the row names itself in place, as Rename in its menu does. */
  renameStart: [id: string]
  renameSubmit: [id: string, title: string]
  renameCancel: []
  unpin: [id: string]
  /** Stop a running pool worker row. */
  stop: [id: string]
}>()

// The dot's look is `ConversationDot`'s. An unread answer also shows in the title's emphasis.

const phone = usePhone()
const shownTitle = computed(() => conversationTitle(props.conversation.title))
const isPool = computed(() => props.conversation.pool !== undefined)
const poolRunning = computed(() => props.conversation.pool?.round !== undefined && isRunning(props.conversation.status))

const marks = computed(() => {
  const { pool, device, pinned, scheduled, worktree } = props.conversation
  return pool ? { profile: pool.profile, device } : { pinned, scheduled, worktree, device }
})

// The row's end holds the marks in the flow, each in a box as wide as its
// glyph (16px for profiles and devices, 14px otherwise), 6px from the row's
// end. They are marks, not buttons. Every glyph at the row's end, mark or button,
// stands 6px from the next, as two side-by-side 20px buttons' 14px glyphs do, so
// the spacing does not change where the buttons meet the marks, and a row with
// several marks keeps most of its title.
//
// Marks and buttons rest in one grey, the ghost button's resting `text-fg-muted`,
// whatever color the row's text takes. Only the button under the pointer darkens
// and shows its fill, as Finder's eject button does, and a mark never changes on
// hover.
//
// The actions are 20px buttons, side by side, whose 14px glyphs sit 3px inside
// them:
//
// - Archive stands over the pin's glyph, or with its glyph 6px left of the
//   first mark when the row is not pinned.
// - Unpin stands left of Archive.
// - The title clears the actions by a margin that leaves 12px before the first
//   button's glyph.
//
// A phone row shows no actions, since a tap meant to open the row could land on
// one. Its long press opens its menu, which holds them, so its title and pin stay
// put, and its marks keep their 32px boxes.
const MARK_GAP_PX = 6
const END_INSET_PX = 6
/** An extra-small icon button (`IconButton` `xs`) is 20px with its glyph centered. */
const BUTTON_INSET_PX = (20 - ICON_PX.in24) / 2

/** The widths of the marks that stay on hover, from the row's end. */
const stayingMarks = computed(() => [
  ...(marks.value.device ? [ICON_PX.markIn28] : []),
  ...(marks.value.profile ? [ICON_PX.markIn28] : []),
  ...(marks.value.worktree ? [ICON_PX.in24] : []),
  ...(marks.value.scheduled ? [ICON_PX.in24] : []),
])

/** Where the actions' right edge stands, from the row's: Archive's glyph where the pin's is. */
const actionsRight = computed(() =>
  stayingMarks.value.reduce((right, width) => right + width + MARK_GAP_PX, END_INSET_PX - BUTTON_INSET_PX))

const titleMargin = computed(() => {
  if (phone.value || (isPool.value && !poolRunning.value)) {
    return ''
  }
  // Pinned: the pin holds the title back by Archive's glyph; Unpin's glyph, the gap before
  // Archive's and 12px remain, less the title's own 8px gap. Not pinned: the first mark
  // holds it back, and Archive's glyph, the gap and the 12px remain the same way; with no
  // mark only the row's end does.
  const margin = marks.value.pinned || stayingMarks.value.length
    ? { hover: 'group-hover/row:mr-6', focus: 'group-focus-within/row:mr-6', menu: 'mr-6' }
    : { hover: 'group-hover/row:mr-[26px]', focus: 'group-focus-within/row:mr-[26px]', menu: 'mr-[26px]' }
  return props.menuOpen ? margin.menu : [margin.hover, isPool.value && margin.focus]
})

const pinClass = computed(() => {
  if (phone.value) {
    return ''
  }
  return props.menuOpen ? 'opacity-0' : 'group-hover/row:opacity-0'
})

// Read the selection here, not in every Fold slot. Only rows whose state
// changed need to render when the selection or the keyboard cursor moves.
const open = computed(() => props.isOpen(props.conversation.id))
const selected = computed(() => props.isSelected(props.conversation.id))
const focused = computed(() => props.isFocused(props.conversation.id))

// Selected rows are lit; the open one is also emphasized, so it stays visible inside a wider selection.
const rowClass = computed(() => [
  selected.value
    ? open.value
      ? 'bg-active text-fg-emphasis'
      : 'bg-active text-fg'
    : props.menuOpen
      ? 'bg-hover text-fg'
      : 'text-fg-body hover:bg-hover hover:text-fg',
  focused.value ? 'focus-ring-shown' : '',
])
</script>

<template>
  <div
    class="group/row relative flex h-7 cursor-default select-none items-center gap-2 rounded-md pr-1.5 text-chrome transition-colors duration-200 ease-out phone:h-11 phone:gap-3 phone:rounded-lg phone:pr-0.5 phone:text-[16px]"
    :class="[rowClass, isPool ? 'pl-1.5 phone:pl-2' : 'pl-2.5 phone:pl-3']"
    :aria-selected="selected"
    v-context-menu="menu(conversation.id)"
    @click="emit('click', conversation.id, $event)"
  >
    <ConversationDot :conversation="conversation" />
    <TitleInput
      v-if="renaming"
      class="flex-1"
      size="sm"
      :title="shownTitle"
      @submit="emit('renameSubmit', conversation.id, $event)"
      @cancel="emit('renameCancel')"
    />
    <!-- The title has the row until hover; then it yields the end to the actions. A cut title ends
         in an ellipsis and shows whole in its tooltip, as Finder and Mail show a long name; it
         never moves. It is clipped, not hidden: a hidden overflow still scrolls when focus or a
         scroll-into-view lands inside it, and the row would be left showing the title's tail. -->
    <span
      v-else
      :data-sidebar-title="conversation.id"
      class="min-w-0 flex-1 overflow-clip text-ellipsis whitespace-nowrap transition-[margin] duration-[80ms] ease-out"
      :class="[!isPool && conversation.unread && !open ? 'text-fg-emphasis' : '', titleMargin]"
      @dblclick="!isPool && emit('renameStart', conversation.id)"
    >{{ shownTitle }}</span>
    <!-- The marks stay on hover; only the pin gives its place to Archive. -->
    <span v-if="!renaming && (marks.pinned || stayingMarks.length)" class="flex shrink-0 items-center gap-1.5 phone:gap-0.5">
      <Tooltip
        v-if="marks.profile"
        tag="span"
        :content="marks.profile"
        role="img"
        :aria-label="marks.profile"
        class="flex h-6 w-4 shrink-0 items-center justify-center text-fg-muted phone:size-8"
      >
        <span class="flex size-4 items-center justify-center rounded-full bg-overlay/10 text-[10px] font-semibold leading-none phone:size-5 phone:text-[12px]">
          {{ marks.profile.charAt(0).toUpperCase() }}
        </span>
      </Tooltip>
      <span
        v-if="marks.pinned"
        class="pointer-events-none flex h-6 w-3.5 items-center justify-center text-fg-muted transition-opacity phone:size-8"
        :class="pinClass"
      >
        <Pin :size="phone ? ICON_PX.in32 : ICON_PX.in24" />
      </span>
      <!-- The alarm clock marks a conversation with schedules, even when all are paused. -->
      <span
        v-if="marks.scheduled"
        role="img"
        :aria-label="scheduleText('mark')"
        class="flex h-6 w-3.5 shrink-0 items-center justify-center text-fg-muted phone:size-8"
      >
        <AlarmClock :size="phone ? ICON_PX.in32 : ICON_PX.in24" />
      </span>
      <!-- The worktree's mark says it works in a linked worktree of its project, which its tip names; a mark only. -->
      <Tooltip
        v-if="marks.worktree"
        :content="deviceText('directory.worktree', { name: marks.worktree })"
        tag="span"
        class="flex h-6 w-3.5 shrink-0 items-center justify-center text-fg-muted phone:size-8"
      >
        <WorktreeIcon
          role="img"
          :aria-label="deviceText('directory.worktree', { name: marks.worktree })"
          :size="phone ? ICON_PX.in32 : ICON_PX.in24"
        />
      </Tooltip>
      <DeviceMark v-if="marks.device" :device="marks.device" />
    </span>
    <!-- While renaming the field has the whole row. Otherwise the actions stand left of the marks. -->
    <span
      v-if="!renaming && !phone && (!isPool || poolRunning)"
      class="on-fill absolute inset-y-0 flex items-center transition-opacity"
      :class="menuOpen ? 'opacity-100' : 'opacity-0 group-hover/row:opacity-100 focus-within:opacity-100'"
      :style="{ right: `${actionsRight}px` }"
    >
      <template v-if="isPool">
        <span data-sidebar-action="stop" class="flex items-center">
          <IconButton
            :icon="Square"
            size="xs"
            :icon-size="ICON_PX.in24"
            variant="ghost"
            :aria-label="t('pool.stop')"
            @click.stop="emit('stop', conversation.id)"
          />
        </span>
      </template>
      <template v-else>
        <!-- A pinned row offers Unpin before Archive; Pin is in the row's menu. -->
        <span v-if="conversation.pinned" data-sidebar-action="unpin" class="flex items-center">
          <IconButton
            :icon="PinOff"
            size="xs"
            :icon-size="ICON_PX.in24"
            variant="ghost"
            :aria-label="t('row.unpin')"
            @click.stop="emit('unpin', conversation.id)"
          />
        </span>
        <span data-sidebar-action="archive" class="flex items-center">
          <IconButton
            :icon="Archive"
            size="xs"
            :icon-size="ICON_PX.in24"
            variant="ghost"
            :aria-label="t('row.archive')"
            :disabled="isRunning(conversation.status)"
            @click.stop="emit('archive', conversation.id)"
          />
        </span>
      </template>
    </span>
  </div>
</template>
