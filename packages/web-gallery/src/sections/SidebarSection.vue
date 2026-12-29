<script setup lang="ts">
import { GALLERY_MARKS } from '../fixtures/device-marks'
import { refusal, simulatedRequestId } from '../fixtures/request-failures'
import { reportError } from '@jush-agent/web-ui/infra/errors'
import { t as sidebarText } from '@jush-agent/web-ui/sidebar/locales/text'
import { computed, onBeforeUnmount, ref, watchEffect, type Ref } from 'vue'
import { moveBefore } from '@jush-agent/utils'
import type { SidebarConversation, SidebarProject, SidebarProjectDevice, SidebarReorder, UnreadEnd } from '@jush-agent/web-ui/sidebar/types'
import { isRunning } from '@jush-agent/web-ui/agent/conversation-status'
import { conversationTitle } from '@jush-agent/web-ui/agent/conversation-title'
import type { SidebarGroup } from '@jush-agent/web-ui/sidebar/list-model'
import type { SidebarSorts } from '@jush-agent/web-ui/sidebar/group-conversations'
import { RestoreSweep } from '../fixtures/restore-sweep'
import type { ListLoad } from '@jush-agent/web-ui/agent/session-status'
import Button from '@jush-agent/web-ui/ui/Button.vue'
import GalleryOverlayWell from '../components/GalleryOverlayWell.vue'
import GallerySection from '../components/GallerySection.vue'
import GallerySettingsFull from '../components/GallerySettingsFull.vue'
import GallerySpecimen from '../components/GallerySpecimen.vue'
import AppSidebar from '@jush-agent/web-ui/sidebar/AppSidebar.vue'
import SidebarUnreadEntry from '@jush-agent/web-ui/sidebar/SidebarUnreadEntry.vue'
import GalleryPoolSidebar from '../components/GalleryPoolSidebar.vue'
import { FRAME_INPUT, USER_ACTION_EVENTS } from '@jush-agent/web-ui/ui/user-input'
import type { UnreadEntry } from '@jush-agent/web-ui/sidebar/unread-entry'
import ChatSession from '@jush-agent/web-ui/agent/ChatSession.vue'
import { useMessageFiles } from '@jush-agent/web-ui/markdown/message-files'
import GalleryComposer from '../components/GalleryComposer.vue'
import { transcriptDemoBlocks } from '../fixtures/blocks'
import { PROJECT_ROOT } from '../fixtures/project'
import { useTurnFlow } from '../turn-flow'
import { useAgentContext } from '../agent-context'
import SidebarLayout from '@jush-agent/web-ui/sidebar/SidebarLayout.vue'
import { SIDEBAR_WIDTH } from '@jush-agent/web-ui/sidebar/sidebar-width'
import SettingsDialog from '@jush-agent/web-ui/settings/SettingsDialog.vue'
import { settingsSections as productSections, withUpdatesSection } from '@jush-agent/web-ui/settings/sections'
import { showArchived, updateArchived } from '@jush-agent/web-ui/sidebar/archived-toast'
import { showRefused } from '@jush-agent/web-ui/sidebar/refused-toast'
import { dismissToast } from '@jush-agent/web-ui/infra/toast'
import { appShortcuts } from '@jush-agent/web-ui/settings/shortcuts'
import { useAppShortcuts } from '@jush-agent/web-ui/composables/useAppShortcuts'
import type { SettingsTab } from '@jush-agent/web-ui/settings/types'
import { appOverlayStore } from '@jush-agent/web-ui/overlay/appOverlay'
import { providePageHost, sidebarEntries, withPluginSections } from '@jush-agent/web-ui/plugins/page'
import { PLUGIN_PAGES } from '../generated/pages'
import { createSettingsState } from '../fixtures/settings'
import { galleryPageHost, openExaSignIn, skillsPlugin, simulatorsPlugin, webPlugin } from '../fixtures/plugins'
import { productWould } from '../product-would'
import WorkspaceSwitcher from '@jush-agent/web-ui/workspaces/WorkspaceSwitcher.vue'
import { groupDot, type DotSource } from '@jush-agent/web-ui/sidebar/conversation-dot'
import type { WorkspaceView } from '@jush-agent/web-ui/workspaces/workspaces'
import HandoffDialog from '@jush-agent/web-ui/auth/HandoffDialog.vue'
import { galleryHandoff } from '../fixtures/handoff'
import { slow } from '../fixtures/slow'
import { demoAccount, demoConversations, demoProjects, savedScopeSwitched, emailOnlyAccount, longEmailAccount } from '../sidebar/sidebar-data'
import { createGalleryWorkspace, galleryWorkspaces } from '../fixtures/workspaces'

const projects = ref(demoProjects())
const conversations = ref(demoConversations())
const activeId = ref<string | null>('c-login')

// The live specimen's workspaces, which Settings › Workspaces shares: every
// conversation and project is in Personal but a few in Work, and the lists
// show the current one's, as a tab of the product does.
const workspaceId = ref('personal')
const workspaceOf = ref<Record<string, string>>({
  'c-shift': 'work',
  'c-wording': 'work',
  'p-dotfiles': 'work',
})
const inWorkspace = (id: string): string => workspaceOf.value[id] ?? 'personal'
const shownConversations = computed(() =>
  conversations.value.filter((conversation) =>
    inWorkspace(conversation.projectId ?? conversation.id) === workspaceId.value,
  ),
)
const shownProjects = computed(() => projects.value.filter((project) => inWorkspace(project.id) === workspaceId.value))
/** The conversation whose dot each workspace's tile carries, as the product finds it. */
const workspaceDots = computed(() => Object.fromEntries(galleryWorkspaces.list.flatMap((workspace) => {
  const found = groupDot(conversations.value.filter((conversation) => inWorkspace(conversation.projectId ?? conversation.id) === workspace.id), null)
  return found ? [[workspace.id, found]] : []
})))
const workspaceShortcuts = appShortcuts()
  .filter((shortcut) => shortcut.id.startsWith('workspace'))
  .map((shortcut) => shortcut.keys)

/** The switcher's choice: the workspace's first conversation shows, or a new one. */
function switchWorkspace(id: string): void {
  workspaceId.value = id
  const first = shownConversations.value[0]
  if (first) {
    show(first.id)
  } else {
    create(null)
  }
}

/** New Workspace: made and shown, then its settings with its name ready to type over. */
function createWorkspace(): void {
  switchWorkspace(createGalleryWorkspace())
  openSettings('workspaces')
}

/**
 * Move To, as the backend moves: a project goes whole, merging into the other workspace's project
 * of its folder when that one has one; a conversation in a project joins the other workspace's
 * project of its folder, made when there is none, and its project keeps the others.
 */
function moveToWorkspace(id: string, moved: string[], movedProjects: string[]): void {
  const next = { ...workspaceOf.value }
  /** The project of `project`'s folder in the workspace, made now when it has none. */
  const projectThere = (project: string): string => {
    const source = projects.value.find((candidate) => candidate.id === project)!
    const there = projects.value.find(
      (candidate) => candidate.path === source.path && candidate.id !== project && (next[candidate.id] ?? 'personal') === id,
    )
    if (there) {
      return there.id
    }
    const made = `p-moved-${nextId++}`
    projects.value = [...projects.value, { ...source, id: made }]
    next[made] = id
    return made
  }
  for (const project of movedProjects) {
    const source = projects.value.find((candidate) => candidate.id === project)!
    const there = projects.value.find(
      (candidate) => candidate.path === source.path && candidate.id !== project && (next[candidate.id] ?? 'personal') === id,
    )
    if (there) {
      conversations.value = conversations.value.map((conversation) =>
        conversation.projectId === project ? { ...conversation, projectId: there.id } : conversation,
      )
      projects.value = projects.value.filter((candidate) => candidate.id !== project)
    } else {
      next[project] = id
    }
  }
  for (const conversationId of moved) {
    const conversation = conversations.value.find((candidate) => candidate.id === conversationId)
    if (!conversation) {
      continue
    }
    if (conversation.projectId) {
      const into = projectThere(conversation.projectId)
      conversations.value = conversations.value.map((candidate) =>
        candidate.id === conversationId ? { ...candidate, projectId: into } : candidate,
      )
    } else {
      next[conversationId] = id
    }
  }
  workspaceOf.value = next
}
const collapsedProjects = ref<string[]>(['p-dotfiles'])
/** The groups folded under their label, which the product keeps per browser. */
const foldedGroups = ref<SidebarGroup[]>([])
/** How each group sorts, which the product keeps per browser. */
const sorts = ref<SidebarSorts>({})
const sidebarWidth = ref<number>(SIDEBAR_WIDTH.default)
const sidebarCollapsed = ref(false)
let nextId = 1

