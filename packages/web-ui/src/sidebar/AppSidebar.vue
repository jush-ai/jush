<script setup lang="ts">
import { keptComputed } from '../infra/keep-same'
import { t } from './locales/text'
import { conversationTitle } from '../agent/conversation-title'
import { computed, nextTick, ref, useId, watch } from 'vue'
import { Archive, CircleArrowUp, FolderPlus, MonitorSmartphone, Search, Settings, SquarePen } from '@lucide/vue'
import { appOverlayStore } from '@jush-agent/web-ui/overlay/appOverlay'
import { closeContextMenu, shownContextMenu, type ContextMenuDeclaration } from '@jush-agent/web-ui/ui/context-menu'
import IconButton from '@jush-agent/web-ui/ui/IconButton.vue'
import IndeterminateSpinner from '@jush-agent/web-ui/ui/IndeterminateSpinner.vue'
import type { Action } from '@jush-agent/web-ui/ui/operations'
import Tooltip from '@jush-agent/web-ui/ui/Tooltip.vue'
import { isTextCut } from '@jush-agent/web-ui/ui/truncation'
import RegionStatus from '@jush-agent/web-ui/ui/RegionStatus.vue'
import ScrollArea from '@jush-agent/web-ui/ui/ScrollArea.vue'
import Fold from '@jush-agent/web-ui/ui/Fold.vue'
import ListTransition from '@jush-agent/web-ui/ui/ListTransition'
import { drawnTop, glideBy } from '@jush-agent/web-ui/ui/glide'
import { drawnScale } from '@jush-agent/web-ui/ui/reveal'
import { prefersReducedMotion } from '@jush-agent/web-ui/ui/stream-reveal'
import { focusedByKeyboard } from '@jush-agent/web-ui/ui/active-row'
import { focusByPage } from '@jush-agent/web-ui/ui/focus-by-page'
import { FOLD_MS } from '@jush-agent/web-ui/ui/fold'
import { usePhone } from '@jush-agent/web-ui/ui/phone'
import { copyId } from '../infra/copy-id'
import { isRunning } from '../agent/conversation-status'
import type {
  ListLoad,
  SavedScope,
  SidebarAccount,
  SidebarConversation,
  SidebarEntry,
  SidebarPoolHistoryEntry,
  SidebarProject,
  SidebarReorder,
  SidebarUpdate
} from './types'
import { plainConversations, projectGroups, recentShown, type SidebarSort, type SidebarSorts } from './group-conversations'
import { useSidebarDrag } from './useSidebarDrag'
import { reorderPeers } from './reorder'
import { listLines, poolLineId, type SidebarGroup } from './list-model'
import SidebarMoreRow from './SidebarMoreRow.vue'
import { groupDot, type DotSource } from './conversation-dot'
import { useSidebarList } from './useSidebarList'
import SidebarAccountRow from './SidebarAccount.vue'
import SidebarGroupLabel from './SidebarGroupLabel.vue'
import SidebarToggle from './SidebarToggle.vue'
import SidebarNavItem from './SidebarNavItem.vue'
import SidebarUnreadEntry from './SidebarUnreadEntry.vue'
import { nextOf, unreadEntry, type EntryPlace, type UnreadEntry } from './unread-entry'
import SidebarProjectHeader from './SidebarProjectHeader.vue'
import SidebarPoolHeader from './SidebarPoolHeader.vue'
import { projectDeviceName, projectQualifiers } from './project-devices'
import { groupEntries, poolFolderEntries, poolRowEntries, projectEntries, selectionEntries } from './selection-menu'
import SidebarRow from './SidebarRow.vue'
import ConversationDeleteDialog from './ConversationDeleteDialog.vue'
import ProjectDeleteDialog from './ProjectDeleteDialog.vue'
import SavedScopeDialog from './SavedScopeDialog.vue'
import WorkspaceSwitcher from '../workspaces/WorkspaceSwitcher.vue'
import type { WorkspaceView } from '../workspaces/workspaces'

/**
 * The sidebar has three regions:
 *
 * - Top: the app, the workspace switcher, and the entries: New, Search, then the
 *   entries the host gives, such as a plugin's settings section, then Archived.
 *   Each but New and Search opens its settings section. Below them the unread
 *   entry counts the conversations with news, or else those that run, and goes
 *   to each in turn without reading it. The lists below are the shown
 *   workspace's.
 * - Middle: plain conversations, then each project that holds one as a collapsible
 *   group of its conversations, with one selection across all of them. The Conversations and
 *   Projects groups each fold under their label, and each sorts its conversations as its
 *   label's menu sets; under Recent Activity each list shows its latest day, then Show More.
 * - Bottom: the account and settings, and, for an administrator, the
 *   server's update while one is offered or runs: green, as Chrome's Update
 *   button, opening Settings › Updates.
 */
const props = defineProps<{
  account: SidebarAccount
  projects: SidebarProject[]
  conversations: SidebarConversation[]
  activeId: string | null
  /** `loading` is a spinner, not a first-run empty list. */
  listStatus?: ListLoad
  /** The entries after Search, before Archived, each opening its settings section. */
  sectionEntries?: readonly SidebarEntry[]
  /** The keys New conversation has in the keyboard settings, which New shows; none when it has none. */
  newShortcut?: string
  /** The keys Search conversations has in the keyboard settings, which Search shows; none when it has none. */
  searchShortcut?: string
  /** The keys Settings has in the keyboard settings, which the account menu shows; none when it has none. */
  settingsShortcut?: string
  /**
   * Deletes a project once the user confirmed it, which archives its
   * conversations; its row works until it settles.
   */
  onRemoveProject?: Action<[id: string]>
  /**
   * Switches how the project's conversations keep their saved messages; to per conversation, `to`
   * names the conversation that takes the project's list, none when it is empty.
   */
  onSwitchSavedScope?: Action<[id: string, scope: SavedScope, to: string | null]>
  /** Signs this browser out; the account's row works until the page goes. */
  onSignOut?: Action
  /** An agent may run code in this page, which the account's row marks. */
  debugging?: boolean
  /** The server's update an administrator sees at the foot; none hides it. */
  update?: SidebarUpdate | null
  /** The account's workspaces, which the switcher lists; none hides the switcher. */
  workspaces?: readonly WorkspaceView[]
  /** The workspace the lists are of. */
  workspaceId?: string | null
  /** The conversation whose dot each workspace's tile carries, by workspace (`groupDot`). */
  workspaceDots?: Readonly<Record<string, DotSource>>
  /** The keys that switch to the workspace at each place of the list. */
  workspaceShortcuts?: readonly (string | undefined)[]
  /** Loads finished worker history for a project's Worker Pool History popover. */
  loadPoolHistory?: (projectId: string) => Promise<SidebarPoolHistoryEntry[]>
}>()

