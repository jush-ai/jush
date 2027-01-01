<script setup lang="ts">
import { keptComputed } from '../infra/keep-same'
import { t } from './locales/text'
import { t as shared } from '../locales/text'
import type { ShownError } from '../infra/errors'
import { provideEditSelection, provideFilePills, type EditSelectionHandler } from './edit-selection'
import { provideResumeAtRetry } from './resume-at-retry'
import { provideCredentialKinds, type CredentialKinds } from './credential-kinds'
import { provideMessageFiles } from '../markdown/message-files'
import type { ConversationFiles } from '../markdown/types'
import { computed, nextTick, onBeforeUnmount, ref, shallowReactive, shallowRef, toRaw, watch } from 'vue'
import { useResizeObserver } from '@vueuse/core'
import { AlarmClock, ArrowRightLeft, ChevronDown, Ellipsis, Menu as MenuLines, MessageCircleQuestionMark, Play, Search, Settings2, Share, TextCursorInput } from '@lucide/vue'
import type { InstructionEntry, Version } from '@jush-ai/protocol'
import {
  beginMessageEdit,
  offeredEditId,
  provideEditLastMessage,
  unchangedEditRequest,
  type MessageEditRequest,
  type MessageEditState,
} from './message-editing'
import { nextWaitingSend, provideSendNextWaiting, type WaitingSend } from './pending-steers'
import AgentMessageList from '@jush-ai/web-ui/agent/AgentMessageList.vue'
import type { DraftMessage, MessageFiles, ReplyCommenting } from './comments/comments'
import CountPill from './comments/CountPill.vue'
import { provideChoices, standsOnChoices, type ChoicesField, type ChoicesPlace, type ReplyChoosing } from './comments/choices'
import type { ReplyAsking } from './comments/asks'
import SideQuestionWindow from './comments/SideQuestionWindow.vue'
import SessionSurface from '@jush-ai/web-ui/agent/SessionSurface.vue'
import SessionStatus from './SessionStatus.vue'
import SessionDock from '@jush-ai/web-ui/agent/SessionDock.vue'
import SessionDockChip from '@jush-ai/web-ui/agent/SessionDockChip.vue'
import PinnedDocuments, { type PinnedDocumentView } from '@jush-ai/web-ui/agent/PinnedDocuments.vue'
import SubagentPanel from '@jush-ai/web-ui/agent/SubagentPanel.vue'
import SubagentHistoryMenu from './SubagentHistoryMenu.vue'
import CommandHistoryMenu from './CommandHistoryMenu.vue'
import TerminalPanel from '@jush-ai/web-ui/agent/TerminalPanel.vue'
import SessionWindows, { type OwnWindow } from '../windows/SessionWindows.vue'
import { useSessionStage, type SessionWork } from '../windows/session-work'
import { useAgentsWindow } from './agents-window'
import { useCommandWindows } from './command-windows'
import { questionText } from './comments/asks'
import { provideLiveCalls, type SetTerminalService } from './live-calls'
import { useCallTerminals, useDockTerminals, type TerminalRecord } from './terminals'
import { provideCommandRevealer } from './command-reports'
import { provideOriginRevealer } from './agent-receipts'
import { provideCommentRevealer, saysSomething, sentByMessages, type CommentPlace, type ShownComment } from './comments/comments'
import { provideConversationComments } from './comments/document-comments'
import { highlightFound } from '../ui/found-highlight'
import { findAgent, provideMessageAgents, type PoolAgentView } from './agent-links'
import IconButton from '@jush-ai/web-ui/ui/IconButton.vue'
import type { ChatSessionState, PendingSubmissionState } from './types'
import { rootActivity } from './agent-activity'
import type { MenuDevice } from '../targets/types'
import type { MessageForkHandler } from './message-fork'
import { useShare, type ShareService } from './sharing'
import ShareDialog from './ShareDialog.vue'
import type { UsageLimits } from './context-usage'
import type { CostShown } from './context-cost'

import Tooltip from '@jush-ai/web-ui/ui/Tooltip.vue'
import { isTextCut } from '@jush-ai/web-ui/ui/truncation'
import TitleInput from '@jush-ai/web-ui/ui/TitleInput.vue'
import { conversationTitle } from './conversation-title'
import Sheet from '../ui/Sheet.vue'
import { appOverlayStore } from '../overlay/appOverlay'
import RenameDialog from '../ui/RenameDialog.vue'
import Dropdown from '../ui/Dropdown.vue'
import Menu from '../ui/Menu.vue'
import MenuDivider from '../ui/MenuDivider.vue'
import MenuItem from '../ui/MenuItem.vue'
import MenuEntries from '../ui/MenuEntries.vue'
import Tag from '../ui/Tag.vue'
import { poolRowEntries, selectionEntries } from '../sidebar/selection-menu'
import type { SidebarPoolMember } from '../sidebar/types'
import ConversationDeleteDialog from '../sidebar/ConversationDeleteDialog.vue'
import { copyId } from '../infra/copy-id'
import StatusDot from '../ui/StatusDot.vue'
import BoardPanel from '../board/BoardPanel.vue'
import { provideMessageBoard } from '../board/board-context'
import { useBoardWindow } from '../board/board-window'
import type { BoardSort, ConversationBoard } from '../board/types'
import SchedulesButton from '../schedules/SchedulesButton.vue'
import SchedulesMenu from '../schedules/SchedulesMenu.vue'
import { t as scheduleText } from '../schedules/locales/text'
import { wakingSchedules, type ConversationSchedule } from '../schedules/types'
import { provideScheduleOpener } from './message-origins'
import { provideComposerFocus } from './composer-focus'
import { provideSuggestedReplies, type SuggestedReplies } from './suggested-replies'
import { usePhone } from '../ui/phone'
import { tabCountIcon } from '../ui/tab-count-icon'
import { useSidebarDrawer } from '../sidebar/sidebar-drawer'
import SidebarToggle from '../sidebar/SidebarToggle.vue'
import { DEVICE_STATE_LABEL, DEVICE_STATE_TONE } from '../devices/state'
import { ICON_PX, useIconPx } from '@jush-ai/web-ui/ui/icon-metrics'
import { provideLabelRoom } from '../ui/label-room'
import { continueWithOffer, endsWithErrorRecord, openProvidersOffer, sessionFailureNotice, sessionShown, behindSession, CATCH_UP_WAIT_MS, transcriptShown, turnRecovery } from './session-status'
import { getVisibleBlocks, isCompactionDivider } from './visible-blocks'
import { latestBlocks, transcriptEnd, type TranscriptReveal } from './history'
import { useTranscriptWindow, type PageReader } from './useTranscriptWindow'
import { provideBlockReader, type BlockReader } from './whole-blocks'
import type { PersistedScrollState } from '../composables/useBlockVirtualizer'
import { useHeldFor } from '../composables/useHeldFor'
import CredentialRequestCard from '../requests/CredentialRequestCard.vue'
import NotificationsCard, { type NotificationsCardView } from '../requests/NotificationsCard.vue'
import type { CredentialRequestAnswer, CredentialRequestView } from '../requests/types'