/** A long list for scrolling, switching, and reordering in the current workspace. */
function addConversations(): void {
  const added = Array.from({ length: 1_000 }, (_, index): SidebarConversation => {
    const number = nextId++
    return {
      id: `c-log-${number}`,
      title: `Station log ${number}`,
      updatedAt: new Date(Date.UTC(2026, 0, 1, 0, 0, -index)).toISOString(),
      status: 'done',
      projectId: null,
      pinned: false,
      unread: null,
    }
  })
  const workspace = workspaceId.value
  workspaceOf.value = { ...workspaceOf.value, ...Object.fromEntries(added.map(({ id }) => [id, workspace])) }
  conversations.value = [...conversations.value, ...added]
  foldedGroups.value = foldedGroups.value.filter((group) => group !== 'conversations')
  sidebarCollapsed.value = false
}

// The live specimen's settings dialog, over the fixture the Settings view uses: an entry opens it
// on its section, and its Plugins page turns a plugin off, which takes that plugin's entry away.
const settings = createSettingsState()
providePageHost(
  galleryPageHost(
    { skills: skillsPlugin(settings.skills), web: webPlugin(settings.web), mobile: simulatorsPlugin(settings.simulators) },
    { openLink: openExaSignIn },
  ),
)
const pluginOn = (plugin: string) =>
  settings.plugins.some((entry) => entry.id === plugin && entry.enabled)
/** New's keys as the keyboard settings set them by default. */
const newShortcut = appShortcuts().find((shortcut) => shortcut.id === 'new')?.keys
const searchShortcut = appShortcuts().find((shortcut) => shortcut.id === 'search')?.keys
const sidebarShortcut = appShortcuts().find((shortcut) => shortcut.id === 'sidebar')?.keys
const settingsShortcut = appShortcuts().find((shortcut) => shortcut.id === 'settings')?.keys
// The Expanded specimen's own sidebar shortcut, as the product's shortcut flips the frame.
useAppShortcuts(() => true, appShortcuts, {
  sidebar: () => {
    sidebarCollapsed.value = !sidebarCollapsed.value
  },
})
// The demo account is the master of a server that offers updates.
const settingsSections = computed(() => withUpdatesSection(withPluginSections(productSections(), PLUGIN_PAGES, pluginOn), true))
const sectionEntries = computed(() => sidebarEntries(PLUGIN_PAGES, pluginOn))
const settingsOpen = ref(false)
const settingsTab = ref<SettingsTab | null>(null)

/** Whether each Debug This Page specimen's page is debugged, as it starts: not, then on. */
const debugged = ref([false, true])

/** The foot's update: a release offered, and an update that runs. */
const footUpdates = [
  ['available', { state: 'available', version: '0.1.5500' }],
  ['running', { state: 'running' }],
] as const

/** Opens the settings dialog, on `section` when an entry names one, as the product does. */
function openSettings(section?: string): void {
  if (section) {
    settingsTab.value = section
  }
  settingsOpen.value = true
}

// The pinned specimens: every plugin on, and the Skills plugin off.
const allEntries = sidebarEntries(PLUGIN_PAGES, () => true)
const entriesWithoutSkills = sidebarEntries(PLUGIN_PAGES, (plugin) => plugin !== 'skills')
/** What the product does with a pinned specimen's entry: settings, on the section the entry names. */
function wouldOpenSettings(section?: string): void {
  productWould(section ? `Open ${section} Settings` : 'Open Settings')
}

/** Hand Off to Another Device, which the live sidebar opens; the other specimens say they would. */
const handoffOpen = ref(false)
const handoff = galleryHandoff('verify')
function wouldHandOff(): void {
  productWould('Open Hand Off to Another Device')
}

const anatomy: [string, string][] = [
  [
    'Top',
    'The app name, then the workspace switcher: the shown workspace’s tile and name, with a dot while another workspace has a conversation that waits for the user; its menu lists the workspaces with the keys that switch to each, then New Workspace, which makes one, shows it and opens Settings › Workspaces with its name selected, and Workspace Settings…. The lists below are the shown workspace’s, and a row’s or a project’s menu moves it to another with Move To. Then the entries: New, then one entry for each plugin whose settings section asks for one (Skills), in the order the backend registers plugins and only while the user has the plugin on, then Archived. Every entry but New opens the settings dialog on its section. The Conversations heading carries the same New as the entry.'
  ],
  [
    'Conversations',
    'Conversations outside projects: those that run in their device’s home, or on the Cloud in a directory of their own. Manual order, pinned on top, or by Recent Activity (Sort By). The group folds under its label, as Projects does (Folded Groups). One on a paired device ends in that device’s mark (Device Marks): its system’s logo with a dot for its state, or the plain computer without a dot once the device is removed, right of the pin when the row is pinned; a row on the Cloud shows none. On hover Archive appears to the left of the mark, over the pin’s place on a pinned row, and a pinned row shows Unpin before it; a row that is not pinned offers Pin in its menu. New opens an empty draft, listed first as New conversation while it is open; one left empty leaves the list, so opening it and leaving leaves nothing behind. The Conversations and Projects headings stick to the top of the list as it scrolls.'
  ],
  [
    'Projects',
    'Every directory a conversation runs in but a home, in manual order under every sort, its conversations in manual order or by Recent Activity (Sort By): moving a conversation to a directory makes its project, and moving it to the home takes it out; the whole group folds under its label (Folded Groups), each ending in the host it lives on as the same mark a conversation’s row ends in (Device Marks): the Cloud icon, or the device’s mark, its system’s logo with a dot, green while the device is online, amber while its runner updates itself, and faint while it is offline. A project shows its device’s name in words only beside another project of the same name on another device: the name stands before the mark, takes its own width, at most half of the text’s, and is cut at its end beyond that; the project’s name takes the rest and is cut only when it does not fit there; each cut name shows whole on hover. On hover the device’s name gives way and New conversation appears to the left of the mark; on a phone, where that button always shows, the name does not show. A project folds, and while a conversation its fold hides has news its row carries that dot after its name, as a folded group’s label does; its header reads as the group: bold, in the emphasis colour, and it sticks under the Projects heading while its rows scroll, which step in under it. A folded project keeps the open conversation under its header, as Slack’s folded sections keep the channel shown, so its place still shows; the fold stays as the user left it. A project shows only while it holds a conversation, the open one included: one whose last conversation is archived or deleted leaves the list (scratch here holds none), and Add project on its folder brings it back with a new conversation.'
  ],
  [
    'Row',
    'A title and one quiet dot: yellow while a command waits for the user’s answer, such as a credential request, and has not been read, over every other mark; otherwise the tone the conversation wears on its tab, the accent breathing while it runs, green once a turn the user asked for finished and red once it failed until the user reads it, and a faint ring once a finished answer, a failure or a request is read, when stopped or when nothing has run yet (Status Dots). An answer not yet read also shows in a brighter title. A cut title ends in an ellipsis and shows whole in its tooltip. Archive appears on hover, to the left of the device’s mark, with Unpin before it on a pinned row; rename is inline. A conversation in a linked worktree of its project shows the worktree’s mark after the bolt, its name, git’s, read aloud. The pin, the bolt, the worktree’s mark, the device’s mark and the buttons rest in one grey, on a selected row and in dark mode too; only the button under the pointer darkens and shows its fill, as Finder’s eject button does, and the marks never change on hover. A row, like every block of the sidebar, keeps 8px from both of its edges, whether the system shows scrollbars or overlays them: the list’s scrollbar floats over that margin and takes no room.'
  ],
  [
    'Selection',
    'One selection across plain rows and projects. Click selects and opens; ⌘-click toggles; Shift-click ranges. Drag rows to reorder within a group and pin partition, where the group sorts manually; in a group sorted by Recent Activity only pinned rows and projects move. Project dragging temporarily folds all projects, restores their expansion on release, and smoothly centers the moved header. Right-click acts on the selection: open, rename and copy conversation ID for one row; pin, archive and delete for any count; a conversation moves into a project from its header, where it runs. Delete asks first in a dialog that names the one conversation or counts several, and its Delete button removes the rows for good. Copy ID writes the identifier to the clipboard and confirms with a toast. Project headers have their own menu: New Conversation Here, Fold, Select Conversations, and Delete Project…, which asks first, naming how many conversations it archives and that the files on the host stay; Delete archives them and the project goes, and a running conversation refuses it with a toast.'
  ],
  [
    'Sort By',
    'Right-click the Conversations or Projects label, or long-press it on a phone: its menu folds the group and holds Sort By, Manual or Recent Activity, with a check on the group’s own, as Reminders’ Sort By offers Manual beside its orders. It sorts conversations; projects keep the user’s order under either, so a project is found where it was put. Manual is the user’s order, which a drag or Alt+↑↓ changes, a new conversation first. Recent Activity puts the conversation last sent to first in each list, the plain conversations or one project’s; an answer, a schedule or a subagent never moves a row, so the list holds still while agents work. Pinned rows keep the user’s order above the others either way, and still drag. Each group sorts on its own, and the product keeps the choice per browser. Send a message in the live specimen with Recent Activity on to see its row rise.'
  ],
  [
    'Show More',
    'Under Recent Activity each list shows its latest day first: the conversations within 24 hours of its own latest one, so a project unused for a week still shows the day it was last used. Pinned rows and the open conversation always show. The rest wait behind Show N More, a faint row with a chevron down where a dot stands, as T3 Code’s Show more is: N counts the next day’s conversations, which a click, or Enter on the row, adds, the keyboard’s cursor on the first of them. While a hidden conversation has news the row carries its dot after its words, as a folded project’s row does. The row leaves once nothing is hidden; there is no Show Less. Folding the project or the group, changing the sort, or reloading the page shows the first day again. In the live specimen, Sort By › Recent Activity on Conversations hides Regex for fenced code lines behind Show 1 More, and on Projects jush shows a day from Cookie helper refactor, with Fix the flaky login test and then Summarize the customer interviews behind Show More.'
  ],
  [
    'Keys',
    'The list is one tab stop. ↑↓ move and select, Shift+↑↓ extend, ⌘↑↓ jump to the ends, Space toggles, Enter opens a row or folds a project, ← → fold and unfold, ⌘A selects all, Esc collapses to the open conversation, F2 renames, ⌘⇧P pins; Alt+↑↓ reorders the focused entry. The focused entry scrolls into view, clear of the headings that stick above it.'
  ],
  [
    'Bottom',
    'The account (avatar and name), whose menu holds settings and sign-out, then Settings. Without a name the email stands in. A name too long to fit beside the avatar ends in an ellipsis; the avatar keeps its size, and Settings keeps the end of the row. The menu names the account, with the email under a name.'
  ],
  ['Search', 'Not designed yet.'],
]