const emit = defineEmits<{
  reorder: [request: SidebarReorder]
  select: [id: string]
  /** The unread entry's click on news: show the conversation without reading it, until an action in it. */
  glance: [id: string]
  create: [projectId: string | null]
  /** Opens the search window. */
  search: []
  addProject: []
  rename: [id: string, title: string]
  pin: [ids: string[], pinned: boolean]
  archive: [ids: string[]]
  /** Delete, once its dialog was answered: the conversations go for good. */
  delete: [ids: string[]]
  /** Settings, on a section when an entry names one (`archived`, or an entry's own). */
  openSettings: [section?: string]
  /** The device mark at the foot: hand off to another device by a code. */
  handOff: []
  /** Debug This Page, from the account's menu. */
  debugPage: []
  retryList: []
  /** The switcher's choice of another workspace. */
  switchWorkspace: [id: string]
  /** The switcher's New Workspace. */
  createWorkspace: []
  /** Move To: conversations or projects into the workspace `workspaceId`. */
  moveToWorkspace: [workspaceId: string, conversations: string[], projects: string[]]
  /** Stop one running pool worker conversation. */
  stopPoolWorker: [projectId: string, conversationId: string, round: number]
  /** Stop all running pool workers in a project. */
  stopAllPool: [projectId: string]
  /** Ask the host to confirm leaving Worker Pool mode for `projectId`. */
  leavePool: [projectId: string]
}>()

/** Move To for the menus, while there is another workspace to move to. */
function workspaceMove(conversations: string[], projects: string[]) {
  const workspaces = props.workspaces ?? []
  return workspaces.length > 1
    ? {
        workspaces,
        currentId: props.workspaceId ?? null,
        run: (workspaceId: string) => emit('moveToWorkspace', workspaceId, conversations, projects),
      }
    : undefined
}

/** On a phone the list's rows are a finger's height (`ui/phone.ts`). */
const phone = usePhone()

const collapsedProjects = defineModel<string[]>('collapsedProjects', { default: () => [] })
/** Projects whose Worker Pool folder is expanded; folded by default. */
const expandedPools = ref(new Set<string>())
const poolHeaders = new Map<string, InstanceType<typeof SidebarPoolHeader>>()
function setPoolHeaderRef(projectId: string, instance: unknown): void {
  if (instance) {
    poolHeaders.set(projectId, instance as InstanceType<typeof SidebarPoolHeader>)
  } else {
    poolHeaders.delete(projectId)
  }
}
function isPoolExpanded(projectId: string): boolean {
  return expandedPools.value.has(projectId)
}
function setPoolExpanded(projectId: string, expanded: boolean): void {
  if (expanded === expandedPools.value.has(projectId))
    return
  const next = new Set(expandedPools.value)
  if (expanded)
    next.add(projectId)
  else
    next.delete(projectId)
  expandedPools.value = next
}
/** The groups folded under their label; the host keeps them per browser. */
const foldedGroups = defineModel<SidebarGroup[]>('foldedGroups', { default: () => [] })
/** How each group sorts; the host keeps it per browser. */
const sorts = defineModel<SidebarSorts>('sorts', { default: () => ({}) })
const sortOf = (group: SidebarGroup): SidebarSort => sorts.value[group] ?? 'manual'
const renamingId = ref<string | null>(null)
const listRef = ref<HTMLElement>()
const scrollArea = ref<InstanceType<typeof ScrollArea>>()
/** The element the list scrolls in. */
const scroller = computed(() => scrollArea.value?.el)
const plain = computed(() => plainConversations(props.conversations, sortOf('conversations')))
const groups = computed(() => projectGroups(props.projects, props.conversations, sortOf('projects')))
/** The projects the list shows: those that hold a listed conversation. */
const shownProjects = computed(() => groups.value.map((group) => group.project))
const drag = useSidebarDrag(
  scroller,
  () => shownProjects.value,
  () => props.conversations,
  () => sorts.value,
  request => emit('reorder', request),
)
const foldedSet = computed(() => {
  // Fold every project while a project's header is dragged; each keeps only the open conversation.
  if (drag.source.value?.kind === 'project') {
    return new Set(shownProjects.value.map(project => project.id))
  }
  return new Set(collapsedProjects.value)
})
/**
 * How many days of each list Recent Activity shows, by project id, null for the plain
 * conversations; one until Show More. The page's alone: a reload, a fold of the list or
 * its group, and a change of sort show the first day again.
 */
const shownDays = ref(new Map<string | null, number>())
const daysOf = (list: string | null): number => shownDays.value.get(list) ?? 1

function forgetDays(lists: (list: string | null) => boolean): void {
  shownDays.value = new Map([...shownDays.value].filter(([list]) => !lists(list)))
}

/** Each list Recent Activity sorts, with its conversations in order. */
const recentLists = computed(() => {
  const found = new Map<string | null, readonly SidebarConversation[]>()
  if (sortOf('conversations') === 'recent')
    found.set(null, plain.value)
  if (sortOf('projects') === 'recent') {
    for (const group of groups.value)
      found.set(group.project.id, group.items)
  }
  return found
})
/** How many rows of each list Recent Activity sorts the list shows. */
const shownCounts = computed(() => new Map(
  [...recentLists.value].map(([list, items]) => [list, recentShown(items, daysOf(list))] as const),
))
// Only opening a row beyond a day's cut affects Show More. Don't scan
// hidden rows for news again when switching between two visible rows.
const beyondCut = computed(() => {
  const ids = new Set<string>()
  for (const [list, items] of recentLists.value) {
    for (let i = shownCounts.value.get(list) ?? items.length; i < items.length; i++)
      ids.add(items[i]!.id)
  }
  return ids
})
const openBeyondCut = computed(() => props.activeId && beyondCut.value.has(props.activeId) ? props.activeId : null)
/** The first day that adds rows, and the dot of the news Show More hides. */
const moreRows = computed(() => new Map([...recentLists.value].map(([list, items]) => {
  const shown = shownCounts.value.get(list) ?? items.length
  const hidden = items.slice(shown)
  const open = openBeyondCut.value
  // A day with only the open row is already on screen.
  const added = (days: number) => hidden.slice(0, recentShown(hidden, days)).filter((row) => row.id !== open)
  const day = added(1)
  const skip = day.length === 0 && hidden.length > 1
  const next = skip ? added(2) : day
  return [list, {
    days: daysOf(list) + (skip ? 2 : 1),
    first: next[0]?.id,
    count: next.length,
    dot: groupDot(hidden, open),
  }] as const
})))