const props = withDefaults(defineProps<{
  conversation: ChatSessionState
  /** The documents the main agent pinned, which the chips row shows first. */
  pins?: readonly PinnedDocumentView[]
  hasProvider: boolean
  /**
   * Whether the page does not hold what the conversation's session says now
   * though it shows the conversation: its opening goes on, or its lane
   * reads the root's transcript again.
   */
  catchingUp?: boolean
  /** The messages sent and not yet confirmed, in the order they were sent. */
  pendingSubmissions?: readonly PendingSubmissionState[]
  /**
   * The waiting messages whose Recall or Delete is on its way, by id. Their rows are gone
   * from the press, and come back only when the removal is refused.
   */
  removing?: readonly string[]
  editVersion?: Version | null
  messageEdit?: MessageEditState | null
  /**
   * The replies the user is likely to send next, kept with the answer they
   * follow: null while none are kept, absent where the conversation offers
   * none, as with Suggested replies off.
   */
  suggestedReplies?: { blockId: string; replies: readonly string[] } | null
  /** Whether the dock and the Agents window show the model's output (Settings › Agent › Output speed). */
  outputSpeed?: boolean
  selectEdit?: EditSelectionHandler
  fork?: MessageForkHandler
  /**
   * Shares the conversation, and an answer by its footer's Share, as the share
   * dialog asks. Absent, the conversation has nothing to share yet, as one not
   * saved, and neither control is offered.
   */
  share?: ShareService
  /** Find in Conversation in the conversation's menu, which `find` asks for: the search window in the conversation. */
  searchable?: boolean
  /** The keys Find has in the keyboard settings, which Find in Conversation shows; none when it has none. */
  findShortcut?: string
  /**
   * The conversation's work: its tabs, which open in windows over and beside
   * the conversation, and their layout. Absent, as on a share, the
   * conversation has only its own windows, such as Agents.
   */
  work?: SessionWork
  /**
   * The conversation as the sidebar lists it. On a phone, its title sheet
   * offers the sidebar row's menu for it. Absent, as for a conversation not
   * saved yet or archived, the sheet offers only where it runs.
   */
  listed?: { pinned: boolean }
  /**
   * The schedules that wake the conversation, which the taskbar's Schedules
   * button lists.
   */
  schedules?: readonly ConversationSchedule[]
  /**
   * The conversation's workflow-defined task board, when enabled by the active
   * workflow or holding historical rows.
   */
  board?: ConversationBoard | null
  /**
   * True when this conversation's project runs in project Worker Pool mode:
   * only a private team needs an Agents window alongside Worker Pool.
   */
  poolMode?: boolean
  /**
   * Pool membership when this conversation is itself a Worker Pool member;
   * absent for ordinary conversations.
   */
  poolMember?: SidebarPoolMember | null
  /**
   * The project's pool workers that Board cells and `agent:` links find in pool
   * mode. Each link and cell names its worker as it renders
   * (`findPoolWorker`), so one that is not among them yet can be added.
   */
  poolAgents?: readonly PoolAgentView[]
  /** A Board cell can name a conversation that has since left the team. */
  linkedTitle?: (id: string) => string | null | undefined
  /**
   * The commands the conversation's calls left running that ended, as the
   * conversation lists them (`endedTerminal`), with their output once read,
   * which the Running and Services windows list under Completed.
   */
  endedTerminals?: readonly TerminalRecord[]
  /**
   * The conversation's device files its messages name; absent, their paths stay
   * text.
   */
  files?: ConversationFiles
  /**
   * The conversation's current primary device, live over its state updates. The
   * dock's Resume continues an unfinished turn there, so it waits while that
   * device is an offline device. Absent, Resume waits for nothing.
   */
  primaryDevice?: MenuDevice | null
  /**
   * The conversation's credential requests, oldest first: the card above the
   * composer shows the first, and says which one of how many it is while
   * several wait.
   */
  credentialRequests?: readonly CredentialRequestView[]
  /** An answer to a credential request is on its way. */
  answeringRequest?: boolean
  /**
   * The card that asks the user to turn notifications on, which shows above
   * the composer once no request waits; absent while the conversation does
   * not show it.
   */
  notificationsCard?: NotificationsCardView | null
  /**
   * What the backend refused the last credential answer for, shown under the
   * card's form.
   */
  requestError?: ShownError | null
  /**
   * A block to bring into view and mark for a moment, as a search result opened
   * at it or a report's title asks. The block is in the list, or in the
   * Agents window, which then shows that subagent.
   */
  reveal?: TranscriptReveal | null
  /**
   * Finds the call that started a command a report names, when the window shown
   * does not hold it. The host reads where the call lies and sets `reveal`.
   * Absent, such a title is no link.
   */
  revealCommand?: (commandId: string) => void
  /** Absent when this conversation cannot change a running command's kind. */
  setTerminalService?: SetTerminalService
  /**
   * Reads a block whole for a row the page holds light; absent, no row is
   * light.
   */
  readBlock?: BlockReader
  readAround?: PageReader
  /**
   * Reads the latest page of a subagent's transcript that the session does not
   * send (`subagentsStreamed`), for its work. The window shows it loading
   * meanwhile, and a failure with Retry. Absent, the window reads nothing.
   */
  readSubagentLatest?: (id: string) => Promise<void>
  /**
   * Whether the page has, or is opening, a session whose lane follows the
   * children the window shows and those read ahead, so that the window reads
   * none itself.
   */
  subagentsStreamed?: boolean
  /** Whether the child's copy is still catching up with its session. */
  subagentCatchingUp?: (id: string) => boolean
  /**
   * The usage limits of the account a provider entry runs on, which a child's
   * context card in the Agents window shows. Absent, it shows none.
   */
  usageLimits?: (providerId: string, account: string | null) => UsageLimits | null
  /**
   * The own cost of a child the Agents window shows, which its context card
   * shows. Absent, it shows none.
   */
  subagentCost?: (id: string) => CostShown | null
  /**
   * What each provider entry holds, which a failure's record names, as *The
   * provider refused the API key*. Absent, records read their code's words.
   */
  credentialKinds?: CredentialKinds
  /**
   * The user's preference to resume a turn by itself at the time its failure
   * names, which such a failure's record offers. Absent, it offers none.
   */
  resumeAtRetry?: boolean
  /**
   * The comments waiting in the draft and what to do with them, which the
   * replies and the documents the windows preview take. Absent, they take
   * none.
   */
  commenting?: ReplyCommenting
  /** What answering the replies' questions with choices does; absent with `commenting`. */
  choosing?: ReplyChoosing
  /**
   * The conversation's side questions and what to do with them, which the
   * replies take. The full conversation of a question opens in the subagent
   * window. Absent, the replies take none.
   */
  asking?: ReplyAsking
  /**
   * Whether calls and folded runs show the files they changed as pills. The
   * product shows none for a conversation outside a project
   * (`crates/agent-store/src/changes.rs`). Absent, they show.
   */
  filePills?: boolean
}>(), {
  resumeAtRetry: undefined,
  filePills: true,
  outputSpeed: true,
})
// A schedule's name above a message in the transcript opens the Schedules menu.
const schedulesOpen = ref(false)
/** How many schedules wake the conversation, which the window list's Schedules row counts as the button does. */
const schedulesWaking = computed(() => wakingSchedules(props.schedules ?? [], props.conversation.archived))
provideScheduleOpener((id) => (props.schedules?.some((schedule) => schedule.id === id)
  ? () => { schedulesOpen.value = true }
  : undefined))
// With no schedule left the chip goes, and its menu does not come back open
// with the next one.
watch(() => props.schedules?.length ?? 0, (count) => {
  if (count === 0) {
    schedulesOpen.value = false
  }
})

const sharing = useShare(() => props.share)
// The functions the lists below take are made once, so a list is not drawn
// again for a new one each time the session is.
function shareAnswer(blockId: string): void {
  void sharing.start({ kind: 'answer', blockId })
}
function shareReplyBlock(tag: string, id: string, title: string): void {
  void sharing.start({ kind: 'reply_block', tag, id, title })
}
function shownOutput() {
  return transcriptShown(props.conversation.load) ? props.conversation.requestOutputs[props.conversation.id] ?? null : null
}
function agentOutput(id: string) {
  return props.conversation.requestOutputs[id] ?? null
}
const shareConversation = { kind: 'conversation' } as const