function reorder(request: SidebarReorder): void {
  if (request.kind === 'project') {
    const item = projects.value.find((item) => item.id === request.id)
    const before = projects.value.find((item) => item.id === request.beforeId) ?? null
    if (item)
      projects.value = moveBefore(projects.value, item, before)
  } else {
    const item = conversations.value.find((item) => item.id === request.id)
    const before = conversations.value.find((item) => item.id === request.beforeId) ?? null
    if (item)
      conversations.value = moveBefore(conversations.value, item, before)
  }
}
/** The new conversations the specimen opened, whose drafts hold nothing: each is listed only while it is open. */
const emptyDrafts = new Set<string>()

/** Shows the conversation `id`; an empty draft left behind leaves the list, as the product's does. */
function show(id: string): void {
  activeId.value = id
  if (emptyDrafts.size) {
    conversations.value = conversations.value.filter(
      (conversation) => conversation.id === id || !emptyDrafts.delete(conversation.id),
    )
  }
}

/** The unread entry in each state it shows. */
const UNREAD_ENTRY_SPECIMENS: { variant: string; entry: UnreadEntry }[] = [
  { variant: 'a failure first', entry: { kind: 'unread', count: 3, tone: 'danger' } },
  { variant: 'a request first', entry: { kind: 'unread', count: 2, tone: 'attention' } },
  { variant: 'answers only', entry: { kind: 'unread', count: 1, tone: 'success' } },
  { variant: 'running', entry: { kind: 'running', count: 2, working: true } },
  { variant: 'waiting on commands', entry: { kind: 'running', count: 1, working: false } },
  { variant: 'nothing running', entry: { kind: 'idle' } },
  { variant: 'list loading', entry: { kind: 'unknown' } },
]

function select(id: string): void {
  show(id)
  const row = conversations.value.find((conversation) => conversation.id === id)
  if (row?.unread || row?.needsYou)
    patch(id, read)
}

/** The conversation the unread entry shows, unread until an action in it, as the product reads it. */
const glanced = ref<string | null>(null)

function glance(id: string): void {
  show(id)
  glanced.value = id
}

/** An action in the conversation, outside its header bar, reads the one the unread entry showed. */
function actInConversation(event?: Event): void {
  if (event?.target instanceof Element && event.target.closest('header'))
    return
  const id = glanced.value
  glanced.value = null
  if (id !== null && id === activeId.value)
    conversations.value = conversations.value.map((conversation) => (conversation.id === id ? read(conversation) : conversation))
}

// The composer's field is a frame, which tells the page of its input.
const frameInput = (event: Event): void => {
  if ((USER_ACTION_EVENTS as readonly string[]).includes((event as CustomEvent<string>).detail))
    actInConversation()
}
window.addEventListener(FRAME_INPUT, frameInput)
onBeforeUnmount(() => window.removeEventListener(FRAME_INPUT, frameInput))

/** The open conversation was sent to: it holds a message now, so it stays listed when the user leaves it. */
function keepDraft(): void {
  if (activeId.value)
    emptyDrafts.delete(activeId.value)
}

/** A send is the conversation's activity, as the backend records it, which Recent Activity sorts by. */
function touchActive(): void {
  const id = activeId.value
  conversations.value = conversations.value.map((conversation) =>
    conversation.id === id ? { ...conversation, updatedAt: new Date().toISOString() } : conversation,
  )
}

/**
 * New opens an empty draft, listed first as New conversation while it is open, in its project
 * when it has one; an empty one already in that project opens again rather than a second.
 */
function create(projectId: string | null): void {
  const empty = conversations.value.find(
    (conversation) =>
      emptyDrafts.has(conversation.id) &&
      conversation.projectId === projectId &&
      inWorkspace(conversation.projectId ?? conversation.id) === workspaceId.value,
  )
  if (empty) {
    show(empty.id)
    return
  }
  const id = `c-draft-${nextId++}`
  emptyDrafts.add(id)
  workspaceOf.value = { ...workspaceOf.value, [id]: workspaceId.value }
  conversations.value = [
    { id, title: null, updatedAt: new Date().toISOString(), status: 'idle', projectId, pinned: false, unread: null },
    ...conversations.value,
  ]
  show(id)
}

/** Adds a project and opens a new conversation in it, as the product's New Project does. */
function addProject(): void {
  const id = `p-new-${nextId++}`
  projects.value = [
    ...projects.value,
    {
      id,
      name: `project-${nextId}`,
      targetKind: 'device',
      device: { kind: 'paired', name: 'alex-mbp', state: 'online', mark: GALLERY_MARKS.mac },
      path: `/Users/alex/Projects/project-${nextId}`,
      savedScope: 'conversation',
      savedCount: 0,
    }
  ]
  workspaceOf.value = { ...workspaceOf.value, [id]: workspaceId.value }
  create(id)
}

function patch(
  id: string,
  change: (conversation: SidebarConversation) => SidebarConversation
): void {
  conversations.value = conversations.value.map(
    (conversation) => (conversation.id === id
      ? change(conversation)
      : conversation)
  )
}

function patchMany(
  ids: string[],
  change: (conversation: SidebarConversation) => SidebarConversation
): void {
  const set = new Set(ids)
  conversations.value = conversations.value.map(
    (conversation) =>
      (set.has(conversation.id) ? change(conversation) : conversation)
  )
}

/** The rows the specimens archived, which the open one's title is still found among. */
const archivedRows = ref<SidebarConversation[]>([])
/** The answers the specimens' archives wait for, cleared when the page goes. */
const answers = new Set<ReturnType<typeof setTimeout>>()

/**
 * Archives the rows of `list` as the product does: they leave at once and the
 * toast says so, and the open one stays open. The backend's answer, which the
 * specimen gives a moment later, refuses a running row, as the backend
 * refuses running work: it comes back where it was, a toast says why, and
 * the same toast counts the others, whose Undo puts only them back.
 */
function archiveRows(list: Ref<SidebarConversation[]>, ids: string[]): void {
  const before = list.value
  const rows = before.filter((conversation) => ids.includes(conversation.id))
  list.value = without(before, ids)
  archivedRows.value = [...archivedRows.value, ...rows]
  const bringBack = (back: string[]) => {
    const kept = new Set(list.value.map((conversation) => conversation.id))
    list.value = before.filter((conversation) => kept.has(conversation.id) || back.includes(conversation.id))
    archivedRows.value = without(archivedRows.value, back)
  }
  const toast = showArchived(ids.length, () => bringBack(ids))
  const refused = rows.filter((conversation) => isRunning(conversation.status))
  if (!refused.length) {
    return
  }
  const answer = setTimeout(() => {
    answers.delete(answer)
    const archived = ids.filter((id) => !refused.some((conversation) => conversation.id === id))
    bringBack(refused.map((conversation) => conversation.id))
    if (archived.length) {
      updateArchived(toast, archived.length, () => bringBack(archived))
    } else {
      dismissToast(toast)
    }
    // One batch request refused them all, as the product's does.
    const requestId = simulatedRequestId(`archive ${ids.join(' ')}`)
    showRefused('archive', refused.map((conversation) => ({
      title: conversationTitle(conversation.title),
      reasons: ['A conversation with running work cannot be archived, restored or moved'],
      requestId,
    })))
  }, 800)
  answers.add(answer)
}

function dropMany(ids: string[]): void {
  archiveRows(conversations, ids)
}