function showMore(key: string | null): void {
  const more = moreRows.value.get(key)
  if (!more?.first)
    return
  shownDays.value = new Map(shownDays.value).set(key, more.days)
  list.focusedId.value = more.first
}

const byId = keptComputed(
  () => new Map(
    props.conversations.map((conversation) => [conversation.id, conversation])
  )
)
// A list can hold thousands of rows. The two placements share one tip
// each, not a floating layer and its listeners on every title and action.
const titleTip = computed(() => ({
  container: listRef.value,
  resolve(target: Element) {
    const trigger = target.closest<HTMLElement>('[data-sidebar-title]')
    if (!trigger || !listRef.value?.contains(trigger))
      return null
    const row = byId.value.get(trigger.dataset.sidebarTitle!)
    return row ? { trigger, content: conversationTitle(row.title) } : null
  },
}))
const actionTip = computed(() => ({
  container: listRef.value,
  resolve(target: Element) {
    const trigger = target.closest<HTMLElement>('[data-sidebar-action]')
    if (!trigger || !listRef.value?.contains(trigger))
      return null
    const action = trigger.dataset.sidebarAction
    const content = action === 'unpin' ? t('row.unpin') : action === 'stop' ? t('pool.stop') : t('row.archive')
    return { trigger, content }
  },
}))

// An archived conversation can be open without a row to select.
const openRow = computed(() => props.activeId ? byId.value.get(props.activeId) : undefined)
// Only the row a fold or a day's cut would hide changes the list's shape.
// An open pool worker always stays visible in the sidebar until navigation away.
const keptOpen = computed(() => {
  const row = openRow.value
  if (!row)
    return null
  if (row.pool)
    return row.id
  const folded = row.projectId === null
    ? foldedGroups.value.includes('conversations')
    : foldedGroups.value.includes('projects') || foldedSet.value.has(row.projectId)
  return folded ? row.id : openBeyondCut.value
})
const lines = computed(() => listLines(
  plain.value,
  groups.value,
  foldedSet.value,
  new Set(foldedGroups.value),
  keptOpen.value,
  shownCounts.value,
  expandedPools.value,
))
/** The lines the keyboard reaches: those no folded group hides. */
const entries = computed(() => lines.value.filter((line) => !line.hidden))
const projectById = computed(() => new Map(props.projects.map((project) => [project.id, project])))
/** The dot each folded project's row carries for the conversations its fold hides. */
const foldedProjectDots = computed(() => new Map(groups.value.flatMap((group) => {
  if (!isFolded(group.project.id))
    return []
  const found = groupDot(group.items, keptOpen.value)
  return found ? [[group.project.id, found] as const] : []
})))
/** The projects whose row names its device, since a project of the same name runs on another. */
const qualifiers = keptComputed(() => projectQualifiers(shownProjects.value))
/** Each group's label, in list order, with the dot it carries while folded. */
const groupLabels = computed(() => {
  const label = (group: SidebarGroup, text: string, conversations: readonly SidebarConversation[]) => {
    const folded = foldedGroups.value.includes(group)
    return {
      kind: 'heading' as const,
      id: `${group}-heading`,
      // A label is never hidden; its group's lines are.
      hidden: false,
      group,
      text,
      folded,
      dot: folded ? groupDot(conversations, keptOpen.value) : null,
    }
  }
  return {
    conversations: label('conversations', t('groups.conversations'), plain.value),
    projects: label('projects', t('groups.projects'), groups.value.flatMap((group) => group.items)),
  }
})
const displayEntries = keptComputed(() => [
  groupLabels.value.conversations,
  ...lines.value.filter(
    (line) => line.kind !== 'project' && line.projectId === null
  ),
  groupLabels.value.projects,
  ...lines.value.filter(
    (line) => line.kind === 'project' || line.projectId !== null
  ),
])

// Growing and shrinking rows carry their neighbors with them. Only a change
// in the order of the rows that stay needs a glide of its own. Read all their
// places before moving any: alternating measurements and transforms made a
// long reorder lay out the whole list once per row.
const ENTRY_MOTION = { duration: 180, easing: 'ease' }
const glides = new WeakMap<Element, Animation>()
watch([displayEntries, () => props.workspaceId], async ([next, workspace], [previous, before], onCleanup) => {
  const list = listRef.value
  if (!list || workspace !== before || prefersReducedMotion())
    return
  const oldIds = new Set(previous.map(entry => entry.id))
  const newIds = new Set(next.map(entry => entry.id))
  const oldOrder = previous.filter(entry => newIds.has(entry.id))
  const newOrder = next.filter(entry => oldIds.has(entry.id))
  const changed = (entry: { id: string }, index: number) => entry.id !== oldOrder[index]!.id
  const first = newOrder.findIndex(changed)
  if (first < 0)
    return

  // Include the middle of a reorder: even a row at the same index can
  // cross one that's leaving. A sticky group heading never changes places.
  const range = newOrder.slice(first, newOrder.findLastIndex(changed) + 1)
  const moving = new Set(range.filter(entry => entry.kind !== 'heading').map(entry => entry.id))
  const rows = [...list.querySelectorAll<HTMLElement>('[data-sidebar-id]')]
    .filter(row => moving.has(row.dataset.sidebarId!))
  // Measure from the list, not the viewport: a scroll isn't a move.
  const top = drawnTop(list)
  const tops = rows.map(row => drawnTop(row) - top)
  for (const row of rows)
    glides.get(row)?.cancel()
  let cancelled = false
  onCleanup(() => { cancelled = true })
  await nextTick()
  if (cancelled || list !== listRef.value)
    return
  const scale = drawnScale(list) || 1
  const origin = drawnTop(list)
  const offsets = rows.map((row, i) => row.isConnected ? (tops[i]! + origin - drawnTop(row)) / scale : 0)
  rows.forEach((row, i) => {
    const glide = glideBy(row, offsets[i]!, ENTRY_MOTION)
    if (!glide)
      return
    glides.set(row, glide)
    const clear = () => {
      if (glides.get(row) === glide)
        glides.delete(row)
    }
    glide.finished.then(clear, clear)
  })
})