const emit = defineEmits<{
  /** Unpin a pinned document, by its id. */
  unpin: [id: number]
  /** Find in Conversation: the search window, searching the conversation. */
  find: []
  /** Turn a schedule that wakes the conversation off, or with `false` on, from the Schedules menu. */
  pauseSchedule: [id: string, paused: boolean]
  /** Delete a schedule that wakes the conversation, from the Schedules menu. */
  deleteSchedule: [id: string]
  /** The user sorted the task board, in its window or in a reply; null for the order its rows were added. */
  sortBoard: [sort: BoardSort | null]
  /**
   * A failure's record turned the preference to resume at its time on or off.
   */
  'update:resumeAtRetry': [on: boolean]
  rename: [title: string]
  /**
   * The row menu's commands, from the phone's title sheet; Delete once the user
   * confirmed it.
   */
  pin: [pinned: boolean]
  archive: []
  delete: []
  retry: []
  /**
   * The failed turn's usage limit offered another account of its entry, without
   * rotation. The host makes it active, then resumes
   * (`crates/provider-registry/src/rotation.rs`).
   */
  continueWith: [providerId: string, credentialId: string]
  /**
   * Open Settings › Providers, where an account the vendor signed out is signed
   * in again.
   */
  openProviders: []
  retryLoad: []
  /**
   * The alert of the message `id`, which was not delivered: it goes again as
   * a new message at the end.
   */
  retryUndelivered: [id: string]
  /**
   * Edit on the message `id`, whose delivery failed: it goes back into the
   * composer.
   */
  editSubmission: [id: string]
  /**
   * Delete on the message `id`, which the agent has not read: not
   * delivered, on its way, a steer or a queued one. It goes at once.
   */
  deleteUnsent: [id: string]
  abortSubagents: []
  abortSubagent: [id: string, round: number]
  /** Stop a running pool worker from an `agent:` link or Board cell in pool mode. */
  abortPoolWorker: [conversationId: string, round: number]
  /** An `agent:` link or a Board cell names pool worker `number`, as it renders. */
  findPoolWorker: [number: number]
  abortTerminal: [id: string]
  /** Read the output of the ended command `id`, which a window shows. */
  readOutput: [id: string]
  recallQueued: [id: string]
  sendQueued: [id: string]
  recallSteer: [id: string]
  interruptPendingSteer: [id: string]
  'update:messageEdit': [state: MessageEditState | null]
  /** A suggested reply's words, sent as a new message on their own. */
  sendSuggestion: [text: string]
  /** A suggested reply's words went into the composer to edit. */
  editSuggestion: [text: string]
  /**
   * Regenerate: the edit of the last message with its content unchanged. The
   * host sends it at once through `regenerateMessage`.
   */
  regenerate: [request: MessageEditRequest]
  /** Show the `to`th version at the place of the block `blockId`. */
  switchVersion: [blockId: string, to: number]
  saveScroll: [id: string, state: PersistedScrollState]
  answerCredentialRequest: [id: string, answer: CredentialRequestAnswer]
  turnOnNotifications: []
  dismissNotificationsCard: []
  /** The block `reveal` names is in view or could not be read. */
  revealed: []
  /**
   * Bring this block into view and mark it, as a receipt's name asks. The host
   * reads the window around it and sets `reveal`.
   */
  reveal: [at: TranscriptReveal]
  /**
   * Show another conversation of the user, at the block of the agent `node`
   * names (null for its main agent), as the name of a message from there asks.
   */
  openConversation: [at: { conversationId: string; node: string | null; blockId: string | null }]
  /**
   * The reader nears the start of the window shown, which does not reach the
   * transcript's.
   */
  readBefore: []
  /**
   * The reader nears the end of the window shown, which does not reach the
   * transcript's.
   */
  readAfter: []
  /**
   * Show the latest window, as the scroll-to-bottom button asks while another
   * is shown.
   */
  showLatest: []
  /**
   * Read the page of a subagent's transcript before the window its work shows.
   */
  readSubagent: [id: string]
  /**
   * Read the page of a subagent's transcript after the window its work
   * shows, which does not reach the transcript's end.
   */
  readSubagentAfter: [id: string]
  /**
   * The block in view of the agent `node`'s transcript, the root's for null,
   * or null for its latest: what of it the page holds follows it.
   */
  shown: [node: string | null, blockId: string | null, within: number]
  /**
   * The child the Agents window shows, at first and whenever it changes; null
   * while the window is closed or shows none.
   */
  showSubagent: [id: string | null]
  /**
   * Compact in a child's context card, in the Agents window: that child's
   * context.
   */
  compactSubagent: [id: string]
  /**
   * A child's context card asks for the usage limits of the account it runs on,
   * `account` of its entry `providerId`, again.
   */
  refreshLimits: [providerId: string, account: string | null]
  /** An instruction in a child's context card opens where it is written. */
  openInstruction: [entry: InstructionEntry]
}>()
provideEditSelection(() => props.selectEdit)
provideFilePills(() => props.filePills)
provideResumeAtRetry(() => props.resumeAtRetry === undefined
  ? undefined
  : { on: props.resumeAtRetry, set: (on) => emit('update:resumeAtRetry', on) })
provideBlockReader(() => props.readBlock)
provideCredentialKinds(() => props.credentialKinds)
// A running call shows its command's output under it. Once the call returned, a
// command that still runs is the dock's.
const commandOf = useCallTerminals(() => props.conversation.terminals)
provideLiveCalls((toolUseId) => commandOf(undefined, toolUseId), () => props.setTerminalService)
// A report's title whose call the window shown does not hold asks the host
// where it lies.
provideCommandRevealer((commandId) => {
  const find = props.revealCommand
  return find && (() => {
    find(commandId)
  })
})
const terminals = useDockTerminals(() => props.conversation, () => props.endedTerminals ?? [])
const { shown, shownEdges, openingPage, reveal: rootReveal } = useTranscriptWindow(props, {
  agent: () => props.conversation,
  node: () => null,
  ready: () => transcriptShown(props.conversation.load),
  scroll: () => props.conversation.scroll,
  show: (block) => emit('shown', null, block, 0),
  revealed: () => emit('revealed'),
})
const shownLatest = computed(() => shownEdges.value.atEnd)

/**
 * The side question whose whole conversation the subagent window shows; ↗ on
 * its card opens it.
 */
const fullAsk = ref<string | null>(null)
const fullQuestion = computed(() => props.asking?.questions.find((question) => question.id === fullAsk.value) ?? null)
const shownAsking = computed<ReplyAsking | undefined>(() => props.asking && {
  ...props.asking,
  openFull: (id: string) => {
    fullAsk.value = id
  },
})
/** What the root does now, as the conversation holds it. */
const activity = keptComputed(() => rootActivity(props.conversation))

/**
 * The blocks at the transcript's end, which a turn, its recovery and the
 * message offered to edit read, as plain data.
 *
 * A block that changes is replaced, never changed in place, so the window's new
 * list is the change to follow. Reading every block through its proxy at each
 * streamed piece would track every field of a long transcript.
 */
const latest = computed(() => toRaw(latestBlocks(props.conversation.history)).map(toRaw))
/** The blocks at the transcript's end the reader sees. */
const latestVisible = computed(() => getVisibleBlocks(latest.value))
// Relative paths resolve against the directory the conversation works in.
provideMessageFiles(() => props.files && {
  ...props.files,
  cwd: props.conversation.cwd,
  ...(props.share ? { shareReplyBlock } : {}),
})
const surface = ref<{ dockHeight: number; dockFootprint: number }>()
// The title shows whole while the header holds it. A longer one is cut first,
// down to this width, while the controls beside it keep their labels; below
// it, the controls give up their labels before the title is cut further.
const TITLE_KEPT_PX = 260
/** The Rename button beside the title, and the gap before it. */
const TITLE_ACTION_PX = 28 + 4
const renaming = ref(false)
/**
 * The rename field's width: the room the title and its Rename button took, so
 * the controls past them stay put, or the title's kept width when that is
 * wider, which may take a label beside it.
 */
const renameWidth = ref(TITLE_KEPT_PX)

// A phone shows one top bar (`SidebarLayout`), with three controls:
//
// - The sidebar's button, drawn as the three lines of a phone app's
//   conversation list.
// - The title, which opens the title sheet with what the desktop's header shows
//   beside the title.
// - The work's button, drawn as the work's tabs are counted on a phone
//   browser's tab button.
const phone = usePhone()
const drawer = useSidebarDrawer()
const titleSheetOpen = ref(false)
/**
 * The Tabs button's icon: the windows' tabs as a phone browser draws its tab
 * button.
 */