/** Deletes the rows the dialog asked about, as the product does: they leave the list for good. */
function deleteMany(ids: string[]): void {
  for (const id of ids)
    emptyDrafts.delete(id)
  const set = new Set(ids)
  conversations.value = conversations.value.filter((conversation) => !set.has(conversation.id))
  if (activeId.value && set.has(activeId.value))
    activeId.value = conversations.value[0]?.id ?? null
}

/** The rows of `list` without `ids`, as an archive or a deletion leaves a specimen's list. */
function without(list: SidebarConversation[], ids: string[]): SidebarConversation[] {
  return list.filter((conversation) => !ids.includes(conversation.id))
}

/**
 * Deleting a project archives its conversations, as the backend does; one
 * of them running refuses it, and the product's toast says why.
 */
async function deleteProject(specimen: 'demo' | 'marks', id: string): Promise<void> {
  const [projectList, list] = specimen === 'demo' ? [projects, conversations] : [markProjectList, markConversations]
  await slow()
  const rows = list.value.filter((conversation) => conversation.projectId === id)
  if (rows.some((conversation) => isRunning(conversation.status))) {
    reportError(sidebarText('refused.deleteProject'), refusal('turn_in_flight'), {
      site: 'refused.deleteProject',
      userVisible: true,
    })
    return
  }
  projectList.value = projectList.value.filter((project) => project.id !== id)
  list.value = without(list.value, rows.map((conversation) => conversation.id))
  archivedRows.value = [...archivedRows.value, ...rows]
}

/**
 * The hover specimen's rows: pinned and not, each on the Cloud and on a paired device, and each
 * of those with a schedule that wakes it, whose alarm clock stands before the device's mark; then,
 * pinned and not, in a project's linked worktree, whose mark follows the alarm clock. A row in a
 * project shows no device's mark, so no row has both.
 */
function hoverRows(): SidebarConversation[] {
  const row = (id: string, title: string, pinned: boolean, device?: SidebarConversation['device'], scheduled?: boolean, worktree?: string): SidebarConversation => ({
    id, title, pinned, device, scheduled, worktree, updatedAt: '2026-10-10T09:00:00Z', status: 'done', projectId: null, unread: null,
  })
  const laptop = { kind: 'paired', name: 'MacBook Pro', state: 'online', mark: GALLERY_MARKS.mac } as const
  const server = { kind: 'paired', name: 'build-01', state: 'online', mark: GALLERY_MARKS.ubuntu } as const
  return [
    row('h-pinned', 'Release checklist', true),
    row('h-pinned-device', 'Profile the indexer', true, laptop),
    row('h-pinned-bolt', 'Watch the nightly build', true, undefined, true),
    row('h-pinned-bolt-device', 'Check the backups', true, server, true),
    row('h-plain', 'Fix the login test', false),
    row('h-plain-device', 'Tidy the dotfiles', false, laptop),
    row('h-plain-bolt', 'Summarize the inbox', false, undefined, true),
    row('h-plain-bolt-device', 'Rotate the server logs', false, server, true),
    row('h-pinned-worktree', 'Try the new parser', true, undefined, undefined, 'parser'),
    row('h-pinned-bolt-worktree', 'Rebuild the docs nightly', true, undefined, true, 'docs'),
    row('h-plain-worktree', 'Bump the dependencies', false, undefined, undefined, '2'),
    row('h-plain-bolt-worktree', 'Check the flaky tests', false, undefined, true, '3'),
  ]
}
const hoverConversations = ref(hoverRows())
const hoverActive = ref<string | null>(null)

/**
 * The device-marks specimens' projects and rows: a project alone of its name, two of one name on
 * two devices (one name long), one on a device since removed and one on the Cloud, and
 * conversations on devices in each state.
 */
function markProjects(): SidebarProject[] {
  const mac = { kind: 'paired', name: 'MacBook Pro', state: 'online', mark: GALLERY_MARKS.mac } as const
  const project = (id: string, name: string, device: SidebarProjectDevice): SidebarProject => ({
    id, name, path: `/Users/alex/${name}`, savedScope: 'conversation', savedCount: 0, ...device,
  })
  return [
    project('m-chromium', 'chromium', { targetKind: 'device', device: mac }),
    project('m-jush-mac', 'jush', { targetKind: 'device', device: mac }),
    project('m-jush-mini', 'jush', { targetKind: 'device', device: { kind: 'paired', name: 'Mac mini', state: 'online', mark: GALLERY_MARKS.macMini } }),
    project('m-dotfiles-mac', 'dotfiles-and-machine-setup-scripts', { targetKind: 'device', device: { kind: 'paired', name: 'Alexs-MacBook-Pro.local', state: 'updating', mark: GALLERY_MARKS.macPro } }),
    project('m-dotfiles-build', 'dotfiles-and-machine-setup-scripts', { targetKind: 'device', device: { kind: 'paired', name: 'build-01', state: 'offline', mark: GALLERY_MARKS.ubuntu } }),
    project('m-old', 'old-experiments', { targetKind: 'device', device: { kind: 'removed' } }),
    project('m-notebooks', 'notebooks', { targetKind: 'cloud' }),
  ]
}
function markRows(): SidebarConversation[] {
  const row = (id: string, title: string, projectId: string | null, pinned: boolean, device?: SidebarConversation['device']): SidebarConversation => ({
    id, title, projectId, pinned, device, updatedAt: '2026-10-10T09:00:00Z', status: 'done', unread: null,
  })
  return [
    row('m-online', 'Profile the indexer', null, false, { kind: 'paired', name: 'MacBook Pro', state: 'online', mark: GALLERY_MARKS.mac }),
    row('m-pinned-offline', 'Release checklist', null, true, { kind: 'paired', name: 'build-01', state: 'offline', mark: GALLERY_MARKS.ubuntu }),
    row('m-removed', 'Regex for fenced code lines', null, false, { kind: 'removed' }),
    row('m-cloud', 'How does limitShift differ from shift?', null, false),
    row('m-chromium-1', 'Takeover handoff', 'm-chromium', false),
    row('m-jush-1', 'New file icons look wrong', 'm-jush-mac', false),
    row('m-jush-2', 'Build the release on the mini', 'm-jush-mini', false),
    row('m-dotfiles-1', 'zsh prompt shows the worktree branch', 'm-dotfiles-mac', false),
    row('m-dotfiles-2', 'Copy the SSH config to the build box', 'm-dotfiles-build', false),
    row('m-old-1', 'Try a hand-written parser', 'm-old', false),
    row('m-notebooks-1', 'Plot last month’s signups', 'm-notebooks', false),
  ]
}
const markProjectList = ref(markProjects())
const markConversations = ref(markRows())
const markActive = ref<string | null>(null)
const markFolded = ref<string[]>([])

function resetMarks(): void {
  markProjectList.value = markProjects()
  markConversations.value = markRows()
  markActive.value = null
}

/** Pins or unpins the rows of the marks specimens; pinned rows lead, as the product's list orders them. */
function pinMarks(ids: string[], pinned: boolean): void {
  const changed = markConversations.value.map((conversation) =>
    ids.includes(conversation.id) ? { ...conversation, pinned } : conversation)
  markConversations.value = [...changed.filter((c) => c.pinned), ...changed.filter((c) => !c.pinned)]
}

/**
 * A conversation read: its answer, its failure and its request settle to the ring, as the
 * product's read acknowledgement settles them. A request read still waits for the decision.
 */
function read(conversation: SidebarConversation): SidebarConversation {
  return { ...conversation, unread: null, needsYou: false }
}

/** A row for each state a conversation's dot shows, read and unread where it matters; a title says what happened, never whether it was read. */
function statusRows(): SidebarConversation[] {
  const row = (id: string, title: string, status: SidebarConversation['status'], unread: UnreadEnd | null, needsYou?: boolean): SidebarConversation => ({
    id, title, status, unread, needsYou, updatedAt: '2026-10-10T09:00:00Z', projectId: null, pinned: false,
  })
  return [
    row('s-running', 'Running', 'active', null),
    row('s-awaiting', 'Waiting for its command', 'awaiting_commands', null),
    row('s-done-unread', 'Answer that came while away', 'done', 'answered'),
    row('s-done-read', 'Answer read before', 'done', null),
    row('s-failed-unread', 'Failure that came while away', 'error', 'failed'),
    row('s-failed-read', 'Failure read before', 'error', null),
    row('s-other-done', 'Another conversation’s turn', 'done', null),
    row('s-other-failed', 'Answer, then others’ failure', 'error', 'answered'),
    row('s-waiting-unread', 'Request that came while away', 'done', null, true),
    row('s-waiting-read', 'Request read, still waiting', 'done', null, false),
    row('s-needs-you', 'Needs you while running', 'active', null, true),
    row('s-stopped', 'Stopped', 'aborted', null),
    row('s-idle', 'Nothing run yet', 'idle', null),
  ]
}
/**
 * The folded specimen's rows: in the projects only dotfiles' finished
 * conversation is new, so the folded label starts green, and a request comes
 * only from Ask for a Credential in a Project. Jush's conversations only run, so
 * its folded row carries no dot.
 */