/** The first project header shown, which sits right under the Projects label without a gap. */
const firstShownProject = computed(() => lines.value.find((line) => line.kind === 'project' && !line.hidden)?.id)

/** The lists in `group`: the plain conversations', or each project's. */
const inGroup = (group: SidebarGroup) => (list: string | null): boolean =>
  group === 'conversations' ? list === null : list !== null

function toggleGroup(group: SidebarGroup): void {
  if (foldedGroups.value.includes(group)) {
    foldedGroups.value = foldedGroups.value.filter((each) => each !== group)
    return
  }
  foldedGroups.value = [...foldedGroups.value, group]
  forgetDays(inGroup(group))
}

function groupMenu(group: SidebarGroup): ContextMenuDeclaration {
  return {
    entries: () => groupEntries({ folded: foldedGroups.value.includes(group), sort: sortOf(group) }, {
      toggleFold: () => toggleGroup(group),
      sort: (sort) => {
        sorts.value = { ...sorts.value, [group]: sort }
        forgetDays(inGroup(group))
      },
    }),
  }
}

// A row can move even if it has no glide: Show More, for example, travels
// a whole day as the rows above it open. Wait for those heights too.
function waitForLanding(row: HTMLElement) {
  const motions = new Set([...resizing.values(), ...row.getAnimations()])
  return Promise.allSettled(Array.from(motions, motion => motion.finished))
}

// Folding is transient; reveal the source again after layout has settled on drop or cancellation.
watch(drag.source, async (source, previous, onCleanup) => {
  const project = source ?? previous
  if (project?.kind !== 'project')
    return

  let cancelled = false
  onCleanup(() => {
    cancelled = true
  })

  await nextTick()
  if (cancelled)
    return

  const container = scroller.value
  if (!container)
    return
  const rows = container.querySelectorAll<HTMLElement>('[data-sidebar-kind="project"]')
  const row = Array.from(rows).find(element => element.dataset.sidebarId === project.id)
  if (!row)
    return

  // Cancelled transitions still leave a measurable row; only the watcher cancellation stops scrolling.
  await waitForLanding(row)
  if (cancelled || !row.isConnected)
    return

  const bounds = container.getBoundingClientRect()
  const item = row.getBoundingClientRect()
  let distance = 0
  let behavior: ScrollBehavior = 'instant'

  if (source) {
    // Keep the dragged header visible without shifting it unnecessarily.
    if (item.top < bounds.top) {
      distance = item.top - bounds.top
    } else if (item.bottom > bounds.bottom) {
      distance = item.bottom - bounds.bottom
    }
  } else {
    // Once the children unfold, bring their project header back to the center.
    distance = item.top + item.height / 2 - (bounds.top + bounds.height / 2)
    if (!window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      behavior = 'smooth'
    }
  }

  if (distance) {
    container.scrollBy({ top: distance, behavior })
  }
})

function isFolded(projectId: string): boolean {
  return foldedSet.value.has(projectId)
}

function setFolded(projectId: string, folded: boolean): void {
  if (folded === isFolded(projectId))
    return
  collapsedProjects.value = folded
    ? [...collapsedProjects.value, projectId]
    : collapsedProjects.value.filter((id) => id !== projectId)
  if (folded)
    forgetDays((list) => list === projectId)
}

function conversationsOf(ids: readonly string[]): SidebarConversation[] {
  return ids.flatMap((id) => {
    const conversation = byId.value.get(id)
    return conversation ? [conversation] : []
  })
}

function togglePin(ids: string[]): void {
  const targets = conversationsOf(ids)
  emit('pin', ids, !targets.every((target) => target.pinned))
}

const list = useSidebarList(entries, computed(() => openRow.value?.id ?? null), {
  open: (id) => emit('select', id),
  toggleFold: (projectId) => setFolded(projectId, !isFolded(projectId)),
  fold: setFolded,
  togglePool: (projectId) => setPoolExpanded(projectId, !isPoolExpanded(projectId)),
  expandPool: setPoolExpanded,
  isPoolExpanded,
  rename: (id) => {
    renamingId.value = id
  },
  togglePin,
  showMore,
})

/**
 * Scrolls only the list, not the page around the sidebar. TypeScript's DOM
 * types do not list `container` yet (CSSOM View's ScrollIntoViewOptions).
 */
const SCROLL_IN_LIST: ScrollIntoViewOptions & { container: 'nearest' } = {
  block: 'nearest',
  container: 'nearest',
}

/**
 * The entry keyboard focus moves to, or that a key reorders, scrolls into view,
 * clear of the headings that stick above it: the list's heading (the viewport's
 * scroll padding) and, for a project's row, its project header (the row's scroll
 * margin).
 *
 * It scrolls once the update and the entry's glide are done.
 */
watch(
  () => [list.focusedId.value, list.keyboardNav.value, entries.value] as const,
  async ([id, keyboard], _previous, onCleanup) => {
    if (!keyboard || id === null)
      return
    let cancelled = false
    onCleanup(() => {
      cancelled = true
    })
    await nextTick()
    const entry = scroller.value?.querySelector<HTMLElement>(`[data-sidebar-id="${CSS.escape(id)}"]`)
    if (!entry)
      return
    // A reordered entry glides from its old place first; it scrolls into view where it lands.
    // A cancelled glide still lands, and the next key's scroll supersedes this one.
    await waitForLanding(entry)
    if (cancelled || !entry.isConnected)
      return
    entry.scrollIntoView(SCROLL_IN_LIST)
  },
)

// The open conversation is the selection until the user makes a wider one.
watch(() => props.activeId, (id) => {
  if (id && !list.isSelected(id))
    list.selectOnly(openRow.value?.id ?? null)
}, { immediate: true })
watch(entries, list.prune)

// A row's menu acts on the selection, which a right-click on a row outside it makes that row alone;
// the rows it acts on show it while it is open.
const menuTargets = ref<SidebarConversation[]>([])