const tabsIcon = computed(() => tabCountIcon(props.work?.tabsState.tabs.length ?? 0))
/** Where the title sheet shows the conversation's place, while it is open. */
const placeTarget = ref<HTMLElement | null>(null)
/** The primary device's state on the title, while it is not ready to run. */
const deviceNotReady = computed(() => {
  const device = props.primaryDevice
  return device && device.state !== 'online' ? device : null
})
/**
 * On a phone, a rename asks in a dialog, as a phone's own apps do. The bar has
 * no room for the field.
 */
const renameAsked = computed(() => renaming.value && phone.value)

/** Closes the title sheet, then does what its item chose. */
function fromTitleSheet(then: () => void): void {
  titleSheetOpen.value = false
  then()
}
/** Delete… from the title sheet asks first, as the sidebar's does. */
const deleteAsked = ref(false)

/**
 * The conversation's commands in the title sheet: the sidebar row's, but Open,
 * since it is the one shown.
 */
function titleSheetEntries(listed: { pinned: boolean }) {
  if (props.poolMember) {
    const { round } = props.poolMember
    return poolRowEntries(
      { id: props.conversation.id, round, running: props.conversation.phase === 'running' },
      {
        open: () => undefined,
        stop: (id, observed) => fromTitleSheet(() => emit('abortPoolWorker', id, observed)),
        copyId: () => fromTitleSheet(() => void copyId(props.conversation.id)),
        delete: () => fromTitleSheet(() => (deleteAsked.value = true)),
      },
      true,
    )
  }
  return selectionEntries([{ id: props.conversation.id, pinned: listed.pinned }], {
    open: () => undefined,
    rename: () => fromTitleSheet(() => (renaming.value = true)),
    copyId: () => fromTitleSheet(() => void copyId(props.conversation.id)),
    pin: (_ids, pinned) => fromTitleSheet(() => emit('pin', pinned)),
    archive: () => fromTitleSheet(() => emit('archive')),
    delete: () => fromTitleSheet(() => (deleteAsked.value = true)),
  }, true)
}

/**
 * The page has been behind the conversation's session for `CATCH_UP_WAIT_MS`:
 * its lane is not open, or the root's transcript is read again. A spinner
 * over the transcript's end, where what it waits for will appear, says so.
 */
const behind = useHeldFor(
  () => !props.conversation.archived && behindSession(props.conversation.load, props.catchingUp),
  CATCH_UP_WAIT_MS,
)
const iconPx = useIconPx()

/** The Rename button, or a double-click on the title, names it in place. */
function beginRename(): void {
  if (!props.conversation.archived) {
    renameWidth.value = Math.max(TITLE_KEPT_PX, (title.value?.offsetWidth ?? 0) + TITLE_ACTION_PX)
    renaming.value = true
  }
}
const titleCell = ref<HTMLElement | null>(null)
const title = ref<HTMLElement | null>(null)
/**
 * The title cell's width, unknown until it is first laid out.
 *
 * Until then its room is unknown, and every label shows. Taken for zero wide,
 * the cell would hide the labels beside it and bring them back within its first
 * measurement, resizing itself inside its own ResizeObserver callback.
 */
/** The title the session shows, the placeholder's in the reader's language. */
const shownTitle = computed(() => conversationTitle(props.conversation.title))
const titleCellWidth = ref<number>()
useResizeObserver(titleCell, ([entry]) => {
  titleCellWidth.value = entry?.contentRect.width
})
const titleRoom = ref<number>()
watch(
  [titleCellWidth, shownTitle, title, renaming],
  () => {
    if (titleCellWidth.value === undefined) {
      return
    }
    // The input a rename swaps in leaves no button beside it.
    const need = title.value
      ? Math.min(title.value.scrollWidth, TITLE_KEPT_PX) + TITLE_ACTION_PX
      : renameWidth.value
    titleRoom.value = titleCellWidth.value - need
  },
  { flush: 'post' },
)
provideLabelRoom(() => titleRoom.value)
// The dock, its cards, chips and composer, shows with the transcript, never
// over the loading pane: what it shows arrives by different reads, such as
// the schedules with the metadata, which answers before the transcript, and
// one that came first would stand alone under Loading, then move up when the
// composer comes.
const dockShown = computed(() => props.conversation.archived || transcriptShown(props.conversation.load))
// Recovery of an unfinished turn needs:
//
// - a provider
// - a conversation that is neither archived nor being edited
// - a session that has told its turn
//
// A message the user sent and still on its way is the other way forward. One
// not delivered is not: its own alert sends it again.
const canRecover = computed(
  () =>
    props.hasProvider &&
    !props.messageEdit &&
    !props.pendingSubmissions?.some((submission) => submission.error === null && !submission.delivered) &&
    !props.conversation.archived &&
    sessionShown(props.conversation.load),
)
// A session-level failure is told once, in the transcript flow. It is never
// told:
//
// - beside the status pane that already replaced the transcript
// - under an error record that already says it, even when receipts arrived
//   behind the record
const failureNotice = computed(() => {
  const visible = latestVisible.value
  return sessionFailureNotice(
    props.conversation.load,
    props.conversation.lastError,
    visible.length > 0,
    endsWithErrorRecord(visible),
  )
})
// One control in the dock: Resume after an error, Continue after the user's
// Stop. None while Jush resumes the turn by itself.
const recovery = computed(() =>
  canRecover.value && !props.conversation.resuming
    ? turnRecovery(props.conversation.phase, latestVisible.value)
    : null,
)
function recover(): void {
  emit('retry')
}
/**
 * The account that a usage limit of an entry without rotation offers to go on
 * with, beside Resume. It is the account Smart rotation would take, as the failure's
 * facts name it. None for any other failure.
 */
const continueWith = computed(() =>
  canRecover.value
    ? continueWithOffer(props.conversation.phase, latestVisible.value, props.conversation.failures)
    : null,
)
/** Whether the turn ended for what only Settings › Providers mends, which the dock answers with Open Providers. */
const opensProviders = computed(() =>
  canRecover.value && openProvidersOffer(props.conversation.phase, latestVisible.value, props.conversation.failures),
)
const canEdit = computed(() => !!props.editVersion && !props.messageEdit
  && !props.pendingSubmissions?.length
  && !props.conversation.archived
  && !props.conversation.subagents.some((agent) => agent.phase === 'running'))

/**
 * The message the page offers to edit, and to regenerate the answer of; null
 * for none.
 */
const offeredId = computed(() => canEdit.value
  ? offeredEditId({ ...props.conversation, blocks: latest.value })
  : null)

/** The offered message's block, with the version an edit of it is taken at. */
function offered(id: string) {
  const block = latest.value.find((item) => item.id === id)
  return block && props.editVersion && id === offeredId.value
    ? { block, version: props.editVersion }
    : null
}

function editUser(id: string): void {
  const target = offered(id)
  if (target) {
    emit('update:messageEdit', beginMessageEdit(target.block, target.version))
  }
}

function regenerate(id: string): void {
  const target = offered(id)
  if (target) {
    emit('regenerate', unchangedEditRequest(target.block, target.version))
  }
}

// What the transcript leaves to the composer, as a comment's sending, puts the focus there.
const composerFocus = provideComposerFocus()
/**
 * The suggested replies under the last answer, while the conversation rests
 * after it, a compaction while idle and its divider included: those kept for
 * it, or none known yet, so the row stands with the footer before the page
 * learns of them, as a copy shown before its session connects has none of
 * the suggestions written after it. An open edit hides the pills and keeps
 * the row; a message on its way, an error or a Stop ends the answer's turn
 * otherwise, and the row goes.
 */