function foldRows(): SidebarConversation[] {
  return demoConversations().map((conversation) => (
    conversation.projectId === null || conversation.projectId === 'p-dotfiles'
      ? conversation
      : { ...conversation, needsYou: false, unread: null }
  ))
}
/** The project conversation Ask for a Credential in a Project makes wait, which is not the open one. */
const FOLD_ASKER = 'c-thumbs'
const foldConversations = ref(foldRows())
const foldActive = ref<string | null>('c-cookie')
const foldGroups = ref<SidebarGroup[]>(['projects'])
const foldProjects = ref<string[]>(['p-dotfiles', 'p-jush'])
const foldAsking = computed(() => foldConversations.value.some((c) => c.id === FOLD_ASKER && c.needsYou))

/** Asks for a credential in a project conversation, or answers it, as a subagent's request and the user's answer would. */
function toggleFoldAsk(): void {
  foldConversations.value = foldConversations.value.map((c) => (c.id === FOLD_ASKER ? { ...c, needsYou: !foldAsking.value } : c))
}

function resetFold(): void {
  foldConversations.value = foldRows()
  foldActive.value = 'c-cookie'
  foldGroups.value = ['projects']
  foldProjects.value = ['p-dotfiles', 'p-jush']
}

/** Opening a row reads it: its dot settles, and its request still waits for the user's answer. */
function selectFold(id: string): void {
  foldActive.value = id
  foldConversations.value = foldConversations.value.map((c) => (c.id === id ? read(c) : c))
}

/** Workspaces enough for every count the switcher specimens show, each with its own name, icon and color. */
const SWITCHER_WORKSPACES: WorkspaceView[] = [
  { id: 'ws-personal', name: null, icon: 'user', color: 'blue' },
  { id: 'ws-work', name: 'Work', icon: 'briefcase', color: 'purple' },
  { id: 'ws-home', name: 'Home', icon: 'house', color: 'green' },
  { id: 'ws-side', name: 'Side Project', icon: 'code', color: 'amber' },
  { id: 'ws-launch', name: 'Launch', icon: 'rocket', color: 'red' },
  { id: 'ws-research', name: 'Research', icon: 'flask', color: 'teal' },
  { id: 'ws-reading', name: 'Reading', icon: 'book', color: 'pink' },
  { id: 'ws-design', name: 'Design', icon: 'palette', color: 'slate' },
]
/** The counts the switcher is shown at: one, two, a few, as many as fit, and more than fit. */
const SWITCHER_COUNTS = [1, 2, 3, 4, 6, 8] as const
/** Each specimen's shown workspace; the last specimen starts at its last, which scrolls it into view. */
const switcherShown = ref<Record<number, string>>(Object.fromEntries(SWITCHER_COUNTS.map((count) => [count, count === 8 ? 'ws-design' : 'ws-personal'])))
/**
 * A conversation of each workspace but the first: a request, an answer and a
 * failure unread, a model at work and a command awaited. The tiles carry the
 * dot the product's rule gives them, so the two that only run carry none.
 */
const SWITCHER_CONVERSATIONS: Readonly<Record<string, DotSource>> = {
  'ws-work': { status: 'idle', needsYou: true, unread: null },
  'ws-home': { status: 'done', unread: 'answered' },
  'ws-side': { status: 'active', unread: null },
  'ws-research': { status: 'awaiting_commands', unread: null },
  'ws-reading': { status: 'error', unread: 'failed' },
}
const SWITCHER_DOTS: Readonly<Record<string, DotSource>> = Object.fromEntries(
  Object.entries(SWITCHER_CONVERSATIONS).flatMap(([id, conversation]) => {
    const dot = groupDot([{ id, ...conversation }], null)
    return dot ? [[id, conversation]] : []
  }),
)

const statusConversations = ref(statusRows())
const statusActive = ref<string | null>(null)
/** The rows a later event lights again, and what lights: an answer, a failure or a request. */
const STATUS_EVENTS: Record<string, Partial<Pick<SidebarConversation, 'unread' | 'needsYou'>>> = {
  's-done-read': { unread: 'answered' },
  's-failed-read': { unread: 'failed' },
  's-waiting-read': { needsYou: true },
}
const statusUnread = computed(() => statusConversations.value.some((c) => c.unread || c.needsYou))
/** A later event lights a read row again, except the open one: the user reads that as it happens. */
const statusRelightable = computed(() => statusConversations.value.some((c) => c.id in STATUS_EVENTS && c.id !== statusActive.value && !c.unread && !c.needsYou))

/** Reads every row, as reading the conversations on another device of the user's would reach this one. */
function markStatusRead(): void {
  statusConversations.value = statusConversations.value.map(read)
}

/** A later answer, failure and request arrive: each read row lights again, the open row stays read. */
function newStatusEvents(): void {
  statusConversations.value = statusConversations.value.map((c) => {
    const lights = STATUS_EVENTS[c.id]
    if (!lights || c.id === statusActive.value) {
      return c
    }
    return { ...c, ...lights }
  })
}

/** Opening a row reads it, as the product acknowledges what the open conversation shows. */
function selectStatus(id: string): void {
  statusActive.value = id
  statusConversations.value = statusConversations.value.map((c) => (c.id === id ? read(c) : c))
}

function archiveStatus(ids: string[]): void {
  archiveRows(statusConversations, ids)
}

function archiveFold(ids: string[]): void {
  archiveRows(foldConversations, ids)
}

function archiveMarks(ids: string[]): void {
  archiveRows(markConversations, ids)
}

function archiveHover(ids: string[]): void {
  archiveRows(hoverConversations, ids)
}

/** Pins or unpins hover rows; pinned rows lead, as the product's list orders them. */
function pinHover(ids: string[], pinned: boolean): void {
  const changed = hoverConversations.value.map((conversation) =>
    ids.includes(conversation.id) ? { ...conversation, pinned } : conversation)
  hoverConversations.value = [...changed.filter((c) => c.pinned), ...changed.filter((c) => !c.pinned)]
}

// The open conversation is the product's ChatSession over the gallery's scripted runtime, so the header
// the sidebar's top row stands beside is the product's own; its title follows the row that is open.
const sessionFlow = useTurnFlow({ id: 'gallery-sidebar-frame', cwd: PROJECT_ROOT, blocks: transcriptDemoBlocks() })
const session = sessionFlow.state
const messageFiles = useMessageFiles()
const agentContext = useAgentContext()

const fixedConversations = computed(() => demoConversations())
const fixedProjects = computed(() => demoProjects())
const activeTitle = computed(() => {
  const listed = conversations.value.find((conversation) => conversation.id === activeId.value)
  if (listed) {
    return listed.title
  }
  // An archived conversation stays open, read-only, as the product shows it.
  const archived = archivedRows.value.find((conversation) => conversation.id === activeId.value)
  return archived ? `${archived.title} · Archived` : 'No conversation selected'
})
watchEffect(() => {
  session.title = activeTitle.value
})

const listRestore = new RestoreSweep()
const recoveredStatus = ref<ListLoad>('failed')
const recoveredConversations = ref<SidebarConversation[]>([])

function recoveredRows(): SidebarConversation[] {
  return demoConversations().filter(
    (conversation) => conversation.projectId === 'p-jush'
  ).slice(
    0,
    5
  )
}

// Open all along, as a page load opens the conversation its address names
// whether or not the list has come.
const recoveredActive = ref<string | null>(recoveredRows()[1]?.id ?? null)

function retrySidebar(): void {
  listRestore.start((phase) => {
    recoveredStatus.value = phase
    recoveredConversations.value = phase === 'ready' ? recoveredRows() : []
  })
}

function breakSidebar(): void {
  listRestore.stop()
  recoveredStatus.value = 'failed'
  recoveredConversations.value = []
}

onBeforeUnmount(() => {
  listRestore.stop()
  for (const answer of answers) {
    clearTimeout(answer)
  }
})
</script>