function rowMenu(id: string): ContextMenuDeclaration {
  return {
    opened: () => {
      list.onRowContextMenu(id)
      menuTargets.value = conversationsOf(list.targetIds(id))
    },
    entries: () => {
      const target = byId.value.get(id)
      if (target?.pool) {
        const { projectId: poolOwner, round } = target.pool
        return poolRowEntries(
          { id: target.id, round, running: isRunning(target.status) },
          {
            open: () => emit('select', target.id),
            stop: (worker, observed) => emit('stopPoolWorker', poolOwner, worker, observed),
            copyId: () => void copyId(target.id),
            delete: () => askDelete([target.id]),
          },
          target.id === props.activeId,
        )
      }
      return selectionEntries(menuTargets.value, {
        open: (targetId) => emit('select', targetId),
        rename: (targetId) => (renamingId.value = targetId),
        copyId: (targetId) => void copyId(targetId),
        pin: (ids, pinned) => emit('pin', ids, pinned),
        archive: (ids) => emit('archive', ids),
        delete: (ids) => askDelete(ids),
        moveTo: workspaceMove(menuTargets.value.map((row) => row.id), []),
      })
    },
    closed: () => {
      menuTargets.value = []
    },
  }
}

function poolFolderMenu(projectId: string): ContextMenuDeclaration {
  return {
    opened: () => {
      list.focusedId.value = poolLineId(projectId)
    },
    entries: () => {
      const project = projectById.value.get(projectId)
      return poolFolderEntries(
        {
          expanded: isPoolExpanded(projectId),
          runningCount: project?.pool?.runningCount ?? 0,
        },
        {
          toggleExpand: () => setPoolExpanded(projectId, !isPoolExpanded(projectId)),
          openHistory: () => poolHeaders.get(projectId)?.openHistory(),
          stopAll: () => emit('stopAllPool', projectId),
          leavePool: () => emit('leavePool', projectId),
        },
      )
    },
  }
}

function stopPoolRow(id: string): void {
  const row = byId.value.get(id)
  if (row?.pool) {
    emit('stopPoolWorker', row.pool.projectId, row.id, row.pool.round)
  }
}

function projectMenu(project: SidebarProject): ContextMenuDeclaration {
  return {
    opened: () => {
      list.focusedId.value = project.id
    },
    entries: () => projectEntries({
      folded: isFolded(project.id),
      count: projectCount(project),
      savedScope: project.savedScope,
      savedCount: project.savedCount,
    }, {
      create: () => emit('create', project.id),
      toggleFold: () => setFolded(project.id, !isFolded(project.id)),
      selectAll: () => selectProjectConversations(project),
      savedScope: (scope) => chooseSavedScope(project, scope),
      delete: () => askDeleteProject(project),
      moveTo: workspaceMove([], [project.id]),
    }),
  }
}

// The list's active row, named for `aria-activedescendant`: the row wears the ring, the list keeps the focus.
const listId = useId()
const rowId = (id: string): string => `${listId}-${id}`

/** What the unread entry says: nothing while the list is not there. */
const entryShown = computed<UnreadEntry>(() =>
  props.listStatus === 'loading' || props.listStatus === 'failed' ? { kind: 'unknown' } : unreadEntry(props.conversations),
)

/** Where the unread entry went last, which places a conversation read since. */
let entryLast: EntryPlace | null = null

/**
 * The unread entry's click: the next conversation in its order after the shown
 * one, glanced at while it has news, opened as its row opens it while it only
 * runs; none while that is the shown one.
 */
function goToNext(): void {
  const next = nextOf(props.conversations, props.activeId, entryLast)
  if (next === null || next.id === props.activeId)
    return
  entryLast = next
  if (entryShown.value.kind === 'unread')
    emit('glance', next.id)
  else
    emit('select', next.id)
}

function onListFocus(event: FocusEvent): void {
  if (focusedByKeyboard(event))
    list.onFocus()
}

// Focus that leaves the list takes the ring with it, except into a menu opened on a row: the ring marks its target.
function onListFocusout(event: FocusEvent): void {
  const next = event.relatedTarget
  if (next instanceof Node && listRef.value?.contains(next))
    return
  if (shownContextMenu.value)
    return
  list.keyboardNav.value = false
}

function onListPointerDown(event: PointerEvent) {
  list.keyboardNav.value = false
  drag.pointerDown(event, renamingId.value)
}

// A key closes an open menu first: its targets are the selection the key is about to change.
// A key typed in a control inside the list, a label's fold or a row's action, is the control's:
// Enter on a focused label folds its group rather than opening the focused row.
function onListKeydown(event: KeyboardEvent): void {
  if (event.target !== event.currentTarget)
    return
  if (event.key === 'Escape' && drag.source.value) {
    event.preventDefault()
    drag.cancel()
    return
  }
  if (event.altKey && (event.key === 'ArrowUp' || event.key === 'ArrowDown')) {
    const entry = entries.value.find((item) => item.id === list.focusedId.value)
    if (!entry || entry.kind === 'more' || entry.kind === 'pool')
      return
    event.preventDefault()
    const peers = reorderPeers(entry, shownProjects.value, props.conversations, sorts.value)
    const index = peers.indexOf(entry.id)
    if (event.key === 'ArrowUp' && index > 0) {
      emit('reorder', {
        kind: entry.kind,
        id: entry.id,
        beforeId: peers[index - 1]!
      })
    }
    if (event.key === 'ArrowDown' && index >= 0 && index < peers.length - 1) {
      emit(
        'reorder',
        {
          kind: entry.kind,
          id: entry.id,
          beforeId: peers[index + 2] ?? null
        }
      )
    }
    return
  }
  if (shownContextMenu.value) {
    closeContextMenu()
    if (event.key === 'Escape') {
      event.preventDefault()
      return
    }
  }
  list.onKeydown(event)
}

// Fold in flow, including the gap and a project's top margin. A grid track
// grows to the row's own height without a layout read per entry.
const CLOSED = { gridTemplateRows: '0fr', marginTop: '0px', marginBottom: '-1px', opacity: 0 }
const OPEN = { gridTemplateRows: '1fr' }
const resizing = new Map<string, Animation>()
const pending = new Set<Animation>()
function endResizes(): void {
  for (const motion of resizing.values())
    motion.cancel()
  resizing.clear()
  pending.clear()
}