const suggested = computed<SuggestedReplies | null>(() => {
  const kept = props.suggestedReplies
  const last = getVisibleBlocks(latest.value).findLast((block) => !isCompactionDivider(block))
  const resting = props.conversation.phase === 'idle' || props.conversation.phase === 'compacting_idle'
  if (kept === undefined || !resting || props.conversation.archived
    || (props.pendingSubmissions?.length ?? 0) > 0 || last?.type !== 'text') {
    return null
  }
  const replies = kept && kept.blockId === last.id ? kept.replies : null
  return { blockId: last.id, replies: props.messageEdit ? [] : replies }
})
provideSuggestedReplies({
  current: () => suggested.value,
  send: (text) => emit('sendSuggestion', text),
  edit: (text) => {
    composerFocus.focus(text)
    emit('editSuggestion', text)
  },
})
// Up Arrow in an empty composer opens the editor on the offered message.
provideEditLastMessage(() => {
  const id = offeredId.value
  // Only the message's own Edit opens the editor while its turn runs.
  return id === null || props.conversation.phase !== 'idle' ? undefined : () => editUser(id)
})
const list = ref<{
  savePlace: () => void
  isAtBottom: boolean
  scrollToBottom: () => void
  revealComment: (comment: { id: string; blockId: string; block?: { tag: string; id: string }; choices?: number }) => boolean
  waiting: readonly WaitingSend[]
}>()
defineExpose({ savePlace: () => list.value?.savePlace() })
// Return in an empty composer sends the next waiting message, as its Send does.
provideSendNextWaiting(() => {
  const next = nextWaitingSend(list.value?.waiting ?? [])
  if (next === undefined) {
    return undefined
  }
  return next.as === 'steer'
    ? () => emit('interruptPendingSteer', next.id)
    : () => emit('sendQueued', next.id)
})
/** The comments and the answers the conversation's messages sent. */
const sent = keptComputed<ShownComment[]>(() => sentByMessages({
  blocks: props.conversation.history.windows.flatMap((window) => window.blocks),
  edited: props.commenting?.edited ?? null,
  waiting: [
    ...props.conversation.pendingSteers,
    ...props.conversation.queue,
    ...(props.conversation.starting ? [props.conversation.starting] : []),
  ],
  submitting: props.pendingSubmissions ?? [],
}))
/** Those the replies mark dimmer; none while the page takes no comments. */
const sentComments = keptComputed<ShownComment[]>(() => (props.commenting ? sent.value : []))
/**
 * The questions' open fields, by place, each with the files of its
 * conversation, which outlives a switch to another.
 */
const choicesFields = shallowReactive(new Map<string, { field: ChoicesField; files: MessageFiles }>())
/** A question of this conversation; a fork's blocks have the ids of the original's. */
const choicesKeyOf = ({ blockId, number }: ChoicesPlace): string => `${props.conversation.id}:${blockId}:${number}`
/** Opens a question's field and holds the files it has of its own, or closes it. */
function showChoicesField(place: ChoicesPlace, field: ChoicesField | null): void {
  const key = choicesKeyOf(place)
  const files = choicesFields.get(key)?.files ?? props.commenting?.files
  if (!files)
    return
  if (field)
    choicesFields.set(key, { field, files })
  else if (!choicesFields.delete(key))
    return
  files.hold(`choices:${key}`, field && field.left.fileIds)
}
/** What a question's open field holds: its answer's words, or without one, those it was left with. */
function choicesWriting(place: ChoicesPlace): DraftMessage | null {
  const open = choicesFields.get(choicesKeyOf(place))
  return open ? waitingAnswer(place)?.content ?? open.field.left : null
}
/** Whether the user still writes the question's answer. */
function choicesUnfinished(place: ChoicesPlace): boolean {
  const written = choicesWriting(place)
  return written !== null && saysSomething(written)
    && (choicesFields.get(choicesKeyOf(place))!.field.sends || !waitingAnswer(place))
}
onBeforeUnmount(() => {
  for (const [key, { files }] of choicesFields)
    files.hold(`choices:${key}`, null)
})
const waitingAnswer = (place: ChoicesPlace) => props.commenting?.waiting.find(({ on }) => standsOnChoices(on, place))
provideChoices({
  state: (place) => {
    const answered = sent.value.find(({ on }) => standsOnChoices(on, place))
    if (answered)
      return { phase: 'sent', ignored: false, answer: answered, content: null }
    const asked = props.commenting && props.choosing?.unanswered.find((each) => each.blockId === place.blockId && each.number === place.number)
    if (!asked)
      return { phase: 'locked', ignored: false, answer: null, content: null }
    const waiting = waitingAnswer(place)
    if (!waiting)
      return { phase: 'open', ignored: asked.ignored, answer: null, content: null }
    const { content, ...answer } = waiting
    return {
      phase: 'open',
      ignored: asked.ignored,
      answer: { ...answer, markdown: content.text, attachments: props.commenting!.files.capsules(content.fileIds) },
      content,
    }
  },
  files: () => props.commenting?.files ?? null,
  answer: ({ blockId, number }, asked, answer, sends) => {
    const place = { blockId, number }
    const unfinished = props.choosing?.unanswered.some((each) =>
      choicesKeyOf(each) !== choicesKeyOf(place) && choicesUnfinished(each)) ?? false
    const open = choicesFields.get(choicesKeyOf(place))
    props.choosing?.answer({
      id: waitingAnswer(place)?.id ?? crypto.randomUUID(),
      on: { kind: 'choices', ...place },
      ...asked,
      ...answer,
    }, !sends || unfinished)
    // The answer has the words now, and holds their files.
    if (open)
      showChoicesField(place, { ...open.field, left: { text: '', fileIds: [] } })
  },
  takeBack: (place, field) => {
    // Shown first, as the answer's files go with it unless something holds them.
    showChoicesField(place, field)
    const waiting = waitingAnswer(place)
    if (waiting)
      props.commenting?.remove(waiting.id)
  },
  ignore: (place) => {
    showChoicesField(place, null)
    props.choosing?.ignore(place)
  },
  writing: choicesWriting,
  showField: showChoicesField,
})
/** The comment on a document the pill last asked to show (`ConversationComments.revealing`). */
const revealingComment = shallowRef<{ comment: CommentPlace } | null>(null)
// The documents the windows preview take comments as the replies do.
provideConversationComments(() => props.commenting
  ? { commenting: props.commenting, device: props.files?.device ?? null, revealing: revealingComment.value }
  : null)

const session = ref<HTMLElement | null>(null)
let revealingDocument: AbortController | null = null
/**
 * Opens the document `comment` stands on in the windows, as its link or card
 * opens it, in Preview, then brings its box into view and marks it once the
 * document's preview draws it. An attachment the page has not read yet opens
 * nothing, and a tab already showing it still shows its box.
 */
async function revealOnDocument(comment: CommentPlace): Promise<void> {
  const { on } = comment
  const files = props.files
  if (on.kind === 'reply' || on.kind === 'reply_block' || on.kind === 'choices' || !files)
    return
  if (on.kind === 'file') {
    files.open?.({ path: on.path, line: null, ...(on.device === files.device ? {} : { device: on.device }) })
  } else {
    const lookup = files.attachment?.(on.id)
    if (lookup?.state === 'found')
      files.openAttachment?.(on.id, lookup.attachment)
  }
  revealingComment.value = { comment }
  revealingDocument?.abort()
  const revealing = new AbortController()
  revealingDocument = revealing
  // The window shows the document after the render its opening asks for.
  await nextTick()
  if (session.value && !revealing.signal.aborted)
    highlightFound(session.value, `[data-comment-id="${CSS.escape(comment.id)}"]`, revealing.signal)
}
onBeforeUnmount(() => revealingDocument?.abort())

