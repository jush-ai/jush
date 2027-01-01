import { computed, effectScope, markRaw, reactive, type Raw, ref, shallowReactive, toRaw, watch } from 'vue'
import { defineStore } from 'pinia'
import { SerialQueue, deferred, delay, isAbortError, moveBefore } from '@jush-ai/utils'
import type { HeadlineText, TitleText } from '@jush-ai/web-ui/ui/ui-text'
import { FIRST_BLOCKS, type ClientComment, type ClientContent, type MessageComment } from '@jush-ai/protocol'
import { openChoices, type ChoicesPlace, type ReplyChoosing } from '@jush-ai/web-ui/agent/comments/choices'
import { commentsReplaced, inReadingOrder, isAnswer, sentComments as blockComments, type CommentPlace, type DraftMessage, type MessageFiles, type ReplyCommenting, type ShownComment, type WaitingComment } from '@jush-ai/web-ui/agent/comments/comments'
import { ConversationCache, type CachedConversation } from '@jush-ai/web-ui/agent/conversation-cache'
import { isRunning } from '@jush-ai/web-ui/agent/conversation-status'
import { NO_COST, agentCost, conversationCost, recentOf, type CostShown, type CostWindow } from '@jush-ai/web-ui/agent/context-cost'
import { boundedHistory, latestBlocks, type TranscriptReveal } from '@jush-ai/web-ui/agent/history'
import { conversationTitle } from '@jush-ai/web-ui/agent/conversation-title'
import { finishedSubagents, runningSubagents } from '@jush-ai/web-ui/agent/subagents'
import { isTerminalRunning, parseScopedCommandId } from '@jush-ai/web-ui/agent/terminals'
import { ConversationRuntime, RemovalRefusedError, isRecordedTurnFailure, untilUnsent } from '@jush-ai/web-ui/agent/conversation-runtime'
import {
  beginSavedEdit,
  changeEditComments,
  editComments,
  editHasContent,
  regenerateMessage,
  restoreMessageEdit,
  sentEditRequest,
  submitMessageEdit,
  type MessageEditContent,
  type MessageEditHost,
  type MessageEditRequest,
} from '@jush-ai/web-ui/agent/message-editing'
import { coded, errorCode, errorFields, errorMessage, reportError, requestIdOf, shownError, type ReportErrorOptions } from '@jush-ai/web-ui/infra/errors'
import { t as shared } from '@jush-ai/web-ui/locales/text'
import { ConversationLaneError } from '@jush-ai/web-ui/transport/conversation-lane'
import { browserOnline, userWaits } from '@jush-ai/web-ui/transport/liveness'
import { operations } from '@jush-ai/web-ui/ui/operations'
import { sendNowOperation } from '@jush-ai/web-ui/agent/pending-steers'
import { sessionShown, transcriptShown } from '@jush-ai/web-ui/agent/session-status'
import { dismissToast, showToast } from '@jush-ai/web-ui/infra/toast'
import { keptComputed } from '@jush-ai/web-ui/infra/keep-same'
import { plainCopy } from '@jush-ai/web-ui/infra/plain-copy'
import { pageLog } from '@jush-ai/web-ui/infra/log'
import type { PersistedScrollState } from '@jush-ai/web-ui/composables/useBlockVirtualizer'
import { viewAbandoned, viewOpened, viewRead } from '@jush-ai/web-ui/infra/view-timing'
import { Slot, type SlotChange } from '@jush-ai/web-ui/infra/slot'
import { showArchived, updateArchived } from '@jush-ai/web-ui/sidebar/archived-toast'
import { showRefused, type Refusal, type RefusedAction } from '@jush-ai/web-ui/sidebar/refused-toast'
import { readRecentCost } from '../api/cost'
import { forkConversation } from '../api/message-fork'
import { createRecentCostWatch } from './recent-cost'
import type { MessageForkRequest } from '@jush-ai/web-ui/agent/message-fork'
import {
  applyModelChange,
  composerModel,
  initialModelSettings,
  lookupSelectedModel,
  offeredSettings,
  type ModelSettings,
  type ModelSettingsChange,
} from '@jush-ai/web-ui/agent/model-selection'
import { hasAcceptedSubmission, isWritten } from '@jush-ai/web-ui/agent/submission'
import { agentWorks, chooseSendWay, markSent, markWithdrawn, turnStartingMessage, type SendWay } from '@jush-ai/web-ui/agent/send-way'
import {
  applyAttachmentUpdate,
  composerAttachmentFromFile,
  composerRemoteAttachment,
  isComposerFile,
} from '@jush-ai/web-ui/agent/message-input/attachments'
import {
  contentCopy,
  missingFilesToast,
  pasteMessage,
  type CopiedDeviceFile,
  type CopiedMessage,
  type CopiedStoredFile,
  type PasteHost,
  type PastedMessage,
} from '@jush-ai/web-ui/agent/message-input/copied-message'
import { composerCapsule, composerTransfer, contentMessage } from '@jush-ai/web-ui/agent/message-editor/capsules'
import { showRecalled } from '@jush-ai/web-ui/agent/recalled-toast'
import { ATTACHMENT_MARK, parseTypedMarkdown, serializeTypedMarkdown } from '@jush-ai/web-ui/markdown/user-markdown'
import { createConversationClient } from '@jush-ai/web-ui/transport/conversation-lane'
import { SessionError } from '@jush-ai/conversation-client'
import type { ConversationClient, ConversationClientOptions, ConversationHeld, ConversationReader, HeldTranscript, TranscriptRead } from '@jush-ai/web-ui/transport/protocol'
import { ApiError, REQUEST_ID_HEADER, apiRequest, jsonBody, logReadAnswered, logReadFailed, readResponse, readSizedResponse } from '../api/client'
import { readSaved } from '../api/saved'
import type { z } from 'zod'
import { loadDraft } from '../api/drafts'
import { reportIgnoredChoices } from '../api/choices'
import { reportSuggestedReplyUsed } from '../api/suggested-replies'
import {
  batchAnswerSchema,
  createdConversationSchema,
  conversationDetailSchema,
  conversationFrameSchema,
  conversationMetadataSchema,
  conversationWorkflowListSchema,
  savedListingSchema,
  conversationUpdateSchema,
  transcriptPageSchema,
  type AttachedDevice,
  type ConversationBatch,
  type ConversationDetail,
  type ConversationDraft,
  type ConversationWorkflowList,
  type SavedListing,
  type BoardSortChange,
  type ConversationMetadata,
  type ConversationPatch,
  type FieldChange,
  type ConversationStatus,
  type ConversationSummary,
  type CreateConversation,
  type DraftFile,
  type SendMessage,
  type ProductState,
  type ReadRequest,
  type SidebarReorder,
  type ScheduleChange,
  type SuggestedReplyUse,
} from '../api/generated/web-api'
import type { BoardSort, CompactionMethod, WorkflowChoice } from '@jush-ai/protocol'
import { isEmptyMessage, joinMessageContent, storedMessageContent } from '@jush-ai/web-ui/agent/message-input/message-content'
import type { RememberedChoices } from '@jush-ai/web-ui/agent/starting-choices'
import { blobPicture, commentFileIds, createConversationUploads, pendingFileIds, referenced, sendingFileIds } from './uploads'
import { useWorkspaces } from '../state/workspaces'
import { useResources } from '../state/resources'
import { known, useProduct, type ProductChange } from '../state/product'
import type { PageState } from '../state/lists'
import { usePreferences } from '../state/preferences'
import { useSession } from '../auth/session'
import type { Conversation, PendingSend, ProductAttachment } from '../state/types'
import type { PendingSubmissionState } from '@jush-ai/web-ui/agent/types'
import { applyConversationEvent, copiesThrough, describeAttachments, describeReplyBlocks, privateRole, syncSubagents, takeAgents, updateLiveStatus } from './activity'
import { createOpeningTurns } from './opening-turns'
import { createSubagentLanes, type SubagentLanesController } from './subagent-lanes'
import { composerWriting, createRecordSync, draftFile, editedMessage, newRecord, wholeListed, type Message, type Writing } from './record'
import { createConversationHistoryReads } from './history'
import type { SideWriting } from './side-questions'
import { createConversationCopies } from './offline'
import { readConversationCopy, readNodeCopy } from '../state/offline'
import { t } from './locales/text'
import { attending } from '../state/attention'
import { EMPTY_TRANSCRIPT, heldEdge, latestWindow, resetTranscript } from '@jush-ai/web-ui/transport/protocol'
import {
  deleteDraft,
  readDraft,
  onDraftStorageDeleted,
  OVER_ANY,
  readLocalDrafts,
  takeLastWords,
  writeDraft,
  writeLastWords,
  writeScroll,
  type SavedDraft,
  type SavedWrite,
  type SavedFile,
} from './drafts'

/**
 * How often the page checks its connections while a message waits for the
 * backend to confirm it (`userWaits`): a confirmation comes within a round
 * trip, so a message that waits this long finds a connection that died
 * without a close, or one that waits to connect again, within seconds.
 */
const CHECK_WHILE_SENDING_MS = 2_000
/**
 * How long Send on a waiting message waits for the session to take it before
 * offering it again: the session takes it within a round trip, so one still
 * waiting after this was not taken, as when the connection went down meanwhile.
 */
const SEND_NOW_WAIT_MS = 30_000
/**
 * How long a message given to the session waits for its confirmation before
 * it shows as not delivered: a confirmation comes within a round trip, and by
 * then the connection checks (`CHECK_WHILE_SENDING_MS`) have found a dead
 * connection and tried a new one, so a message still waiting has no way to
 * the backend that the user can see.
 */
const NOT_DELIVERED_AFTER_MS = 10_000
/**
 * How long a session's first connection waits for the conversation's copy on
 * disk, to follow from it with no read. The web browser's storage answers in
 * tens of milliseconds; one that has not answered by then is stuck, as when a
 * tab that never lets go blocks rebuilding the database, and reading from the
 * backend is faster than waiting for it.
 */
const COPY_WAIT_MS = 1_000

async function waitForCopy(read: Promise<void>, signal: AbortSignal): Promise<void> {
  const waited = new AbortController()
  try {
    await Promise.race([read, delay(COPY_WAIT_MS, AbortSignal.any([signal, waited.signal]))])
  } finally {
    waited.abort()
  }
}

/** Save for Later empties the composer before the new conversation has a record. */
function isEmptyDraft(draft: Conversation | SavedDraft): boolean {
  const stored = 'local' in draft
  return (stored ? draft.local?.phase : draft.persistence) === 'draft' &&
    !draft.pendingSends.length && !draft.savedWrites.length &&
    (stored ? isEmptyMessage(draft.text, draft.files.length) : isEmptyMessage(draft.draft, draft.attachmentIds.length))
}

/**
 * What Recall did with a message the session held, until the session
 * answers its removal: the composer it refilled, with what it put there, or
 * the toast whose Undo sends the message again.
 */
/** What a read of the conversation brought: its detail, and with it whole its lists and draft with the tags they are followed by. */
interface ConversationFetch {
  detail: ConversationDetail
  whole: {
    saved: SavedListing
    savedTag: string
    workflows: ConversationWorkflowList
    workflowsTag: string
    draft: ConversationDraft
  } | null
}

/** The reads a first load by address started before the page knew the conversation; each is taken once. */
interface EarlyReads {
  conversation: Promise<ConversationFetch> | null
  root: Promise<TranscriptRead> | null
}

/** What the user pressed on a message on its way, which waits to be carried out. */
type Wish = Withdrawal | 'sendNow'

/** What takes a waiting message away: Recall gives it back to the user, Delete does not. */
type Withdrawal = 'recall' | 'delete'

type TakenBack =
  | { kind: 'refilled'; text: string; fileIds: string[]; comments: WaitingComment[] }
  | { kind: 'recalled'; toast: string }

/** `state` with the conversation `id` as `change` makes it; one that is gone stays gone. */
function withConversation(
  state: PageState,
  id: string,
  change: (record: ConversationSummary) => ConversationSummary,
): PageState {
  return {
    ...state,
    conversations: known(state.conversations, 'conversations').map((record) => record.id === id ? change(record) : record),
  }
}

/** `restored`, then what the page added meanwhile that `restored` does not name. */
function joined<T extends { id: string }>(restored: readonly T[], meanwhile: readonly T[]): T[] {
  return [...restored, ...meanwhile.filter((item) => !restored.some((each) => each.id === item.id))]
}