function resizeEntry(row: HTMLElement, enter: boolean, done: () => void): void {
  const id = row.dataset.sidebarId!
  const current = resizing.get(id)
  // Reversing at time zero would start at the far end. Nothing moved yet.
  if (prefersReducedMotion() || (current?.currentTime === 0 && current.playbackRate > 0)) {
    if (current) {
      pending.delete(current)
      current.cancel()
      resizing.delete(id)
    }
    done()
    return
  }
  if (!enter)
    row.style.pointerEvents = 'none'
  // A second click turns each row around where it stands. When a leaving
  // key returns, Vue has already replaced its element with a new one.
  if (current && current.effect instanceof KeyframeEffect) {
    current.effect.target = row
    current.reverse()
    current.finished.then(done, done)
    return
  }
  const motion = row.animate(enter ? [CLOSED, OPEN] : [OPEN, CLOSED], ENTRY_MOTION)
  resizing.set(id, motion)
  // Mounting a whole day can outlast the motion. Start the batch on the
  // first frame the browser can draw, not on the click that added it.
  motion.pause()
  if (!pending.size) {
    requestAnimationFrame(() => {
      for (const animation of pending)
        animation.play()
      pending.clear()
    })
  }
  pending.add(motion)
  const finish = () => {
    if (resizing.get(id) === motion)
      resizing.delete(id)
    done()
  }
  motion.finished.then(finish, finish)
}
function enterEntry(el: Element, done: () => void): void {
  resizeEntry(el as HTMLElement, true, done)
}
function leaveEntry(el: Element, done: () => void): void {
  resizeEntry(el as HTMLElement, false, done)
}

// Delete asks first. The dialog keeps its targets while it closes, so its leave shows what it asked.
const deleteTargets = ref<SidebarConversation[]>([])
const deleteOpen = ref(false)

function askDelete(ids: string[]): void {
  deleteTargets.value = conversationsOf(ids)
  deleteOpen.value = deleteTargets.value.length > 0
}

function confirmDelete(): void {
  deleteOpen.value = false
  emit('delete', deleteTargets.value.map((target) => target.id))
}

/** The project whose list of saved messages Per Conversation asks a conversation for, and whether it asks. */
const savingProject = ref<SidebarProject | null>(null)
const savedScopeOpen = ref(false)

/** The conversations of the project that asks, which may take its list: the latest changed first. */
const savingConversations = computed(() => {
  const project = savingProject.value
  if (!project) {
    return []
  }
  return props.conversations
    .filter((conversation) => !conversation.pool && conversation.projectId === project.id)
    .sort((a, b) => Date.parse(b.updatedAt) - Date.parse(a.updatedAt))
})

/**
 * A choice of Saved Messages: to per project, or back to per conversation with an empty list, it
 * switches at once; back with messages, it asks which conversation takes them.
 */
function chooseSavedScope(project: SidebarProject, scope: SavedScope): void {
  if (scope === 'conversation' && project.savedCount > 0) {
    savingProject.value = project
    savedScopeOpen.value = true
    return
  }
  void props.onSwitchSavedScope?.(project.id, scope, null)
}

/** Move confirmed: once it is done, the question closes, if it still asks about this project. */
async function confirmSavedScope(to: string): Promise<void> {
  const project = savingProject.value
  if (!project) {
    return
  }
  try {
    await props.onSwitchSavedScope?.(project.id, 'conversation', to)
  } finally {
    if (savingProject.value?.id === project.id) {
      savedScopeOpen.value = false
    }
  }
}

/** The project Delete Project… asks about, and whether it asks. */
const deletingProject = ref<SidebarProject | null>(null)
const projectDeleteOpen = ref(false)

function askDeleteProject(project: SidebarProject): void {
  deletingProject.value = project
  projectDeleteOpen.value = true
}

/** Delete confirmed: once it is done, the question closes, if it still asks about this project. */
async function confirmProjectDelete(): Promise<void> {
  const project = deletingProject.value
  if (!project) {
    return
  }
  try {
    await props.onRemoveProject?.(project.id)
  } finally {
    if (deletingProject.value?.id === project.id) {
      projectDeleteOpen.value = false
    }
  }
}

/** How many of the project's conversations the sidebar lists, which its deletion archives. */
function projectCount(project: SidebarProject): number {
  return groups.value.find((group) => group.project.id === project.id)?.items.length ?? 0
}

function rowMenuOpenFor(id: string): boolean {
  return menuTargets.value.some((target) => target.id === id)
}

function submitRename(id: string, title: string): void {
  renamingId.value = null
  emit('rename', id, title)
  if (listRef.value)
    focusByPage(listRef.value)
}

// A cancelled rename gives the keys back to the list too, as a submitted one does.
function startRename(id: string): void {
  renamingId.value = id
}

function archiveRow(id: string): void {
  emit('archive', [id])
}

function unpinRow(id: string): void {
  emit('pin', [id], false)
}

function createIn(projectId: string): void {
  emit('create', projectId)
}

function cancelRename(): void {
  renamingId.value = null
  if (listRef.value)
    focusByPage(listRef.value)
}

function selectProjectConversations(project: SidebarProject): void {
  const group = groups.value.find((candidate) => candidate.project.id === project.id)
  if (!group || group.items.length === 0)
    return
  setFolded(project.id, false)
  // The selection holds only listed rows (`prune`): the project shows them all first.
  shownDays.value = new Map(shownDays.value).set(project.id, Number.POSITIVE_INFINITY)
  list.replaceSelection(group.items.map((item) => item.id))
  list.focusedId.value = group.items[0]!.id
}
</script>