// The comments pill shows each comment's box in turn. A box on a block the
// list does not hold waits for the host to read the window around it; one on
// a document opens it.
provideCommentRevealer((comment) => {
  const { on } = comment
  if (on.kind === 'reply' || on.kind === 'reply_block' || on.kind === 'choices') {
    const block = on.kind === 'reply_block' ? { tag: on.tag, id: on.id } : undefined
    if (!list.value?.revealComment({ id: comment.id, blockId: on.blockId, block, choices: on.kind === 'choices' ? on.number : undefined }))
      emit('reveal', { node: null, blockId: on.blockId })
    return
  }
  void revealOnDocument(comment)
})
// Only the latest window shows a message on its way. From an earlier
// page the list cannot see the send to follow it, so go there first.
watch([() => props.conversation.id, () => props.pendingSubmissions], ([id, now], [was, before]) => {
  if (id !== was || (shownLatest.value && !openingPage.value))
    return
  if (now?.some((send) => send.error === null && !send.delivered && !before?.some((old) => old.id === send.id)))
    scrollToBottom()
})

/** Goes to the latest window when another is shown, then to its end. */
function scrollToBottom(): void {
  if (props.reveal?.node === null)
    emit('revealed')
  if (!shownLatest.value || openingPage.value) {
    openingPage.value = null
    emit('showLatest')
    void nextTick(() => list.value?.scrollToBottom())
    return
  }
  list.value?.scrollToBottom()
}
/**
 * The children the Agents window and `agent:` links show: those started on the
 * current path. A child of another version of a message stays stored and comes
 * back with its version.
 */
const shownAgents = keptComputed(() => props.conversation.subagents.filter((agent) => agent.onPath))

// ---- windows ----------------------------------------------------------------

/** The conversation's windows, from the layout it keeps; a phone keeps none. */
const stage = useSessionStage(() => props.conversation.id, () => props.work, () => !phone.value)
const windowsArea = ref<InstanceType<typeof SessionWindows> | null>(null)
/** On a phone, the list of windows the top bar's Tabs button opens. */
const windowListOpen = ref(false)
const agentsWindow = useAgentsWindow(() => shownAgents.value, {
  stop: (id, round) => emit('abortSubagent', id, round),
  stopAll: () => emit('abortSubagents'),
}, () => props.conversation, () => props.conversation.load === 'ready' && !props.catchingUp)
/** The child the Agents window shows; none shows it empty. */
const activeSubagentId = agentsWindow.activeId
const commandWindows = useCommandWindows(() => terminals.value, (id) => emit('abortTerminal', id), () => props.work?.devices ?? [], {
  setService: () => props.setTerminalService,
  focused: (id) => stage.value.state.focused === id && windowShown(id),
  show: (id) => windowsArea.value?.show(id),
  remove: (id) => stage.value.remove(id),
})
const boardWindow = useBoardWindow(() => props.board)
provideMessageBoard(() => ({
  board: props.board ?? null,
  sort: (sort) => emit('sortBoard', sort),
  open: props.board ? () => windowsArea.value?.show('board') : undefined,
}))
// Another conversation's windows show their own tabs.
watch(() => props.conversation.id, () => {
  commandWindows.active.value = { command: null, service: null }
  fullAsk.value = null
})

/** Whether the window `id` is on screen. */
function windowShown(id: string): boolean {
  const placed = stage.value.find(id)
  return placed !== undefined && placed.placement !== 'minimized'
}
const hasAgentsWindow = computed(() => !props.poolMode || shownAgents.value.length > 0)
const agentsOpen = computed(() => windowShown('agents'))

/** Shows the Agents window on the child `id`. */
function showAgent(id: string | null): void {
  activeSubagentId.value = id
  windowsArea.value?.show('agents')
}

const ownWindows = computed<OwnWindow[]>(() => {
  const windows: OwnWindow[] = [
    ...(hasAgentsWindow.value ? [agentsWindow.window.value] : []),
    ...commandWindows.windows.value,
  ]
  const board = boardWindow.value
  if (board) {
    windows.push(board)
  }
  const question = fullQuestion.value
  if (question) {
    windows.push({
      id: 'question',
      icon: MessageCircleQuestionMark,
      name: question.title ?? questionText(question),
      tabs: [{ id: question.id, title: question.title ?? questionText(question), closable: false }],
      current: question.id,
      single: true,
      select: () => {},
      closed: () => {
        fullAsk.value = null
      },
    })
  }
  return windows
})
// When a conversation is known to have no board, remove any board window from
// the stage — including one restored from a saved layout. (`undefined` means
// metadata has not loaded yet.)
watch(
  [() => props.board, stage],
  ([board, current]) => {
    if (board === null && current.find('board')) {
      current.remove('board')
    }
  },
  { immediate: true },
)
// A restored stage can precede the first roster.
watch(
  [hasAgentsWindow, stage, () => props.conversation.load],
  ([available, current, load]) => {
    if (!available && load === 'ready' && current.find('agents')) {
      current.remove('agents')
    }
  },
  { immediate: true },
)
// ↗ on a side question's card opens its window; a layout kept with one open
// shows none, as the question it showed is not open.
watch(fullQuestion, (question) => {
  if (question) {
    windowsArea.value?.show('question')
  } else if (stage.value.find('question')) {
    stage.value.remove('question')
  }
}, { immediate: true })
// A receipt's name opens the Agents window on its sender's tab. A finished
// sender is picked as Completed picks it. The host brings the block the receipt
// names into view there; the root's block, in the transcript. A message from
// another conversation opens that conversation, at the call that sent it.
provideOriginRevealer(({ conversationId, node, blockId }) => {
  if (conversationId !== null) {
    return () => emit('openConversation', { conversationId, node, blockId })
  }
  if (node === null && blockId === null) {
    return undefined
  }
  // A worker or a former member has its own page, not a tab here.
  if (node !== null && !shownAgents.value.some((agent) => agent.id === node)) {
    return () => emit('openConversation', { conversationId: node, node: null, blockId })
  }
  return () => {
    if (node !== null) {
      showAgent(node)
    }
    if (blockId !== null) {
      emit('reveal', { node, blockId })
    }
  }
})
function messageAgent(number: number, conversationId?: string) {
  const workers = props.poolMode ? props.poolAgents : undefined
  const agent = findAgent(shownAgents.value, number, conversationId, workers)
  if (agent?.conversationId && !agent.run) {
    const title = props.linkedTitle?.(agent.conversationId)
    if (title !== undefined) {
      return { ...agent, description: conversationTitle(title) }
    }
  }
  if (props.poolMode && !conversationId && number !== 0 && !agent) {
    emit('findPoolWorker', number)
  }
  return agent
}

provideMessageAgents(() => ({
  find: messageAgent,
  open: (number, conversationId) => {
    if (number === 0 && !conversationId) {
      if (stage.value.find('agents')) {
        stage.value.minimize('agents')
      }
      return
    }
    const id = conversationId ?? messageAgent(number)?.run?.id
    if (!id) {
      return
    }
    if (shownAgents.value.some((agent) => agent.id === id)) {
      showAgent(id)
    } else {
      emit('openConversation', { conversationId: id, node: null, blockId: null })
    }
  },
  stop: (id, round) => {
    if (shownAgents.value.some((agent) => agent.id === id && agent.round === round)) {
      emit('abortSubagent', id, round)
    } else if (props.poolAgents?.some((worker) => worker.conversationId === id && worker.round === round)) {
      emit('abortPoolWorker', id, round)
    }
  },
}))
// The page is told which child the Agents window shows, which a receipt's name
// and a followed link open it on, and keeps that child read and followed.
watch(
  () => (hasAgentsWindow.value && agentsOpen.value ? activeSubagentId.value : null),
  (id) => emit('showSubagent', id),
  { immediate: true },
)
// A link can change conversations. Show its tab on the destination's
// stage, not on the one the windows still hold before the render.
watch(
  [() => props.reveal?.node, windowsArea, stage],
  ([node, area]) => {
    if (node && area)
      showAgent(node)
  },
  { flush: 'post' },
)
</script>