export const useConversations = defineStore('conversations', () => {
  const product = useProduct()
  const preferences = usePreferences()
  const resources = useResources()
  const session = useSession()
  const items = ref<Conversation[]>([])
  // The list changes far less often than the transcript of an open conversation.
  const byId = computed(() => new Map(items.value.map((item) => [item.id, item])))
  /**
   * The conversations this page had a record of that were deleted since, by
   * this page or another; a page that shows one goes to a new conversation.
   */
  const deleted = reactive(new Set<string>())
  /**
   * The conversations with a change the page shows in progress until the
   * backend answers, as a move to another device.
   */
  const pendingChanges = ref<string[]>([])
  /**
   * Unlisted conversations (such as subagent conversations opened directly at
   * `/chat/<id>`) held temporarily while active; released upon navigating away.
   */
  const heldUnlisted = shallowReactive(new Map<string, Conversation>())
  /** Id of an unlisted conversation currently being fetched via `GET /conversations/:id`. */
  const loadingUnlisted = ref<string | null>(null)
  /** Unlisted conversation ids whose lookup failed (e.g. 404), preventing refetch loops. */
  const missingUnlisted = new Set<string>()
  /** Newer reads and lane notifications invalidate earlier detail requests. */
  const readingRole = new Map<string, { revision: number }>()
  /** Independent subagent lane controllers keyed by parent conversation id. */
  const subagentLanes = new Map<string, SubagentLanesController>()
  /**
   * The archive or restore of each conversation on its way, which its
   * opening and its lane's connections wait for: the backend refuses an
   * archived conversation's lane.
   */
  const archiving = new Map<string, Promise<void>>()
  /**
   * This web browser's own drafts, new conversations before their first
   * send, are on their way back from IndexedDB (`restoreLocalDrafts`): an
   * address that names no conversation yet may name one of them. Nothing else
   * waits for them.
   */
  const restoringLocalDrafts = ref(false)
  /**
   * What the sidebar lists: every conversation not archived; a new
   * conversation whose draft holds nothing yet only while it is the open
   * one, so it shows the moment it opens and goes when it is left empty.
   *
   * The same array while it lists the same conversations: it reads each new
   * conversation's draft, and what follows the list would otherwise draw every
   * row again at each keystroke there.
   */
  const listed = computed<Conversation[]>((previous) => {
    const next = items.value.filter((item) =>
      !item.archived
      && (!privateRole(item) && (!heldUnlisted.has(item.id) || item.pool !== undefined))
      && (!isEmptyDraft(item) || item.id === product.activeConversationId))
    return previous?.length === next.length && previous.every((item, index) => item === next[index]) ? previous : next
  })
  /**
   * The writes on their way, by the conversation they change, or by
   * `conversation_order` for a move: each conversation's go one at a time in
   * order, and a write of several waits for each of them.
   */
  const writes = new SerialQueue()
  // Reactive: words sent to a conversation wait for its draft to be restored (`appendToDraft`).
  const restored = reactive(new Set<string>())
  /** Each conversation's draft as this page last saved or restored it, in the shape `changedDraft` compares. */
  const savedDrafts = new Map<string, string>()
  const draftScope = effectScope()
  const draftWatches = new Map<Conversation, () => void>()
  const changedDrafts = new Set<Conversation>()
  const changedPlaces = new Set<Conversation>()
  // The next save repopulates a database another page deleted.
  onDraftStorageDeleted(() => {
    savedDrafts.clear()
    for (const item of draftWatches.keys()) {
      if (restored.has(item.id))
        changedDrafts.add(item)
      if (item.scroll)
        changedPlaces.add(item)
    }
  })
  /** How many changes made in one step are under way (`atOnce`); none is saved halfway. */
  let steps = 0
  const uploads = createConversationUploads(saveDrafts, (error) =>
    report('failures.uploadAttachment', t('failures.uploadAttachment'), error),
  )
  const { uploadInComposer, addFiles, removeFile, releaseFile, releaseSpare, arrangeFiles, retryFile } = uploads
  const recordSync = createRecordSync({
    show: showWriting,
    prepend: prependToComposer,
    persist: persistConversation,
    report,
  })
  let lifetime = new AbortController()
  const cache = new ConversationCache()
  const openingTurns = createOpeningTurns()
  /** The history a conversation's page reads beyond its opening. */
  const history = createConversationHistoryReads(
    () => lifetime.signal,
    (conversation) => cache.get(conversation.id)?.runtime != null,
    () => session.user?.id ?? null,
  )
  /** The copies of the conversations opened here, for opening offline. */
  const copies = createConversationCopies((id) => byId.value.get(id), () => session.user?.id ?? null)
  /**
   * Counts the times New gave the user the draft already shown, whose
   * composer then takes the focus again.
   */
  const composerFocusRequests = ref(0)
  /**
   * The block a search result opened its conversation at, or a report's
   * title went to, which the conversation's page brings into view and marks
   * once, then clears.
   */
  const reveal = ref<(TranscriptReveal & { conversationId: string }) | null>(null)
  /**
   * The deliveries of the messages sent, by conversation: each
   * conversation's go one at a time, in the order they were sent, so a
   * message never overtakes the one before it.
   */
  let deliveries = new SerialQueue()
  /**
   * Recall, Delete or Steer pressed on a steer or a queued message still on
   * its way, by its message id: the user's latest wish, carried out once the
   * session holds the message.
   */
  const wishes = new Map<string, Wish>()
  /**
   * The messages on their way that a comment's Steer made, each holding
   * that comment alone: one not delivered leaves no failed message, its
   * comment going back to the waiting ones.
   */
  const commentSends = new Set<string>()
  /** The draft storage failures this page reported, each once. */
  const storageReported = new Set<'save' | 'restore'>()

  // A failed operation is a toast; server state is never replaced by a message.
  function report(site: string, title: HeadlineText, error: unknown, options: Omit<ReportErrorOptions, 'site'> = {}): void {
    if (isAbortError(error)) {
      return
    }
    if (!lifetime.signal.aborted) {
      reportError(title, error, { ...options, site, userVisible: true })
    }
  }

  /**
   * Reports, once a page, that the draft storage failed to save or restore.
   * The toast says it in words; what failed goes to the console.
   */
  function storageError(error: unknown, what: 'save' | 'restore'): void {
    if (storageReported.has(what)) {
      return
    }
    storageReported.add(what)
    switch (what) {
      case 'save':
        reportError(t('failures.saveDrafts'), error, {
          site: 'failures.saveDrafts',
          userVisible: true,
          message: t('drafts.storeFailed'),
        })
        break
      case 'restore':
        reportError(t('failures.restoreDrafts'), error, {
          site: 'failures.restoreDrafts',
          userVisible: true,
          message: t('drafts.readFailed'),
        })
        break
    }
  }

  function summaryStatus(
    status: ConversationStatus,
  ): Conversation['status'] {
    // A turn Jush resumes after a restart runs again without the user.
    if (status === 'running' || status === 'compacting' || status === 'resuming') {
      return 'active'
    }
    if (status === 'awaiting_commands') {
      return 'awaiting_commands'
    }
    // A turn the process died under is a failure, like a provider's; only the
    // user's own Stop is an abort.
    if (status === 'error' || status === 'interrupted') {
      return 'error'
    }
    if (status === 'stopped') {
      return 'aborted'
    }
    return status === 'completed' ? 'done' : 'idle'
  }

  /** What the sidebar's entry `record` sets on its conversation. */
  function listEntry(
    record: Pick<
      ConversationSummary,
      | 'id'
      | 'workspaceId'
      | 'title'
      | 'pinned'
      | 'archived'
      | 'archivedAt'
      | 'scheduled'
      | 'target'
      | 'worktree'
      | 'revision'
      | 'readRevision'
      | 'unread'
      | 'unreadCredentialRequests'
      | 'createdAt'
      | 'updatedAt'
      | 'pool'
      | 'lifetime'
      | 'roleRevision'
    >,
  ) {
    return {
      id: record.id,
      workspaceId: record.workspaceId,
      title: record.title,
      pinned: record.pinned,
      archived: record.archived,
      archivedAt: record.archivedAt,
      scheduled: record.scheduled,
      target: record.target,
      projectId:
        record.target.kind === 'project' ? record.target.projectId : null,
      worktree: record.worktree ?? undefined,
      pool: record.pool,
      lifetime: record.lifetime,
      roleRevision: record.roleRevision,
      revision: record.revision,
      readRevision: record.readRevision,
      unread: record.unread,
      // The sidebar's mark settles once the request is read, though it still waits.
      needsYou: record.unreadCredentialRequests > 0,
      createdAt: record.createdAt,
      updatedAt: record.updatedAt,
    }
  }

  /**
   * The conversation shows its metadata as the page holds it now, with the
   * page's changes over it: the model settings its record holds, whichever
   * page or device changed them last, its directory, workflow and plugins.
   * A record without a model leaves the page's own settings, which a send
   * writes to it. Its devices come whole with it, under their revision, and
   * one no newer than the page's changes nothing.
   */
  function followMetadata(conversation: Conversation): void {
    const shown = conversation.metadata.shown.value
    if (!shown || shown.role.revision < conversation.roleRevision) {
      return
    }
    conversation.cwd = shown.cwd
    conversation.workflow = shown.workflow
    conversation.turnSpeed = shown.turnSpeed
    conversation.suggestedReplies = shown.suggestedReplies
    conversation.unansweredChoices = shown.unansweredChoices
    const { role, assignment } = shown
    conversation.roleRevision = role.revision
    conversation.pool = role.kind === 'pool_worker' ? {
      projectId: role.projectId,
      workflowId: role.workflowId,
      number: role.number,
      profile: (assignment ? assignment.profile : role.defaultProfile) ?? undefined,
      round: assignment?.round,
      endedAt: assignment?.endedAt ?? undefined,
      outcome: assignment?.outcome ?? undefined,
      error: assignment?.error ?? undefined,
    } : undefined
    if (shown.model) {
      conversation.model = { ...shown.model }
    }
    conversation.attachedDevices.replace(shown.devices.devices, { revisions: { '': shown.devices.revision } })
    syncSubagents(conversation, shown.subagents ?? [])
  }

  /** Takes `metadata` as a read of the conversation's, as its lane or a read of it brings it, in the backend's run `run`. */
  function takeMetadata(conversation: Conversation, metadata: ConversationMetadata, run = product.snapshot?.run ?? null): void {
    if (metadata.lifetime !== conversation.lifetime || metadata.role.revision < conversation.roleRevision) {
      return
    }
    readingRole.delete(conversation.id)
    conversation.metadataRun = run
    conversation.metadata.replace(metadata)
  }

  /**
   * The entity tag of each metadata the lane or a read brought, by the
   * object the slot holds: a change the lane sends of its fields applies to
   * the metadata of its base tag alone, never to one a copy on disk or an
   * action's answer left.
   */
  const metadataTags = new WeakMap<ConversationMetadata, string>()

  /** `held` with the lane's `fields` changed, checked as the whole metadata is; null when the result is no metadata. */
  function changedMetadata(held: ConversationMetadata, fields: Record<string, FieldChange>): ConversationMetadata | null {
    const next: Record<string, unknown> = { ...held }
    for (const [name, change] of Object.entries(fields)) {
      // A field of a backend newer than the page, which its check drops.
      if (!(name in held)) {
        continue
      }
      if (change.kind === 'set') {
        next[name] = change.value
        continue
      }
      const list = next[name]
      if (!Array.isArray(list) || change.at + change.remove > list.length) {
        return null
      }
      next[name] = list.toSpliced(change.at, change.remove, ...change.insert)
    }
    const parsed = conversationMetadataSchema.safeParse(next)
    return parsed.success ? parsed.data : null
  }

  // Each conversation follows its metadata as the page shows it, in the same
  // step, whatever changed it: a read, the page's own change, or one left.
  watch(
    () => items.value.map((item) => [item, item.metadata.shown.value] as const),
    (now, before) => {
      const was = new Map(before ?? [])
      for (const [conversation, shown] of now) {
        if (shown !== was.get(conversation)) {
          followMetadata(conversation)
        }
      }
    },
    { flush: 'sync' },
  )

  /**
   * The settings the composer shows: the conversation's, with the first
   * usable model while it has none chosen.
   */
  function shownSettings(conversation: Conversation): ModelSettings {
    const pick = composerModel(resources.providerInfos, resources.models, conversation.model)
    if (!pick.providerId || !pick.modelId) {
      return conversation.model
    }
    return { ...conversation.model, providerId: pick.providerId, modelId: pick.modelId }
  }

  /**
   * A conversation as the sidebar's entry `record` lists it, with what only
   * the page knows of one without a record: `local`'s model settings,
   * workflow and directory.
   */
  function newConversation(
    record: Omit<ConversationSummary, 'work'>,
    local: { model?: ModelSettings, workflow?: WorkflowChoice, cwd?: string } = {},
  ): Conversation {
    return {
      ...listEntry(record),
      persistence: 'synced',
      status: summaryStatus(record.status),
      metadata: markRaw(new Slot<ConversationMetadata>()),
      metadataRun: null,
      agentsHeld: null,
      cwd: local.cwd ?? '',
      turnSpeed: null,
      suggestedReplies: null,
      unansweredChoices: [],
      workflows: null,
      history: EMPTY_TRANSCRIPT,
      shownAt: null,
      instructions: [],
      summaries: {},
      phase: 'idle',
      queue: [],
      pendingSteers: [],
      starting: null,
      pendingCalls: [],
      waitingSince: null,
      requestOutputs: {},
      model: local.model ?? initialModelSettings(),
      workflow: local.workflow ?? { type: 'default' },
      lastError: null,
      draft: '',
      draftShown: 0,
      comments: [],
      record: newRecord(),
      savedWrites: [],
      files: [],
      attachmentIds: [],
      pendingSends: [],
      delivered: [],
      removing: [],
      messageEdit: null,
      scroll: null,
      attachedDevices: markRaw(new Slot<AttachedDevice[]>([])),
      attachmentDescriptions: {},
      subagentAttachments: {},
      replyBlockFacts: {},
      subagentReplyBlocks: {},
      subagents: [],
      shownSubagent: null,
      turnStartedAt: null,
      sides: [],
      terminals: [],
      endedOutputs: {},
      load: 'loading',
      pendingAction: null,
      resuming: false,
      failures: {},
      contextUsage: null,
      cost: NO_COST,
      charts: {},
    }
  }

  /**
   * Keeps everything the conversation shows as its archive flag changes:
   *
   * - Archived, it lets its lane go, which the backend would close.
   * - Brought back, it connects again from the blocks it holds once the restore
   *   lands, or, opened while archived, starts its session then.
   *
   * Nothing is read again; a change of its draft held back while it was
   * archived is saved once the restore lands.
   */
  function followArchive(conversation: Conversation): void {
    if (!conversation.archived) {
      void Promise.resolve(archiving.get(conversation.id)).then(() => {
        if (!conversation.archived) {
          recordSync.changed(conversation)
        }
      })
    }
    const entry = cache.get(conversation.id)
    if (!entry) {
      return
    }
    if (conversation.archived) {
      entry.runtime?.suspend()
      return
    }
    if (entry.runtime) {
      void entry.runtime.connect().catch(() => {
        // A refused connection is the conversation's load state, which the
        // page shows with Retry; a suspend meanwhile ends it with nothing to say.
      })
      return
    }
    void entry.opening.then(async () => {
      if (cache.get(conversation.id) === entry && !entry.runtime && !conversation.archived) {
        await startSession(conversation, entry)
      }
    }).catch((error: unknown) => {
      // A failed opening already says so; a session that did not start says
      // so as an opening does.
      if (cache.get(conversation.id) === entry && !entry.controller.signal.aborted) {
        failOpening(conversation, error)
      }
    })
  }

  function takeSummary(current: Conversation, record: ConversationSummary, previous?: ConversationSummary): void {
    if ((current.lifetime && record.lifetime !== current.lifetime) || record.roleRevision < current.roleRevision) {
      return
    }
    const archiveChanged = current.archived !== record.archived
    // Other entries are shared with the last list. A newly synced draft may
    // still show its own title until the list speaks again.
    if (record !== previous || current.title !== record.title || archiveChanged) {
      Object.assign(current, listEntry(record))
    }
    // A session that knew better than the list may have disconnected since.
    const status = summaryStatus(record.status)
    if (current.status !== status && !cache.get(current.id)?.runtime?.connected) {
      current.status = status
    }
    if (archiveChanged) {
      followArchive(current)
    }
  }

  // A reconnect can skip both a deletion and a creation. Only a new
  // lifetime, never a lower role revision, replaces the whole page.
  function releaseInstance(item: Conversation): void {
    const { id } = item
    readingRole.delete(id)
    earlyReads.delete(id)
    madeHere.delete(id)
    cache.delete(id)
    copies.forget(id)
    history.release(item)
    recordSync.forget(item)
  }

  // Apply list changes in the same step so what follows a write sees them.
  watch(
    () => product.conversationSummaries,
    (conversations, before) => {
      if (!conversations) {
        return
      }
      const previous = items.value
      const held = byId.value
      const listed = new Set(conversations.map((record) => record.id))
      for (const item of previous) {
        if (item.persistence === 'synced' && !listed.has(item.id)) {
          // The list may arrive first. Keep a tab, its drafts and its
          // subscriptions alive until the server actually says it was deleted.
          if (item.id === product.activeConversationId || busyConversation(item)) {
            if (!heldUnlisted.has(item.id)) {
              heldUnlisted.set(item.id, item)
              void readRole(item)
            }
          }
        }
      }
      for (const id of deleted) {
        if (listed.has(id)) {
          deleted.delete(id)
        }
      }
      for (const id of missingUnlisted) {
        if (listed.has(id)) {
          missingUnlisted.delete(id)
        }
      }
      // New conversations before their first send, which only this page
      // has; they keep the front, in their own order.
      const local = previous.filter((item) => item.persistence !== 'synced' && !listed.has(item.id))
      const synced = conversations.map((record, index) => {
        heldUnlisted.delete(record.id)
        const current = held.get(record.id)
        if (!current) {
          return newConversation(record)
        }
        if (current.persistence === 'synced') {
          if (current.lifetime && current.lifetime !== record.lifetime) {
            releaseInstance(current)
            return newConversation(record)
          }
          takeSummary(current, record, before?.[index])
        }
        return current
      })
      const retainedUnlisted: Conversation[] = []
      for (const [id, item] of heldUnlisted) {
        if (listed.has(id) || (id !== product.activeConversationId && !busyConversation(item))) {
          heldUnlisted.delete(id)
        } else {
          retainedUnlisted.push(item)
        }
      }
      const next = [...local, ...synced, ...retainedUnlisted]
      // The same conversations in the same order are the same list: what
      // follows the list, every draft and the sidebar's rows, has nothing new.
      if (next.length !== previous.length || next.some((item, index) => item !== previous[index])) {
        items.value = next
      }
      const ids = new Set(next.map((item) => item.id))
      cache.retain(ids)
      // Keep an early read for the active address so opening an unlisted or finished pool worker reuses it.
      for (const id of earlyReads.keys()) {
        if (!ids.has(id) && id !== product.activeConversationId) {
          earlyReads.delete(id)
        }
      }
      openListed()
    },
    { flush: 'sync' },
  )

  /**
   * The conversation's draft as this web browser stores it, read through the
   * conversation's proxies: an effect that reads it deeply depends on each
   * value stored.
   */
  function draftOf(conversation: Conversation): SavedDraft {
    const local = conversation.persistence !== 'synced'
    // The web browser keeps the composer's text only while the backend does not
    // have it: a new conversation's, or a change not yet confirmed.
    const unsaved = local || recordSync.unsaved(conversation)
    const sending = sendingFileIds(conversation)
    // Each file once, under its id: the composer's message in the order of
    // its capsules, its comments', then those of the sends not yet accepted.
    const ids = new Set([...(unsaved ? [...conversation.attachmentIds, ...commentFileIds(conversation)] : []), ...sending])
    const files = filesById(conversation, [...ids])
    return {
      lifetime: conversation.lifetime || undefined,
      messageEdit: conversation.messageEdit,
      pendingSends: conversation.pendingSends,
      local:
        conversation.persistence === 'synced'
          ? null
          : {
              phase: conversation.persistence,
              conversation: {
                id: conversation.id,
                workspaceId: conversation.workspaceId,
                title: conversation.title,
                pinned: conversation.pinned,
                archived: conversation.archived,
                archivedAt: conversation.archivedAt,
                target: conversation.target,
                createdAt: conversation.createdAt,
                updatedAt: conversation.updatedAt,
              },
            },
      over: !local && unsaved ? recordSync.over(conversation) : null,
      text: unsaved ? conversation.draft : '',
      comments: unsaved ? conversation.comments : [],
      savedWrites: conversation.savedWrites,
      // A conversation with a record holds its model settings there.
      model: local ? conversation.model : null,
      // And its Workflow menu choice; Default goes unwritten.
      ...(local && conversation.workflow.type !== 'default' ? { workflow: conversation.workflow } : {}),
      files: files.map((file) =>
        isComposerFile(file)
          ? {
              kind: 'file',
              id: file.id,
              name: file.name,
              file: file.file,
              upload: file.upload,
              ...(file.claim ? { claim: { file: file.claim.file, picture: file.claim.picture } } : {}),
              ...(file.snippet ? { snippet: file.snippet } : {}),
            }
          : file,
      ),
      scroll: null,
    }
  }

  /**
   * The first row held and the row heights can change without the reader
   * moving. A tab still at the default end has no new place to save either.
   */
  function samePlace(previous: PersistedScrollState | null, state: PersistedScrollState): boolean {
    if (!state.anchor)
      return !previous?.anchor
    return previous?.anchor?.blockId === state.anchor.blockId &&
      previous.anchor.offsetPx === state.anchor.offsetPx &&
      previous.anchor.source?.block === state.anchor.source?.block &&
      previous.end === state.end
  }

  /** The list hands over a fresh snapshot, never a live table of row sizes. */
  function saveScroll(id: string, state: PersistedScrollState): void {
    const item = items.value.find((item) => item.id === id)
    if (!item || item.persistence === 'draft')
      return
    const previous = item.scroll
    item.scroll = markRaw(state)
    // Leaving an unchanged view must not undo progress in another tab.
    if (!samePlace(previous, state))
      changedPlaces.add(item)
    saveDrafts()
  }

  /**
   * Issue the writes now, including on pagehide. A tab that changed only
   * its reading place must not replace another tab's newer draft, or vice
   * versa. Compare before copying: the record can change without changing
   * anything this page needs to keep.
   */
  function saveDrafts(): void {
    if (steps > 0 || (!changedDrafts.size && !changedPlaces.size))
      return
    const userId = session.user?.id ?? product.snapshot?.user?.id
    if (!userId)
      return
    const current = lifetime
    for (const item of changedDrafts) {
      changedDrafts.delete(item)
      // Even input before the local read is a change from the first key.
      recordSync.changed(item)
      if (!restored.has(item.id))
        continue
      const draft = draftOf(item)
      const written = changedDraft(item.id, draft)
      if (written === null)
        continue
      const operation = isEmptyDraft(draft)
        ? deleteDraft(userId, item.id)
        : writeDraft(userId, item.id, plainCopy(draft))
      void operation.catch((error) => {
        if (current === lifetime && draftWatches.has(item) && savedDrafts.get(item.id) === written) {
          savedDrafts.delete(item.id)
          changedDrafts.add(item)
          storageError(error, 'save')
        }
      })
    }
    for (const item of changedPlaces) {
      changedPlaces.delete(item)
      const scroll = item.scroll!
      void writeScroll(userId, item.id, scroll).catch((error) => {
        if (current === lifetime && draftWatches.has(item) && samePlace(item.scroll, scroll)) {
          changedPlaces.add(item)
          storageError(error, 'save')
        }
      })
    }
  }

  /**
   * Writes, as the page closes, each composer's text the backend does not
   * have yet, and the messages on their way, where the web browser writes
   * at once; the IndexedDB writes still under way may be lost with the page.
   */
  function keepLastWords(): void {
    const userId = session.user?.id
    if (!userId) {
      return
    }
    for (const item of items.value) {
      if (!restored.has(item.id)) {
        continue
      }
      const unsaved = item.persistence !== 'synced' || recordSync.unsaved(item)
      if (!unsaved && !item.pendingSends.length && !item.savedWrites.length) {
        continue
      }
      // The record's form without the files' bytes, which this storage cannot hold.
      const { pendingSends, files, savedWrites } = draftOf(item)
      const sending = sendingFileIds(item)
      writeLastWords(userId, item.id, {
        lifetime: item.lifetime || undefined,
        composer: unsaved
          ? {
              over: item.persistence === 'synced' ? recordSync.over(item) : null,
              text: item.draft,
              attachmentIds: [...item.attachmentIds],
            }
          : null,
        pendingSends,
        savedWrites,
        files: files
          .filter((file) => sending.has(file.id))
          .map((file) => (file.kind === 'file' ? { kind: 'file', id: file.id, name: file.name, file: null, upload: file.upload, ...(file.snippet ? { snippet: file.snippet } : {}) } : file)),
      })
    }
  }

  /**
   * The shape saved, or null if unchanged since this page last saved or
   * restored it. Compare each file by its ID, name, and upload, not its bytes.
   */
  function changedDraft(id: string, draft: SavedDraft): string | null {
    const shape = JSON.stringify(draft)
    if (savedDrafts.get(id) === shape) {
      return null
    }
    savedDrafts.set(id, shape)
    return shape
  }

  async function restoreLocalDrafts(): Promise<void> {
    const userId = session.user?.id
    if (!userId) {
      return
    }
    const signal = lifetime.signal
    try {
      const drafts = await readLocalDrafts(userId)
      signal.throwIfAborted()
      for (const draft of drafts) {
        if (
          !draft.local || isEmptyDraft(draft) ||
          items.value.some((item) => item.id === draft.local?.conversation.id)
        ) {
          continue
        }
        const conversation = newConversation({
          ...draft.local.conversation,
          archivedAt: draft.local.conversation.archivedAt ?? null,
          workspaceId: draft.local.conversation.workspaceId ?? useWorkspaces().current ?? '',
          // A draft is created where the page chose, never in a worktree.
          worktree: null,
          scheduled: false,
          credentialRequests: 0,
          unreadCredentialRequests: 0,
          status: 'idle',
          revision: 0,
          lifetime: '',
          roleRevision: 0,
          readRevision: 0,
          unread: null,
        })
        conversation.persistence = draft.local.phase
        conversation.load = 'ready'
        // Drafts lead the list, newest first, whether the channel's state
        // is here yet or not.
        const index = items.value.findIndex((item) =>
          item.persistence === 'synced' || item.createdAt < conversation.createdAt)
        items.value.splice(index < 0 ? items.value.length : index, 0, conversation)
        const restoredConversation = items.value.find(
          (item) => item.id === conversation.id,
        )!
        await restoreDraft(restoredConversation, signal, draft)
      }
    } catch (error) {
      if (!signal.aborted) {
        storageError(error, 'restore')
      }
    }
  }

  function initialize(): void {
    const signal = lifetime.signal
    restoringLocalDrafts.value = true
    // The start never waits on the web browser's storage: the drafts of the
    // new conversations join the list when it answers.
    product.start()
    void restoreLocalDrafts().then(() => {
      if (!signal.aborted) {
        restoringLocalDrafts.value = false
        // The address may name one of them, shown before they were back.
        openListed()
      }
    })
  }

  function forgetDeleted(id: string): void {
    const current = byId.value.get(id)
    if (current) {
      releaseInstance(current)
    }
    earlyReads.delete(id)
    heldUnlisted.delete(id)
    deleted.add(id)
    items.value = items.value.filter((item) => item.id !== id)
  }

  // A role can change while the project still has exactly as many workers.
  // Use the ordered sync events, not counts or an ordering of opaque tags.
  watch(() => product.listingChange, (event) => {
    if (!event) {
      return
    }
    if (event.type === 'snapshot') {
      // A missed deletion and an unchanged private role are both absent.
      for (const item of heldUnlisted.values()) {
        void readRole(item)
      }
      return
    }
    const id = event.type === 'conversation' ? event.conversation.id : event.id
    const item = byId.value.get(id)
    if (event.type === 'conversation_deleted') {
      if (item || heldUnlisted.has(id) || product.activeConversationId === id) {
        forgetDeleted(id)
      }
      return
    }
    if (!item) {
      return
    }
    if (event.type === 'conversation_unlisted' && item.lifetime !== event.lifetime) {
      void readRole(item)
      return
    }
    if (event.type === 'conversation_unlisted' && event.revision > item.roleRevision) {
      item.roleRevision = event.revision
      item.pool = undefined
    }
    if (item.id === product.activeConversationId && !cache.get(id)?.runtime?.connected && item.metadata.shown.value && readingRole.get(id)?.revision !== item.roleRevision) {
      void readRole(item)
    }
  }, { flush: 'sync' })

  watch(() => product.snapshot?.projects, (projects, previous) => {
    if (!projects || !previous) {
      return
    }
    for (const item of items.value) {
      const entry = cache.get(item.id)
      const owner = item.pool?.projectId ?? privateRole(item)?.projectId ?? item.projectId
      if (item.persistence !== 'synced' || !owner || !entry || entry.runtime?.connected) {
        continue
      }
      if (item.id === product.activeConversationId) {
        if (item.metadata.shown.value) {
          void readRole(item)
        }
      } else if (!entry.runtime && projects.find((p) => p.id === owner)?.pool?.workflowId !== previous.find((p) => p.id === owner)?.pool?.workflowId) {
        cache.delete(item.id)
      }
    }
  })

  async function readRole(item: Conversation): Promise<void> {
    const { id } = item
    const read = { revision: item.roleRevision }
    readingRole.set(id, read)
    try {
      const fetched = await fetchConversation(id, lifetime.signal, false)
      if (readingRole.get(id) !== read || byId.value.get(id) !== item) {
        return
      }
      const record = fetched.detail.conversation
      if (heldUnlisted.has(id) && item.lifetime !== record.lifetime) {
        releaseInstance(item)
        const next = newConversation(record)
        items.value = items.value.map((other) => other === item ? next : other)
        heldUnlisted.set(id, byId.value.get(id)!)
        openListed()
        return
      }
      if (!cache.get(id)?.runtime?.connected) {
        takeSummary(item, record)
        takeMetadata(item, fetched.detail.metadata)
        metadataTags.set(fetched.detail.metadata, fetched.detail.metadataTag)
      }
    } catch (error) {
      if (readingRole.get(id) === read && heldUnlisted.has(id) && errorCode(error) === 'conversation_not_found') {
        forgetDeleted(id)
      }
    } finally {
      if (readingRole.get(id) === read) {
        readingRole.delete(id)
      }
    }
  }

  /**
   * Opens the conversation the address names once the list has it, unless
   * its opening failed, which waits for Retry.
   */
  function openListed(): void {
    const id = product.activeConversationId
    const active = id === null ? undefined : byId.value.get(id)
    if (active && active.load !== 'failed' && !cache.get(active.id)) {
      void activate(active.id)
    } else if (
      id !== null
      && !active
      && !deleted.has(id)
      && !missingUnlisted.has(id)
      && loadingUnlisted.value !== id
      && product.snapshot
    ) {
      void activate(id)
    }
  }

  // Each composer follows only its own draft. Its files and pending sends
  // can still change after the view that opened it has gone.
  function watchDraft(item: Conversation): void {
    if (draftWatches.has(item))
      return
    const stop = draftScope.run(() => watch(() => draftOf(item), () => {
      changedDrafts.add(item)
      saveDrafts()
    }, { flush: 'sync', deep: true }))!
    draftWatches.set(item, stop)
  }

  watch(() => items.value.slice(), (now) => {
    const present = new Set(now)
    for (const [item, stop] of draftWatches) {
      if (!present.has(item)) {
        stop()
        draftWatches.delete(item)
        changedDrafts.delete(item)
        changedPlaces.delete(item)
        restored.delete(item.id)
        savedDrafts.delete(item.id)
      }
    }
  }, { flush: 'sync' })

  /**
   * Makes `change` as one step of the drafts this web browser keeps: the
   * drafts are saved once it is whole, never from the state halfway through
   * it, such as a message both in the composer and on its way, which a
   * reload at that moment would restore with its files twice.
   */
  function atOnce<T>(change: () => T): T {
    steps += 1
    let made: T
    try {
      made = change()
    } finally {
      steps -= 1
    }
    saveDrafts()
    return made
  }

  /** Between receiving a draft and showing it, the old text looks like a local edit. */
  function receiveDraft(conversation: Conversation, draft: ConversationDraft): void {
    atOnce(() => recordSync.receiveDraft(conversation, draft))
  }

  /**
   * Whether the user changed the composer since the conversation opened: a
   * synced conversation's composer may show the backend's draft, read
   * meanwhile, which is no change of theirs.
   */
  function typedIn(conversation: Conversation): boolean {
    return conversation.persistence === 'synced'
      ? recordSync.unsaved(conversation)
      : conversation.draft !== '' || conversation.comments.length > 0 || conversation.attachmentIds.length > 0
  }

  async function restoreDraft(
    conversation: Conversation,
    signal: AbortSignal,
    saved?: SavedDraft,
  ): Promise<void> {
    watchDraft(conversation)
    if (restored.has(conversation.id) || !session.user) {
      return
    }
    // What the page restores from the web browser's storage, which answers when
    // it does: the conversation is open and typeable meanwhile, so each part
    // fills in only what the user has not set since.
    let sends: Conversation['pendingSends'] = []
    let writes: SavedDraft['savedWrites'] = []
    let files: ProductAttachment[] = []
    let composer: { text: string; comments: WaitingComment[]; over: number | null; attachmentIds: string[] } | null = null
    let typed = false
    try {
      const { draft, scroll } = saved
        ? { draft: saved, scroll: saved.scroll }
        : await readDraft(session.user.id, conversation.id)
      signal.throwIfAborted()
      if (restored.has(conversation.id)) {
        // Another call of this restore came first.
        return
      }
      typed = typedIn(conversation)
      const same = !draft?.lifetime || draft.lifetime === conversation.lifetime
      if (same && !conversation.scroll && scroll)
        conversation.scroll = markRaw(scroll)
      if (same && draft) {
        // A message whose answer the page did not hear is still on its way,
        // as a message: the backend may hold it already. One refused stays not
        // delivered.
        sends = draft.pendingSends.map((pending) => ({ ...pending, way: 'send' }))
        if (conversation.messageEdit === null) {
          conversation.messageEdit = restoreMessageEdit(draft.messageEdit ?? null)
        }
        // A draft holds model settings only for a conversation without a
        // record.
        if (draft.model && conversation.persistence !== 'synced') {
          conversation.model = draft.model
        }
        if (draft.workflow && conversation.persistence !== 'synced') {
          conversation.workflow = draft.workflow
        }
        writes = draft.savedWrites
        files = draft.files.map(savedAttachment)
        // The composer's text is here only when the backend does not have
        // it; a synced conversation's composer shows the backend's draft
        // otherwise, once read.
        if (conversation.persistence !== 'synced' || draft.over !== null) {
          const others = new Set([...sendingFileIds({ pendingSends: sends }), ...commentFileIds(draft)])
          composer = {
            text: draft.text,
            comments: draft.comments,
            over: draft.over,
            // The files of the message, in the order of its capsules; the rest
            // are its comments' and those of the sends not yet accepted.
            attachmentIds: files.filter((file) => !others.has(file.id)).map((file) => file.id),
          }
        }
      }
      // What a page of the conversation held as it closed is newer than the
      // record, whose last writes may not have made it.
      const words = takeLastWords(session.user.id, conversation.id)
      if (words && (!words.lifetime || words.lifetime === conversation.lifetime)) {
        // The messages on their way then; a file of theirs the record lacks
        // is known by its upload, or is gone.
        sends = words.pendingSends.map((pending) => ({ ...pending, way: 'send' }))
        writes = words.savedWrites
        files = [
          ...files,
          ...words.files.filter((file) => !files.some((held) => held.id === file.id)).map(savedAttachment),
        ]
        const sending = sendingFileIds({ pendingSends: sends })
        if (words.composer) {
          composer = {
            text: words.composer.text,
            comments: composer?.comments ?? [],
            over: words.composer.over ?? composer?.over ?? null,
            attachmentIds: words.composer.attachmentIds.filter((id) => files.some((file) => file.id === id)),
          }
        } else if (composer) {
          // The composer's text is the backend's: a file the record held for
          // it was the sent message's.
          composer.attachmentIds = composer.attachmentIds.filter((id) => !sending.has(id))
        }
      }
      // The composer's text the backend's draft has replaced since, or the one
      // the user typed meanwhile, stays.
      const revision = conversation.record.revision('draft')
      const replaced = composer?.over != null && composer.over !== OVER_ANY && revision >= 0 && composer.over !== revision
      if (composer && !typed && !replaced) {
        // Before the draft is read, the read says whether the backend took
        // the composer (`receiveDraft`); once read, the composer is a change
        // of the draft shown, as typing is.
        if (composer.over !== null && revision < 0) {
          recordSync.restore(conversation, composer.over)
        }
        conversation.draft = composer.text
        conversation.comments = composer.comments
        conversation.attachmentIds = composer.attachmentIds
      } else {
        // Only the files of the messages on their way come back.
        const sending = sendingFileIds({ pendingSends: sends })
        files = files.filter((file) => sending.has(file.id))
      }
      conversation.pendingSends = joined(sends, conversation.pendingSends)
      conversation.savedWrites = joined(writes, conversation.savedWrites)
      conversation.files = joined(files, conversation.files)
      // A message on its way from the list keeps it out of the list.
      for (const pending of sends) {
        if (pending.saved) {
          recordSync.hideSent(conversation, pending.saved, pending.id)
        }
      }
    } catch (error) {
      signal.throwIfAborted()
      typed = typedIn(conversation)
      storageError(error, 'restore')
    }
    restored.add(conversation.id)
    if (typed) {
      // What the user typed meanwhile is not in storage: it is saved now.
      changedDrafts.add(conversation)
      saveDrafts()
    } else {
      // The page starts from what storage held: saving the restored draft
      // unchanged could only replace a newer one another tab saved since.
      changedDraft(conversation.id, draftOf(conversation))
    }
    // A Save the backend did not confirm goes again, and shows meanwhile; once
    // answered, the stored draft lets it go.
    for (const write of writes) {
      void writeSaved(conversation, write)
    }
    // A file of a message not delivered whose upload did not finish failed
    // with it: its capsule says so, as before the page closed, and only the
    // dock's Retry uploads it again. One with nothing to upload from is gone,
    // which it says already.
    const undelivered = new Set(sends.flatMap((pending) => pending.error === null ? [] : pending.fileIds))
    const brought = new Set(files.map((file) => file.id))
    for (const file of conversation.files.filter((held) => brought.has(held.id))) {
      if (undelivered.has(file.id) && isComposerFile(file) && !file.upload && (file.file || file.claim)) {
        applyAttachmentUpdate(file, { phase: 'failed' })
      }
    }
    for (const file of conversation.files.filter((held) => brought.has(held.id))) {
      if (isComposerFile(file) && !file.upload && !undelivered.has(file.id)) {
        // A pasted file whose attaching the page did not see end attaches
        // again, and falls back as a paste does. Any other failure its capsule
        // shows, with Retry.
        const claimed = !!file.claim
        void uploadInComposer(file).then((uploaded) => {
          if (!uploaded && claimed && !file.file) {
            unattached(conversation, file)
          }
        })
      }
    }
    // Each message still on its way goes again with its id once the session
    // is open, which takes it once: one the backend already holds is not
    // sent twice, and only its answer ends it, taken or refused.
    for (const pending of sends) {
      if (pending.error === null) {
        void deliverInOrder(conversation, conversation.pendingSends.find((held) => held.id === pending.id) ?? pending)
      }
    }
  }

  /**
   * A pasted file the paste could not use, with no picture to upload in its
   * place: its name stands where its capsule stood in the composer, and a
   * toast says so. A file of a message sent meanwhile stays; its bubble says
   * it was not delivered.
   */
  function unattached(conversation: Conversation, file: ProductAttachment): void {
    const named = (text: string, ids: readonly string[]) => {
      const doc = parseTypedMarkdown(text, ids.map((id) => ({ id })))
      for (const block of doc.content ?? []) {
        block.content = block.content?.map((node) =>
          node.type === 'attachment' && node.attrs?.['capsule']?.id === file.id ? { type: 'text', text: file.name } : node)
      }
      return serializeTypedMarkdown(doc).markdown
    }
    if (conversation.attachmentIds.includes(file.id)) {
      conversation.draft = named(conversation.draft, conversation.attachmentIds)
      arrangeFiles(conversation, conversation.attachmentIds.filter((id) => id !== file.id))
      conversation.draftShown += 1
    } else if (commentFileIds(conversation).includes(file.id)) {
      setComments(conversation, conversation.comments.map((comment) => comment.content.fileIds.includes(file.id)
        ? { ...comment, content: { text: named(comment.content.text, comment.content.fileIds), fileIds: comment.content.fileIds.filter((id) => id !== file.id) } }
        : comment))
      removeFile(conversation, file.id)
    } else {
      return
    }
    const toast = missingFilesToast([file.name])
    if (toast) {
      showToast({ ...toast, tone: 'danger' })
    }
  }

  /** A file of a draft this web browser kept, as the composer carries it. */
  function savedAttachment(file: SavedFile | Extract<ProductAttachment, { kind: 'reference' }>): ProductAttachment {
    if (file.kind === 'reference') {
      return file
    }
    return {
      ...(file.file
        ? composerAttachmentFromFile(file.file)
        : { src: file.upload ? blobPicture(file.upload) : file.claim ? blobPicture(file.claim.file) : undefined }),
      ...file,
      // A file with no upload and nothing to make one from is gone.
      phase: file.upload ? 'ready' : file.claim ? 'attaching' : file.file ? 'uploading' : 'missing',
    }
  }

  /**
   * A file of a draft the backend holds, as the composer carries it: the one
   * the composer already has for the same upload or remote file, or a new
   * one known by its upload alone.
   */
  function draftAttachment(conversation: Conversation, file: DraftFile): ProductAttachment {
    if (file.type === 'upload') {
      const carried = conversation.files.find(
        (item) => isComposerFile(item) && item.upload?.id === file.ref,
      )
      const upload = { id: file.ref, mediaType: file.mediaType, sha256: file.sha256 }
      return carried ?? {
        kind: 'file',
        id: file.ref,
        name: file.fileName,
        src: blobPicture(upload),
        phase: 'ready',
        ...(file.snippet ? { snippet: file.snippet } : {}),
        file: null,
        upload,
      }
    }
    const carried = conversation.files.find(
      (item) => item.kind === 'reference' && item.deviceId === file.deviceId && item.path === file.path,
    )
    const device =
      conversation.attachedDevices.shown.value?.find((attached) => attached.deviceId === file.deviceId)?.name ??
      resources.deviceById(file.deviceId)?.name ??
      file.deviceId
    return carried ?? { ...composerRemoteAttachment({ device, path: file.path }), deviceId: file.deviceId }
  }

  /** Shows `writing` in the conversation's composer, from outside: another page's draft, a restored one, or what the slot shows. */
  function showWriting(conversation: Conversation, writing: Writing): void {
    const files = writing.files.map((file) => draftAttachment(conversation, file))
    const commentFiles: ProductAttachment[] = []
    conversation.draft = writing.text
    conversation.comments = writing.comments.map(({ content, ...comment }): WaitingComment => {
      const own = content.files.map((file) => draftAttachment(conversation, file))
      commentFiles.push(...own)
      return { ...comment, content: { text: content.text, fileIds: own.map((file) => file.id) } }
    })
    uploads.showFiles(conversation, files, commentFiles)
    conversation.draftShown += 1
  }

  /**
   * Puts `message`, files included, in the composer before what it holds,
   * whose files may still be uploading, which `showWriting` would let go.
   */
  function prependToComposer(conversation: Conversation, message: Message): void {
    const files = message.files.map((file) => draftAttachment(conversation, file))
    conversation.draft = conversation.draft.trim() === '' ? message.text : `${message.text}\n\n${conversation.draft}`
    conversation.files = [...files, ...conversation.files.filter((held) => !files.some((file) => file.id === held.id))]
    conversation.attachmentIds = [...files.map((file) => file.id), ...conversation.attachmentIds]
    conversation.draftShown += 1
  }

  /**
   * Changes the comments waiting in the conversation's draft, which the draft
   * saves at once, a change made in one step rather than typed.
   */
  function setComments(conversation: Conversation, comments: WaitingComment[]): void {
    if (conversation.archived) {
      return
    }
    const had = commentFileIds(conversation)
    conversation.comments = comments
    // The files of a comment that went go with it.
    uploads.letGo(conversation, had)
    saveDrafts()
    void recordSync.save(conversation).catch((error) => report('failures.saveDraft', t('failures.saveDraft'), error))
  }

  /**
   * The files of the messages the conversation's page writes beside the
   * composer's, a comment's or a side question's, which it takes, uploads and
   * pastes as the composer does, among the conversation's (`MessageFiles`).
   */
  function messageFilesOf(conversation: Conversation): MessageFiles {
    const file = (id: string) => conversation.files.find((each) => each.id === id)
    return {
      add: (files) => addFiles(conversation, files).map(composerCapsule),
      capsules: (ids) => filesById(conversation, ids).map((each) => composerCapsule(referenced(each))),
      transfers: {
        transfer: (id) => {
          const item = file(id)
          return item ? composerTransfer(item) : undefined
        },
        carries: (id) => file(id) !== undefined,
        retry: (id) => retryFile(conversation, id),
        current: (id) => {
          const item = file(id)
          return item ? composerCapsule(referenced(item)) : undefined
        },
      },
      paste: pasteHost(conversation),
      hold: (editor, ids) => uploads.hold(conversation, editor, ids),
    }
  }

  /** How the conversation's side questions write their messages (`SideWriting`). */
  function sideWriting(conversation: Conversation): SideWriting {
    return {
      files: messageFilesOf(conversation),
      content: (message) => writtenContent(conversation, message.text, message.fileIds),
    }
  }

  /** What the replies' comments do in the conversation's draft (`ReplyCommenting`). */
  function commenting(conversation: Conversation): ReplyCommenting {
    return {
      get waiting() {
        return conversation.comments
      },
      get edited() {
        const edit = conversation.messageEdit
        if (edit?.kind !== 'message' || edit.phase === 'regenerating') {
          return null
        }
        return {
          blockId: edit.request.targetBlockId,
          comments: editComments(edit),
          // Delete takes a comment out of the edit while it can be changed.
          ...(edit.phase === 'editing'
            ? { remove: (id: string) => {
                if (conversation.messageEdit?.kind === 'message') {
                  conversation.messageEdit = changeEditComments(conversation.messageEdit, (comments) => comments.filter((each) => each.id !== id))
                }
              } }
            : {}),
        }
      },
      files: messageFilesOf(conversation),
      add: (comment) => setComments(conversation, [...conversation.comments, comment]),
      sendNow: (comment) => void sendComment(conversation, comment),
      edit: (id, content) => setComments(conversation, conversation.comments.map((each) => (each.id === id ? { ...each, content } : each))),
      move: (id, on) => setComments(conversation, conversation.comments.map((each) => (each.id === id ? { ...each, on } : each))),
      remove: (id) => setComments(conversation, conversation.comments.filter((each) => each.id !== id)),
    }
  }

  /**
   * The questions that wait for the user's pick, in reading order. An answer the transcript holds counts before the backend
   * lists its question as answered.
   */
  function openQuestions(conversation: Conversation): CommentPlace[] {
    if (conversation.unansweredChoices.length === 0) {
      return []
    }
    return openChoices(conversation.unansweredChoices, [
      ...conversation.history.windows.flatMap((window) => window.blocks).flatMap(blockComments),
      ...conversation.comments,
      ...conversation.pendingSends.flatMap((send) => send.comments),
      ...conversation.delivered.flatMap((send) => send.comments),
      ...[...conversation.queue, ...conversation.pendingSteers, ...(conversation.starting ? [conversation.starting] : [])]
        .flatMap((message) => message.comments ?? []),
    ])
  }

  /** What answering the replies' questions does in the conversation (`ReplyChoosing`). */
  function choosing(conversation: Conversation): ReplyChoosing {
    return {
      get unanswered() {
        return conversation.unansweredChoices
      },
      get open() {
        return openQuestions(conversation)
      },
      answer: (answer, waits) => {
        setComments(conversation, [...conversation.comments.filter((comment) => comment.id !== answer.id), answer])
        // The last answer sends them all, unless the message holds something
        // the user still writes.
        const unfinished = waits
          || conversation.messageEdit !== null
          || !isEmptyMessage(conversation.draft, conversation.attachmentIds.length)
          || conversation.comments.some((comment) => !isAnswer(comment))
        if (!unfinished && openQuestions(conversation).length === 0) {
          void send(conversation, chooseSendWay(agentWorks(conversation.phase, conversation.pendingSends), preferences.sendWhileRunning, false))
        }
      },
      ignore: (place) => void ignoreQuestion(conversation, place),
    }
  }

  /** × on a question: it leaves the count at once, and comes back when the backend did not take it. */
  async function ignoreQuestion(conversation: Conversation, { blockId, number }: ChoicesPlace): Promise<void> {
    const mark = (ignored: boolean) => {
      conversation.unansweredChoices = conversation.unansweredChoices.map((each) =>
        each.blockId === blockId && each.number === number ? { ...each, ignored } : each)
    }
    mark(true)
    try {
      await reportIgnoredChoices(conversation.id, { blockId, number })
    } catch (error) {
      mark(false)
      report('failures.ignoreChoices', t('failures.ignoreChoices'), error)
    }
  }

  /** The waiting comments a change at `blockId` replaces the replies of (`commentsReplaced`). */
  function commentsAfter(conversation: Conversation, blockId: string): string[] {
    return commentsReplaced(conversation.history, conversation.comments, blockId)
  }

  /**
   * The replies the comments `ids` were on left the path: the comments go
   * with them, and a toast says how many.
   */
  function dropReplaced(conversation: Conversation, ids: readonly string[]): void {
    const gone = conversation.comments.filter((comment) => ids.includes(comment.id))
    if (gone.length === 0) {
      return
    }
    setComments(conversation, conversation.comments.filter((comment) => !ids.includes(comment.id)))
    showToast({
      title: t('commentsReplaced', { count: gone.length }, gone.length),
      tone: 'neutral',
    })
  }

  /** × on a pill of the composer: the waiting comments `gone` picks out go. */
  function clearComments(conversation: Conversation, gone: (comment: WaitingComment) => boolean): void {
    setComments(conversation, conversation.comments.filter((comment) => !gone(comment)))
  }


  /** Where a conversation's edit is kept while it is sent, and the session it is sent to. */
  function editHost(conversation: Conversation): MessageEditHost {
    return {
      get: () => conversation.messageEdit,
      set: (state) => { conversation.messageEdit = state },
      version: () => cache.get(conversation.id)?.runtime?.transcriptVersion() ?? null,
      send: async (request, regenerate) => {
        const replaced = commentsAfter(conversation, request.targetBlockId)
        if (regenerate) {
          const { operationId, targetBlockId, version } = request
          await (await runtimeFor(conversation)).regenerate({ operationId, targetBlockId, version })
        } else {
          const edit = sentEditRequest(request)
          const runtime = await runtimeFor(conversation)
          await runtime.editAndSend(edit)
        }
        dropReplaced(conversation, replaced)
      },
    }
  }

  /**
   * Shows the conversation `id`, or none. `newConversation`: the address is
   * a new conversation's, as its history entry says, so it has no record to
   * read before its first send.
   */
  async function activate(id: string | null, options: { newConversation?: boolean } = {}): Promise<void> {
    const previous = items.value.find(
      (item) => item.id === product.activeConversationId,
    )
    if (previous && previous.id !== id && isEmptyDraft(previous)) {
      saveDrafts()
      items.value = items.value.filter((item) => item !== previous)
      cache.delete(previous.id)
    }
    if (previous && previous.id !== id && heldUnlisted.has(previous.id) && !busyConversation(previous)) {
      heldUnlisted.delete(previous.id)
      items.value = items.value.filter((item) => item !== previous)
      cache.delete(previous.id)
    }
    product.activeConversationId = id
    if (previous && previous.id !== id) {
      history.release(previous)
    }
    let conversation = items.value.find((item) => item.id === id)
    if (id && !heldUnlisted.has(id)) {
      shownRecently.splice(0, shownRecently.length, id, ...shownRecently.filter((each) => each !== id).slice(0, KEPT_CONVERSATIONS - 1))
    }
    if (id) {
      letGoBeyondKept()
    }
    if (!conversation) {
      if (!id || options.newConversation || deleted.has(id)) {
        return
      }
      if (!product.snapshot) {
        // The first load reads the conversation its address names by its id,
        // before the channel's first state names it, but not a new
        // conversation's, which has no record before its first send.
        if (!earlyReads.has(id)) {
          earlyReads.set(id, startEarlyReads(id))
        }
        return
      }
      // Snapshot is ready, so `id` is not in the sidebar list (for example a
      // subagent conversation opened directly at `/chat/<id>`). Fetch once and
      // hold it temporarily while active.
      if (missingUnlisted.has(id) || loadingUnlisted.value === id) {
        return
      }
      loadingUnlisted.value = id
      try {
        const reads = earlyReads.get(id) ?? startEarlyReads(id)
        earlyReads.set(id, reads)
        const fetched = await reads.conversation
        if (!fetched || product.activeConversationId !== id) {
          if (!fetched) {
            missingUnlisted.add(id)
            earlyReads.delete(id)
          }
          return
        }
        if (deleted.has(id)) {
          return
        }
        // The summary lane may already have promoted this conversation.
        if (!byId.value.has(id)) {
          const created = newConversation(fetched.detail.conversation)
          items.value = [...items.value, created]
          heldUnlisted.set(id, byId.value.get(id)!)
        }
        takeFetched(id, fetched)
        conversation = items.value.find((item) => item.id === id)
      } catch (error) {
        earlyReads.delete(id)
        if (error instanceof ApiError && error.status === 404) {
          missingUnlisted.add(id)
        }
        return
      } finally {
        if (loadingUnlisted.value === id) {
          loadingUnlisted.value = null
        }
      }
      if (!conversation || product.activeConversationId !== id) {
        return
      }
    }
    watchDraft(conversation)
    pageLog.info('conversation.activated', {
      previous: previous?.id ?? null,
      held: cache.get(conversation.id) !== undefined,
      load: conversation.load,
      persistence: conversation.persistence,
      rows_held: latestBlocks(conversation.history).length,
    }, conversation.id)
    if (conversation.persistence === 'synced') {
      copies.opened(conversation.id)
    }
    // A conversation the page shows already stays shown while it opens: the
    // first send opens the record it just created, and the composer the user
    // sent from must stay where it is, with the focus in it.
    if (!cache.get(conversation.id) && conversation.load !== 'ready') {
      if (conversation.persistence === 'synced') {
        startLoading(conversation)
      } else {
        conversation.load = 'ready'
      }
    }
    try {
      await cache.open(conversation.id, (entry) => loadConversation(conversation, entry))
      // Navigation retries a connection whose opening failed, without
      // refetching REST history; an open one is kept as it is, and an
      // archived one has none.
      if (!conversation.archived) {
        await cache.get(conversation.id)?.runtime?.connect()
      }
    } catch {
      // The failure is the conversation's load state: the pane or the
      // transcript's tail notice tells it, with Retry.
    }
  }

  async function reloadSession(id: string): Promise<void> {
    cache.delete(id)
    await activate(id)
  }

  /**
   * The reads the first load started for the conversation its address names,
   * before the channel's first state named it, which its opening takes: the
   * conversation with its lists and draft, and the root's latest page with
   * the one before it.
   */
  const earlyReads = new Map<string, EarlyReads>()
  /**
   * What each opening shows of its conversation from the copy on disk, with
   * the transcript shown, which its client follows from while the page shows
   * that transcript still; null once the client opened without it. An
   * opening is named by its cache entry's signal, so what it kept goes with
   * the entry.
   */
  const shownCopies = new WeakMap<AbortSignal, { held: ConversationHeld, transcript: HeldTranscript } | null>()
  /** Conversations whose record this page just created, which their opening does not read back. */
  const madeHere = new Set<string>()
  // A creation can confirm the first message before the opening shows it.
  // Only that message is known to precede a partial first read.
  const takenAtCreation = new WeakSet<PendingSend>()

  /**
   * The client's options for the conversation `id`: the reads of what it
   * follows, and the frames of the conversation itself its lane sends beside
   * its agents', its metadata, its lists and its draft, which the page decodes
   * against the backend's schema.
   */
  function clientOptions(conversation: Conversation): ConversationClientOptions {
    const { id } = conversation
    return {
      reader: conversationReader(id),
      copiesThrough: () => copiesThrough(conversation.attachmentDescriptions),
      logged: (event, fields) => pageLog.info(event, fields, id),
      unapplied: (node, reason) => {
        // A change the page could not apply goes to the server's log, as the
        // page reads what it follows again.
        reportError(
          node === null ? t('failures.readAgents') : t('failures.readMessages'),
          new Error(`A change of ${node ?? 'the agents'} did not follow what the page holds (${reason})`),
          { site: node === null ? 'failures.readAgents' : 'failures.readMessages', conversation: id },
        )
      },
      understands: ['metadata_changed'],
      conversationFrame: (frame: unknown) => {
        const parsed = conversationFrameSchema.safeParse(frame)
        if (!parsed.success) {
          return null
        }
        const data = parsed.data
        if (byId.value.get(id) !== conversation) {
          return { apply: () => {} }
        }
        switch (data.type) {
          case 'conversation':
            return {
              apply: () => {
                takeMetadata(conversation, data.metadata)
                metadataTags.set(data.metadata, data.etag)
              },
              tagged: { value: 'metadata', tag: data.etag },
            }
          case 'metadata_changed': {
            const held = conversation.metadata.read.value
            const tag = held ? metadataTags.get(held) : undefined
            // A read during the connection brought the metadata already.
            if (tag === data.etag) {
              return { apply: () => {}, tagged: { value: 'metadata', tag: data.etag } }
            }
            if (!held || tag !== data.base) {
              return { apply: () => {}, refollow: { value: 'metadata', reason: 'base' } }
            }
            const next = changedMetadata(held, data.fields)
            if (!next) {
              return { apply: () => {}, refollow: { value: 'metadata', reason: 'unapplied' } }
            }
            return {
              apply: () => {
                takeMetadata(conversation, next)
                metadataTags.set(next, data.etag)
              },
              tagged: { value: 'metadata', tag: data.etag },
            }
          }
          case 'saved':
            return { apply: () => recordSync.receiveSaved(conversation, data.saved), tagged: { value: 'saved', tag: data.etag } }
          case 'workflows':
            return { apply: () => { conversation.workflows = data.workflows }, tagged: { value: 'workflows', tag: data.etag } }
          // The share dialog reads the shares when it opens.
          case 'shares':
            return { apply: () => {} }
          case 'attachments':
            return { apply: () => describeAttachments(conversation, data.attachments, { through: data.copiesThrough }) }
          // A draft no newer than the one held, as this page's own save's,
          // which its answer's revision already holds, changes nothing.
          case 'draft':
            return { apply: () => receiveDraft(conversation, data.draft) }
        }
      },
    }
  }

  /**
   * What the conversation's client reads, by routes that depend on no lane:
   * the conversation with its agents and the request output, its saved
   * messages, workflows and draft, and a node's latest page. A read that could
   * not reach the backend is a lost connection, which the client tries again.
   */
  function conversationReader(id: string): ConversationReader {
    return {
      conversation: (signal, { whole }) => connectionLost(async () => {
        const early = earlyReads.get(id)
        const started = whole ? early?.conversation : undefined
        if (early && started) {
          early.conversation = null
        }
        const fetched = await (started ?? fetchConversation(id, signal, whole))
        signal.throwIfAborted()
        const { detail } = fetched
        if (detail.metadata.lifetime !== byId.value.get(id)?.lifetime) {
          throw new ConversationLaneError('The conversation was replaced')
        }
        if (whole) {
          takeFetched(id, fetched)
          // A record that holds no model opens no session until one is
          // chosen: what the page reads of it is read once, by the opening
          // that shows it without one (`openWithoutSession`).
          if (!detail.metadata.model) {
            throw new SessionError({ type: 'error', message: 'Choose a model for the conversation before opening it', code: 'model_not_selected' })
          }
        }
        return {
          agents: detail.agents,
          entries: detail.entries,
          tags: fetched.whole
            ? { metadata: detail.metadataTag, saved: fetched.whole.savedTag, workflows: fetched.whole.workflowsTag }
            : {},
        }
      }),
      transcript: (node, signal, options) => connectionLost(async () => {
        const early = earlyReads.get(id)
        const first = options?.first === true
        const started = node === id && first ? early?.root : undefined
        if (early && started) {
          early.root = null
        }
        const page = await (started ?? fetchTranscript(id, node, signal, first))
        signal.throwIfAborted()
        if (first && page.start > 0) {
          readBeforeOnceShown(id)
        }
        return page
      }),
    }
  }

  /** Takes the conversation's metadata, saved messages, workflows and draft that a read brought whole. */
  function takeFetched(id: string, fetched: ConversationFetch): void {
    const conversation = items.value.find((item) => item.id === id)
    if (conversation?.lifetime === fetched.detail.metadata.lifetime && fetched.whole) {
      takeMetadata(conversation, fetched.detail.metadata)
      metadataTags.set(fetched.detail.metadata, fetched.detail.metadataTag)
      recordSync.receiveSaved(conversation, fetched.whole.saved)
      conversation.workflows = fetched.whole.workflows
      receiveDraft(conversation, fetched.whole.draft)
    }
  }

  /** Reads through the page's requests, which a failure to reach the backend is a connection lost. */
  async function connectionLost<T>(request: () => Promise<T>): Promise<T> {
    try {
      return await request()
    } catch (error) {
      if (error instanceof TypeError) {
        throw new ConversationLaneError(error.message)
      }
      throw error
    }
  }

  /**
   * The conversation's detail, and with `whole` its saved messages,
   * workflows and draft, each with the entity tag the page follows it by.
   */
  async function fetchConversation(id: string, signal: AbortSignal, whole: boolean): Promise<ConversationFetch> {
    const path = `/conversations/${encodeURIComponent(id)}`
    const began = performance.now()
    const detail = apiRequest(path, { signal })
      .then(async (response) => {
        const read = await readResponse(response, conversationDetailSchema)
        logReadAnswered(response, began, {
          read: 'conversation',
          agents: read.entries.length,
          revision: read.agents.revision,
          epoch: read.agents.epoch,
        }, id)
        return read
      })
      .catch((error: unknown) => {
        logReadFailed(error, began, { read: 'conversation' }, id)
        throw error
      })
    if (!whole) {
      return { detail: await detail, whole: null }
    }
    const tagged = async <T>(route: string, schema: z.ZodType<T>): Promise<{ value: T; tag: string }> => {
      const response = await apiRequest(route, { signal })
      const tag = response.headers.get('ETag') ?? ''
      return { value: await readResponse(response, schema), tag }
    }
    const [read, saved, workflows, draft] = await Promise.all([
      detail,
      tagged(`${path}/saved`, savedListingSchema),
      tagged(`${path}/workflows`, conversationWorkflowListSchema),
      loadDraft(id, signal),
    ])
    return {
      detail: read,
      whole: { saved: saved.value, savedTag: saved.tag, workflows: workflows.value, workflowsTag: workflows.tag, draft },
    }
  }

  /** The node's latest page with its version; with `first`, its last `FIRST_BLOCKS` alone. */
  async function fetchTranscript(id: string, node: string, signal: AbortSignal, first: boolean): Promise<TranscriptRead> {
    const query = first ? `latest=true&blocks=${FIRST_BLOCKS}` : 'latest=true'
    const began = performance.now()
    try {
      const response = await apiRequest(`/conversations/${encodeURIComponent(id)}/agents/${encodeURIComponent(node)}/transcript?${query}`, { signal })
      const { value: page, bytes } = await readSizedResponse(response, transcriptPageSchema)
      if (!page.version) {
        throw new Error('The latest page names no version of its transcript')
      }
      viewRead(id, node === id ? null : node)
      logReadAnswered(response, began, {
        read: 'transcript',
        node,
        first,
        blocks: page.blocks.length,
        bytes,
        revision: page.version.revision,
        epoch: page.version.epoch,
      }, id)
      return { ...page, version: page.version }
    } catch (error) {
      logReadFailed(error, began, { read: 'transcript', node, first }, id)
      throw error
    }
  }

  /**
   * Reads the page before what a root's first read brought, once those rows
   * show, while the conversation is still the one shown: the reader who
   * scrolls up finds it held, and the one who only looks at the end did not
   * wait for it. A conversation left meanwhile has released its reads.
   */
  function readBeforeOnceShown(id: string): void {
    // The read is taken and drawn in this task; the frame after it shows it.
    requestAnimationFrame(() => setTimeout(() => {
      const conversation = items.value.find((item) => item.id === id)
      if (!conversation || product.activeConversationId !== id) {
        return
      }
      // A failure leaves the window's edge to the reader's scroll, which reads it again.
      history.readBefore(conversation, null).catch(() => {})
    }))
  }

  /** Starts the reads of a first load by address, which the opening takes. */
  function startEarlyReads(id: string): EarlyReads {
    const { signal } = lifetime
    const reads: EarlyReads = {
      conversation: fetchConversation(id, signal, true),
      root: fetchTranscript(id, id, signal, true),
    }
    // The opening that takes a read reports its failure; one never taken has nobody to tell.
    reads.conversation?.catch(() => {})
    reads.root?.catch(() => {})
    return reads
  }

  /**
   * Opens the conversation: it shows at once what the disk keeps of it,
   * its messages, metadata, agents and attachment descriptions, then its
   * lane's open, after which the page reads the conversation, its saved
   * messages, workflows and draft, and each shown node's latest page
   * (`conversationReader`), and the lane keeps it live. A conversation
   * the lane opens no session for, archived or without a model, reads its
   * metadata and its latest page instead.
   */
  async function loadConversation(
    conversation: Conversation,
    entry: CachedConversation,
  ): Promise<void> {
    const { controller } = entry
    const { signal } = controller
    // An archive or a restore on its way lands first, so the conversation
    // opens as the backend then has it.
    const landing = archiving.get(conversation.id)
    if (landing) {
      await landing
      signal.throwIfAborted()
    }
    try {
      // The draft and the copy read in parallel. The first page needs the
      // place the draft holds, but a blocked database must not keep the
      // reader waiting or move a view that has already opened.
      const draft = waitForCopy(restoreDraft(conversation, signal).catch(() => {}), signal)
      if (conversation.persistence !== 'synced') {
        conversation.load = 'ready'
        return
      }
      // The session's first connection waits for the copy, which it follows
      // from with no read when the page still shows it.
      let disk: Promise<void> = Promise.resolve()
      if (madeHere.delete(conversation.id)) {
        // Its record is what the page created: no transcript yet, the
        // metadata its answer brought, and the composer's draft.
        conversation.load = 'ready'
      } else {
        disk = showFromDisk(conversation, signal, draft).catch(() => {})
      }
      // The saved list and the devices come with the metadata, the disk's now
      // and the lane's as it arrives.
      followMetadata(conversation)
      if (conversation.archived) {
        await openWithoutSession(conversation, signal, draft)
        return
      }
      await startSession(conversation, entry, disk)
    } catch (error) {
      if (!signal.aborted) {
        failOpening(conversation, error)
      }
      throw error
    }
  }

  /**
   * Shows what the disk keeps of the conversation, its root's latest run,
   * its metadata and its agents, unless the backend's answer came first; a
   * cold opening with no copy to show shows Loading.
   */
  async function showFromDisk(conversation: Conversation, signal: AbortSignal, draft: Promise<void>): Promise<void> {
    let shown = false
    try {
      shown = await showCopy(conversation, signal, draft)
    } finally {
      if (!shown && conversation.load === 'reading') {
        conversation.load = 'loading'
      }
    }
  }

  /** Shows the conversation's copy on disk; answers whether it did. */
  async function showCopy(conversation: Conversation, signal: AbortSignal, draft: Promise<void>): Promise<boolean> {
    const userId = session.user?.id
    if (!userId) {
      return false
    }
    const [copy, root] = await Promise.all([
      readConversationCopy(userId, conversation.id),
      readNodeCopy(userId, conversation.id, conversation.lifetime, draft.then(() => conversation.scroll?.anchor?.source)),
      // Even without a copy, the server's first page needs the saved place.
      draft,
    ])
    signal.throwIfAborted()
    // The opening does not wait for the copy: it shows only while the
    // backend's data has not come, and fills in only what is still empty.
    if (conversation.load !== 'reading' && conversation.load !== 'loading') {
      return false
    }
    if (copy && copy.metadata.lifetime !== conversation.lifetime) {
      return false
    }
    if (copy && conversation.metadata.read.value === null) {
      takeMetadata(conversation, copy.metadata, copy.run)
    }
    // The agents show with the transcript, never over the loading pane.
    if (!root || latestBlocks(root.transcript).length === 0 || conversation.history.windows.length > 0) {
      return false
    }
    if (copy && conversation.agentsHeld === null) {
      takeAgents(conversation, copy.agents.entries, copy.agents.version, Date.now(), true)
      const rootEntry = copy.agents.entries.find((each) => each.role.kind === 'root')
      if (rootEntry) {
        conversation.phase = rootEntry.phase
        conversation.pendingCalls = rootEntry.pendingCalls
        conversation.contextUsage = rootEntry.context
      }
      // What the copy shows is followed from the versions it holds, with no
      // read, when its transcript was vouched for by a stream.
      if (root.transcript.version && !shownCopies.has(signal)) {
        shownCopies.set(signal, {
          held: {
            agents: { version: copy.agents.version, entries: copy.agents.entries },
            nodes: { [conversation.id]: root.transcript.version },
          },
          transcript: root.transcript,
        })
      }
    }
    if (copy) {
      describeAttachments(conversation, Object.values(copy.attachments), { fromCopy: true, baseline: copy.copiesThrough })
      for (const [key, facts] of Object.entries(copy.replyBlocks)) {
        conversation.replyBlockFacts[key] ??= facts
      }
    }
    copies.shownFromDisk(conversation.id, conversation.id, root.transcript)
    conversation.history = root.transcript
    conversation.failures = root.failures
    conversation.instructions = root.instructions
    conversation.summaries = root.summaries
    conversation.load = 'opening'
    return true
  }

  /**
   * Opens a conversation the lane opens no session for, archived or
   * without a model: its metadata and agents, and its latest page, read
   * together; the opening stops at its first step.
   */
  async function openWithoutSession(conversation: Conversation, signal: AbortSignal, draft?: Promise<void>): Promise<void> {
    const path = `/conversations/${encodeURIComponent(conversation.id)}`
    const [read, page] = await Promise.all([
      fetchConversation(conversation.id, signal, true),
      apiRequest(`${path}/agents/${encodeURIComponent(conversation.id)}/transcript?latest=true`, { signal })
        .then((response) => readResponse(response, transcriptPageSchema)),
      draft,
    ])
    signal.throwIfAborted()
    if (conversation.lifetime !== read.detail.metadata.lifetime) {
      return
    }
    takeFetched(conversation.id, read)
    takeAgents(conversation, read.detail.entries, read.detail.agents, Date.now(), true)
    // The disk copy can already be showing an earlier page. As in a live
    // reset, keep it in view while the list checks its stale blocks.
    conversation.history = boundedHistory(resetTranscript(conversation.history, page), conversation)
    if (page.cacheChart) {
      conversation.charts[conversation.id] = page.cacheChart
    }
    conversation.failures = { ...conversation.failures, ...page.failures }
    describeAttachments(conversation, page.attachments ?? [], { baseline: page.copiesThrough })
    describeReplyBlocks(conversation, page.replyBlocks ?? [])
    conversation.instructions = page.instructions
    conversation.summaries = Object.fromEntries(page.summaries.map((summary) => [summary.marker, summary.summaryTokens]))
    reconcileSubmission(conversation)
    // No session runs: the status stays the sidebar's, which the transcript
    // alone would not tell, such as a turn the process died under.
    const summary = product.conversationSummaries?.find((item) => item.id === conversation.id)
    if (summary) {
      conversation.status = summaryStatus(summary.status)
    }
    conversation.load = 'ready'
  }

  /**
   * The conversation did not open: the pane or the transcript's tail says
   * why, with Retry. A database the server could not read is said in the
   * page's words; the error itself goes to the console.
   */
  function failOpening(conversation: Conversation, error: unknown): void {
    void pageLog.error('conversation.open_failed', errorFields(error), conversation.id)
    conversation.load = 'failed'
    // A refusal is worded from its code, as `conversation_unreadable` is in
    // the page's words rather than the server's, which name its files.
    conversation.lastError = shownError(error)
  }

  /**
   * What a client that opens the conversation follows from with no read: its
   * copy on disk, taken once, while the page shows it still. A copy that
   * shows after the client opened, or that the backend's data or a later
   * copy replaced, holds versions the page no longer shows, and following
   * from them would add what the page holds again.
   */
  function takeShownCopy(conversation: Conversation, signal: AbortSignal): ConversationHeld | undefined {
    const shown = shownCopies.get(signal)
    shownCopies.set(signal, null)
    if (!shown) {
      return undefined
    }
    const version = shown.held.nodes[conversation.id]!
    const agents = conversation.agentsHeld
    const held = shown.held.agents?.version
    const showing = toRaw(conversation.history) === shown.transcript
      && agents !== null && held !== undefined && agents.epoch === held.epoch && agents.revision === held.revision
    pageLog.info(showing ? 'copy.followed' : 'copy.unfollowed', {
      blocks: latestBlocks(shown.transcript).length,
      revision: version.revision,
      epoch: version.epoch,
      ...(showing ? {} : { shown_length: conversation.history.length, shown_revision: conversation.history.version?.revision ?? null }),
    }, conversation.id)
    return showing ? shown.held : undefined
  }

  /**
   * Starts the session of a conversation, unless it is archived, and
   * connects it; `made` is a connection made before the opening, which the
   * first attempt takes.
   */
  async function startSession(
    conversation: Conversation,
    entry: CachedConversation,
    disk: Promise<void> = Promise.resolve(),
  ): Promise<void> {
    const { signal } = entry.controller
    if (conversation.archived) {
      return
    }
    // A conversation that shows its transcript before its session, one this
    // page made or one restored from the archive, stays shown while its
    // lane connects, even with no block yet.
    const shownBefore = conversation.load === 'ready'
    const runtime = new ConversationRuntime({
      state: conversation,
      client: createConversationClient(conversation.id, clientOptions(conversation), () => archiving.get(conversation.id)),
      holding: async (attempt) => {
        await waitForCopy(disk, attempt)
        return attempt.aborted ? undefined : takeShownCopy(conversation, signal)
      },
      nodes: () => sideNodes(conversation),
      held: (node) => {
        const record = conversation.subagents.find((agent) => agent.id === node) ?? conversation.sides.find((side) => side.id === node)
        return record ? heldEdge(record.history) : undefined
      },
      draft: () => {
        const revision = conversation.record.revision('draft')
        return revision < 0 ? undefined : revision
      },
      shown: () => shownBefore || conversation.history.windows.length > 0,
      turn: (attempt) => openingTurns.take(
        () => conversation.id === product.activeConversationId
          || conversation.pendingSends.some((pending) => pending.error === null) ? 'now' : 'later',
        attempt,
      ),
      onEvent: (next) => {
        applyConversationEvent(conversation, next)
        reconcileSubmission(conversation)
        settleDelivered(conversation)
      },
    })
    entry.runtime = runtime
    // Independent subagent conversations stream over their own lanes (when
    // running) or a single REST read (when finished), while side questions
    // stay on this conversation's own lane.
    const childLanes = createSubagentLanes(conversation, {
      readDetail: (childId, childSignal) => connectionLost(async () => {
        const fetched = await fetchConversation(childId, childSignal, false)
        return {
          agents: fetched.detail.agents,
          entries: fetched.detail.entries,
          tags: {},
        }
      }),
      readTranscript: (childId, childSignal, first) => connectionLost(
        () => fetchTranscript(childId, childId, childSignal, first),
      ),
      turn: (childId, childSignal) => openingTurns.take(
        () => conversation.id !== product.activeConversationId ? 'later'
          : conversation.shownSubagent === childId ? 'now' : 'next',
        childSignal,
      ),
      signal,
    })
    subagentLanes.set(conversation.id, childLanes)
    const stopListing = watch(
      () => wantedSubagents(conversation),
      (now, before) => listChanged(conversation, now, before),
      { immediate: true },
    )
    const stopChildLanes = watch(
      () => wantedSubagents(conversation)
        .filter((id) => childrenRead.has(id))
        .map((id) => {
          const agent = conversation.subagents.find((each) => each.id === id)
          return `${id}:${agent?.lifetime}:${agent?.phase ?? ''}:${agent?.round ?? 0}`
        })
        .join(' '),
      () => childLanes.sync(wantedSubagents(conversation).filter((id) => childrenRead.has(id))),
      { immediate: true },
    )
    const stopNoting = watch(() => conversation.history, () => noteTurnStart(conversation), { immediate: true })
    const following = createFollowing(runtime)
    const stopFollowing = watch(() => sideNodes(conversation), following.changed)
    signal.addEventListener('abort', () => {
      stopListing()
      stopChildLanes()
      stopNoting()
      stopFollowing()
      if (subagentLanes.get(conversation.id) === childLanes) {
        subagentLanes.delete(conversation.id)
      }
      childLanes.dispose()
    }, { once: true })
    try {
      await runtime.connect()
    } catch (error) {
      // Archived meanwhile, the session waits for Restore with all it shows.
      if (conversation.archived && !signal.aborted) {
        return
      }
      // A record that holds no model opens no session until one is chosen:
      // it shows its transcript, and the composer's choice writes the record
      // and opens it (`changeModel`), never a failed opening.
      if (errorCode(error) === 'model_not_selected' && !signal.aborted) {
        entry.runtime = null
        runtime.dispose()
        await openWithoutSession(conversation, signal)
        return
      }
      throw error
    }
  }

  /**
   * Begins a cold opening: nothing of an earlier attempt shows, neither its
   * transcript and agents nor its session or its failure, and nothing at all
   * while the copy on disk is read, which shows next, or Loading without one.
   */
  function startLoading(conversation: Conversation): void {
    conversation.load = 'reading'
    conversation.history = EMPTY_TRANSCRIPT
    conversation.shownAt = null
    conversation.shownWithin = 0
    conversation.failures = {}
    conversation.instructions = []
    conversation.summaries = {}
    conversation.turnStartedAt = null
    for (const child of conversation.subagents) {
      childrenRead.delete(child.id)
    }
    conversation.subagents = []
    conversation.endedOutputs = {}
    conversation.sides = conversation.sides.filter((side) => !side.listed)
    conversation.agentsHeld = null
    conversation.lastError = null
    conversation.cost = NO_COST
    conversation.charts = {}
    clearSession(conversation)
  }

  /**
   * Clears what only the live session knows, which joins at the second
   * step of the opening; nothing of a session the page held before shows
   * meanwhile.
   */
  function clearSession(conversation: Conversation): void {
    conversation.phase = 'idle'
    conversation.resuming = false
    conversation.queue = []
    conversation.pendingSteers = []
    conversation.starting = null
    conversation.pendingCalls = []
    conversation.waitingSince = null
    conversation.requestOutputs = {}
    conversation.contextUsage = null
    conversation.terminals = []
  }

  /**
   * The subagents the page keeps whose disk copy it has looked for: a node's
   * subscription names the blocks the page holds, so it waits for that copy,
   * as the root's opening waits for the root's.
   */
  const childrenRead = reactive(new Set<string>())

  /**
   * Notes where the user's last turn starts in the root's transcript: the time
   * of the last `user` block the page holds. A transcript the page holds only
   * the tail of, a turn so long that its `user` block was let go, keeps the
   * time it noted; one opened in the middle of such a turn notes the first
   * block it holds, as the nearest it knows.
   */
  function noteTurnStart(conversation: Conversation): void {
    const blocks = latestBlocks(conversation.history)
    const asked = blocks.findLast((block) => block.type === 'user')
    const at = asked?.createdAt ?? (conversation.turnStartedAt === null ? blocks[0]?.createdAt : undefined)
    if (at !== undefined) {
      conversation.turnStartedAt = Date.parse(at)
    }
  }

  /**
   * The subagents read ahead: the running ones on the current path, then those
   * that ended since the user's last message, failed, stopped or finished, the
   * latest ended first, as the Agents window orders them. Those ended before
   * the turn the page knows (`turnStartedAt`) are read when chosen.
   */
  function readAheadSubagents(conversation: Conversation): string[] {
    const listed = conversation.subagents.filter((agent) => agent.onPath)
    const since = conversation.turnStartedAt
    const recent = listed.filter((agent) => since !== null && agent.endedAt !== undefined && Date.parse(agent.endedAt) >= since)
    return [...runningSubagents(listed), ...finishedSubagents(recent)].map((agent) => agent.id)
  }

  /**
   * The subagents the page keeps read and followed: those read ahead, once the
   * session is shown so that the root never waits for them, and the one the
   * Agents window shows, whatever the session does, so that a window that
   * opens while the lane cannot connect, or after an opening failed, still
   * reads it.
   */
  function wantedSubagents(conversation: Conversation): string[] {
    const ahead = sessionShown(conversation.load) ? readAheadSubagents(conversation) : []
    const shown = conversation.shownSubagent
    return shown !== null && !ahead.includes(shown) && conversation.subagents.some((agent) => agent.id === shown) ? [...ahead, shown] : ahead
  }

  /** A folded card can still own a taskbar command that needs its final frame. */
  function sideNodes(conversation: Conversation): string[] {
    return conversation.sides.flatMap((side) => {
      if (!side.listed) {
        return []
      }
      const shown = !side.record.folded || conversation.terminals.some(
        (terminal) => terminal.subagentId === side.id && isTerminalRunning(terminal.phase),
      )
      return shown ? [side.id] : []
    })
  }

  /** Follows the side questions the card or the taskbar shows on the conversation's own lane. */
  function createFollowing(runtime: ConversationRuntime) {
    return {
      changed(now: readonly string[], before: readonly string[]): void {
        for (const node of before.filter((each) => !now.includes(each))) {
          runtime.unsubscribeNode(node)
        }
        for (const node of now.filter((each) => !before.includes(each))) {
          void runtime.subscribeNode(node)
        }
      },
    }
  }

  /**
   * The set of subagents the page keeps changed: one that left it, its turn
   * past and its window not showing it, is let go, its transcript with it, and
   * the disk copies of those that joined are looked for, after which they are
   * followed.
   */
  function listChanged(conversation: Conversation, now: readonly string[], before: readonly string[] = []): void {
    const left = before.filter((id) => !now.includes(id))
    const joined = now.filter((id) => !before.includes(id))
    if (left.length === 0 && joined.length === 0) {
      return
    }
    for (const id of left) {
      const agent = conversation.subagents.find((each) => each.id === id)
      if (agent) {
        agent.history = EMPTY_TRANSCRIPT
        agent.failures = {}
      }
      delete conversation.charts[id]
      childrenRead.delete(id)
      history.release(conversation, id)
    }
    pageLog.info('subagents.kept', { kept: now.length, joined: joined.length, left: left.length }, conversation.id)
    void takeCopies(conversation, joined)
  }

  /** Looks for the disk copies of the subagents `ids`, one at a time, and lets each be followed once looked for. */
  async function takeCopies(conversation: Conversation, ids: readonly string[]): Promise<void> {
    for (const id of ids.filter((each) => !childrenRead.has(each))) {
      await showChildFromDisk(conversation, id)
      if (wantedSubagents(conversation).includes(id)) {
        childrenRead.add(id)
      }
    }
  }

  /**
   * How many conversations shown most recently stay open, the one shown among
   * them: each holds its state and lane in memory, and someone who works in
   * several conversations switches between about this many.
   */
  const KEPT_CONVERSATIONS = 8
  /** The conversations shown, most recent first, at most `KEPT_CONVERSATIONS`. */
  const shownRecently: string[] = []

  /** The conversations whose turn runs, as the list says it. */
  const listedRunning = keptComputed(() => new Set(
    (product.conversationSummaries ?? [])
      .filter((record) => isRunning(summaryStatus(record.status)))
      .map((record) => record.id),
  ))

  /**
   * Whether the conversation runs: its session says so, a subagent's or a
   * terminal's work included, or the list does, which knows of a turn the
   * page holds no session of.
   */
  function running(conversation: Conversation): boolean {
    return isRunning(conversation.status) || listedRunning.value.has(conversation.id)
  }

  /**
   * Whether the page holds the conversation but not yet what its session
   * says now: its opening goes on, or its session is not connected or still
   * reads the transcript of `node`, the root by default. Until then neither
   * its status nor its copy tells whether its turn ended.
   */
  function catchingUp(conversation: Conversation, node = conversation.id): boolean {
    const entry = cache.get(conversation.id)
    if (!entry || conversation.archived) {
      return false
    }
    if (node !== conversation.id && conversation.subagents.some((agent) => agent.id === node)) {
      const lanes = subagentLanes.get(conversation.id)
      return lanes ? !lanes.caughtUp(node) : !entry.settled
    }
    return entry.runtime ? !entry.runtime.caughtUp(node) : !entry.settled
  }

  /**
   * Whether the page keeps the conversation open: shown recently, running,
   * so that showing it again shows what it holds now, still catching up with
   * its session, which may say it runs, or with a message still on its way,
   * as its delivery needs its session.
   */
  function busyConversation(conversation: Conversation): boolean {
    return running(conversation)
      || catchingUp(conversation)
      || conversation.pendingSends.length > 0
      || conversation.delivered.length > 0
  }

  function kept(conversation: Conversation): boolean {
    if (heldUnlisted.has(conversation.id)) {
      return conversation.id === product.activeConversationId || busyConversation(conversation)
    }
    return shownRecently.includes(conversation.id) || busyConversation(conversation)
  }

  /**
   * Lets go each conversation the page holds that it no longer keeps: its
   * connection closes and its transcripts leave memory, which its copy on
   * disk keeps, so showing it again opens it from its copy. A running one
   * is let go once its turn ends, when its copy holds the end of the turn.
   */
  function letGoBeyondKept(): void {
    const dropUnlisted: string[] = []
    for (const conversation of items.value) {
      if (heldUnlisted.has(conversation.id)) {
        if (!kept(conversation)) {
          pageLog.info('conversation.let_go', {}, conversation.id)
          heldUnlisted.delete(conversation.id)
          cache.delete(conversation.id)
          copies.released(conversation.id)
          dropUnlisted.push(conversation.id)
        }
        continue
      }
      if (!cache.get(conversation.id) || kept(conversation)) {
        continue
      }
      pageLog.info('conversation.let_go', {}, conversation.id)
      cache.delete(conversation.id)
      copies.released(conversation.id)
      startLoading(conversation)
      // Not open now: the next showing opens it.
      conversation.load = 'loading'
      // Its status is the list's again, as for any conversation not open.
      const record = product.conversationSummaries?.find((item) => item.id === conversation.id)
      if (record) {
        conversation.status = summaryStatus(record.status)
      }
    }
    if (dropUnlisted.length > 0) {
      const dropSet = new Set(dropUnlisted)
      items.value = items.value.filter((item) => !dropSet.has(item.id))
    }
  }

  /**
   * Opens a conversation the page does not show, as a shown one opens, so
   * that showing it later shows what it holds by then; nothing on screen
   * changes. A failure is its load state, which showing it retries.
   */
  function openInBackground(conversation: Conversation): void {
    if (cache.get(conversation.id) || conversation.persistence !== 'synced' || conversation.archived) {
      return
    }
    pageLog.info('conversation.opened_in_background', { load: conversation.load }, conversation.id)
    copies.opened(conversation.id)
    if (conversation.load !== 'ready') {
      startLoading(conversation)
    }
    void cache.open(conversation.id, (entry) => loadConversation(conversation, entry)).catch(() => {})
  }

  // A conversation that starts to run opens, one a schedule's run or
  // another conversation's message started included, and one that stops
  // running, catches up with its session or ends its delivery is let go
  // unless it is kept. A pool's worker opens only when it is shown: a project
  // runs any number of them, in a folder that starts folded, and each one
  // opened costs the backend five reads and a lane.
  watch(
    () => items.value
      .filter((item) => running(item) || catchingUp(item) || item.pendingSends.length > 0)
      .map((item) => item.id)
      .join(' '),
    () => {
      for (const conversation of items.value) {
        if (running(conversation) && !conversation.pool) {
          openInBackground(conversation)
        }
      }
      letGoBeyondKept()
    },
    { immediate: true },
  )

  /**
   * The Agents window shows the subagent `id`, or none. It shows at once from
   * what the page holds, read ahead; choosing lets the reads the window made of
   * the one it showed before go, and has one that is still to open go first.
   */
  function showSubagent(conversation: Conversation, id: string | null): void {
    const previous = conversation.shownSubagent
    if (previous === id) {
      return
    }
    conversation.shownSubagent = id
    if (previous !== null) {
      viewAbandoned(conversation.id, previous)
      history.release(conversation, previous)
    }
    if (id === null) {
      return
    }
    const agent = conversation.subagents.find((each) => each.id === id)
    viewOpened(conversation.id, id, 'agents_window')
    pageLog.info('subagent.shown', {
      node: id,
      held: agent ? latestBlocks(agent.history).length : 0,
      phase: agent?.phase ?? null,
    }, conversation.id)
    void takeCopies(conversation, [id])
  }

  /** A subagent the page keeps shows what the disk keeps of it, when the page holds none of it. */
  async function showChildFromDisk(conversation: Conversation, id: string): Promise<void> {
    const userId = session.user?.id
    const agent = conversation.subagents.find((each) => each.id === id)
    if (!userId || !agent || agent.history.windows.length > 0) {
      return
    }
    const copy = await readNodeCopy(userId, id, agent.lifetime)
    if (copy && conversation.subagents.includes(agent) && agent.history.windows.length === 0) {
      copies.shownFromDisk(conversation.id, id, copy.transcript)
      agent.history = copy.transcript
      agent.failures = copy.failures
    }
  }

  /**
   * What the context card of the conversation, `node` null, or of its
   * agent `node`, shows of their cost: from their agents' metadata, with
   * the cache chart of the node it shows, and the last hour's and the last
   * day's cost while a card shows them (`watchRecentCost`).
   */
  function costShown(conversation: Conversation, node: string | null = null): CostShown | null {
    const chart = conversation.charts[node ?? conversation.id] ?? null
    const of = (window: CostWindow) => {
      const answer = recentCost(conversation, window, node)
      return answer ? recentOf(answer.agents, node !== null) : null
    }
    const recent = { hour: of('hour'), day: of('day') }
    if (node !== null) {
      const agent = conversation.subagents.find((each) => each.id === node)
      return agent ? { cost: agentCost(agent.cost), node, chart, recent, firstCallAt: agent.firstCallAt ?? null } : null
    }
    const metadata = conversation.metadata.shown.value
    const costs = (metadata?.subagentCosts ?? []).map((entry) => ({
      number: entry.number,
      profile: entry.profile ?? null,
      cost: entry.cost,
    }))
    const cost = conversationCost(conversation.cost, costs, metadata?.otherCost ?? NO_COST)
    return { cost, node, chart, recent, firstCallAt: metadata?.firstCallAt ?? null }
  }

  /**
   * Starts keeping a window of the conversation's cost current, for a card
   * that shows it; the function it answers ends that.
   */
  const { recentCost, watchRecentCost } = createRecentCostWatch({
    read: (conversationId, window, signal) => readRecentCost(conversationId, window, signal),
    failed: (error) => report('failures.readRecentCost', t('failures.readRecentCost'), error),
  })

  async function runtimeFor(
    conversation: Conversation,
  ): Promise<ConversationRuntime> {
    if (conversation.archived) {
      throw coded(new Error('Restore this conversation before sending.'), 'restore_before_sending')
    }
    const cached = cache.get(conversation.id)
    if (cached) {
      await cached.opening
      if (!cached.runtime) {
        cache.delete(conversation.id)
      }
    }
    // A conversation the page does not show, one whose restored message goes
    // again as it opens in the background, opens without being shown: only
    // the user's choice changes what the page shows.
    if (conversation.id === product.activeConversationId) {
      await activate(conversation.id)
    } else {
      openInBackground(conversation)
      await cache.get(conversation.id)?.opening.catch(() => {})
    }
    // A change of the conversation's context, which the channel can bring
    // while the conversation opens, replaces its entry: the send waits for
    // the entry that stands.
    for (let entry = cache.get(conversation.id); entry && !entry.runtime;) {
      await entry.opening.catch(() => {})
      const standing = cache.get(conversation.id)
      if (standing === entry) {
        break
      }
      entry = standing
    }
    const runtime = cache.get(conversation.id)?.runtime
    if (!runtime) {
      throw conversation.lastError
        ? new Error(conversation.lastError.message)
        : coded(new Error('No available model for this conversation.'), 'no_model_available')
    }
    return runtime
  }

  /**
   * The patch that writes the whole of `settings` to a record. A model that
   * lists no efforts has none to name; the backend chooses the first effort
   * of one whose settings name none.
   */
  function settingsPatch(settings: ModelSettings): ConversationPatch {
    return {
      model: { providerId: settings.providerId, modelId: settings.modelId },
      ...(settings.thinkingEffort === null ? {} : { thinkingEffort: settings.thinkingEffort }),
      serviceTierId: settings.serviceTierId,
    }
  }

  /**
   * Sends `changes` of the conversation `id` and applies the entry and the
   * metadata it answers; with `shown`, the change of its entry the page
   * shows meanwhile, or with `shownMetadata`, of its metadata, which lands
   * with it, or leaves when a field was refused. Reports refused fields and
   * answers whether every field applied.
   */
  async function patch(
    id: string,
    changes: ConversationPatch,
    shown?: ProductChange,
    shownMetadata?: SlotChange<ConversationMetadata>,
  ): Promise<boolean> {
    const signal = lifetime.signal
    const sentAt = product.sent()
    shown?.send()
    shownMetadata?.send()
    const response = await apiRequest(
      `/conversations/${encodeURIComponent(id)}`,
      {
        method: 'PATCH',
        signal: lifetime.signal,
        ...jsonBody(changes),
      },
    )
    const result = await readResponse(response, conversationUpdateSchema)
    signal.throwIfAborted()
    const failed = result.results.flatMap((field) => field.status === 'failed' ? [field] : [])
    // The answer is the record as the patch left it, which shows at once.
    const answer = { type: 'conversation', conversation: result.conversation } as const
    if (!shown) {
      product.answered(sentAt, answer)
    } else if (failed.length) {
      shown.drop(answer)
    } else {
      shown.land(answer)
    }
    const conversation = items.value.find((item) => item.id === id)
    if (conversation) {
      // Taken unless a read of the metadata came since the write went out,
      // which may be newer.
      const metadata = { value: () => result.metadata }
      if (!shownMetadata) {
        conversation.metadata.answered([''], conversation.metadata.now(), metadata)
      } else if (failed.length) {
        shownMetadata.drop(metadata)
      } else {
        shownMetadata.land(metadata)
      }
    }
    if (failed.length) {
      reportError(
        t('failures.fieldsNotUpdated'),
        failed.map((field) => `${field.field}: ${field.message}`).join('\n'),
        { site: 'failures.fieldsNotUpdated', userVisible: true, expected: true },
      )
    }
    return failed.length === 0
  }

  async function changeConversations<T>(
    ids: string[],
    action: () => Promise<T>,
    busyResult: T,
  ): Promise<T> {
    if (ids.some((id) => pendingChanges.value.includes(id))) {
      return busyResult
    }
    const current = lifetime
    pendingChanges.value.push(...ids)
    try {
      return await action()
    } finally {
      if (lifetime === current) {
        pendingChanges.value = pendingChanges.value.filter(
          (id) => !ids.includes(id),
        )
      }
    }
  }

  /**
   * Changes the conversations' `fields`: a draft's at once, and those with
   * a record by a write, after the earlier writes of each of them. With
   * `shown`, the change shows at once and the write lands it; without, it shows
   * once answered, as a move does. A refused item is reported
   * with why, in a toast that says it could not `action` it, and only its own
   * change leaves. Answers whether every one changed, and the ones that did.
   */
  async function applyBatch(
    ids: string[],
    fields: Pick<ConversationPatch, 'pinned' | 'archived' | 'target'>,
    shown: boolean,
    action: RefusedAction,
  ): Promise<{ success: boolean; changed: string[] }> {
    // What the page shows until the answer: an archive's time by its own clock,
    // and for a draft, which no backend answers for, for good.
    const shownFields = fields.archived === undefined
      ? fields
      : { ...fields, archivedAt: fields.archived ? new Date().toISOString() : null }
    for (const conversation of items.value) {
      if (
        ids.includes(conversation.id) &&
        conversation.persistence !== 'synced'
      ) {
        Object.assign(conversation, shownFields)
        conversation.projectId =
          conversation.target.kind === 'project'
            ? conversation.target.projectId
            : null
      }
    }
    const changed = ids.filter((id) => items.value.some((item) => item.id === id && item.persistence !== 'synced'))
    ids = ids.filter(
      (id) =>
        items.value.find((item) => item.id === id)?.persistence === 'synced',
    )
    saveDrafts()
    if (!ids.length) {
      return { success: true, changed }
    }
    // A conversation opened before the archive or restore lands waits for
    // it; the entry stands before the change shows, which may open it.
    const landed = deferred<void>()
    if (fields.archived !== undefined) {
      for (const id of ids) {
        archiving.set(id, landed.promise)
      }
    }
    const shownChanges = new Map(shown
      ? ids.map((id) => [id, product.change(`conversation:${id}`, (state) =>
          withConversation(state, id, (record) => ({ ...record, ...shownFields })))])
      : [])
    const signal = lifetime.signal
    try {
      return await writes.run(ids, async () => {
        signal.throwIfAborted()
        let success = true
        for (let offset = 0; offset < ids.length; offset += 100) {
          const chunk = ids.slice(offset, offset + 100)
          const sentAt = product.sent()
          for (const id of chunk) {
            shownChanges.get(id)?.send()
          }
          const response = await apiRequest('/conversations/batch', {
            method: 'POST',
            signal,
            ...jsonBody({
              items: chunk.map((id) => ({ id, patch: fields })),
            } satisfies ConversationBatch),
          })
          const result = await readResponse(response, batchAnswerSchema)
          signal.throwIfAborted()
          const requestId = response.headers.get(REQUEST_ID_HEADER)
          const refusals: Refusal[] = []
          for (const item of result.results) {
            const change = shownChanges.get(item.id)
            // A refusal names the conversation as the list shows it now: its title may have come meanwhile.
            const listed = items.value.find((conversation) => conversation.id === item.id)
            const title = listed ? conversationTitle(listed.title) : item.id
            if (item.status === 'refused') {
              change?.drop()
              // A conversation another page deleted meanwhile has nothing
              // left to change, and the channel takes its row away.
              if (item.code !== 'conversation_not_found') {
                refusals.push({ title, reasons: [item.message], requestId })
              }
              continue
            }
            const answer = { type: 'conversation', conversation: item.conversation } as const
            const failed = item.results.flatMap((field) => field.status === 'failed' ? [field] : [])
            if (!change) {
              product.answered(sentAt, answer)
            } else if (failed.length) {
              change.drop(answer)
            } else {
              change.land(answer)
            }
            if (failed.length) {
              refusals.push({ title, reasons: failed.map((field) => field.message), requestId })
            } else {
              changed.push(item.id)
            }
          }
          if (refusals.length) {
            success = false
            showRefused(action, refusals)
          }
        }
        return { success, changed }
      })
    } catch (error) {
      report('failures.updateConversations', t('failures.updateConversations'), error)
      return { success: false, changed }
    } finally {
      // A change the answer did not name, or one whose write failed, leaves.
      for (const change of shownChanges.values()) {
        change.drop()
      }
      landed.resolve()
      for (const id of ids) {
        if (archiving.get(id) === landed.promise) {
          archiving.delete(id)
        }
      }
    }
  }

  /**
   * Archives the conversations, which leave the list at once, and says so in
   * a toast whose Undo restores them. Once the backend answered, the toast
   * counts, and its Undo restores, only those it archived; the refusal's own
   * toast says why of the others. Answers whether every one was archived.
   */
  async function archive(ids: string[]): Promise<boolean> {
    const shown = ids.filter((id) => items.value.some((item) => item.id === id && !item.archived))
    const done = applyBatch(ids, { archived: true }, true, 'archive')
    if (!shown.length) {
      return (await done).success
    }
    const toast = showArchived(shown.length, () => void restore(shown))
    const { success, changed } = await done
    const archived = shown.filter((id) => changed.includes(id))
    if (!archived.length) {
      dismissToast(toast)
    } else if (archived.length < shown.length) {
      updateArchived(toast, archived.length, () => void restore(archived))
    }
    return success
  }

  /**
   * Deletes the conversations for good, once the user confirmed it: they leave
   * the list at once; one the backend has no record of leaves this page, and
   * each other one leaves the backend and every page. What this browser keeps
   * of their drafts goes too. A refusal brings the conversation back with a
   * toast. Answers whether every one was deleted.
   */
  async function remove(ids: string[]): Promise<boolean> {
    const userId = session.user?.id ?? product.snapshot?.user?.id
    const forget = (id: string) => {
      if (userId) {
        void deleteDraft(userId, id).catch((error) => storageError(error, 'save'))
      }
    }
    const synced = ids.filter((id) => items.value.find((item) => item.id === id)?.persistence === 'synced')
    const local = ids.filter((id) => !synced.includes(id))
    items.value = items.value.filter((item) => !local.includes(item.id))
    local.forEach(forget)
    const titles = new Map(synced.map((id) => {
      const listed = items.value.find((item) => item.id === id)
      return [id, listed ? conversationTitle(listed.title) : id]
    }))
    const removals = new Map(synced.map((id) => [id, product.change(`conversation:${id}`, (state) => ({
      ...state,
      conversations: known(state.conversations, 'conversations').filter((record) => record.id !== id),
    }))]))
    const signal = lifetime.signal
    try {
      return await writes.run(synced, async () => {
        const refusals: Refusal[] = []
        for (const [id, removal] of removals) {
          signal.throwIfAborted()
          removal.send()
          try {
            await apiRequest(`/conversations/${encodeURIComponent(id)}`, { method: 'DELETE', signal })
          } catch (error) {
            if (signal.aborted) {
              throw error
            }
            // One another page deleted meanwhile is deleted: that is done.
            if (errorCode(error) === 'conversation_not_found') {
              removal.land()
              forget(id)
              continue
            }
            removal.drop()
            const { message, requestId } = shownError(error)
            refusals.push({ title: titles.get(id) ?? id, reasons: [message], requestId })
            continue
          }
          // The deletion lands; the channel brings it to every other page.
          removal.land()
          if (heldUnlisted.delete(id)) {
            deleted.add(id)
            items.value = items.value.filter((item) => item.id !== id)
            cache.delete(id)
          }
          forget(id)
        }
        if (refusals.length) {
          showRefused('delete', refusals)
        }
        return refusals.length === 0
      })
    } catch (error) {
      for (const removal of removals.values()) {
        removal.drop()
      }
      report('failures.deleteConversations', t('failures.deleteConversations'), error)
      return false
    }
  }

  /** Brings archived conversations back at once; answers whether every one came back. */
  async function restore(ids: string[]): Promise<boolean> {
    const { success } = await applyBatch(ids, { archived: false }, true, 'restore')
    return success
  }

  /**
   * Opens a new conversation in the project `projectId`, or outside
   * projects in the workspace `workspaceId`, the tab's when none, with the
   * choices last made there; an empty one already open there takes them again.
   */
  function create(projectId: string | null = null, workspaceId?: string): string {
    const project = product.snapshot?.projects?.find((candidate) => candidate.id === projectId) ?? null
    const workspace = project?.workspaceId ?? workspaceId ?? useWorkspaces().current ?? ''
    const choices = product.snapshot?.startingChoices
    const starting = (projectId === null ? undefined : choices?.projects[projectId]) ?? choices?.outside
    const workflow: WorkflowChoice = starting?.workflow ?? { type: 'none' }
    const empty = items.value.find(
      (item) => isEmptyDraft(item) && !item.archived && item.projectId === projectId && item.workspaceId === workspace,
    )
    if (empty) {
      empty.model = initialModelSettings(starting?.model)
      empty.workflow = workflow
      saveDrafts()
      return empty.id
    }
    const now = new Date().toISOString()
    const conversation = newConversation({
      id: crypto.randomUUID(),
      workspaceId: workspace,
      title: null,
      worktree: null,
      pinned: false,
      archived: false,
      archivedAt: null,
      scheduled: false,
      target: projectId
        ? { kind: 'project', projectId: projectId }
        : { kind: 'cloud' },
      revision: 0,
      lifetime: '',
      roleRevision: 0,
      readRevision: 0,
      unread: null,
      credentialRequests: 0,
      unreadCredentialRequests: 0,
      createdAt: now,
      updatedAt: now,
      status: 'idle',
    }, { model: initialModelSettings(starting?.model), workflow })
    conversation.persistence = 'draft'
    conversation.persistence = 'draft'
    conversation.model = initialModelSettings(starting?.model)
    conversation.load = 'ready'
    restored.add(conversation.id)
    items.value.unshift(conversation)
    watchDraft(items.value[0]!)
    return conversation.id
  }

  async function fork(sourceId: string, request: MessageForkRequest): Promise<string> {
    const signal = lifetime.signal
    const sentAt = product.sent()
    const { conversation: record, metadata } = await forkConversation(sourceId, request, signal)
    signal.throwIfAborted()
    product.answered(sentAt, { type: 'conversation', conversation: record })
    // The destination's metadata holds the model settings it inherited.
    const branch = items.value.find((item) => item.id === record.id)
    if (branch) {
      takeMetadata(branch, metadata)
    }
    return record.id
  }

  /**
   * Creates the conversation's record with one request that carries its
   * target and its settings: for a part its model no longer offers, the model's first
   * effort and the vendor's default tier. The page shows what the answer says; a record
   * this request made is opened without reading it back.
   *
   * With `first`, the request carries the conversation's first message too, and
   * resolves once the session took it; a refusal of the message rejects, with
   * the conversation made all the same.
   */
  async function persistConversation(
    conversation: Conversation,
    first?: SendMessage,
  ): Promise<void> {
    if (conversation.persistence === 'synced') {
      return
    }
    const signal = lifetime.signal
    const sentAt = product.sent()
    const shown = shownSettings(conversation)
    const listed = lookupSelectedModel(resources.models, shown.providerId, shown.modelId)
    const settings = listed ? offeredSettings(shown, listed.model) : null
    const request: CreateConversation = {
      id: conversation.id,
      workspaceId: conversation.workspaceId,
      // The placeholder goes as no title, which holds no words.
      ...(conversation.title === null ? {} : { title: conversation.title }),
      pinned: conversation.pinned,
      target: conversation.target,
      ...(settings ? settingsPatch(settings) : {}),
      ...(conversation.workflow.type === 'default' ? {} : { workflow: conversation.workflow }),
      ...(first ? { firstMessage: first } : {}),
    }
    const response = await apiRequest('/conversations', {
      method: 'POST',
      signal,
      ...jsonBody(request),
    })
    const result = await readResponse(response, createdConversationSchema)
    signal.throwIfAborted()
    product.answered(sentAt, { type: 'conversation', conversation: result.conversation })
    conversation.persistence = 'synced'
    cache.delete(conversation.id)
    // The list skipped this draft until now. The channel may already have
    // brought a newer entry than the creation's answer.
    const summary = product.conversationSummaries?.find((item) => item.id === conversation.id) ?? result.conversation
    const shownTitle = conversation.title
    takeSummary(conversation, summary)
    conversation.title ??= shownTitle
    if (response.status === 201) {
      madeHere.add(conversation.id)
      // A repeated creation can submit a later message to the queue.
      // Only a new record places the accepted message at the start.
      if (first && result.firstMessage?.type === 'taken') {
        const pending = conversation.pendingSends.find((each) => each.id === first.messageId)
        if (pending) {
          takenAtCreation.add(pending)
        }
      }
    }
    takeMetadata(conversation, result.metadata)
    // Save for Later creates a record too. Replace the open draft's cache
    // entry with a live session even if no more list changes follow.
    if (conversation.id === product.activeConversationId) {
      openListed()
    } else if (result.firstMessage?.type === 'taken') {
      openInBackground(conversation)
    }
    if (result.firstMessage?.type === 'refused') {
      const { refusal } = result.firstMessage
      // A refusal's parameters are the strings and numbers its message names.
      const params = refusal.params as Readonly<Record<string, string | number>> | undefined
      throw Object.assign(coded(new Error(refusal.reason), refusal.code, params), {
        requestId: response.headers.get(REQUEST_ID_HEADER),
      })
    }
  }

  function rename(id: string, title: string): void {
    const conversation = items.value.find((item) => item.id === id)
    if (conversation && conversation.persistence !== 'synced') {
      conversation.title = title
      saveDrafts()
      return
    }
    // The new title shows at once; a write that fails or is refused gives
    // the stored title back.
    const change = product.change(`conversation:${id}`, (state) =>
      withConversation(state, id, (record) => ({ ...record, title })))
    const signal = lifetime.signal
    void writes
      .run(id, () => {
        signal.throwIfAborted()
        return patch(id, { title }, change)
      })
      .catch((error) => {
        change.drop()
        // A conversation another page deleted meanwhile has no title to change.
        if (errorCode(error) !== 'conversation_not_found') {
          report('failures.renameConversation', t('failures.renameConversation'), error)
        }
      })
  }

  /**
   * Moves the conversation before `beforeId`, or to the end of its part of
   * the list, at once; the write follows the earlier moves.
   */
  function reorder(id: string, beforeId: string | null): Promise<void> {
    const conversation = items.value.find((item) => item.id === id)
    // A new conversation before its first send moves among the others
    // like it, which keep the front; its first send gives it its place.
    if (conversation && conversation.persistence !== 'synced') {
      const reordered = items.value.filter((item) => item.id !== id)
      const before = reordered.find((item) => item.id === beforeId)
      const index = before && before.persistence !== 'synced'
        ? reordered.indexOf(before)
        : reordered.filter((item) => item.persistence !== 'synced').length
      reordered.splice(index, 0, conversation)
      items.value = reordered
      return Promise.resolve()
    }
    if (beforeId) {
      const index = items.value.findIndex((item) => item.id === beforeId)
      beforeId =
        items.value.slice(index).find((item) => item.persistence === 'synced')
          ?.id ?? null
    }
    const before = beforeId
    // The end of its part of the list is the end of the list there.
    const change = product.change('conversation_order', (state) => {
      const conversations = known(state.conversations, 'conversations')
      const moved = conversations.find((record) => record.id === id)
      const next = conversations.find((record) => record.id === before) ?? null
      return moved && (before === null || next)
        ? { ...state, conversations: moveBefore(conversations, moved, next) }
        : state
    })
    const signal = lifetime.signal
    return writes
      .run('conversation_order', async () => {
        signal.throwIfAborted()
        change.send()
        await apiRequest('/sidebar/reorder', {
          method: 'POST',
          signal,
          ...jsonBody({
            kind: 'conversation',
            id,
            beforeId: before,
          } satisfies SidebarReorder),
        })
        change.land()
      })
      .catch((error) => {
        change.drop()
        // A move naming a conversation another page deleted meanwhile has
        // nothing to say; the channel brings the order there is.
        if (errorCode(error) !== 'conversation_not_found') {
          report('failures.reorderConversations', t('failures.reorderConversations'), error)
        }
      })
  }

  /**
   * The acknowledgement of each conversation waiting for its turn among the
   * conversation's writes: the newest revision it will acknowledge, and the
   * marks it lands.
   */
  const acknowledgements = new Map<string, { revision: number, changes: ProductChange[], done: Promise<void> }>()

  /**
   * Marks what the conversation shows as read, at once, once it shows its
   * transcript while the user attends the page (`state/attention.ts`); the
   * write follows the conversation's earlier ones. Marks
   * made while one waits for its turn join it, so it acknowledges the
   * newest revision shown, once.
   */
  function markRead(id: string): Promise<void> {
    const conversation = items.value.find((item) => item.id === id)
    if (
      !conversation ||
      !transcriptShown(conversation.load) ||
      !(conversation.unread || conversation.needsYou) ||
      !attending()
    ) {
      return Promise.resolve()
    }
    const revision = conversation.revision
    const change = product.change(`conversation:${id}`, (state) =>
      withConversation(state, id, (record) => {
        const readRevision = Math.max(record.readRevision, revision)
        // Read through the entry's revision, the page read the end its mark
        // stands for; read short of it, the backend's next entry says.
        return { ...record, readRevision, unread: record.revision > readRevision ? record.unread : null, unreadCredentialRequests: 0 }
      }))
    const waiting = acknowledgements.get(id)
    if (waiting) {
      waiting.revision = Math.max(waiting.revision, revision)
      waiting.changes.push(change)
      return waiting.done
    }
    const signal = lifetime.signal
    const acknowledgement = { revision, changes: [change], done: Promise.resolve() }
    acknowledgements.set(id, acknowledgement)
    acknowledgement.done = writes
      .run(id, async () => {
        // From its turn on, a new mark waits for the next.
        acknowledgements.delete(id)
        signal.throwIfAborted()
        for (const each of acknowledgement.changes) {
          each.send()
        }
        await apiRequest(`/conversations/${encodeURIComponent(id)}/read`, {
          method: 'POST',
          signal,
          ...jsonBody({ revision: acknowledgement.revision } satisfies ReadRequest),
        })
        for (const each of acknowledgement.changes) {
          each.land()
        }
      })
      .catch((error) => {
        if (acknowledgements.get(id) === acknowledgement) {
          acknowledgements.delete(id)
        }
        for (const each of acknowledgement.changes) {
          each.drop()
        }
        // A conversation deleted meanwhile, by this page or another, has
        // nothing left to acknowledge.
        if (errorCode(error) === 'conversation_not_found') {
          return
        }
        report('failures.updateReadStatus', t('failures.updateReadStatus'), error)
      })
    return acknowledgement.done
  }

  /**
   * Unpins a document the conversation's main agent pinned, which the agent
   * learns before its next request; the chip leaves with the metadata the
   * socket sends.
   */
  async function unpin(conversation: Conversation, pin: number): Promise<void> {
    try {
      await apiRequest(
        `/conversations/${encodeURIComponent(conversation.id)}/pins/${pin}`,
        { method: 'DELETE', signal: lifetime.signal },
      )
    } catch (error) {
      // A conversation another page deleted meanwhile has nothing to unpin.
      if (errorCode(error) !== 'conversation_not_found') {
        report('failures.unpin', t('failures.unpin'), error)
      }
    }
  }

  /**
   * Detaches a device the conversation's agents attached; a draft has none.
   * It ends the device's access, so the device menu shows it in progress until
   * the backend answers.
   */
  async function detachDevice(
    conversation: Conversation,
    deviceId: string,
  ): Promise<void> {
    try {
      const sentAt = conversation.attachedDevices.now()
      await apiRequest(
        `/conversations/${encodeURIComponent(
          conversation.id,
        )}/devices/${encodeURIComponent(deviceId)}`,
        {
          method: 'DELETE',
          signal: lifetime.signal,
        },
      )
      // The answer says the device is detached.
      conversation.attachedDevices.answered([''], sentAt, {
        value: (devices) => devices.filter((device) => device.deviceId !== deviceId),
      })
    } catch (error) {
      // A conversation another page deleted meanwhile has no device attached.
      if (errorCode(error) !== 'conversation_not_found') {
        report('failures.detachDevice', t('failures.detachDevice'), error)
      }
    }
  }

  /**
   * Makes one change of the conversation's model settings, which names only
   * the parts the user changed: a conversation with a record changes its record and
   * shows the answer, and every other page shows it from the summary its channel
   * brings; a conversation without one keeps the change in its draft. The result is the
   * user's last choice for new conversations.
   */
  async function changeModel(
    conversation: Conversation,
    change: ModelSettingsChange,
  ): Promise<void> {
    if (conversation.persistence !== 'synced') {
      conversation.model = applyModelChange(shownSettings(conversation), change)
      saveDrafts()
      rememberModel(conversation)
      return
    }
    // A record without a model takes the whole settings, as a first send
    // writes them.
    const recorded = !!conversation.metadata.read.value?.model
    const settings = recorded ? null : applyModelChange(shownSettings(conversation), change)
    // The record shows the new settings at once; a refused change gives the stored ones back.
    const shown = conversation.metadata.change((metadata) => ({
      ...metadata,
      model: settings ?? applyModelChange(metadata.model ?? shownSettings(conversation), change),
    }))
    if (!conversation.metadata.read.value) {
      conversation.model = settings ?? applyModelChange(shownSettings(conversation), change)
    }
    const signal = lifetime.signal
    try {
      const changed = await writes.run(conversation.id, async () => {
        signal.throwIfAborted()
        return patch(conversation.id, settings ? settingsPatch(settings) : change, undefined, shown)
      })
      if (!changed) {
        return
      }
      signal.throwIfAborted()
      rememberModel(conversation)
      // A conversation opened without a usable model opens now with this
      // one, outside the queue: its opening waits for an archive or a
      // restore of it that may stand behind this write.
      const cached = cache.get(conversation.id)
      if (cached && !cached.runtime) {
        await reloadSession(conversation.id)
      }
    } catch (error) {
      shown.drop()
      report('failures.changeModel', t('failures.changeModel'), error)
    }
  }

  /** A null choice follows the preference again, even after it changes. */
  async function changeCompactionMethod(conversation: Conversation, compactionMethod: CompactionMethod | null): Promise<void> {
    if (conversation.persistence !== 'synced' || conversation.metadata.shown.value?.compactionMethod === compactionMethod) {
      return
    }
    const shown = conversation.metadata.change((metadata) => ({ ...metadata, compactionMethod }))
    const signal = lifetime.signal
    try {
      await writes.run(conversation.id, () => {
        signal.throwIfAborted()
        return patch(conversation.id, { compactionMethod }, undefined, shown)
      })
    } catch (error) {
      shown.drop()
      report('failures.fieldsNotUpdated', t('failures.fieldsNotUpdated'), error)
    }
  }

  /**
   * The user makes `workflow` the conversation's Workflow menu choice, which
   * its project's next conversation starts with; settles once it is written or
   * refused.
   */
  async function changeWorkflow(id: string, workflow: WorkflowChoice): Promise<void> {
    const conversation = items.value.find((item) => item.id === id)
    if (conversation) {
      remember(conversation, { lastWorkflow: workflow })
    }
    await applyWorkflow(id, workflow)
  }

  /**
   * A new conversation that chose the workflow `chosen`, which its directory
   * does not have, goes on with `starting`, what the backend says it starts
   * with; nothing is remembered.
   */
  function settleStartingWorkflow(id: string, chosen: string, starting: WorkflowChoice): void {
    const conversation = items.value.find((item) => item.id === id)
    if (!conversation || conversation.persistence !== 'draft' || starting.type === 'workflow') {
      return
    }
    if (conversation.workflow.type === 'workflow' && conversation.workflow.id === chosen) {
      conversation.workflow = starting
      saveDrafts()
    }
  }

  /**
   * Makes `workflow` the conversation's Workflow menu choice: it shows at
   * once, and a write that fails or is refused gives the stored choice
   * back; settles once it is written or refused. A conversation without a
   * record keeps it in its draft, which its first send gives the record.
   */
  async function applyWorkflow(id: string, workflow: WorkflowChoice): Promise<void> {
    const conversation = items.value.find((item) => item.id === id)
    if (conversation && conversation.persistence !== 'synced') {
      conversation.workflow = workflow
      saveDrafts()
      return
    }
    if (!conversation) {
      return
    }
    const change = conversation.metadata.change((metadata) => ({ ...metadata, workflow }))
    conversation.workflow = workflow
    const signal = lifetime.signal
    await writes
      .run(id, () => {
        signal.throwIfAborted()
        return patch(id, { workflow }, undefined, change)
      })
      .catch((error) => {
        change.drop()
        report('failures.changeWorkflow', t('failures.changeWorkflow'), error)
      })
  }

  /**
   * Turns the schedule `schedule` of the conversation `id` off, or with
   * `paused` false on, the switch of its row in the Schedules menu: the row
   * shows it at once, and returns if the backend refuses. When it next wakes
   * the conversation comes with the metadata the change brings.
   */
  async function pauseSchedule(id: string, schedule: string, paused: boolean): Promise<void> {
    const conversation = items.value.find((item) => item.id === id)
    if (!conversation || conversation.persistence !== 'synced') {
      return
    }
    const change = conversation.metadata.change((metadata) => ({
      ...metadata,
      schedules: metadata.schedules.map((each) => (each.id === schedule
        ? { ...each, paused, nextAt: paused ? null : each.nextAt }
        : each)),
    }))
    const signal = lifetime.signal
    await writes
      .run(id, async () => {
        signal.throwIfAborted()
        change.send()
        await apiRequest(`/conversations/${encodeURIComponent(id)}/schedules/${encodeURIComponent(schedule)}`, {
          method: 'PATCH',
          signal,
          ...jsonBody({ paused } satisfies ScheduleChange),
        })
        change.land()
      })
      .catch((error) => {
        change.drop()
        report('failures.pauseSchedule', t('failures.pauseSchedule'), error)
      })
  }

  /**
   * Deletes the schedule `schedule` of the conversation `id`, the Schedules menu's
   * Delete: it leaves the menu at once, and returns if the backend refuses.
   */
  async function deleteSchedule(id: string, schedule: string): Promise<void> {
    const conversation = items.value.find((item) => item.id === id)
    if (!conversation || conversation.persistence !== 'synced') {
      return
    }
    const change = conversation.metadata.change((metadata) => ({
      ...metadata,
      schedules: metadata.schedules.filter((each) => each.id !== schedule),
    }))
    const signal = lifetime.signal
    await writes
      .run(id, async () => {
        signal.throwIfAborted()
        change.send()
        await apiRequest(`/conversations/${encodeURIComponent(id)}/schedules/${encodeURIComponent(schedule)}`, {
          method: 'DELETE',
          signal,
        })
        change.land()
      })
      .catch((error) => {
        change.drop()
        report('failures.deleteSchedule', t('failures.deleteSchedule'), error)
      })
  }

  /**
   * Sorts the task board the conversation `id` shows, or with null shows its
   * rows in the order they were added: the board shows it at once, and goes
   * back if the backend refuses.
   */
  async function sortBoard(id: string, sort: BoardSort | null): Promise<void> {
    const conversation = items.value.find((item) => item.id === id)
    if (!conversation || conversation.persistence !== 'synced') {
      return
    }
    const change = conversation.metadata.change((metadata) => {
      const { board } = metadata
      // Metadata that holds the sort already stays the same object, which lets
      // the change leave: else it would show again once a later click's left.
      return !board || (board.sort?.columnId === sort?.columnId && board.sort?.direction === sort?.direction)
        ? metadata
        : { ...metadata, board: { ...board, sort: sort ?? undefined } }
    })
    const signal = lifetime.signal
    await writes
      .run(id, async () => {
        signal.throwIfAborted()
        change.send()
        await apiRequest(`/conversations/${encodeURIComponent(id)}/board/sort`, {
          method: 'PUT',
          signal,
          ...jsonBody({ sort } satisfies BoardSortChange),
        })
        change.land()
      })
      .catch((error) => {
        change.drop()
        report('failures.sortBoard', t('failures.sortBoard'), error)
      })
  }

  /** Whether two choices of the Workflow menu are the same. */
  /** The conversation's model settings become the last choice where it belongs. */
  function rememberModel(conversation: Conversation): void {
    const settings = conversation.model
    if (!settings.providerId || !settings.modelId) {
      return
    }
    remember(conversation, { lastModel: { ...settings } })
  }

  /**
   * Saves an explicit choice made in `conversation` where it belongs: on its
   * project, which its next conversation starts with, or in the
   * preferences for one outside projects.
   */
  function remember(conversation: Conversation, choice: RememberedChoices): void {
    if (conversation.projectId === null) {
      preferences.update(choice)
      return
    }
    resources.rememberInProject(conversation.projectId, choice)
  }

  /**
   * Sends the draft the way the composer chose: as the next message, as a steer
   * of the running turn, or into the queue, which is a message sent while a
   * turn runs. The message shows as what it will be from the send, and goes
   * after the messages still on their way, never ahead of them.
   */
  async function send(conversation: Conversation, way: SendWay = 'send'): Promise<void> {
    if (
      conversation.archived ||
      // A file whose upload failed, or one gone, is retried, removed or
      // attached again in the composer first.
      filesById(conversation, [...conversation.attachmentIds, ...commentFileIds(conversation)])
        .some((file) => isComposerFile(file) && (file.phase === 'failed' || file.phase === 'missing')) ||
      (!conversation.draft.trim() && !conversation.attachmentIds.length && !conversation.comments.length)
    ) {
      return
    }
    // In the order the conversation reads them, as the pill lists them.
    const comments = inReadingOrder(conversation.comments, latestBlocks(conversation.history))
    // The waiting comments go with the message, whether it steers or queues.
    const fileIds = messageFiles(conversation).map((file) => file.id)
    // The message leaves the composer as it becomes one on its way, in one
    // step: no saved draft holds it in both.
    let pending!: PendingSend
    atOnce(() => {
      pending = addPendingSend(conversation, way, conversation.draft, fileIds, { comments })
      conversation.draft = ''
      conversation.attachmentIds = []
      conversation.comments = []
    })
    await deliverInOrder(conversation, pending)
  }

  /**
   * Steer on a new comment: a message holding this comment alone goes at
   * once, as the composer's Return would send one, steering or waiting in the
   * queue while the agent works; the comments waiting in the draft and its text
   * and files stay as they are.
   */
  async function sendComment(conversation: Conversation, comment: WaitingComment): Promise<void> {
    // Refused, it waits with the others rather than being lost.
    if (conversation.archived) {
      setComments(conversation, [...conversation.comments, comment])
      return
    }
    const way = chooseSendWay(agentWorks(conversation.phase, conversation.pendingSends), preferences.sendWhileRunning, false)
    const pending = addPendingSend(conversation, way, '', [], { comments: [comment] })
    commentSends.add(pending.id)
    try {
      await deliverInOrder(conversation, pending)
    } finally {
      commentSends.delete(pending.id)
    }
  }

  /**
   * Tells the backend the user took the suggested reply `text`. This only
   * measures: a failure is logged and changes nothing the user sees.
   */
  function reportSuggestion(conversation: Conversation, text: string, as: SuggestedReplyUse): void {
    const kept = conversation.suggestedReplies
    const reply = kept?.replies.indexOf(text) ?? -1
    if (!kept || reply < 0) {
      return
    }
    reportSuggestedReplyUsed(conversation.id, { blockId: kept.blockId, reply, as }).catch((error: unknown) => {
      pageLog.warn('suggested_replies.report_failed', errorFields(error), conversation.id)
    })
  }

  /**
   * A suggested reply's tap: its words go at once as a message of their own,
   * as the composer's Return would send one, steering or waiting in the queue
   * while the agent works; the draft, its comments and its files stay as they
   * are.
   */
  async function sendSuggestion(conversation: Conversation, text: string): Promise<void> {
    if (conversation.archived) {
      return
    }
    reportSuggestion(conversation, text, 'sent')
    const way = chooseSendWay(agentWorks(conversation.phase, conversation.pendingSends), preferences.sendWhileRunning, false)
    await deliverInOrder(conversation, addPendingSend(conversation, way, text, []))
  }

  /**
   * Save for Later: the composer's message, its files included, stands at the top
   * of the list and leaves the composer at once, under the id the page gives it,
   * once its files are uploaded; the backend keeps it and empties the draft with
   * it.
   */
  async function saveForLater(conversation: Conversation): Promise<void> {
    if (
      conversation.archived ||
      messageFiles(conversation).some((file) => isComposerFile(file) && file.phase === 'failed') ||
      isEmptyMessage(conversation.draft, conversation.attachmentIds.length)
    ) {
      return
    }
    try {
      await uploaded(conversation)
    } catch (error) {
      report('failures.saveMessage', t('failures.saveMessage'), error)
      return
    }
    const { text, files } = composerWriting(conversation).writing
    const write: SavedWrite = { kind: 'save', id: crypto.randomUUID(), text, files }
    // The save is queued in the same step that empties the composer, so a
    // page that closes now leaves it for the next one, and no emptied
    // composer without it.
    const started = atOnce(() => {
      const sent = recordSync.saveForLater(conversation, write.id, { text, files })
      conversation.savedWrites = [...conversation.savedWrites, write]
      return sent
    })
    await writeSaved(conversation, write, started)
  }

  /** Resolves once every file of the composer's message is uploaded; rejects when one cannot be. */
  async function uploaded(conversation: Conversation): Promise<void> {
    await Promise.all(messageFiles(conversation).flatMap((file) => isComposerFile(file) ? [uploads.uploaded(file)] : []))
  }

  /**
   * Edit on a message of the list: it opens in the composer's edit mode and
   * stays in the list in its place, and the draft waits unchanged until the
   * edit ends. An edit of another saved message gives way, its changes
   * dropped. `message` is what the edit opens with, the message as the list
   * holds it unless an edited send of it came back undelivered.
   */
  function editSaved(conversation: Conversation, id: string, message?: Message): Promise<void> {
    const editable = () => {
      const open = conversation.messageEdit
      return !conversation.archived && !(open?.kind === 'message' && open.phase !== 'editing')
    }
    const open = (opened: Message) => {
      if (editable()) {
        conversation.messageEdit = beginSavedEdit(id, savedEditContent(conversation, opened))
      }
    }
    if (!editable()) {
      return Promise.resolve()
    }
    if (message) {
      open(message)
      return Promise.resolve()
    }
    return withSavedMessage(conversation, id, open)
  }

  /**
   * Runs `use` with the saved message `id` whole, as a use of it needs: at
   * once when the page holds its whole text, in its queue or in the list,
   * otherwise once it is read. It
   * does not run for a message no longer listed, nor when the read failed,
   * which is reported.
   */
  function withSavedMessage(conversation: Conversation, id: string, use: (message: Message) => void): Promise<void> {
    // What the row shows while the backend has not taken the message or its
    // edit: the queued write, the newest of the message's.
    const queued = conversation.savedWrites.findLast((each) => each.id === id)
    if (queued) {
      use({ text: queued.text, files: queued.files })
      return Promise.resolve()
    }
    const listedNow = () => conversation.record.shown.value?.saved.find((each) => each.id === id)
    const listed = listedNow()
    if (!listed) {
      return Promise.resolve()
    }
    const whole = wholeListed(listed)
    if (whole) {
      use(whole)
      return Promise.resolve()
    }
    return readSaved(conversation.id, id, lifetime.signal).then(
      ({ text, files }) => {
        // Another page may have sent or deleted it while it was read.
        if (listedNow()) {
          use({ text, files })
        }
      },
      (error: unknown) => {
        if (!(error instanceof ApiError && error.code === 'saved_not_found')) {
          report('failures.readSaved', t('failures.readSaved'), error)
        }
      },
    )
  }

  /** A saved message as its edit holds it: its text, and each file where its mark stands. */
  function savedEditContent(conversation: Conversation, message: Message): MessageEditContent[] {
    return storedMessageContent<MessageEditContent>(message.text, message.files.map((file): MessageEditContent[] => {
      if (file.type === 'upload') {
        return [{
          type: 'upload',
          ref: file.ref,
          fileName: file.fileName,
          mediaType: file.mediaType,
          sha256: file.sha256,
          ...(file.snippet ? { snippet: file.snippet } : {}),
        }]
      }
      const shown = draftAttachment(conversation, file)
      return [{ type: 'remote_file', deviceId: file.deviceId, path: file.path, device: shown.kind === 'reference' ? shown.device : file.deviceId }]
    }))
  }

  /**
   * Save on a saved message's edit: the message holds the edit in its place
   * at once, and the edit ends. One another page sent or deleted meanwhile is
   * refused, and the edit is dropped with a toast that says so.
   */
  function saveSavedEdit(conversation: Conversation): void {
    const edit = conversation.messageEdit
    if (edit?.kind !== 'saved' || conversation.archived || !editHasContent(edit)) {
      return
    }
    const message = editedMessage(edit.content)
    conversation.messageEdit = null
    const write: SavedWrite = { kind: 'edit', id: edit.savedId, ...message }
    // A newer edit takes an older one's place; a Save for Later of the
    // message still on its way stays, and the edit follows it.
    conversation.savedWrites = [...conversation.savedWrites.filter((each) => each.kind !== 'edit' || each.id !== write.id), write]
    saveDrafts()
    void writeSaved(conversation, write)
  }

  /**
   * Writes a Save for Later or an edit of a saved message, `write`, which the
   * web browser keeps until the backend takes it or refuses it; `started` is
   * the write when the caller sent it already. A page that lets the
   * conversation go before the answer keeps it, for the next page to send
   * again. A refused Save for Later is back in the composer, and a message
   * sent or deleted meanwhile ends its edit; any other refusal of an edit
   * keeps it, with its text, for the next page.
   */
  async function writeSaved(
    conversation: Conversation,
    write: SavedWrite,
    started?: Promise<'landed' | 'waiting' | 'refused' | 'gone'>,
  ): Promise<void> {
    const signal = lifetime.signal
    const message = { text: write.text, files: write.files }
    const ended = await (started ?? (write.kind === 'save'
      ? recordSync.saveForLater(conversation, write.id, message, true)
      : recordSync.rewrite(conversation, write.id, message)))
    if (signal.aborted || (write.kind === 'edit' && ended === 'refused')) {
      return
    }
    // By identity, never by id: a newer edit of the same message took this
    // write's place in the queue and stays until its own answer. The queue is
    // reactive, so both sides are read raw.
    conversation.savedWrites = conversation.savedWrites.filter((each) => toRaw(each) !== toRaw(write))
    saveDrafts()
  }

  /**
   * Send on the edit the composer shows: a sent message's goes as its edit;
   * a saved message's goes the way the composer chose, `way`, as the edit
   * holds it, and leaves the list as Send on its row does.
   */
  function submitEdit(conversation: Conversation, way: SendWay): Promise<void> {
    const edit = conversation.messageEdit
    if (edit?.kind !== 'saved') {
      return submitMessageEdit(editHost(conversation))
    }
    if (conversation.archived || !editHasContent(edit)) {
      return Promise.resolve()
    }
    conversation.messageEdit = null
    const message = editedMessage(edit.content)
    sendListed(conversation, edit.savedId, message, way, true)
    return Promise.resolve()
  }

  /**
   * Send on a saved message: it goes the way the composer chose, `way`, as a
   * turn of its own, and shows in the conversation at once as a message on
   * its way, as one sent from the composer does, which leaves the list. The
   * page keeps where it came from, so a send interrupted by a reload goes
   * again from the list with the same turn; one another page sent or
   * deleted first is gone, and nothing is sent.
   */
  function sendSaved(conversation: Conversation, id: string, way: SendWay): Promise<void> {
    if (conversation.archived) {
      return Promise.resolve()
    }
    return withSavedMessage(conversation, id, (message) => {
      if (!conversation.archived) {
        // A queued edit is what the row shows, and what goes.
        sendListed(conversation, id, message, way, conversation.savedWrites.some((write) => write.kind === 'edit' && write.id === id))
      }
    })
  }

  /**
   * Sends `message` from the list as the saved message `id`, `edited` when an
   * edit changed it.
   */
  function sendListed(conversation: Conversation, id: string, message: Message, way: SendWay, edited: boolean): void {
    const files = message.files.map((file) => draftAttachment(conversation, file))
    conversation.files = [
      ...conversation.files,
      ...files.filter((file) => !conversation.files.some((held) => held.id === file.id)),
    ]
    const fileIds = files.map((file) => file.id)
    const pending = addPendingSend(conversation, way, message.text, fileIds, { saved: id, edited })
    recordSync.hideSent(conversation, id, pending.id)
    void deliverInOrder(conversation, pending)
  }

  /**
   * Delete on a message of the list: it goes at once, and the toast's Undo
   * saves it again, under a new id. A refused deletion brings the message
   * back, and the toast goes.
   */
  async function deleteSaved(conversation: Conversation, id: string): Promise<void> {
    const open = conversation.messageEdit
    if (open?.kind === 'saved' && open.savedId === id) {
      conversation.messageEdit = null
    }
    const listed = conversation.record.shown.value?.saved.find((each) => each.id === id)
    if (!listed || conversation.archived) {
      return
    }
    // What was to be written of a message that goes is no more to write.
    conversation.savedWrites = conversation.savedWrites.filter((write) => write.id !== id)
    // The message leaves and the toast shows at once, whatever its length. Undo
    // saves it again whole: the list holds it whole when it is short, and the
    // backend's answer to the deletion carries it otherwise.
    const whole = wholeListed(listed)
    const removal = recordSync.remove(conversation, id)
    const saveAgain = (message: Message | null) => {
      if (message) {
        void recordSync.resave(conversation, crypto.randomUUID(), message)
      }
    }
    const toast = showDeleted(() => {
      if (whole) {
        saveAgain(whole)
      } else {
        void removal.then(({ message }) => saveAgain(message))
      }
    })
    if ((await removal).ended === 'refused') {
      dismissToast(toast)
    }
  }

  /** The toast a deletion shows, whose Undo runs `undo`. */
  function showDeleted(undo: () => void): string {
    return showToast({ title: t('savedDeleted'), tone: 'neutral', action: { label: shared('common.undo'), run: undo } })
  }

  /**
   * Holds a message as sent and not yet confirmed, after those still on
   * their way, with the comments it carries or the message saved for later
   * it is; answers it as the conversation holds it.
   */
  function addPendingSend(
    conversation: Conversation,
    way: SendWay,
    text: string,
    fileIds: string[],
    { comments = [], saved, edited }: { comments?: WaitingComment[]; saved?: string; edited?: boolean } = {},
  ): PendingSend {
    if (conversation.persistence === 'draft') {
      conversation.persistence = 'pending'
    }
    const id = crypto.randomUUID()
    // Plain copies: the page keeps its messages on their way in the web browser's storage.
    const carried = comments.map((comment) => ({ ...comment, content: { text: comment.content.text, fileIds: [...comment.content.fileIds] } }))
    conversation.pendingSends = [...conversation.pendingSends, { id, way, text, fileIds, comments: carried, error: null, followers: [], ...(saved ? { saved } : {}), ...(edited ? { edited: true as const } : {}) }]
    sentNow(conversation, id)
    pageLog.info('message.sent', {
      message: id,
      way,
      saved: saved !== undefined,
      attachments: fileIds.length,
      comments: comments.length,
      held_before: conversation.pendingSends.length - 1,
    }, conversation.id)
    return conversation.pendingSends.find((pending) => pending.id === id)!
  }

  /**
   * Writes each change of where a message on its way stands (`composing` is
   * the composer, before the send; `uploading` waits for its files; `sending`
   * has been given to the session; `delivered` is accepted; `failed` is
   * refused), with how long it stood in the one it left. Answers the change.
   */
  function trackSend(conversationId: string, message: string): (to: 'uploading' | 'sending' | 'delivered' | 'failed', cause: string) => void {
    let state: 'composing' | 'uploading' | 'sending' | 'delivered' | 'failed' = 'composing'
    let since = performance.now()
    return (to, cause) => {
      const now = performance.now()
      pageLog.info('message.state_changed', { message, from: state, to, cause, ms: Math.round(now - since) }, conversationId)
      state = to
      since = now
    }
  }

  /**
   * The alert of the message `id`, which was not delivered: it goes again
   * with its id as a new message at the end, after the messages on their way,
   * answered next, or queued while a turn runs or a message on its way starts
   * one. A steer the session already holds is not sent again, and one a resend
   * cannot deliver stays where it is, for its Edit.
   */
  async function retrySend(conversation: Conversation, id: string): Promise<void> {
    if (conversation.archived) {
      return
    }
    const again = conversation.pendingSends.filter((pending) =>
      pending.id === id && pending.error !== null && resendable(conversation, pending))
    const delivered = again.map((pending) => {
      withdrawSend(conversation, pending)
      pending.followers = []
      pending.way = agentWorks(conversation.phase, conversation.pendingSends) ? 'queue' : 'send'
      pending.error = null
      delete pending.requestId
      conversation.pendingSends = [...conversation.pendingSends, pending]
      sentNow(conversation, pending.id)
      return deliverInOrder(conversation, pending)
    })
    await Promise.all(delivered)
  }

  /**
   * The message leaves the messages on their way without being delivered:
   * the messages it followed keep their place before the one sent after it.
   */
  function withdrawSend(conversation: Conversation, pending: PendingSend): void {
    conversation.pendingSends = conversation.pendingSends.filter((each) => each.id !== pending.id)
    markWithdrawn(conversation.pendingSends, pending.id)
  }

  /**
   * The message `id` is sent now, after every message held: each follows
   * it with `id`, but one a message after which the transcript holds
   * already, which stands before that one for good.
   */
  function sentNow(conversation: Conversation, id: string): void {
    markSent(conversation.pendingSends, id, (message) => message.followers.some((each) => isWritten(conversation, each)))
  }

  /** Delivers the message once the conversation's messages sent before it are delivered or failed. */
  function deliverInOrder(conversation: Conversation, pending: PendingSend): Promise<void> {
    return deliveries.run(conversation.id, () =>
      deliver(conversation, pending, pending.way === 'steer' ? 'steer' : 'message'))
  }

  /**
   * Delivers the message the conversation holds as sent: waits for every
   * upload of its files, trying again one that failed, makes the
   * conversation's record when it has none, then gives the message to the
   * session with its id, which takes it once, as a message or as a steer. A
   * message never goes without a file of it: one that cannot be uploaded leaves
   * it undelivered.
   */
  async function deliver(
    conversation: Conversation,
    pending: PendingSend,
    way: 'message' | 'steer',
  ): Promise<void> {
    const signal = lifetime.signal
    pending.error = null
    delete pending.requestId
    // The files of the message and of its comments.
    const files = filesById(conversation, pendingFileIds(pending))
    const moved = trackSend(conversation.id, pending.id)
    moved(files.length > 0 ? 'uploading' : 'sending', 'delivery_started')
    const sentFiles = async () => {
      const [content, comments] = await Promise.all([sentContent(conversation, pending), sentComments(conversation, pending)])
      if (files.length > 0) {
        moved('sending', 'files_uploaded')
      }
      return { content, comments }
    }
    saveDrafts()
    // A backend out of reach fails nothing: the record's request waits in the
    // HTTP client, and the message waits in the runtime for the conversation
    // to open, and goes with its id once the backend answers again. Only a
    // refusal is a failed delivery.
    const current = () => conversation.pendingSends.some((each) => each.id === pending.id)
    const checking = setInterval(userWaits, CHECK_WHILE_SENDING_MS)
    try {
      if (pending.saved) {
        const unsent = notDeliveredAfter(NOT_DELIVERED_AFTER_MS)
        try {
          await untilUnsent(deliverSaved(conversation, pending, pending.saved, way), unsent.signal)
        } finally {
          unsent.stop()
        }
        moved('delivered', 'accepted')
        return
      }
      if (way === 'message' && conversation.persistence !== 'synced') {
        // The conversation's first message goes with its creation, once its
        // files are uploaded. It stays on its way until the session shows it,
        // which the lane's opening brings, so the tail row says Requesting
        // throughout.
        const { content, comments } = await sentFiles()
        const unsent = notDeliveredAfter(NOT_DELIVERED_AFTER_MS)
        try {
          await untilUnsent(persistConversation(conversation, {
            messageId: pending.id,
            content,
            ...(comments.length > 0 ? { comments } : {}),
          }), unsent.signal)
        } finally {
          unsent.stop()
        }
        moved('delivered', 'created_with_conversation')
        return
      }
      // The record is made while the files upload; the wait for the session
      // to confirm the message counts from the end of the uploads, which a
      // slow network makes as long as the files are large.
      const persisted = persistConversation(conversation)
      persisted.catch(() => {})
      const { content, comments } = await sentFiles()
      const unsent = notDeliveredAfter(NOT_DELIVERED_AFTER_MS)
      try {
        await untilUnsent(persisted, unsent.signal)
        const runtime = await untilUnsent(runtimeFor(conversation), unsent.signal)
        await (way === 'steer'
          ? runtime.steer(content, pending.id, comments, unsent.signal)
          : runtime.submit(content, pending.id, comments, unsent.signal))
      } finally {
        unsent.stop()
      }
      clearSubmission(conversation, pending.id)
      moved('delivered', 'accepted')
    } catch (error) {
      moved('failed', errorCode(error) ?? (error instanceof Error ? error.name : 'unknown'))
      // The page let the conversations go, as a sign-out does, or the message is no longer one to send.
      if (!signal.aborted && current()) {
        const wish = wishes.get(pending.id)
        // A message not delivered is no steer or queued message to act on.
        wishes.delete(pending.id)
        stopRemoving(conversation, pending.id)
        if (wish === 'delete') {
          // One the user deleted meanwhile goes as a message not delivered does.
          deleteNotDelivered(conversation, pending)
        } else if (wish === 'recall' && pending.saved) {
          // One from the list the user took back meanwhile is listed again.
          dropSubmission(conversation, pending.id, 'withdrawn')
          recordSync.unsend(conversation, pending.id)
        } else if (wish === 'recall' && isEmptyMessage(conversation.draft, conversation.attachmentIds.length) && conversation.comments.length === 0) {
          // One the user took back meanwhile goes back into the empty
          // composer as it was, its files and its comments with it.
          withdrawSend(conversation, pending)
          refill(conversation, pending.text, pending.fileIds)
          setComments(conversation, pending.comments)
        } else if (commentSends.has(pending.id)) {
          // A comment's Steer not delivered: its comment waits with the
          // others again, the draft and they as they were, and says why.
          withdrawSend(conversation, pending)
          setComments(conversation, [...conversation.comments, ...pending.comments])
          report('failures.sendComment', t('failures.sendComment'), error)
        } else {
          // Its row comes back, undelivered with the reason and the request
          // it was refused on: a draft the composer holds is not to be
          // replaced, and the message is not lost.
          pending.error = errorMessage(error)
          const requestId = requestIdOf(error)
          if (requestId !== null) {
            pending.requestId = requestId
          }
        }
      }
    } finally {
      clearInterval(checking)
    }
    if (!signal.aborted) {
      saveDrafts()
    }
  }

  /**
   * Gives up waiting for the session to confirm a message after `ms`, or at
   * once while the browser says it is offline: the message is then not
   * delivered, with its Try Again, rather than on its way for as long as the
   * network is gone. One that arrives after all is taken once by its id.
   */
  function notDeliveredAfter(ms: number): { signal: AbortSignal; stop: () => void } {
    const controller = new AbortController()
    const giveUp = () => controller.abort(coded(new Error('Jush can’t be reached.'), 'unreachable'))
    const timer = setTimeout(giveUp, ms)
    const stopWatching = watch(browserOnline, (online) => {
      if (!online) {
        giveUp()
      }
    }, { immediate: true })
    return {
      signal: controller.signal,
      stop: () => {
        clearTimeout(timer)
        stopWatching()
      },
    }
  }

  /**
   * The content a message on its way sends: its text with each file where its
   * mark stands, once the file's upload is done. A message never goes
   * without a file of it: one that cannot be uploaded rejects.
   */
  function sentContent(conversation: Conversation, pending: PendingSend): Promise<ClientContent[]> {
    return writtenContent(conversation, pending.text, pending.fileIds)
  }

  /** The comments a message on its way sends, each one's content as `sentContent` makes the message's. */
  function sentComments(conversation: Conversation, pending: PendingSend): Promise<ClientComment[]> {
    return Promise.all(pending.comments.map(async ({ content, ...comment }) =>
      ({ ...comment, content: await writtenContent(conversation, content.text, content.fileIds) })))
  }

  /**
   * The content of a message the page wrote, `text` with each file of `fileIds`
   * where its mark stands, once its upload is done; rejects when a file
   * cannot be uploaded or is gone.
   */
  async function writtenContent(conversation: Conversation, text: string, fileIds: readonly string[]): Promise<ClientContent[]> {
    const files = filesById(conversation, fileIds)
    if (files.length !== fileIds.length || files.length !== markCount(text)) {
      throw new Error('A file of this message is no longer available. Attach it again.')
    }
    const references = await Promise.all(files.map(async (file): Promise<ClientContent> => {
      if (!isComposerFile(file)) {
        return { type: 'remote_file', deviceId: file.deviceId, path: file.path }
      }
      const upload = await uploads.uploaded(file)
      return { type: 'upload', ref: upload.id, fileName: file.name }
    }))
    return joinMessageContent(text, references.map((reference) => [reference]))
  }

  /**
   * Delivers a message from the list, `saved`, as the turn `pending.id`: the
   * backend sends it, as an edit changed it when it did, and takes it off the
   * list. One gone from the list, which another page sent or deleted, is sent
   * by nobody, and its row here goes too; an edited one goes as edited.
   */
  async function deliverSaved(conversation: Conversation, pending: PendingSend, saved: string, way: 'message' | 'steer'): Promise<void> {
    // A message saved a moment ago is on the backend's list only once its
    // save, made before the send, is answered.
    await recordSync.settled(conversation)
    const runtime = await runtimeFor(conversation)
    const delivery = way === 'steer' ? 'steer' : pending.way === 'queue' ? 'queue' : 'message'
    const content = pending.edited ? await sentContent(conversation, pending) : undefined
    if (await runtime.sendSaved(saved, pending.id, delivery, content)) {
      clearSubmission(conversation, pending.id)
    } else {
      dropSubmission(conversation, pending.id, 'withdrawn')
    }
    recordSync.sent(conversation, pending.id)
    saveDrafts()
  }

  /** A sent message waits for a file's upload, which closing the page would stop. */
  const waitingForUploads = computed(() => items.value.some((conversation) =>
    conversation.pendingSends.some((pending) => pending.error === null && conversation.files.some((file) =>
      pendingFileIds(pending).includes(file.id) && isComposerFile(file) && !file.upload))))

  /**
   * Takes a file a pasted message holds as a blob of the user's into the
   * conversation's composer at once, attaching beside its capsule
   * (`ConversationUploads.claimFile`).
   */
  function claimFile(conversation: Conversation, file: CopiedStoredFile, picture: File | null) {
    return uploads.claimFile(conversation, file, picture)
  }

  /** Takes a file on a paired device a pasted message names, as many times as messages name it. */
  function carryDeviceFile(conversation: Conversation, file: CopiedDeviceFile): ProductAttachment {
    conversation.files.push({ ...composerRemoteAttachment({ device: file.device, path: file.path }), deviceId: file.deviceId })
    return conversation.files.at(-1)!
  }

  /**
   * How a message pasted into the conversation's composer brings its files
   * back: a stored file at once, attaching beside its capsule without its
   * bytes, and a device file by its device and path.
   */
  function pasteHost(conversation: Conversation): PasteHost {
    return {
      claim: (file, picture) => {
        const { item, kept } = claimFile(conversation, file, picture)
        return { capsule: composerCapsule(item), kept }
      },
      remote: (file) => composerCapsule(carryDeviceFile(conversation, file)),
    }
  }

  /** How many files a message's text holds a place for. */
  function markCount(text: string): number {
    return text.split(ATTACHMENT_MARK).length - 1
  }

  /** The files the message has, in the order of its capsules; the rest wait for an undo. */
  function messageFiles(conversation: Conversation): Conversation['files'] {
    return filesById(conversation, conversation.attachmentIds)
  }

  /** The conversation's file under each of `ids` it holds one under, in their order. */
  function filesById(conversation: Conversation, ids: readonly string[]): Conversation['files'] {
    return ids.flatMap((id) => {
      const file = conversation.files.find((each) => each.id === id)
      return file ? [file] : []
    })
  }

  /** A file of the composer's with no upload and nothing to make one from: its bytes went with the page that had them. */
  function isGone(file: ProductAttachment): boolean {
    return isComposerFile(file) && !file.upload && !file.file && !file.claim
  }

  /**
   * Whether sending the message again could deliver it: a file of it gone,
   * or files that do not match the places its text holds for them, fail
   * every time, and only Edit mends the message. A message from the list goes again from
   * there.
   */
  function resendable(conversation: Conversation, pending: PendingSend): boolean {
    if (pending.saved) {
      return true
    }
    const whole = (text: string, fileIds: readonly string[]) => {
      const files = filesById(conversation, fileIds)
      return files.length === fileIds.length && files.length === markCount(text) && !files.some(isGone)
    }
    const all = pendingFileIds(pending)
    return new Set(all).size === all.length &&
      whole(pending.text, pending.fileIds) &&
      pending.comments.every((comment) => whole(comment.content.text, comment.content.fileIds))
  }

  /** `comments` as a message's bubble shows them, each file found among `files`. */
  function shownComments(comments: readonly WaitingComment[], files: readonly ProductAttachment[]): ShownComment[] {
    return comments.map(({ content, ...comment }) => ({
      ...comment,
      markdown: content.text,
      attachments: content.fileIds.flatMap((id) => files.filter((file) => file.id === id).map(composerCapsule)),
    }))
  }

  /** The messages on their way and those not delivered, as the conversation shows them. */
  function submissions(conversation: Conversation): PendingSubmissionState[] {
    const shown = conversation.pendingSends.filter((pending) => !aboveOpeningPage(conversation, pending))
    const sending: PendingSubmissionState[] = shown.map((pending) => ({
      id: pending.id,
      way: pending.way,
      text: pending.text,
      attachments: filesById(conversation, pending.fileIds),
      comments: shownComments(pending.comments, conversation.files),
      error: pending.error,
      requestId: pending.requestId ?? null,
      // An archived conversation sends nothing until it is restored.
      ...(pending.error !== null && (conversation.archived || !resendable(conversation, pending)) ? { retryable: false } : {}),
      ...(pending.followers.length > 0 ? { followers: [...pending.followers] } : {}),
    }))
    const delivered: PendingSubmissionState[] = conversation.delivered.map((sent) => ({
      id: sent.id,
      way: 'send',
      text: sent.text,
      attachments: sent.fileIds.flatMap((id) => sent.files.filter((file) => file.id === id)),
      comments: shownComments(sent.comments, sent.files),
      error: null,
      delivered: true,
    }))
    // Every message the backend took was sent before those still on their way.
    return [...delivered, ...sending]
  }


  /**
   * Edit on a message not delivered: its text, files and comments go back into
   * the composer, after what it holds, as a paste at its end adds them, and its
   * row goes, in one step.
   *
   * - A file of it that is gone comes back as a capsule that says so, to remove
   *   or attach again.
   * - So does each place its text holds for a file it has none for.
   * - A file it has beyond those places stands at the end of its text.
   *
   * One sent from the list is listed again and edited there, as the list's Edit
   * does.
   */
  function editSend(conversation: Conversation, id: string): void {
    const pending = conversation.pendingSends.find((each) => each.id === id)
    if (conversation.archived || pending?.error == null) {
      return
    }
    if (pending.saved) {
      // An edited one opens as it was sent, so the edit is not lost.
      const edited = pending.edited
        ? { text: pending.text, files: filesById(conversation, pending.fileIds).flatMap((file) => draftFile(file) ?? []) }
        : undefined
      backToList(conversation, id)
      void editSaved(conversation, pending.saved, edited)
      return
    }
    const taken = new Set<string>()
    // Each place for a file and each file, the file where it is still held.
    const whole = (text: string, fileIds: readonly string[]) => {
      const marks = markCount(text)
      const files = Array.from({ length: Math.max(marks, fileIds.length) }, (_, index): ProductAttachment => {
        const fileId = fileIds[index]
        const held = fileId === undefined || taken.has(fileId) ? undefined : conversation.files.find((file) => file.id === fileId)
        if (fileId !== undefined) {
          taken.add(fileId)
        }
        return held && !isGone(held)
          ? held
          : { kind: 'file', id: crypto.randomUUID(), name: held?.name ?? t('drafts.missingFile'), phase: 'missing', file: null, upload: null }
      })
      return { text: text + ATTACHMENT_MARK.repeat(Math.max(0, fileIds.length - marks)), files }
    }
    const { text, files } = whole(pending.text, pending.fileIds)
    const comments = pending.comments.map(({ content, ...comment }) => {
      const kept = whole(content.text, content.fileIds)
      return { comment: { ...comment, content: { text: kept.text, fileIds: kept.files.map((file) => file.id) } }, files: kept.files }
    })
    atOnce(() => {
      wishes.delete(id)
      withdrawSend(conversation, pending)
      for (const file of [...files, ...comments.flatMap((each) => each.files)]) {
        if (!conversation.files.includes(file)) {
          conversation.files.push(file)
        }
      }
      const fileIds = [...conversation.attachmentIds, ...files.map((file) => file.id)]
      const draft = conversation.draft.trimEnd()
      const joined = draft === '' ? text : `${draft}\n\n${text}`
      // As the editor writes the message out.
      refill(conversation, serializeTypedMarkdown(parseTypedMarkdown(joined, fileIds)).markdown, fileIds)
      conversation.comments = [...conversation.comments, ...comments.map((each) => each.comment)]
    })
    // The backend's draft may still hold the message as it was sent.
    void recordSync.save(conversation).catch((error) => report('failures.saveDraft', t('failures.saveDraft'), error))
  }

  /**
   * Delete on a message the agent has not read: not delivered, on its way,
   * a steer or a queued one. Its row goes at once, with its files and its
   * comments, and nothing goes back to the composer. One on its way is
   * deleted once the session holds it, or as one not delivered when it
   * turns out to be.
   */
  function deleteUnsent(conversation: Conversation, id: string): void {
    const pending = conversation.pendingSends.find((each) => each.id === id)
    if (pending && pending.error !== null) {
      deleteNotDelivered(conversation, pending)
    } else {
      withdraw(conversation, id, 'delete')
    }
  }

  /**
   * Delete on a message not delivered: it goes at once, with its files. One
   * sent from the list goes from the list, as the list's Delete takes it.
   */
  function deleteNotDelivered(conversation: Conversation, pending: PendingSend): void {
    if (pending.saved) {
      backToList(conversation, pending.id)
      void deleteSaved(conversation, pending.saved)
      return
    }
    wishes.delete(pending.id)
    dropSubmission(conversation, pending.id, 'withdrawn')
  }

  /** The message `id`, sent from the list and not delivered, is no longer on its way, and is listed again. */
  function backToList(conversation: Conversation, id: string): void {
    wishes.delete(id)
    dropSubmission(conversation, id, 'withdrawn')
    recordSync.unsend(conversation, id)
  }

  /** The session holds the message `id`: it leaves the messages on their way, and a wish kept for it is carried out. */
  function clearSubmission(conversation: Conversation, id: string): void {
    if (!dropSubmission(conversation, id, 'delivered')) {
      return
    }
    const wish = wishes.get(id)
    wishes.delete(id)
    if (wish) {
      carryOut(conversation, id, wish)
    }
  }

  /**
   * Takes the message `id` out of those on their way, with its files, as
   * the session took it or as the user withdrew it; answers whether it was
   * one.
   */
  function dropSubmission(conversation: Conversation, id: string, fate: 'delivered' | 'withdrawn'): boolean {
    const pending = conversation.pendingSends.find((each) => each.id === id)
    if (!pending) {
      return false
    }
    if (fate === 'withdrawn') {
      withdrawSend(conversation, pending)
    } else {
      conversation.pendingSends = conversation.pendingSends.filter((each) => each.id !== id)
    }
    if (fate === 'delivered' && !aboveOpeningPage(conversation, pending) && !isWritten(conversation, id)) {
      // Shown as sent until the transcript the page shows holds it, with its
      // files, which leave the composer's but keep their pictures till then.
      const held = pendingFileIds(pending)
      const files = conversation.files.filter((file) => held.includes(file.id))
      conversation.files = conversation.files.filter((file) => !held.includes(file.id))
      conversation.attachmentIds = conversation.attachmentIds.filter((each) => !held.includes(each))
      conversation.delivered = [...conversation.delivered, { id, text: pending.text, files, fileIds: [...pending.fileIds], comments: pending.comments }]
    } else {
      for (const fileId of pendingFileIds(pending)) {
        removeFile(conversation, fileId)
      }
    }
    // The message is gone: what its composer still held for an undo goes with it.
    releaseSpare(conversation)
    saveDrafts()
    // Once no message is on its way, the backend has accepted them all: the
    // draft they were written in goes too, everywhere, and a change another
    // page made meanwhile stays to restore.
    void recordSync.save(conversation).catch((error) => report('failures.clearDraft', t('failures.clearDraft'), error))
    return true
  }

  /**
   * Keeps Recall, Delete or Steer pressed on a message on its way as the
   * user's wish, when `id` is one; false for any other.
   */
  function keepWish(conversation: Conversation, id: string, wish: Wish): boolean {
    if (!conversation.pendingSends.some((pending) => pending.id === id && pending.error === null)) {
      return false
    }
    wishes.set(id, wish)
    return true
  }

  /**
   * Carries out the wish kept for the message `id`, which the session now
   * holds: on the steer or the queued message it became, as the controls on
   * those do. A steer sent again as a message after a lost connection may
   * have joined the queue; one already in the transcript is past both, which
   * a removal tells.
   */
  function carryOut(conversation: Conversation, id: string, wish: Wish): void {
    if (wish !== 'sendNow') {
      carryOutRemoval(conversation, id, wish)
    } else if (conversation.pendingSteers.some((steer) => steer.id === id)) {
      action(conversation, (runtime) => runtime.interruptPendingSteer(id))
    } else if (conversation.queue.some((message) => message.id === id)) {
      action(conversation, (runtime) => runtime.sendQueuedNow(id))
    }
  }

  /** Recall on a steer or a queued message, or on a message on its way that will be one. */
  function recall(conversation: Conversation, id: string): void {
    withdraw(conversation, id, 'recall')
  }

  /**
   * Recall or Delete on a steer or a queued message, or on a message on its
   * way that will be one: its row goes at once, and the rest follows once
   * the session holds the message.
   */
  function withdraw(conversation: Conversation, id: string, wish: Withdrawal): void {
    if (conversation.removing.includes(id)) {
      return
    }
    conversation.removing = [...conversation.removing, id]
    if (!keepWish(conversation, id, wish)) {
      carryOutRemoval(conversation, id, wish)
    }
  }

  /**
   * Takes the message `id` the session holds out of the steers or the
   * queue. Recall gives it back to the user at once (`takeBack`), which a
   * removal that fails takes back; Delete gives nothing back. One the agent
   * beat, as when it read the steer meanwhile, is no failure: the message
   * shows where the agent took it, with no toast; any other failure brings
   * the row back with a toast.
   */
  function carryOutRemoval(conversation: Conversation, id: string, wish: Withdrawal): void {
    const steer = conversation.pendingSteers.find((each) => each.id === id)
    const waiting = steer ?? conversation.queue.find((each) => each.id === id)
    const removal = runtimeFor(conversation).then((runtime) => runtime.removeWaiting(id))
    const back = waiting && wish === 'recall'
      ? takeBack(conversation, { copy: contentCopy(waiting.content), comments: waiting.comments ?? [] }, steer ? 'steer' : 'queue', removal)
      : null
    void removal
      .then(() => {
        // The message no longer waits anywhere: a message not delivered
        // keeps its place by the ones sent after it. A removal refused
        // leaves it where it was, and the order with it.
        markWithdrawn(conversation.pendingSends, id)
        saveDrafts()
      }, (error) => {
        if (back) {
          giveBack(conversation, back)
        }
        if (!(error instanceof RemovalRefusedError)) {
          const failure = wish === 'recall' ? 'failures.recallMessage' : 'failures.deleteMessage'
          report(failure, t(failure), error)
        }
      })
      .finally(() => stopRemoving(conversation, id))
  }

  /**
   * Gives a message Recall took back to the user: into the composer when it is
   * empty, its files coming back as a paste brings them, without their bytes,
   * and its comments waiting again; otherwise, comments waiting there included,
   * the draft stays as it is, and a toast's Undo sends the message again the
   * way it was sent, its comments with it, once its removal is done.
   */
  function takeBack(
    conversation: Conversation,
    message: { copy: CopiedMessage; comments: MessageComment[] },
    way: 'steer' | 'queue',
    removal: Promise<void>,
  ): TakenBack {
    if (!isEmptyMessage(conversation.draft, conversation.attachmentIds.length) || conversation.comments.length > 0) {
      // A removal that fails dismisses this one.
      const toast = showRecalled(() => void removal.then(() => resend(conversation, message, way), () => {}))
      return { kind: 'recalled', toast }
    }
    const comments = pastedComments(conversation, message.comments)
    if (comments.length > 0) {
      setComments(conversation, comments)
    }
    return { kind: 'refilled', ...pasteAtEnd(conversation, message.copy), comments }
  }

  /**
   * Comments a sent message held, waiting in the draft again: each one's
   * content comes back as the composer's message does, by `pasteAtEnd`'s
   * paste, its files without their bytes.
   */
  function pastedComments(conversation: Conversation, comments: readonly MessageComment[]): WaitingComment[] {
    return comments.map(({ content, ...comment }) => {
      const pasted = pasteMessage(contentCopy(content), null, pasteHost(conversation))
      const fileIds = pasted.capsules.map((capsule) => capsule.id)
      // As the editor writes the message out, so that it shows unchanged.
      const text = serializeTypedMarkdown(parseTypedMarkdown(pasted.markdown, fileIds)).markdown
      followPaste(conversation, pasted)
      return { ...comment, content: { text, fileIds } }
    })
  }

  /**
   * Pastes the copied message at the end of the draft, as a paste there
   * adds it: after the draft's text, as a paragraph of its own, its files
   * coming back as a paste brings them, without their bytes; a file the
   * paste cannot use stands as its name, and a toast names it. The composer
   * shows the draft anew, in focus when it shows.
   */
  function pasteAtEnd(conversation: Conversation, copy: CopiedMessage): { text: string; fileIds: string[] } {
    const pasted = pasteMessage(copy, null, pasteHost(conversation))
    const fileIds = [...conversation.attachmentIds, ...pasted.capsules.map((capsule) => capsule.id)]
    const draft = conversation.draft.trimEnd()
    const joined = draft === '' ? pasted.markdown : `${draft}\n\n${pasted.markdown}`
    // As the editor writes the message out, so that a refusal finds it unchanged.
    const text = serializeTypedMarkdown(parseTypedMarkdown(joined, fileIds)).markdown
    refill(conversation, text, fileIds)
    followPaste(conversation, pasted)
    return { text, fileIds }
  }

  /**
   * What follows a paste into a message of the conversation's draft: a file
   * the paste could not use stands as its name once that is known, and a
   * toast names those it had no file for.
   */
  function followPaste(conversation: Conversation, pasted: PastedMessage): void {
    for (const { id, kept } of pasted.attaching) {
      void kept.then((stays) => {
        const file = conversation.files.find((each) => each.id === id)
        if (!stays && file) {
          unattached(conversation, file)
        }
      })
    }
    const missing = missingFilesToast(pasted.missing)
    if (missing) {
      showToast({ ...missing, tone: 'danger' })
    }
  }

  /**
   * Send to Conversation's end: the words go to the end of the conversation's
   * draft as pasting them there would add them, and nothing is sent. A
   * conversation just opened takes them once its draft is the one to change:
   * restored from this web browser and, for one the backend has, read from it,
   * so they never land on a draft that the read then replaces; one that fails
   * to open, or a sign-out, drops them.
   */
  function appendToDraft(conversation: Conversation, words: CopiedMessage): void {
    const known = () =>
      restored.has(conversation.id) && (conversation.persistence !== 'synced' || conversation.record.revision('draft') >= 0)
    if (known()) {
      pasteAtEnd(conversation, words)
      return
    }
    const signal = lifetime.signal
    const stop = watch(
      () => (known() ? 'known' : conversation.load === 'failed' ? 'failed' : 'waiting'),
      (state) => {
        if (state === 'waiting') {
          return
        }
        release()
        if (state === 'known') {
          pasteAtEnd(conversation, words)
        }
      },
    )
    const release = () => {
      stop()
      signal.removeEventListener('abort', release)
    }
    signal.addEventListener('abort', release)
  }

  /** The empty composer holds the message `text` with the files `fileIds`, the caret at its end, in focus when it shows. */
  function refill(conversation: Conversation, text: string, fileIds: string[]): void {
    conversation.draft = text
    arrangeFiles(conversation, fileIds)
    conversation.draftShown += 1
    if (conversation.id === product.activeConversationId) {
      composerFocusRequests.value += 1
    }
  }

  /**
   * Takes back what `takeBack` did once the removal failed, as the row comes
   * back: the toast goes, and the composer it refilled is empty again,
   * unless the user changed it since, when it stays as they left it; the
   * comments it gave back leave the draft, those the user changed since
   * included.
   */
  function giveBack(conversation: Conversation, back: TakenBack): void {
    if (back.kind === 'recalled') {
      dismissToast(back.toast)
      return
    }
    if (back.comments.length > 0) {
      setComments(conversation, conversation.comments.filter((each) => !back.comments.some((taken) => taken.id === each.id)))
    }
    if (conversation.draft !== back.text || conversation.attachmentIds.join('\n') !== back.fileIds.join('\n')) {
      return
    }
    conversation.draft = ''
    arrangeFiles(conversation, [])
    releaseSpare(conversation)
    conversation.draftShown += 1
  }

  /**
   * Undo on the toast of a message Recall took back: it is sent again the
   * way it was, its files attached again without their bytes and its
   * comments with it, as one the composer sent.
   */
  function resend(conversation: Conversation, message: { copy: CopiedMessage; comments: MessageComment[] }, way: 'steer' | 'queue'): void {
    const pasted = pasteMessage(message.copy, null, pasteHost(conversation))
    const comments = pastedComments(conversation, message.comments)
    const pending = addPendingSend(conversation, way, pasted.markdown, pasted.capsules.map((capsule) => capsule.id), { comments })
    void deliverInOrder(conversation, pending)
  }

  function stopRemoving(conversation: Conversation, id: string): void {
    conversation.removing = conversation.removing.filter((each) => each !== id)
  }

  /** A long reply can put the first message above the page before it opens. */
  function aboveOpeningPage(conversation: Conversation, pending: PendingSend): boolean {
    return (latestWindow(conversation.history)?.start ?? 0) > 0 && takenAtCreation.has(pending)
  }

  function reconcileSubmission(conversation: Conversation): void {
    for (const pending of conversation.pendingSends) {
      // History and the agent's phase arrive separately. Keep Stop and the
      // composer's send mode until the agent says whether it still runs.
      if ((conversation.agentsHeld !== null && aboveOpeningPage(conversation, pending)) || hasAcceptedSubmission(conversation, pending.id)) {
        clearSubmission(conversation, pending.id)
      }
    }
  }

  /**
   * Lets go each message the backend took that no longer needs showing as
   * sent: the transcript the page shows holds it, or the page holds what the
   * session says now and neither the transcript nor the waiting messages hold
   * it, as a queued message recalled from another page.
   *
   * While the page reads the transcript again, or its connection is down,
   * what the session says of the message, starting a turn, waiting in the
   * queue, may move on before the transcript the page shows does, so a
   * message the backend took stays in sight until that transcript holds it.
   */
  function settleDelivered(conversation: Conversation): void {
    if (conversation.delivered.length === 0) {
      return
    }
    const current = cache.get(conversation.id)?.runtime?.caughtUp() ?? false
    const gone = conversation.delivered.filter((sent) =>
      isWritten(conversation, sent.id) || (current && !hasAcceptedSubmission(conversation, sent.id)))
    if (gone.length === 0) {
      return
    }
    conversation.delivered = conversation.delivered.filter((sent) => !gone.includes(sent))
    for (const file of gone.flatMap((sent) => sent.files)) {
      releaseFile(file)
    }
  }

  /**
   * Send on the waiting message `id`, which `list` holds, or will once it
   * arrives, for one still on its way, whose press is kept as the user's wish
   * and carried out then. The press is sent, which the session does not
   * answer, and the work lasts until the session took the message, which
   * leaves the list, so its button shows the spinner until then.
   */
  async function sendNow(
    conversation: Conversation,
    id: string,
    list: () => readonly { id: string }[],
    operation: (runtime: ConversationRuntime) => Promise<void>,
  ): Promise<void> {
    if (keepWish(conversation, id, 'sendNow')) {
      await untilLeaves(() => conversation.pendingSends, id)
    } else if (!(await attempt(conversation, operation))) {
      return
    }
    await untilLeaves(list, id)
  }

  /**
   * Resolves once `list` no longer holds the message `id`, or after
   * `SEND_NOW_WAIT_MS`: a message still there was not taken, and its Send is
   * offered again.
   */
  function untilLeaves(list: () => readonly { id: string }[], id: string): Promise<void> {
    return new Promise<void>((resolve) => {
      const timer = setTimeout(done, SEND_NOW_WAIT_MS)
      const stop = watch(() => list().some((message) => message.id === id), (held) => {
        if (!held) {
          done()
        }
      })
      function done(): void {
        clearTimeout(timer)
        stop()
        resolve()
      }
      if (!list().some((message) => message.id === id)) {
        done()
      }
    })
  }

  /** Runs `operation` on the conversation's runtime, reporting a failure; answers whether it succeeded. */
  async function attempt(
    conversation: Conversation,
    operation: (runtime: ConversationRuntime) => Promise<void>,
  ): Promise<boolean> {
    try {
      await operation(await runtimeFor(conversation))
      return true
    } catch (error) {
      if (error instanceof ConversationLaneError) {
        // The lane dropped before the session answered: the page cannot
        // tell whether it got the request, and never sends it again. The drop
        // itself is reported where the lane was replaced.
        report('failures.connectionLost', t('failures.connectionLost'), error, {
          expected: true,
          message: t('failures.connectionLostMessage'),
        })
      } else if (!isRecordedTurnFailure(error)) {
        // A turn that ran and failed is already a record in the transcript.
        report('failures.requestNotAccepted', t('failures.requestNotAccepted'), error)
      }
      return false
    }
  }

  function action(
    conversation: Conversation,
    operation: (runtime: ConversationRuntime) => Promise<void>,
  ): void {
    void attempt(conversation, operation)
  }

  /**
   * Stops the conversation's turn. A Stop pressed while the message that
   * starts the turn is still on its way stops that turn once the session
   * holds the message, after the messages sent before the press; a message
   * that was not delivered started nothing.
   */
  async function stop(conversation: Conversation): Promise<boolean> {
    const starting = turnStartingMessage(conversation.phase, conversation.pendingSends)?.id
    await deliveries.run(conversation.id, async () => {})
    // One still listed after its delivery ended and failed started nothing;
    // one listed without a failure is held by the session, whose opening has
    // yet to show it, as the first message of a new conversation is.
    if (starting !== undefined && conversation.pendingSends.some((pending) => pending.id === starting && pending.error !== null)) {
      return true
    }
    return attempt(conversation, async (runtime) => {
      // A turn stopped before its answer began gives its message back, as
      // Recall gives back a waiting one.
      const given = await runtime.abort()
      if (given) {
        takeBack(conversation, { copy: contentCopy(given.content), comments: given.comments ?? [] }, 'queue', Promise.resolve())
      }
    })
  }

  /**
   * Moves the conversation to run on `target`, at once whatever its agent does,
   * and answers whether it moved once the backend made the move: the sidebar
   * shows it in its new place with the answer.
   */
  function switchTarget(id: string, target: ConversationSummary['target']): Promise<boolean> {
    return changeConversations(
      [id],
      async () => (await applyBatch([id], { target }, false, 'move')).success,
      false,
    )
  }

  function stopAll(): void {
    copies.clear()
    acknowledgements.clear()
    pendingChanges.value = []
    cache.clear()
    earlyReads.clear()
    restoringLocalDrafts.value = false
    madeHere.clear()
    deliveries = new SerialQueue()
    wishes.clear()
    recordSync.stop()
    lifetime.abort()
    lifetime = new AbortController()
    uploads.dispose(items.value)
    items.value = []
    deleted.clear()
    heldUnlisted.clear()
    missingUnlisted.clear()
    readingRole.clear()
    loadingUnlisted.value = null
    storageReported.clear()
  }

  return {
    items,
    listed,
    titleOf: (id: string) => byId.value.get(id)?.title,
    deleted,
    restoringLocalDrafts,
    loadingUnlisted,
    composerFocusRequests,
    appendToDraft,
    reveal,
    history,
    catchingUp,
    activate,
    create,
    fork,
    reorder,
    rename,
    markRead,
    reloadList: () => product.reconnect(),
    reloadSession,
    pin: async (ids: string[], pinned: boolean) =>
      (await applyBatch(ids, { pinned }, true, pinned ? 'pin' : 'unpin')).success,
    archive,
    restore,
    remove,
    switchTarget,
    pendingChanges,
    detachDevice: (conversation: Conversation, deviceId: string) =>
      changeConversations(
        [conversation.id],
        () => detachDevice(conversation, deviceId),
        undefined,
      ),
    unpin,
    changeModel,
    changeCompactionMethod,
    changeWorkflow,
    pauseSchedule,
    deleteSchedule,
    sortBoard,
    settleStartingWorkflow,
    send,
    retrySend,
    editSend,
    deleteUnsent,
    submissions,
    commenting,
    choosing,
    sendSuggestion,
    reportSuggestion,
    clearComments,
    editVersion: (conversation: Conversation) =>
      cache.get(conversation.id)?.runtime?.transcriptVersion() ?? null,
    submitEdit,
    saveSavedEdit,
    regenerate: (conversation: Conversation, request: MessageEditRequest) =>
      regenerateMessage(editHost(conversation), request),
    switchVersion: (conversation: Conversation, blockId: string, to: number) => {
      const replaced = commentsAfter(conversation, blockId)
      void attempt(conversation, (runtime) => runtime.switchVersion(blockId, to)).then((switched) => {
        if (switched) {
          dropReplaced(conversation, replaced)
        }
      })
    },
    addFiles,
    claimFile,
    waitingForUploads,
    arrangeFiles,
    retryFile,
    saveDrafts,
    saveScroll,
    keepLastWords,
    /** Writes the copies for opening offline that wait for their delay, as the page hides; resolves once written. */
    keepCopies: () => copies.keep(),
    /** Saves the drafts that wait for typing to pause: when the page is hidden, or, with `keepalive`, closes. */
    flushDrafts: (keepalive = false) => recordSync.flush(items.value, keepalive),
    saveForLater,
    /** A saved message as the composer shows it: its Markdown, and each file's capsule in the order of their marks. */
    savedMessage: (conversation: Conversation, message: Message) => contentMessage(savedEditContent(conversation, message)),
    editSaved,
    sendSaved,
    deleteSaved,
    initialize,
    stopAll,
    abortSubagents: (conversation: Conversation) =>
      action(conversation, (runtime) => runtime.abortSubagents()),
    abortSubagent: (conversation: Conversation, id: string, round: number) =>
      action(conversation, (runtime) => runtime.abortSubagent(id, round)),
    showSubagent,
    /** The metadata of the conversation `id` as the page shows it; null while it holds none. */
    metadataOf: (id: string): ConversationMetadata | null =>
      items.value.find((item) => item.id === id)?.metadata.shown.value ?? null,
    /** The backend's run the metadata of the conversation `id` was read in; null when none is known. */
    metadataRunOf: (id: string): string | null => items.value.find((item) => item.id === id)?.metadataRun ?? null,
    // Only an open lane confirms what a cached page shows of its devices.
    currentBindings: (id: string): boolean => cache.get(id)?.runtime?.connected ?? false,
    costShown,
    watchRecentCost,
    /**
     * Whether the page has, or is opening, a session of the conversation,
     * whose lane follows the children it reads ahead: none when
     * the opening started none, as for a conversation whose model is gone, or
     * failed.
     */
    streamsSubagents: (conversation: Conversation) =>
      conversation.load === 'opening' || (cache.get(conversation.id)?.runtime != null && conversation.load !== 'failed'),
    terminalService: (conversation: Conversation) => {
      const role = conversation.metadata.shown.value?.role
      if (role?.kind !== 'conversation' || role.revision < conversation.roleRevision || conversation.archived
        || !cache.get(conversation.id)?.runtime?.supportsShellService) {
        return undefined
      }
      return (id: string, service: boolean) => action(conversation, (runtime) => runtime.setTerminalService(id, service))
    },
    abortTerminal: (conversation: Conversation, id: string) => {
      const { subagentId, commandId } = parseScopedCommandId(id)
      const targetSubagent = subagentId ?? conversation.terminals.find((item) => item.id === id)?.subagentId
      if (
        targetSubagent
        && conversation.subagents.some((agent) => agent.id === targetSubagent)
        && subagentLanes.get(conversation.id)?.abortTerminal(targetSubagent, commandId)
      ) {
        return
      }
      return action(conversation, (runtime) => runtime.abortTerminal(commandId))
    },
    start: (conversation: Conversation) =>
      action(conversation, (runtime) => runtime.resume()),
    stop,
    /** Compacts the root's context, or the live subagent `node`'s, as its context card asks. */
    compact: (conversation: Conversation, node?: string) => {
      if (node !== undefined && conversation.subagents.some((agent) => agent.id === node)) {
        const lanes = subagentLanes.get(conversation.id)
        if (lanes) {
          void lanes.compact(node)
          return
        }
      }
      return action(conversation, (runtime) => runtime.compact(node))
    },
    /** Clears the root's context, as its context card asks. */
    clear: (conversation: Conversation) =>
      action(conversation, (runtime) => runtime.clear()),
    // Steer on a steer or a queued message still on its way waits for the
    // session to hold it; on any other, it goes at once. Recall takes the
    // row away at once in either case.
    recall,
    pasteHost,
    sideWriting,
    besideComposer: uploads.besideComposer,
    // Send on a waiting message runs as its button's operation until the
    // session takes it, so the press shows at once however slow the way.
    sendQueued: (conversation: Conversation, id: string) =>
      void operations.start(sendNowOperation(id), () =>
        sendNow(conversation, id, () => conversation.queue, (runtime) => runtime.sendQueuedNow(id))),
    interruptWithSteer: (conversation: Conversation, id: string) =>
      void operations.start(sendNowOperation(id), () =>
        sendNow(conversation, id, () => conversation.pendingSteers, (runtime) => runtime.interruptPendingSteer(id))),
  }
})