<template>
  <aside
    class="flex h-full w-[var(--sidebar-width,16rem)] shrink-0 select-none flex-col bg-surface-base text-fg"
  >
    <div class="flex h-11 shrink-0 items-center px-2">
      <span
        class="min-w-0 flex-1 truncate pl-2.5 text-chrome font-medium leading-5 text-fg-emphasis phone:pl-3 phone:text-[17px] phone:font-semibold phone:leading-normal"
      >Jush</span>
      <SidebarToggle placement="sidebar" />
    </div>
    <div v-if="workspaces?.length" class="shrink-0 px-2 pb-1.5">
      <WorkspaceSwitcher
        :workspaces="workspaces"
        :current-id="workspaceId ?? null"
        :dots="workspaceDots ?? {}"
        :shortcuts="workspaceShortcuts"
        @switch="emit('switchWorkspace', $event)"
        @create="emit('createWorkspace')"
        @open-settings="emit('openSettings', 'workspaces')"
      />
    </div>

    <!-- Every block of the sidebar keeps 8px from both edges, so a row's background
         ends the same distance from the left edge as from the right.

         The list scrolls in a ScrollArea, whose scrollbar takes no room, so the inset
         is the same whether the system shows scrollbars or overlays them, and the list
         scrolls without shifting anything.

         A row's content starts 10px inside that, so the title, entries, headings,
         project headers and conversation rows align at one line while a lit row has
         room around its status dot. Row actions sit 2px inside the row's end, the same
         as their 2px above and below in the 28px row. -->
    <!-- The entries, all alike: New, Search, then the settings sections a conversation reaches for. -->
    <div class="flex shrink-0 flex-col gap-px px-2">
      <SidebarNavItem
        :icon="SquarePen"
        :label="t('nav.new')"
        :shortcut="newShortcut"
        @click="emit('create', null)"
      />
      <SidebarNavItem
        :icon="Search"
        :label="t('nav.search')"
        :shortcut="searchShortcut"
        @click="emit('search')"
      />
      <SidebarNavItem
        v-for="entry in sectionEntries"
        :key="entry.section"
        :icon="entry.icon"
        :label="entry.label"
        @click="emit('openSettings', entry.section)"
      />
      <SidebarNavItem
        :icon="Archive"
        :label="t('nav.archived')"
        @click="emit('openSettings', 'archived')"
      />
    </div>
    <!-- As wide as a lit row's background, 8px from both edges like every block. -->
    <div class="mt-3 shrink-0 px-2">
      <SidebarUnreadEntry
        :entry="entryShown"
        @next="goToNext"
      />
    </div>

    <!-- Plain conversations first, then the projects. One focusable list; rows are not tab stops. -->
    <ScrollArea
      ref="scrollArea"
      class="mt-4 min-h-0 flex-1"
      viewport-class="flex scroll-pt-[30px] flex-col px-2 phone:scroll-pt-[42px]"
    >
      <div
        ref="listRef"
        class="flex-1 pb-2 outline-none"
        :class="list.keyboardNav.value ? 'is-keyboard' : ''"
        tabindex="0"
        role="listbox"
        aria-multiselectable="true"
        :aria-activedescendant="list.focusedId.value ? rowId(list.focusedId.value) : undefined"
        :aria-busy="listStatus === 'loading' || undefined"
        @focus="onListFocus"
        @focusout="onListFocusout"
        @keydown="onListKeydown"
        @pointerdown="onListPointerDown"
        @click.capture="drag.click"

      >
        <RegionStatus
          v-if="listStatus === 'loading' || listStatus === 'failed'"
          class="h-full min-h-40"
          :status="listStatus"
          :label="listStatus === 'loading' ? t('list.loading') : t('list.failed')"
          :loading-label="t('list.loading')"
          :on-retry="() => emit('retryList')"
        />
        <!-- Rows sit a hairline apart, the way menu items and the entries above do.
             Another workspace is another list, which replaces this one at once, as a switch of
             folder in Finder does: rows of one workspace never leave for or enter from another's.
             The group's slot tracks its own entries. Moving focus on the listbox must not
             update the group as well. -->
        <ListTransition
          v-else
          :key="workspaceId ?? ''"
          v-memo="[workspaceId]"
          :css="false"
          tag="div"
          class="relative flex flex-col gap-px"
          :style="{ '--fold-ms': `${FOLD_MS}ms` }"
          @enter="enterEntry"
          @leave="leaveEntry"
          @vue:before-unmount="endResizes"
        >
          <div
            v-for="entry in displayEntries"
            :key="entry.id"
            class="sidebar-entry relative grid grid-cols-1"
            :class="[
              // A line its folded group hides gives back the 1px gap above it, so the label stands alone.
              entry.hidden ? '-mt-px' : entry.kind === 'project' && entry.id !== firstShownProject ? 'mt-3' : '',
              // Headings stick to the top of the list; a project's header sticks just under the Projects heading,
              // 30px, and 42px on a phone, where rows are a finger's height.
              // The gap above Projects is a margin on the entry, outside the sticky box, so both headings stick the same.
              entry.kind === 'heading' ? 'sticky top-0 z-20 bg-surface-base' : entry.kind === 'project' ? 'sticky top-[30px] z-10 bg-surface-base phone:top-[42px]' : '',
              entry.id === 'projects-heading' ? 'mt-4' : '',
              // A project's row scrolls into view below its project header, which sticks under the 30px heading.
              entry.kind === 'conversation' && entry.projectId !== null ? 'scroll-mt-7 phone:scroll-mt-11' : '',
              drag.source.value?.id === entry.id ? 'opacity-40' : '',
              drag.target.value?.id === entry.id ? (drag.target.value.after ? 'drop-after' : 'drop-before') : '',
            ]"
            :data-sidebar-id="entry.id"
            :data-sidebar-kind="entry.kind"
          >
            <SidebarGroupLabel
              v-if="entry.kind === 'heading'"
              :label="entry.text"
              :folded="entry.folded"
              :dot="entry.dot"
              :menu="groupMenu(entry.group)"
              @toggle="toggleGroup(entry.group)"
            >
              <template #action>
                <Tooltip
                  v-if="entry.group === 'projects'"
                  :content="t('groups.addProject')"
                  placement="right"
                >
                  <IconButton
                    :icon="FolderPlus"
                    :size="phone ? 'lg' : 'xs'"
                    variant="ghost"
                    :aria-label="t('groups.addProject')"
                    @click="emit('addProject')"
                  />
                </Tooltip>
                <Tooltip
                  v-else
                  :content="t('groups.newConversation')"
                  placement="right"
                >
                  <IconButton
                    :icon="SquarePen"
                    :size="phone ? 'lg' : 'xs'"
                    variant="ghost"
                    :aria-label="t('groups.newConversation')"
                    @click="emit('create', null)"
                  />
                </Tooltip>
              </template>
            </SidebarGroupLabel>
            <!-- A line a folded group hides stays listed and folds by height, so the label's
                 group closes smoothly and the open conversation's row glides up under it. -->
            <Fold v-else class="min-h-0 overflow-clip" :open="!entry.hidden">
              <SidebarProjectHeader
                v-if="entry.kind === 'project'"
                :id="rowId(entry.id)"
                :project="projectById.get(entry.id)!"
                :qualifier="qualifiers.get(entry.id)"
                :collapsed="isFolded(entry.id)"
                :dot="foldedProjectDots.get(entry.id) ?? null"
                :focused="list.isFocused(entry.id)"
                :menu="projectMenu"
                @toggle="list.onProjectClick"
                @create="createIn"
              />
              <SidebarPoolHeader
                v-else-if="entry.kind === 'pool'"
                :id="rowId(entry.id)"
                :ref="(instance) => setPoolHeaderRef(entry.projectId, instance)"
                :project-id="entry.projectId"
                :pool="projectById.get(entry.projectId)!.pool!"
                :expanded="isPoolExpanded(entry.projectId)"
                :focused="list.isFocused(entry.id)"
                :active-id="activeId"
                :menu="poolFolderMenu"
                :load-history="loadPoolHistory"
                @toggle="list.onPoolClick"
                @select-history="emit('select', $event)"
              />
              <SidebarMoreRow
                v-else-if="entry.kind === 'more'"
                :id="rowId(entry.id)"
                :count="moreRows.get(entry.projectId)?.count ?? 0"
                :dot="moreRows.get(entry.projectId)?.dot ?? null"
                :focused="list.isFocused(entry.id)"
                @click="list.keyboardNav.value = false; showMore(entry.projectId)"
              />
              <div
                v-else-if="entry.pool"
                class="ml-4 border-l border-line-subtle pl-1.5 phone:ml-5 phone:pl-2"
              >
                <SidebarRow
                  :id="rowId(entry.id)"
                  :conversation="byId.get(entry.id)!"
                  :is-open="list.isOpen"
                  :is-selected="list.isSelected"
                  :is-focused="list.isFocused"
                  :menu-open="rowMenuOpenFor(entry.id)"
                  :renaming="renamingId === entry.id"
                  :menu="rowMenu"
                  @click="list.onRowClick"
                  @archive="archiveRow"
                  @rename-start="startRename"
                  @rename-submit="submitRename"
                  @rename-cancel="cancelRename"
                  @unpin="unpinRow"
                  @stop="stopPoolRow"
                />
              </div>
              <SidebarRow
                v-else
                :id="rowId(entry.id)"
                :conversation="byId.get(entry.id)!"
                :is-open="list.isOpen"
                :is-selected="list.isSelected"
                :is-focused="list.isFocused"
                :menu-open="rowMenuOpenFor(entry.id)"
                :renaming="renamingId === entry.id"
                :menu="rowMenu"
                @click="list.onRowClick"
                @archive="archiveRow"
                @rename-start="startRename"
                @rename-submit="submitRename"
                @rename-cancel="cancelRename"
                @unpin="unpinRow"
                @stop="stopPoolRow"
              />
            </Fold>
          </div>
        </ListTransition>
      </div>
    </ScrollArea>
    <Tooltip :delegate="titleTip" :show-if="isTextCut" placement="bottom-start" />
    <Tooltip :delegate="actionTip" />
    <Teleport to="body">
      <div
        v-if="drag.source.value"
        class="overlay-shell pointer-events-none fixed z-50 max-w-56 truncate rounded-md px-3 py-1 text-chrome text-fg"
        :style="{ left: `${drag.pointer.value.x + 12}px`, top: `${drag.pointer.value.y + 12}px` }"
        aria-hidden="true"
      >
        {{ drag.source.value.kind === 'project' ? projectById.get(drag.source.value.id)?.name : conversationTitle(byId.get(drag.source.value.id)?.title ?? null) }}
      </div>
    </Teleport>

    <!-- The account, signing in on a phone, and settings. -->
    <div
      class="flex shrink-0 items-center gap-1 border-t border-line px-2 py-2 phone:h-[52px] phone:py-0"
    >
      <SidebarAccountRow
        :account="account"
        :on-sign-out="onSignOut"
        :settings-shortcut="settingsShortcut"
        :debugging="debugging"
        @open-settings="emit('openSettings')"
        @debug-page="emit('debugPage')"
      />
      <!-- A computer hands off; a page on a phone has no button for it. -->
      <Tooltip v-if="!phone" :content="t('foot.handOff')" placement="top">
        <IconButton
          :icon="MonitorSmartphone"
          :size="phone ? 'lg' : 'md'"
          variant="ghost"
          :aria-label="t('foot.handOff')"
          @click="emit('handOff')"
        />
      </Tooltip>
      <!-- The last button's tip opens to the right, over the page; one before it would hide the next button. -->
      <Tooltip :content="t('foot.settings')" :placement="update ? 'top' : 'right'">
        <IconButton
          :icon="Settings"
          :size="phone ? 'lg' : 'md'"
          variant="ghost"
          :aria-label="t('foot.settings')"
          @click="emit('openSettings')"
        />
      </Tooltip>
      <Tooltip
        v-if="update"
        :content="update.state === 'available' ? t('foot.updateAvailable', { version: update.version }) : t('foot.updating')"
        placement="right"
      >
        <!-- The spinner is its icon, not `loading`, which would refuse the click that shows the progress. -->
        <IconButton
          :icon="update.state === 'running' ? IndeterminateSpinner : CircleArrowUp"
          :size="phone ? 'lg' : 'md'"
          variant="success"
          :aria-label="update.state === 'available' ? t('foot.updateAvailable', { version: update.version }) : t('foot.updating')"
          @click="emit('openSettings', 'updates')"
        />
      </Tooltip>
    </div>

    <ConversationDeleteDialog
      :is-open="deleteOpen"
      :overlay-store="appOverlayStore"
      :titles="deleteTargets.map((target) => conversationTitle(target.title))"
      @close="deleteOpen = false"
      @delete="confirmDelete"
    />
    <ProjectDeleteDialog
      v-if="deletingProject"
      :is-open="projectDeleteOpen"
      :overlay-store="appOverlayStore"
      :id="deletingProject.id"
      :name="deletingProject.name"
      :count="projectCount(deletingProject)"
      :device="projectDeviceName(deletingProject)"
      @close="projectDeleteOpen = false"
      @delete="confirmProjectDelete"
    />
    <SavedScopeDialog
      v-if="savingProject"
      :is-open="savedScopeOpen"
      :overlay-store="appOverlayStore"
      :id="savingProject.id"
      :count="savingProject.savedCount"
      :conversations="savingConversations"
      :initial="savingConversations.some((conversation) => conversation.id === activeId) ? activeId : null"
      @close="savedScopeOpen = false"
      @move="confirmSavedScope"
    />
  </aside>
</template>

<style scoped>
/* A line its folded group hides gives back its margin as its height folds. */
.sidebar-entry {
  transition: margin-top var(--fold-ms) ease;
}
.drop-before::before,
.drop-after::after {
  content: '';
  position: absolute;
  left: 4px;
  right: 4px;
  height: 2px;
  background: var(--on-accent);
  pointer-events: none;
  z-index: 1;
}
/* One line per boundary: "after A" and "before B" paint the same two pixels, centred on
   the 1px gap between the rows, so the line never jumps as the pointer crosses the middle. */
.drop-before::before {
  top: -2px;
}
.drop-after::after {
  bottom: -1px;
}
@media (prefers-reduced-motion: reduce) {
  .sidebar-entry {
    transition: none;
  }
}
</style>