<template>
  <section
    ref="session"
    class="flex min-h-0 flex-1 flex-col overflow-hidden bg-surface md:rounded-tl-xl"
  >
    <header
      v-if="phone"
      class="flex h-[calc(2.75rem+var(--safe-top))] shrink-0 select-none items-center gap-1 px-1.5 pt-[var(--safe-top)]"
    >
      <IconButton
        v-if="drawer"
        :icon="MenuLines"
        variant="ghost"
        :aria-label="t('session.conversations')"
        @click="drawer.open()"
      />
      <!--
        The title is centered between the bar's two buttons, whichever of them
        shows.
      -->
      <span v-else class="size-hit shrink-0" />
      <button
        type="button"
        class="flex h-full min-w-0 flex-1 items-center justify-center gap-1.5 px-1 text-fg"
        :aria-label="t('session.options', { title: shownTitle })"
        :aria-expanded="titleSheetOpen"
        @click="titleSheetOpen = true"
      >
        <StatusDot
          v-if="deviceNotReady"
          :tone="DEVICE_STATE_TONE[deviceNotReady.state]"
          :label="t('session.deviceState', { name: deviceNotReady.name, state: DEVICE_STATE_LABEL[deviceNotReady.state].toLowerCase() })"
        />
        <h1 class="min-w-0 truncate text-[15px] font-medium">{{ shownTitle }}</h1>
        <ChevronDown :size="ICON_PX.in20" class="shrink-0 text-fg-subtle" />
      </button>
      <IconButton
        v-if="work"
        :icon="tabsIcon"
        variant="ghost"
        :aria-label="work.tabsState.tabs.length > 0 ? t('session.tabsOpen', { count: work.tabsState.tabs.length }) : t('session.tabs')"
        data-window-list
        @click="windowListOpen = true"
      />
      <span v-else class="size-hit shrink-0" />
      <!--
        A menu sheet: the title it acts on stays in the bar above it, so the
        sheet repeats no heading.
      -->
      <Sheet :open="titleSheetOpen" :label="shownTitle" :overlay-store="appOverlayStore" @close="titleSheetOpen = false">
        <Menu v-if="listed || share || searchable">
          <MenuItem
            v-if="searchable"
            :icon="Search"
            :label="t('session.findInConversation')"
            @select="fromTitleSheet(() => emit('find'))"
          />
          <MenuDivider v-if="searchable && (share || listed)" />
          <template v-if="share">
            <MenuItem
              :icon="Share"
              :label="t('session.shareConversation')"
              @select="fromTitleSheet(() => void sharing.start(shareConversation))"
            />
            <MenuDivider v-if="listed" />
          </template>
          <MenuEntries
            v-if="listed"
            :groups="titleSheetEntries(listed)"
          />
        </Menu>
        <!--
          Where the conversation runs, as the desktop's header shows it beside
          the title.
        -->
        <div v-if="$slots.place" class="px-4 pb-3 pt-1">
          <p class="pb-1 text-detail text-fg-subtle">{{ t('session.runsOn') }}</p>
          <div ref="placeTarget" />
        </div>
      </Sheet>
      <!--
        The place stays mounted while the sheet is closed, as the desktop's
        header keeps it. The composer's offline card moves the conversation
        through it. The sheet shows it while open.
      -->
      <div class="hidden">
        <Teleport :to="placeTarget ?? 'body'" :disabled="placeTarget === null">
          <slot name="place" />
        </Teleport>
      </div>
      <RenameDialog
        :is-open="renameAsked"
        :overlay-store="appOverlayStore"
        :title="t('session.renameTitle')"
        :label="t('session.titleLabel')"
        :name="shownTitle"
        @close="renaming = false"
        @rename="renaming = false; emit('rename', $event)"
      />
      <ConversationDeleteDialog
        :is-open="deleteAsked"
        :overlay-store="appOverlayStore"
        :titles="[shownTitle]"
        @close="deleteAsked = false"
        @delete="deleteAsked = false; emit('delete')"
      />
    </header>
    <header
      v-else
      class="grid shrink-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-2 gap-y-1 border-b border-line-subtle px-3 py-2"
    >
      <div ref="titleCell" class="col-span-2 flex min-w-0 items-center gap-1 sm:col-span-1">
        <SidebarToggle placement="bar" />
        <TitleInput
          v-if="renaming"
          :style="{ width: `${renameWidth}px` }"
          :title="shownTitle"
          @submit="renaming = false; emit('rename', $event)"
          @cancel="renaming = false"
        />
        <template v-else>
          <h1
            ref="title"
            class="min-w-0 select-none truncate text-chrome font-normal leading-5 text-fg"
            @dblclick="!poolMember && beginRename()"
          >
            {{ shownTitle }}
          </h1>
          <Tag v-if="poolMember" class="shrink-0">#{{ poolMember.number }}</Tag>
          <Tag v-if="poolMember?.profile" class="shrink-0">{{ poolMember.profile }}</Tag>
          <!-- A cut title shows whole in its tip, as a sidebar row's does. -->
          <Tooltip :trigger="title" :content="shownTitle" :show-if="isTextCut" placement="bottom-start" />
          <Tooltip v-if="!poolMember" :content="shared('common.rename')" class="shrink-0">
            <IconButton
              :icon="TextCursorInput"
              variant="ghost"
              :aria-label="shared('common.rename')"
              :disabled="conversation.archived"
              @click="beginRename"
            />
          </Tooltip>
        </template>
      </div>
      <div
        class="col-span-2 row-start-2 flex min-w-0 items-center gap-1 sm:col-span-1 sm:col-start-2 sm:row-start-1"
      >
        <div class="min-w-0 flex-1">
          <slot name="place" />
        </div>
        <Dropdown v-if="share || searchable" :overlay-store="appOverlayStore">
          <template #trigger="{ isOpen }">
            <Tooltip :content="t('work.more')" class="shrink-0">
              <IconButton
                :icon="Ellipsis"
                variant="ghost"
                :aria-label="t('work.more')"
                :pressed="isOpen"
              />
            </Tooltip>
          </template>
          <template #content="{ close }">
            <Menu @click="close">
              <MenuItem
                v-if="searchable"
                :icon="Search"
                :label="t('session.findInConversation')"
                :shortcut="findShortcut"
                @select="emit('find')"
              />
              <MenuItem
                v-if="share"
                :icon="Share"
                :label="t('session.shareConversation')"
                @select="sharing.start(shareConversation)"
              />
            </Menu>
          </template>
        </Dropdown>
      </div>
    </header>
    <div class="relative min-h-0 flex-1 overflow-hidden">
      <SessionWindows
        ref="windowsArea"
        v-model:list-open="windowListOpen"
        :stage="stage"
        :work="work"
        :own="ownWindows"
        :bottom="surface?.dockFootprint ?? 0"
      >
        <TerminalPanel :key="conversation.id" :screens="commandWindows.screens.value" @read="(command) => emit('readOutput', command)" />
        <SessionSurface ref="surface">
          <div class="flex h-full min-h-0 flex-col">
            <SessionStatus v-if="openingPage" kind="loading" />
            <AgentMessageList
              v-else
              ref="list"
              class="min-h-0 flex-1"
              :key="conversation.id"
              :conversation-id="conversation.id"
              :blocks="shown.blocks"
              :window-start="shown.start"
              :at-start="shownEdges.atStart"
              :at-end="shownEdges.atEnd"
              :latest="shownLatest"
              :summaries="conversation.summaries"
              :activity="activity"
              :queue="conversation.queue"
              :starting="conversation.starting"
              :pending-steers="conversation.pendingSteers"
              :phase="conversation.phase"
              :load="conversation.load"
              :catching-up="catchingUp"
              :pending-action="conversation.pendingAction"
              :resuming="conversation.resuming"
              :failures="conversation.failures"
              :load-error="conversation.lastError"
              :failure="failureNotice"
              :pending-submissions="pendingSubmissions"
              :removing="removing"
              :read-only="!canEdit"
              :fork="fork"
              :share="share ? shareAnswer : undefined"
              :edit-target-id="messageEdit?.kind === 'message' ? messageEdit.request.targetBlockId : undefined"
              :commenting="commenting"
              :sent-comments="sentComments"
              :asking="shownAsking"
              @edit-submission="(id) => emit('editSubmission', id)"
              @delete-unsent="(id) => emit('deleteUnsent', id)"
              :bottom-offset="surface?.dockHeight ?? 0"
              :persisted-scroll-state="conversation.scroll ?? undefined"
              :transcript-end="shownLatest ? transcriptEnd(conversation.history) : undefined"
              :reveal-block-id="rootReveal?.blockId ?? null"
              @revealed="emit('revealed')"
              @save-scroll-state="(id, state) => emit('saveScroll', id, state)"
              @recall-queued="(id) => emit('recallQueued', id)"
              @send-queued="(id) => emit('sendQueued', id)"
              @recall-steer="(id) => emit('recallSteer', id)"
              @interrupt-pending-steer="(id) => emit('interruptPendingSteer', id)"
              @retry-undelivered="(id) => emit('retryUndelivered', id)"
              @edit-user="editUser"
              @regenerate="regenerate"
              @switch-version="(id, to) => emit('switchVersion', id, to)"
              @retry-load="emit('retryLoad')"
              @read-before="emit('readBefore')"
              @read-after="emit('readAfter')"
              @shown="(block, within) => emit('shown', null, block, within)"
            />
          </div>
          <template #dock>
            <SessionDock
              :catching-up="behind"
              :show-scroll-to-bottom="!shownLatest || (!!list && !list.isAtBottom)"
              :output="shownOutput"
              :scope="conversation.id"
              :turn-speed="transcriptShown(conversation.load) ? conversation.turnSpeed : null"
              :output-speed="outputSpeed"
              @scroll-to-bottom="scrollToBottom"
            >
              <template v-if="dockShown && (credentialRequests?.length || notificationsCard)" #above>
                <!-- Keyed by request: the next one starts with its own empty form. -->
                <CredentialRequestCard
                  v-if="credentialRequests?.[0]"
                  :key="credentialRequests[0].id"
                  :request="credentialRequests[0]"
                  :count="credentialRequests.length"
                  :answering="answeringRequest"
                  :error="requestError"
                  @answer="(id, answer) => emit('answerCredentialRequest', id, answer)"
                />
                <NotificationsCard
                  v-else-if="notificationsCard"
                  :permission="notificationsCard.permission"
                  :home-screen-icon="notificationsCard.homeScreenIcon"
                  :turning="notificationsCard.turning"
                  @turn-on="emit('turnOnNotifications')"
                  @dismiss="emit('dismissNotificationsCard')"
                />
              </template>
              <template v-if="dockShown" #chips>
                <!--
                  The transcript says what happened; the recovery controls are
                  here, over the input.
                -->
                <PinnedDocuments
                  :pins="pins ?? []"
                  :opens-on="files?.open ? (files.device ?? null) : null"
                  @open="(pin) => files?.open?.({ path: pin.path, line: null })"
                  @unpin="(id) => emit('unpin', id)"
                />
                <CountPill v-if="choosing && choosing.open.length > 0" kind="todos" :places="choosing.open" />
                <SessionDockChip v-if="recovery" @click="recover">
                  <Play :size="ICON_PX.in28" />
                  {{ recovery === 'resume' ? t('dock.resume') : t('dock.continue') }}
                </SessionDockChip>
                <SessionDockChip
                  v-if="continueWith"
                  @click="emit('continueWith', continueWith.providerId, continueWith.credentialId)"
                >
                  <ArrowRightLeft :size="ICON_PX.in28" />
                  <span class="min-w-0 truncate">{{ t('dock.continueWith', { label: continueWith.label }) }}</span>
                </SessionDockChip>
                <SessionDockChip v-if="opensProviders" data-open-providers @click="emit('openProviders')">
                  <Settings2 :size="ICON_PX.in28" />
                  {{ t('dock.openProviders') }}
                </SessionDockChip>
              </template>
              <!-- A message sent while the session opens goes once it has. -->
              <slot v-if="dockShown" name="composer" />
            </SessionDock>
          </template>
        </SessionSurface>
        <template #own="{ id }">
          <SubagentPanel
            v-if="id === 'agents'"
            :key="conversation.id"
            v-model:active-id="activeSubagentId"
            :conversation="conversation"
            :on-screen="agentsOpen"
            :agents="shownAgents"
            :terminals="conversation.terminals"
            :reveal="reveal?.node ? reveal : null"
            :read-latest="readSubagentLatest"
            :read-around="readAround"
            :streamed="subagentsStreamed"
            :catching-up="subagentCatchingUp"
            :output-speed="outputSpeed"
            @read="(id) => emit('readSubagent', id)"
            @read-after="(id) => emit('readSubagentAfter', id)"
            @shown="(id, block, within) => emit('shown', id, block, within)"
            @revealed="emit('revealed')"
            :usage-limits="usageLimits"
            :agent-cost="subagentCost"
            :output="agentOutput"
            @compact-agent="(id) => emit('compactSubagent', id)"
            @refresh-limits="(providerId, account) => emit('refreshLimits', providerId, account)"
            @open-instruction="(entry) => emit('openInstruction', entry)"
          />
          <SideQuestionWindow
            v-else-if="id === 'question'"
            :question="fullQuestion"
            @read="(question, at) => asking?.read(question, at)"
          />
          <div
            v-else-if="id === 'running' || id === 'services'"
            :ref="commandWindows.targets[id === 'running' ? 'command' : 'service']"
            class="h-full min-h-0"
          />
          <BoardPanel
            v-else-if="id === 'board' && board"
            :board="board"
            @sort="(sort) => emit('sortBoard', sort)"
          />
        </template>
        <template #trailing="{ id }">
          <!-- Agents' Completed: a finished child picked replaces the finished tab. -->
          <SubagentHistoryMenu
            v-if="id === 'agents'"
            :agents="shownAgents"
            :active-id="activeSubagentId"
            @select="(agent) => (activeSubagentId = agent)"
          />
          <!-- Running's and Services' Completed, alike: an ended command picked replaces the ended tab. -->
          <CommandHistoryMenu
            v-else-if="id === 'running' || id === 'services'"
            :kind="id === 'running' ? 'command' : 'service'"
            :terminals="commandWindows.ended(id === 'running' ? 'command' : 'service')"
            :active-id="commandWindows.shown(id === 'running' ? 'command' : 'service')"
            @select="(command) => commandWindows.pick(id === 'running' ? 'command' : 'service', command)"
          />
        </template>
        <template #system>
          <SchedulesButton
            v-model:open="schedulesOpen"
            :schedules="schedules ?? []"
            :archived="conversation.archived"
            @pause="(schedule, paused) => emit('pauseSchedule', schedule, paused)"
            @delete="(schedule) => emit('deleteSchedule', schedule)"
          />
        </template>
        <template #list>
          <MenuItem
            v-if="schedules?.length"
            :icon="AlarmClock"
            :label="scheduleText('name')"
            :value="schedulesWaking ? String(schedulesWaking) : undefined"
            value-faint
            @select="windowListOpen = false; schedulesOpen = true"
          />
        </template>
      </SessionWindows>
      <!-- On a phone the Schedules button's menu is a sheet the window list opens. -->
      <Sheet
        v-if="phone"
        :open="schedulesOpen && !!schedules?.length"
        :label="scheduleText('name')"
        :overlay-store="appOverlayStore"
        @close="schedulesOpen = false"
      >
        <SchedulesMenu
          :schedules="schedules ?? []"
          :archived="conversation.archived"
          @pause="(schedule, paused) => emit('pauseSchedule', schedule, paused)"
          @delete="(schedule) => emit('deleteSchedule', schedule)"
        />
      </Sheet>
    </div>
    <ShareDialog
      v-if="sharing.shown.value"
      :is-open="sharing.isOpen.value"
      :overlay-store="appOverlayStore"
      :target="sharing.shown.value.target"
      :phase="sharing.shown.value"
      :copied="sharing.copied.value"
      :on-update="sharing.update"
      :on-stop="sharing.stop"
      @copy="sharing.copy"
      @retry="sharing.retry"
      @close="sharing.close"
    />
  </section>
</template>