<template>
  <div class="flex flex-col gap-10">
    <GallerySection
      title="Sidebar"
      note="The conversation list, by project. Entries at the top, the account at the bottom. Everything here is live: select, fold a project, pin, rename. Skills, Archived and Settings open the settings dialog, where turning the Skills plugin off takes its entry away."
    >
      <div class="gallery-frame divide-y divide-line">
        <div
          v-for="[name, note] in anatomy"
          :key="name"
          class="grid gap-2 px-4 py-3 md:grid-cols-[180px_1fr]"
        >
          <div class="text-[13px] text-fg">{{ name }}</div>
          <div class="text-[13px] leading-5 text-fg-muted">{{ note }}</div>
        </div>
      </div>
    </GallerySection>

    <GallerySection
      title="Expanded"
      note="The product frame: the sidebar on the base surface, the raised session beside it, and the divider between them. Drag the divider, use the arrows on it, or double-click it to return to the default. The button at the end of the sidebar’s top row, or ⌘\, collapses the sidebar: it slides out to the left over 200 ms while the main pane widens with it, and the same button, now left of the page’s title, brings it back. Archive acts as the product does: the rows leave and the toast says so at once, and the open conversation stays open, read-only. A moment later the specimen answers as the backend would, which refuses a running conversation: its row comes back where it was, a toast says why, and the archive’s toast then counts, and its Undo brings back, only the others."
    >
      <GallerySpecimen variant="expanded · live" wide>
        <div class="mb-3 flex flex-wrap items-center gap-3">
          <Button size="sm" variant="ghost" @click="addConversations">Add 1,000 Conversations</Button>
          <span class="text-[13px] text-fg-muted">Scroll down and switch rows. Only the selection should move.</span>
        </div>
        <GalleryOverlayWell size="tall" class="w-full">
        <div class="gallery-frame flex h-[40rem] w-full overflow-hidden">
          <SidebarLayout
            v-model:width="sidebarWidth"
            v-model:collapsed="sidebarCollapsed"
            class="w-full"
            :toggle-shortcut="sidebarShortcut"
          >
          <template #sidebar>
          <AppSidebar
            v-model:collapsed-projects="collapsedProjects"
            v-model:folded-groups="foldedGroups"
            v-model:sorts="sorts"
            :account="demoAccount"
            :projects="shownProjects"
            :conversations="shownConversations"
            :active-id="activeId"
            :section-entries="sectionEntries"
            :new-shortcut="newShortcut"
            :search-shortcut="searchShortcut"
            :settings-shortcut="settingsShortcut"
            :update="{ state: 'available', version: '0.1.5500' }"
            :workspaces="galleryWorkspaces.list"
            :workspace-id="workspaceId"
            :workspace-dots="workspaceDots"
            :workspace-shortcuts="workspaceShortcuts"
            @switch-workspace="switchWorkspace"
            @create-workspace="createWorkspace"
            @move-to-workspace="moveToWorkspace"
            @search="productWould('Open the Search Window')"
            @reorder="reorder"
            @select="(id) => { glanced = null; select(id) }"
            @glance="glance"
            @create="create"
            @add-project="addProject"
            @remove-project="(id) => deleteProject('demo', id)"
            @switch-saved-scope="(id, scope, to) => (projects = savedScopeSwitched(projects, id, scope, to))"
            @rename="(id, title) => patch(id, (c) => ({ ...c, title }))"
            @pin="(ids, pinned) => patchMany(ids, (c) => ({ ...c, pinned }))"
            @archive="dropMany"
            @delete="deleteMany"
            @open-settings="openSettings"
            @hand-off="handoffOpen = true"
            @sign-out="productWould('Sign Out')"
          />
          </template>
          <!-- An action in the conversation, as the product counts one, reads what the unread entry showed. -->
          <div
            class="contents"
            @pointerdown.capture="actInConversation"
            @keydown.capture="actInConversation"
            @wheel.capture.passive="actInConversation"
          >
          <ChatSession
            :conversation="session"
            :files="messageFiles()"
            has-provider
            @rename="(title) => activeId && patch(activeId, (c) => ({ ...c, title }))"
            @abort-subagents="sessionFlow.abortSubagents"
            @abort-subagent="sessionFlow.abortSubagent"
            @abort-terminal="sessionFlow.abortTerminal"
            @edit-submission="sessionFlow.editSubmission"
            @delete-unsent="sessionFlow.deleteUnsent"
            @retry-undelivered="(id) => sessionFlow.retrySubmission(id)"
            @retry="sessionFlow.resume()"
            @recall-queued="sessionFlow.recallQueued"
            @send-queued="sessionFlow.sendQueued"
            @recall-steer="sessionFlow.recallSteer"
            @interrupt-pending-steer="sessionFlow.interruptPendingSteer"
            :pending-submissions="sessionFlow.pendingSubmissions.value"
            :removing="sessionFlow.removing.value"
            v-bind="agentContext.session"
          >
            <template #composer>
              <GalleryComposer
                :running="session.phase === 'running' || sessionFlow.startingTurn.value"
                :compacting="session.phase === 'compacting'"
                :usage="session.contextUsage ?? undefined"
                :flow="sessionFlow"
                @send="(...message) => { keepDraft(); touchActive(); sessionFlow.turn(...message) }"
                @steer="sessionFlow.steer"
                @queue="sessionFlow.queue"
                @stop="sessionFlow.stop"
                @compact="sessionFlow.compact"
              />
            </template>
          </ChatSession>
          </div>
          <template #dialogs>
            <SettingsDialog
              v-slot="{ section }"
              v-model:tab="settingsTab"
              :is-open="settingsOpen"
              :overlay-store="appOverlayStore"
              :account="demoAccount"
              :sections="settingsSections"
              @close="settingsOpen = false"
            >
              <GallerySettingsFull :tab="section ?? ''" :state="settings" />
            </SettingsDialog>
            <HandoffDialog
              :is-open="handoffOpen"
              :overlay-store="appOverlayStore"
              :host="handoff.host"
              :email="demoAccount.email"
              @close="handoffOpen = false"
            />
          </template>
          </SidebarLayout>
        </div>
        </GalleryOverlayWell>
      </GallerySpecimen>
    </GallerySection>

    <GallerySection
      title="Unread Entry"
      note="Below Archived, the unread entry, a rounded button framed as the workspace switcher is, counts the workspace’s conversations whose dot says something is new, beside the dot of the most urgent, red, then yellow, then green; with none, it counts those that run, beside the accent, which breathes while a model works; with neither it says Nothing Running, faint, and does nothing; while the list loads it shows its frame alone. It keeps its one row in every state, so the list below never moves. A click on news shows the next conversation in its order, the most urgent and then the most recent first, without reading it: the conversation keeps its dot until an action in it, a click, a key or a wheel in the conversation below its header bar, so the next click goes on to the one after it, even after the shown one is read. The entry’s own click reads nothing, and the composer does not take the focus from it. With only running conversations, a click opens the next one as its row would. In the product frame above, Unread goes through the green and red rows; click in the conversation to read the one shown. These specimens show each state; a click says what the product would show."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen v-for="specimen in UNREAD_ENTRY_SPECIMENS" :key="specimen.variant" :variant="specimen.variant">
          <div class="w-60 bg-surface-base px-2 py-2">
            <SidebarUnreadEntry
              :entry="specimen.entry"
              @next="productWould(specimen.entry.kind === 'unread' ? 'Show the Next Unread Conversation' : 'Show the Next Running Conversation')"
            />
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="Folded Groups"
      note="Conversations and Projects each fold under their label, as Finder’s sidebar sections do. Click a label, or the chevron after it, which shows while the pointer is over the label and always on a phone: it points down while the group is open and right while it is folded. A folded group shows its label alone, but keeps the open conversation under it, in Projects with its project’s row above it so its place still shows, and while a conversation the fold hides has news, the label carries the dot of the most urgent, red for a failure, then yellow for a request, then green for a finished turn not read yet, between the label and the chevron, so whatever the tab’s title counts has a dot to find; with no news it carries none, however many of them run, since a dot there says that going there is worth it; the open conversation shows its own dot. A folded project's row carries the same dot after its name, as dotfiles does once Projects is unfolded, and none while its conversations only run, as Jush. Here Projects starts folded with Cookie helper refactor open, its label green for dotfiles’ finished conversation; Ask for a Credential in a Project makes Resize the product photos for the shop wait, and the label turns yellow, until Answer the Request or until it is opened and read, which settles its dot. The product keeps the folded groups per browser, across reloads. Reset gives the specimen its rows and folds again."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen variant="projects folded · live">
          <div class="flex flex-col gap-2">
            <div class="flex gap-2">
              <Button variant="ghost" size="sm" @click="toggleFoldAsk">{{ foldAsking ? 'Answer the Request' : 'Ask for a Credential in a Project' }}</Button>
              <Button variant="ghost" size="sm" @click="resetFold">Reset</Button>
            </div>
            <div class="gallery-frame flex h-[30rem] overflow-hidden">
              <AppSidebar
                v-model:collapsed-projects="foldProjects"
                v-model:folded-groups="foldGroups"
                :new-shortcut="newShortcut"
                :search-shortcut="searchShortcut"
                :settings-shortcut="settingsShortcut"
                :account="demoAccount"
                :projects="fixedProjects"
                :conversations="foldConversations"
                :active-id="foldActive"
                @search="productWould('Open the Search Window')"
                @create="productWould('Start a New Conversation')"
                @add-project="productWould('Add a Project')"
                @remove-project="async () => { await slow(); productWould('Delete the Project') }"
                @switch-saved-scope="(id, scope, to) => savedScopeSwitched(fixedProjects, id, scope, to)"
                @open-settings="wouldOpenSettings"
                @sign-out="productWould('Sign Out')"
                @hand-off="wouldHandOff"
                @select="selectFold"
                @glance="(id) => (foldActive = id)"
                @reorder="(request) => productWould(request.kind === 'project' ? 'Move the Project' : 'Move the Conversation')"
                @rename="(id, title) => (foldConversations = foldConversations.map((c) => (c.id === id ? { ...c, title } : c)))"
                @pin="(ids, pinned) => (foldConversations = foldConversations.map((c) => (ids.includes(c.id) ? { ...c, pinned } : c)))"
                @archive="archiveFold"
                @delete="(ids) => (foldConversations = without(foldConversations, ids))"
              />
            </div>
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="Updates"
      note="For the master and admins of a server that offers updates: a green arrow at the foot, right of Settings, while the channel offers a newer release, as Chrome’s toolbar shows Update beside its menu; its tip names the release. While an update downloads and prepares it spins for every administrator. A click opens Settings › Updates, as the Expanded specimen’s does. A user never sees it."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen v-for="[variant, update] in footUpdates" :key="variant" :variant="variant">
          <div class="gallery-frame flex h-[14rem] w-[16rem] overflow-hidden">
            <AppSidebar
              :account="demoAccount"
              :projects="[]"
              :conversations="[]"
              :active-id="null"
              :update="update"
              @search="productWould('Open the Search Window')"
              @create="productWould('Start a New Conversation')"
              @add-project="productWould('Add a Project')"
              @open-settings="wouldOpenSettings"
              @sign-out="productWould('Sign Out')"
              @hand-off="wouldHandOff"
            />
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="Debug This Page"
      note="The account’s menu holds Debug This Page under Settings, which opens its dialog (Dialogs › Debug This Page). While an agent may debug the page, an amber dot stands on the avatar’s corner, over it, so the name and the buttons beside it never move as it comes and goes; pointed at, it says why. The specimen’s menu item turns debugging on and off, as starting and Stop Debugging do."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen v-for="on in [false, true]" :key="String(on)" :variant="on ? 'debugged · live' : 'not debugged · live'">
          <div class="gallery-frame flex h-[14rem] w-[16rem] overflow-hidden">
            <AppSidebar
              :account="demoAccount"
              :projects="[]"
              :conversations="[]"
              :active-id="null"
              :debugging="debugged[on ? 1 : 0]"
              @search="productWould('Open the Search Window')"
              @create="productWould('Start a New Conversation')"
              @add-project="productWould('Add a Project')"
              @open-settings="wouldOpenSettings"
              @sign-out="productWould('Sign Out')"
              @hand-off="wouldHandOff"
              @debug-page="debugged[on ? 1 : 0] = !debugged[on ? 1 : 0]"
            />
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="Row Hover"
      note="Hover a row: Archive appears at its end, to the left of the device’s mark and the alarm clock that marks the schedules that wake it, which stay. The marks and the buttons stand evenly apart. A pinned row shows Unpin before Archive, and Archive takes the pin’s place; a row that is not pinned offers Pin in its menu, as right-click shows. Archive drops the row, and the toast’s Undo brings it back; Reset gives the specimen its rows again."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen variant="pinned and not · live">
          <div class="flex flex-col gap-2">
            <div>
              <Button variant="ghost" size="sm" @click="hoverConversations = hoverRows()">Reset</Button>
            </div>
            <div class="gallery-frame flex h-[34rem] overflow-hidden">
              <AppSidebar
                :new-shortcut="newShortcut"
                :search-shortcut="searchShortcut"
                :settings-shortcut="settingsShortcut"
                :account="demoAccount"
                :projects="[]"
                :conversations="hoverConversations"
                :active-id="hoverActive"
                @search="productWould('Open the Search Window')"
                @create="productWould('Start a New Conversation')"
                @add-project="productWould('Add a Project')"
                @open-settings="wouldOpenSettings"
                @sign-out="productWould('Sign Out')"
                @hand-off="wouldHandOff"
                @select="(id) => (hoverActive = id)"
                @glance="(id) => (hoverActive = id)"
                @reorder="(request) => productWould(request.kind === 'project' ? 'Move the Project' : 'Move the Conversation')"
                @rename="(id, title) => (hoverConversations = hoverConversations.map((c) => (c.id === id ? { ...c, title } : c)))"
                @pin="pinHover"
                @archive="archiveHover"
                @delete="(ids) => (hoverConversations = without(hoverConversations, ids))"
              />
            </div>
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="Device Marks"
      note="A conversation’s row and a project’s row end in the same mark, in the same column down both groups: the device’s system’s logo with a dot for its state, green online, amber while its runner updates itself, faint offline, and a number while another of the user’s devices has the same logo (the three Macs read 1, 2 and 3); a device since removed is the plain computer without a dot. Its tip, and its accessible label, name the device and its state, MacBook Pro · Online, or say Removed device. A project’s row names its device in words only beside a project of the same name on another device (jush on MacBook Pro and Mac mini; the two dotfiles projects, whose long names are cut at their ends); chromium alone shows the mark. A project on the Cloud shows the Cloud’s icon in the same place; a conversation on the Cloud shows none. The mark rests in the same grey as the row’s buttons and stays on hover: New conversation and Archive appear to its left, and on a project the device’s name, when it shows, disappears while the pointer is over the row, giving New conversation its place; on a phone, where the button always shows, the name does not show at all. Both frames share their rows: Reset gives them back."
    >
      <div class="flex flex-col gap-2">
        <div>
          <Button variant="ghost" size="sm" @click="resetMarks">Reset</Button>
        </div>
        <div class="specimen-row specimen-row-wide items-start">
          <GallerySpecimen
            v-for="specimen in [
              { variant: '256px · live', width: SIDEBAR_WIDTH.default },
              { variant: '200px · live', width: SIDEBAR_WIDTH.min },
            ]"
            :key="specimen.variant"
            :variant="specimen.variant"
          >
            <div class="gallery-frame flex h-[46rem] overflow-hidden" :style="{ '--sidebar-width': `${specimen.width}px` }">
              <AppSidebar
                v-model:collapsed-projects="markFolded"
                :new-shortcut="newShortcut"
                :search-shortcut="searchShortcut"
                :settings-shortcut="settingsShortcut"
                :account="demoAccount"
                :projects="markProjectList"
                :conversations="markConversations"
                :active-id="markActive"
                @search="productWould('Open the Search Window')"
                @create="(projectId) => productWould(projectId ? 'Start a New Conversation in the Project' : 'Start a New Conversation')"
                @add-project="productWould('Add a Project')"
                @remove-project="(id) => deleteProject('marks', id)"
                @switch-saved-scope="(id, scope, to) => (markProjectList = savedScopeSwitched(markProjectList, id, scope, to))"
                @open-settings="wouldOpenSettings"
                @sign-out="productWould('Sign Out')"
                @hand-off="wouldHandOff"
                @select="(id) => (markActive = id)"
                @glance="(id) => (markActive = id)"
                @reorder="(request) => productWould(request.kind === 'project' ? 'Move the Project' : 'Move the Conversation')"
                @rename="(id, title) => (markConversations = markConversations.map((c) => (c.id === id ? { ...c, title } : c)))"
                @pin="pinMarks"
                @archive="archiveMarks"
                @delete="(ids) => (markConversations = without(markConversations, ids))"
              />
            </div>
          </GallerySpecimen>
        </div>
      </div>
    </GallerySection>

    <GallerySection
      title="Workspace Switcher"
      note="Under the app’s name, in the sidebar’s width. With one workspace it is the row whose menu makes another. With two and more the workspaces are segments of one track, equally wide, the shown one on a segmented control’s thumb, and a click on another switches: with two each segment has its tile and name, with three and more its tile alone; each segment’s tooltip says the name and the keys that switch to it. When the tiles do not fit, the track scrolls sideways and shows whole tiles and half of the next, its end with more past it faded, and the shown one kept in view. Another workspace’s tile carries on its corner the dot its conversations would carry folded: the most urgent news, red, yellow, then green, and with none no dot, however many of its conversations run; a tile the track hides lends its dot to that end’s corner. Left and Right, Home and End move the focus along the segments, and Return or Space switches to the focused one, as tabs that wait to be chosen do. A right-click opens the row’s own menu: every workspace with its keys and its tile’s dot, a check on the shown one, then New Workspace and Workspace Settings. Click any segment to switch in its specimen."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen v-for="count in SWITCHER_COUNTS" :key="count" :variant="count === 1 ? '1 workspace' : `${count} workspaces`">
          <div class="w-64 rounded-lg bg-surface-base px-2 py-2">
            <WorkspaceSwitcher
              :workspaces="SWITCHER_WORKSPACES.slice(0, count)"
              :current-id="switcherShown[count] ?? null"
              :dots="SWITCHER_DOTS"
              :shortcuts="workspaceShortcuts"
              @switch="(id) => (switcherShown[count] = id)"
              @create="productWould('Make a New Workspace')"
              @open-settings="productWould('Open Settings › Workspaces')"
            />
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="Status Dots"
      note="A row’s dot says what the conversation’s work is doing, in the tones its tab and an agent’s link wear: the accent breathing while a model works, all rows in one beat, and still while the conversation only waits for a command it left running, green once finished and red once failed; yellow while a request waits for the user, the same size as every other dot and with nothing around it, over every other dot. Every color but the running blue says there is something new to see: once the user reads it the row settles into the faint ring, as Mail’s unread mark does, whether it is an answer, a failure or a request; a request read but not answered still waits in its conversation, and only the dot settles. Only a turn the user asked for lights green or red: one that another conversation or a schedule started lights nothing, and an answer not yet read keeps its green when such a turn fails after it. An answer not yet read also shows in a brighter title. Open a row to read it, or use Mark Read to read every row as another device of the user’s would. What happens while the user has a row open is read as it happens, so New Events lights each read row again except the open one. A later event lights the dot again: a turn that fails after the user read the last one turns it red. A Stop is the user’s own decision, and a stopped row, like one that has run nothing yet, keeps the faint ring of a settled row. An agent’s tab and link have no read state and stay green once the agent finished. Reset gives the specimen its rows again."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen variant="every state · live">
          <div class="flex flex-col gap-2">
            <div class="flex gap-1">
              <Button variant="ghost" size="sm" :disabled="!statusUnread" @click="markStatusRead">Mark Read</Button>
              <Button variant="ghost" size="sm" :disabled="!statusRelightable" @click="newStatusEvents">New Events</Button>
              <Button variant="ghost" size="sm" @click="statusConversations = statusRows(); statusActive = null">Reset</Button>
            </div>
            <div class="gallery-frame flex h-[46rem] overflow-hidden">
              <AppSidebar
                :new-shortcut="newShortcut"
                :search-shortcut="searchShortcut"
                :settings-shortcut="settingsShortcut"
                :account="demoAccount"
                :projects="[]"
                :conversations="statusConversations"
                :active-id="statusActive"
                @search="productWould('Open the Search Window')"
                @create="productWould('Start a New Conversation')"
                @add-project="productWould('Add a Project')"
                @open-settings="wouldOpenSettings"
                @sign-out="productWould('Sign Out')"
                @hand-off="wouldHandOff"
                @select="selectStatus"
                @glance="(id) => (statusActive = id)"
                @reorder="(request) => productWould(request.kind === 'project' ? 'Move the Project' : 'Move the Conversation')"
                @rename="(id, title) => (statusConversations = statusConversations.map((c) => (c.id === id ? { ...c, title } : c)))"
                @pin="(ids, pinned) => (statusConversations = statusConversations.map((c) => (ids.includes(c.id) ? { ...c, pinned } : c)))"
                @archive="archiveStatus"
                @delete="(ids) => (statusConversations = without(statusConversations, ids))"
              />
            </div>
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="Plugin Entries"
      note="A plugin’s entry shows while the user has the plugin on: Skills on, then off. Each entry, like Archived and Settings, says what the product would open."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen
          v-for="specimen in [
            { variant: 'skills on', entries: allEntries },
            { variant: 'skills off', entries: entriesWithoutSkills },
          ]"
          :key="specimen.variant"
          :variant="specimen.variant"
        >
          <div class="gallery-frame flex h-[14rem] overflow-hidden">
            <AppSidebar
              :account="demoAccount"
              :projects="[]"
              :conversations="[]"
              :active-id="null"
              :section-entries="specimen.entries"
              :new-shortcut="newShortcut"
              :search-shortcut="searchShortcut"
              :settings-shortcut="settingsShortcut"
              @search="productWould('Open the Search Window')"
              @create="productWould('Start a New Conversation')"
              @add-project="productWould('Add a Project')"
              @open-settings="wouldOpenSettings"
              @sign-out="productWould('Sign Out')"
              @hand-off="wouldHandOff"
            />
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="States"
      note="Loading the list is a spinner, not a first run. Retry on failed sweeps the spinner, then the rows — not a first-run empty. The conversation open all along, as a page load opens the one its address names, is lit as soon as its row is listed. Break returns to failed. Empty is only after the list is ready."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen variant="loading">
          <div class="gallery-frame flex h-[28rem] overflow-hidden">
            <AppSidebar
              :new-shortcut="newShortcut"
              :search-shortcut="searchShortcut"
              :settings-shortcut="settingsShortcut"
              @search="productWould('Open the Search Window')"
              :account="demoAccount"
              :projects="fixedProjects.slice(0, 1)"
              @switch-saved-scope="(id, scope, to) => savedScopeSwitched(fixedProjects, id, scope, to)"
              :conversations="[]"
              :active-id="null"
              list-status="loading"
              @open-settings="wouldOpenSettings"
              @hand-off="wouldHandOff"
              @sign-out="productWould('Sign Out')"
            />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="failed · live">
          <!-- The stage lays children out in a row; the control and the frame stack in their own column. -->
          <div class="flex flex-col gap-2">
          <div>
            <Button
              variant="ghost"
              size="sm"
              :disabled="recoveredStatus === 'failed'"
              @click="breakSidebar"
            >Break</Button>
          </div>
          <div class="gallery-frame flex h-[28rem] overflow-hidden">
            <AppSidebar
              :new-shortcut="newShortcut"
              :search-shortcut="searchShortcut"
              :settings-shortcut="settingsShortcut"
              @search="productWould('Open the Search Window')"
              :account="demoAccount"
              :projects="fixedProjects.slice(0, 1)"
              @switch-saved-scope="(id, scope, to) => savedScopeSwitched(fixedProjects, id, scope, to)"
              :conversations="recoveredConversations"
              :active-id="recoveredActive"
              :list-status="recoveredStatus"
              @retry-list="retrySidebar"
              @open-settings="wouldOpenSettings"
              @hand-off="wouldHandOff"
              @sign-out="productWould('Sign Out')"
              @select="(id) => (recoveredActive = id)"
              @glance="(id) => (recoveredActive = id)"
              @archive="(ids) => (recoveredConversations = without(recoveredConversations, ids))"
              @delete="(ids) => (recoveredConversations = without(recoveredConversations, ids))"
            />
          </div>
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="first run">
          <div class="gallery-frame flex h-[28rem] overflow-hidden">
            <AppSidebar
              :new-shortcut="newShortcut"
              :search-shortcut="searchShortcut"
              :settings-shortcut="settingsShortcut"
              @search="productWould('Open the Search Window')"
              :account="demoAccount"
              :projects="fixedProjects.slice(0, 1)"
              @switch-saved-scope="(id, scope, to) => savedScopeSwitched(fixedProjects, id, scope, to)"
              :conversations="[]"
              :active-id="null"
              @create="(projectId) => productWould(projectId ? 'Start a New Conversation in the Project' : 'Start a New Conversation')"
              @open-settings="wouldOpenSettings"
              @hand-off="wouldHandOff"
              @sign-out="productWould('Sign Out')"
            />
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

    <GallerySection
      title="Worker Pool"
      note="A project running a pool-enabled workflow gains a pinned Worker Pool folder as its first child, folded by default. Its running dot and count reserve a fixed width so starting or finishing workers never shifts layout. Finished workers vanish immediately from the active list—staying visible only while open until navigating away—and move to the folder’s own searchable Pool History popover, excluded from Unread and Archived."
    >
      <GallerySpecimen wide variant="live · expand Worker Pool, open Pool History, right-click for pool actions">
        <GalleryPoolSidebar />
      </GallerySpecimen>
    </GallerySection>

    <GallerySection
      title="Account"
      note="The foot of the sidebar at its narrowest and at its default width. The email that stands in for a missing name fits at 256px but not at 200px, where it ends in an ellipsis beside the avatar, with Settings still at the row’s end; a longer email, as a new master account has, ends in one at 256px too. The account menu and Settings say what the product would open."
    >
      <div class="specimen-row specimen-row-wide items-start">
        <GallerySpecimen
          v-for="specimen in [
            { variant: '200px · a name', width: SIDEBAR_WIDTH.min, account: demoAccount },
            { variant: '200px · only an email', width: SIDEBAR_WIDTH.min, account: emailOnlyAccount },
            { variant: '256px · only an email', width: SIDEBAR_WIDTH.default, account: emailOnlyAccount },
            { variant: '256px · a long email', width: SIDEBAR_WIDTH.default, account: longEmailAccount },
          ]"
          :key="specimen.variant"
          :variant="specimen.variant"
        >
          <div class="gallery-frame flex h-[20rem] overflow-hidden" :style="{ '--sidebar-width': `${specimen.width}px` }">
            <AppSidebar
              :new-shortcut="newShortcut"
              :search-shortcut="searchShortcut"
              :settings-shortcut="settingsShortcut"
              @search="productWould('Open the Search Window')"
              :account="specimen.account"
              :projects="[]"
              :conversations="[]"
              :active-id="null"
              @create="productWould('Start a New Conversation')"
              @add-project="productWould('Add a Project')"
              @open-settings="wouldOpenSettings"
              @sign-out="productWould('Sign Out')"
              @hand-off="wouldHandOff"
            />
          </div>
        </GallerySpecimen>
      </div>
    </GallerySection>

  </div>
</template>
