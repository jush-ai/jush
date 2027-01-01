<script setup lang="ts">
import { keptComputed } from '@jush-ai/web-ui/infra/keep-same'
import { computed, onUnmounted, useTemplateRef, watch } from 'vue'
import { useRouter } from 'vue-router'
import { coded } from '@jush-ai/web-ui/infra/errors'
import { fileIntent } from '@jush-ai/web-ui/plugins/intents'
import { viewAbandoned, viewOpened } from '@jush-ai/web-ui/infra/view-timing'
import { loadRegionRenderers } from '@jush-ai/web-ui/infra/region-load'
import ChatSession from '@jush-ai/web-ui/agent/ChatSession.vue'
import { provideCostWatch } from '@jush-ai/web-ui/agent/context-cost'
import { provideHistoryReading } from '@jush-ai/web-ui/agent/history-reading'
import SessionStatus from '@jush-ai/web-ui/agent/SessionStatus.vue'
import { conversationPageKind, transcriptShown } from '@jush-ai/web-ui/agent/session-status'
import ConversationComposer from './ConversationComposer.vue'
import { useContextCard } from './context-card'
import ProjectInfo from '../targets/ProjectInfo.vue'
import { executionFor, primaryDeviceOf } from '../targets/execution'
import { useConversations } from './store'
import { onDraftStorageClosing } from './drafts'
import { useConversationNavigation } from './navigation'
import { useResources } from '../state/resources'
import { targetKindOf, deviceLabel } from '../state/devices'
import { provideDeviceNames } from '@jush-ai/web-ui/agent/device-names'
import { endedTerminal } from '@jush-ai/web-ui/agent/terminals'
import type { CredentialKinds } from '@jush-ai/web-ui/agent/credential-kinds'
import { useProviderSettings } from '../settings/providers'
import { useSettingsAddress } from '../settings/address'
import { messageCredentials } from '../settings/credentials'
import { useProduct } from '../state/product'
import { usePreferences } from '../state/preferences'
import { useWork } from './work'
import { useSessionWork } from './session-work'
import { useCredentialRequests } from './credential-requests'
import { useNotifications } from '../state/notifications'
import { APP_ICON } from '@jush-ai/web-ui/assets/app-icon'
import type { NotificationsCardView } from '@jush-ai/web-ui/requests/NotificationsCard.vue'
import { useSideQuestions } from './side-questions'
import { conversationFiles } from './files'
import { usePoolWorkers } from './pool-workers'
import type { EditSelectionHandler } from '@jush-ai/web-ui/agent/edit-selection'
import { blobUrl } from '../api/blobs'
import { attachmentOrigin, useMessageAttachments, useSubagentMessageAttachments } from './attachments'
import { useReplyBlockFacts, useSubagentReplyBlockFacts } from './reply-blocks'
import type { ConversationFiles } from '@jush-ai/web-ui/markdown/types'
import { FileBrowserError } from '@jush-ai/web-ui/files/types'
import { readCommitHash } from '@jush-ai/web-ui/files/history'
import type { MessageForkRequest } from '@jush-ai/web-ui/agent/message-fork'
import type { Conversation } from '../state/types'
import { conversationShareService } from './sharing'

const store = useConversations()
const settingsAddress = useSettingsAddress()
const providerSettings = useProviderSettings()

/**
 * Continue with another account after a usage limit, without rotation: the
 * account becomes the entry's active one, as Activate in Settings makes it,
 * then the turn resumes on it (`crates/provider-registry/src/rotation.rs`).
 */
async function continueWith(conversation: Parameters<typeof store.start>[0], providerId: string, credentialId: string): Promise<void> {
  const provider = providerSettings.providers.find((entry) => entry.id === providerId)
  if (provider && (await providerSettings.activateAccount(provider, credentialId))) {
    store.start(conversation)
  }
}
const resources = useResources()
const product = useProduct()
const preferences = usePreferences()
const work = useWork()
const credentialRequests = useCredentialRequests()
const notifications = useNotifications()
/** The card that asks the user to turn notifications on, while the conversation shows it, as this browser can answer it. */
const notificationsCard = computed((): NotificationsCardView | null =>
  conversation.value?.metadata.shown.value?.notificationsCard
    ? {
        permission: notifications.permission,
        homeScreenIcon: notifications.homeScreen ? APP_ICON : undefined,
        turning: notifications.turningOn,
      }
    : null,
)
const sideQuestions = useSideQuestions()
/**
 * The open conversation, from the address the page shows: under open
 * settings, that is the address they opened over, not the settings' own.
 */
const props = defineProps<{ id?: string }>()
const emit = defineEmits<{
  /** Find in Conversation: the search window, searching the conversation shown. */
  find: []
}>()
const router = useRouter()
const navigation = useConversationNavigation()
const conversation = computed(() =>
  store.items.find((c) => c.id === props.id),
)
/** The conversation's work, which opens in its windows. */
const sessionWork = useSessionWork(() => conversation.value?.id ?? null)
provideCostWatch((window, node) => {
  const current = conversation.value
  return current ? store.watchRecentCost(current, window, node) : () => {}
})
// The transcripts of the open conversation show a loading row at an edge only
// while a page is being read for it.
// A subagent on another device than the conversation's, or a command run on
// another, names it as the account's devices do: by its id, or by the name a
// command's call gave it.
provideDeviceNames(() => (device) => {
  const named = product.snapshot?.devices?.find((candidate) => candidate.name === device)
  const record = resources.deviceById(device) ?? resources.deviceById(named?.id ?? null)
  const kind = targetKindOf(record)
  return { name: deviceLabel(kind, record), kind }
})
provideHistoryReading((node) => {
  const current = conversation.value
  return current ? store.history.reading(current, node) : { before: false, after: false }
})
/** The schedules that wake the conversation, which the taskbar's Schedules button lists. */
const schedules = computed(() => conversation.value?.metadata.shown.value?.schedules ?? [])
/** The conversation's workflow-defined task board; `undefined` until metadata loads, `null` when absent. */
const board = computed(() => {
  const shown = conversation.value?.metadata.shown.value
  return shown == null ? undefined : (shown.board ?? null)
})
/** The commands the conversation's calls left running that ended, with their output once read. */
const endedTerminals = computed(() => {
  const current = conversation.value
  if (!current) {
    return []
  }
  return (current.metadata.shown.value?.endedCommands ?? [])
    .map((entry) => endedTerminal(entry, current.id, current.endedOutputs[entry.commandId]))
})
/** The header's place, which carries out a move the offline primary device's card asks for. */
const place = useTemplateRef<InstanceType<typeof ProjectInfo>>('place')
/** Where the conversation runs now, live over the account's device states: Resume runs there. */
const primaryDevice = keptComputed(() =>
  conversation.value ? primaryDeviceOf(executionFor(conversation.value)) : null,
)
/**
 * Whether the conversations are known: an address that names none yet waits
 * for the drafts the web browser stored, which may hold it, and no other
 * address waits for them.
 */
const listStatus = computed(() =>
  props.id !== undefined && !conversation.value && (store.restoringLocalDrafts || store.loadingUnlisted === props.id)
    ? 'loading'
    : product.partLoad('conversations'),
)
const pageKind = computed(() =>
  !props.id && listStatus.value === 'ready'
    ? 'none'
    : conversationPageKind(listStatus.value, !!conversation.value),
)
// A new conversation's address, as a reload of it shows, has nothing to read.
watch(
  () => props.id,
  (id, previous) => {
    if (previous) {
      viewAbandoned(previous, null)
    }
    if (id) {
      viewOpened(id, null, previous === undefined ? 'load' : 'navigation')
    }
    void store.activate(id ?? null, { newConversation: navigation.showsNewConversation() })
  },
  { immediate: true },
)
onUnmounted(() => void store.activate(null))
// The chat's own address with no conversation open starts a new one, an
// immediately typeable draft, as New does. Settings opened by a link over that
// address leave it as it is, since moving the address would close them.
watch(
  () => router.currentRoute.value.path === '/chat' && listStatus.value === 'ready',
  (start) => {
    if (start) {
      navigation.replaceWithNew()
    }
  },
  { immediate: true },
)
// A conversation deleted while the page shows it, by this page or another,
// gives way to a new one. Under open settings the address waits until they close,
// since moving it would close them.
watch(
  () => props.id !== undefined && store.deleted.has(props.id) && router.currentRoute.value.path.startsWith('/chat/'),
  (gone) => {
    if (gone) {
      navigation.replaceWithNew()
    }
  },
  { immediate: true },
)
// An address the page has no conversation for, once it knows them all,
// was a new conversation's when its history entry says so, as a reload of
// it finds: a new conversation opens again. Any other shows that the
// conversation is not found.
watch(
  () => props.id !== undefined && !conversation.value && listStatus.value === 'ready' && router.currentRoute.value.path.startsWith('/chat/'),
  (missing) => {
    if (missing) {
      navigation.reopenNew()
    }
  },
  { immediate: true },
)
// A conversation the backend has a record of has credential requests to read.
watch(
  () => conversation.value?.persistence === 'synced' ? conversation.value.id : null,
  (id) => {
    if (id) {
      credentialRequests.follow(id)
    }
  },
  { immediate: true },
)
const project = computed(() => {
  const ownerId = conversation.value?.pool?.projectId ?? conversation.value?.projectId
  return resources.projects.find((p) => p.id === ownerId)
})
const poolMode = computed(() =>
  conversation.value?.metadata.shown.value?.poolMode ?? Boolean(project.value?.pool),
)
const poolMember = computed(() =>
  conversation.value?.pool ?? null,
)
const { workers: poolAgents, find: findPoolWorker } = usePoolWorkers(
  () => project.value?.pool
    ? { projectId: project.value.id, workflowId: project.value.pool.workflowId, historyCount: project.value.pool.historyCount }
    : null,
  () => {
    const metadata = conversation.value?.metadata.shown.value
    return metadata ? metadata.poolAgents ?? [] : undefined
  },
  resources.loadPoolHistory,
)
/** What each entry holds, which a failure's record names. */
const credentialKinds: CredentialKinds = (providerId) =>
  resources.providers.find((provider) => provider.id === providerId)?.kind ?? null
// Until the entries are known, as when the offline copy kept no models, the
// conversation's own is taken to be there: its recovery stays where it is,
// and the backend says when the entry is gone.
const hasProvider = computed(() =>
  product.catalogLoad !== 'ready' || resources.providerInfos.some(
    (p) => p.id === conversation.value?.model.providerId && p.isAvailable,
  ),
)

/**
 * A read of history the reader's scroll asked for: a failure shows as the
 * window's edge staying a loading row, which the next scroll there tries
 * again, so it is only logged.
 */
function readHistory(read: Promise<void>): void {
  // The read wrote its own failure (`history-reads.ts`).
  read.catch(() => {})
}

// Once the first conversation has shown, what its regions need, the highlighter,
// KaTeX, the editor and the file icons' list, loads in the background.
watch(
  () => !!conversation.value && transcriptShown(conversation.value.load),
  (shown) => {
    if (shown)
      loadRegionRenderers()
  },
  { immediate: true, flush: 'post' },
)

/** Goes to the call that started a command a report names, wherever it lies. */
function revealCommand(current: Conversation, commandId: string): void {
  readHistory(store.history.findCommand(current, commandId).then((at) => {
    store.reveal = { conversationId: current.id, ...at }
  }))
}

// Reloading does not unmount the list. A separate pagehide handler can
// run after the page closed the connection and too late to reopen it.
const session = useTemplateRef<InstanceType<typeof ChatSession>>('session')
onDraftStorageClosing(() => session.value?.savePlace())

/** A tool call's file pill opens its edit through the `edit` intent, while a plugin opens it. */
const selectEdit = computed<EditSelectionHandler | undefined>(() => {
  const current = conversation.value
  if (!current || !work.canOpen('edit')) {
    return undefined
  }
  return (selection) => work.openIn(current.id, { intent: 'edit', payload: selection })
})

/** The attachments the conversation's messages name. */
const attachments = useMessageAttachments(() => props.id)
/** Scoped attachments for independent subagents shown in the Agents window. */
const subagentAttachments = useSubagentMessageAttachments(() => props.id)
/** The facts of the plugins' reply blocks the conversation's messages name. */
const replyBlocks = useReplyBlockFacts(() => props.id)
/** Scoped reply-block facts for independent subagents shown in the Agents window. */
const subagentReplyBlocks = useSubagentReplyBlockFacts(() => props.id)
/** The user's credentials, which the cards of the replies name. */
const credentials = messageCredentials()

/**
 * The Device files the conversation's messages name:
 *
 * - Images from the files the conversation's service keeps, at the version its
 *   file watch keeps current.
 * - Files opened through the `file` intent while a plugin opens it, at their
 *   lines.
 * - Commits opened through the `commit` intent, and a branch through the `branch` intent.
 * - The history a subagent's bar reads its branch from.
 * - Which paths of a reply's inline code are files, from the device, whose home a
 *   `~/` path starts from.
 * - The attachments they deliver, a card's opened through the `attachment`
 *   intent while a plugin opens it.
 * - The user's credentials their credential cards name.
 */
const files = computed<ConversationFiles | undefined>(() => {
  const current = conversation.value
  if (!current) {
    return undefined
  }
  const contents = conversationFiles(current.id).tree?.source.contents
  const device = executionFor(current).deviceId
  return {
    home: resources.deviceById(device)?.home ?? null,
    ...(contents ? { contents } : {}),
    ...(device ? { device } : {}),
    open: work.canOpen('file')
      ? (target) => work.openIn(current.id, fileIntent(target))
      : undefined,
    showInFiles: work.canOpen('file')
      ? (target) => work.openIn(current.id, fileIntent(target, true))
      : undefined,
    openConversation: (id) => navigation.open(id),
    openCommit: work.canOpen('commit')
      ? ({ commit, root }) => work.openIn(current.id, { intent: 'commit', payload: { commit, ...(root === undefined ? {} : { root }) } })
      : undefined,
    history: (root) => conversationFiles(current.id).history(root),
    openBranch: work.canOpen('branch')
      ? ({ root, branch }) => work.openIn(current.id, { intent: 'branch', payload: { root, branch } })
      : undefined,
    commitHash: async ({ commit, root }) => {
      const history = conversationFiles(current.id).history(root)
      if (!history) {
        throw new FileBrowserError('offline')
      }
      return readCommitHash(history, commit)
    },
    ...(attachments.value ? { attachment: attachments.value } : {}),
    ...(subagentAttachments.value ? { attachmentForAgent: subagentAttachments.value } : {}),
    ...(replyBlocks.value ? { replyBlock: replyBlocks.value } : {}),
    ...(subagentReplyBlocks.value ? { replyBlockForAgent: subagentReplyBlocks.value } : {}),
    credentials,
    attachmentOrigin: (id, attachment) => attachmentOrigin(id, attachment, {
      conversation: current.id,
      device: executionFor(current).deviceId ?? null,
      online: primaryDevice.value?.state === 'online',
    }),
    attachmentOriginForAgent: (agentId, id, attachment) => attachmentOrigin(id, attachment, {
      conversation: current.id,
      agent: agentId,
      device: executionFor(current).deviceId ?? null,
      online: primaryDevice.value?.state === 'online',
    }),
    sentFileUrl: blobUrl,
    openAttachment: work.canOpen('attachment')
      ? (id, { name, size, url }) => work.openIn(current.id, { intent: 'attachment', payload: { id, name, size, url } })
      : undefined,
  }
})

/** What a child's context card in the Agents window shows and opens beside its usage. */
const card = useContextCard(() => files.value?.open)

/** What the replies' comments do in the conversation's draft; an archived conversation takes none. */
const commenting = computed(() => (conversation.value ? store.commenting(conversation.value) : undefined))
/** What answering the replies' questions does, where they take comments. */
const choosing = computed(() => (conversation.value ? store.choosing(conversation.value) : undefined))
/** The side questions on the replies; a conversation without a backend record has none yet. */
const asking = computed(() => {
  const shown = conversation.value
  return shown && shown.persistence === 'synced' && !shown.archived
    ? sideQuestions.asking(shown, store.sideWriting(shown), (id, at) =>
        readHistory(at === 'latest' ? store.history.readLatest(shown, id) : store.history.readBefore(shown, id)))
    : undefined
})

/** What the header's menu and an answer's footer share with, once the conversation has a record and the page knows the backend's public address. */
const shareTarget = keptComputed(() => {
  const current = conversation.value
  const publicUrl = product.snapshot?.publicUrl
  return current?.persistence === 'synced' && publicUrl ? { id: current.id, publicUrl } : null
})
const share = computed(() => shareTarget.value ? conversationShareService(shareTarget.value.id, shareTarget.value.publicUrl) : undefined)

// What the session view shows of the conversation and its runtime, each a
// value of its own: the runtime tells of every event of the session, and a
// value read in the template would draw the page again for each.
const setTerminalService = computed(() => conversation.value ? store.terminalService(conversation.value) : undefined)
const catchingUp = computed(() => conversation.value ? store.catchingUp(conversation.value) : false)
const pendingSubmissions = keptComputed(() => conversation.value ? store.submissions(conversation.value) : [])
const editVersion = keptComputed(() => conversation.value ? store.editVersion(conversation.value) : null)
const subagentsStreamed = computed(() => conversation.value ? store.streamsSubagents(conversation.value) : false)
function subagentCatchingUp(id: string): boolean {
  const current = conversation.value
  return !!current && (current.load !== 'ready' || store.catchingUp(current, id))
}
const listed = keptComputed(() => {
  const current = conversation.value
  return current?.persistence === 'synced' && store.listed.includes(current)
    ? { pinned: current.pinned }
    : undefined
})
async function readBlock(node: string | null, id: string): Promise<void> {
  if (conversation.value)
    await store.history.readWhole(conversation.value, node, id)
}
function revealCommandOf(id: string) {
  return revealCommand(conversation.value!, id)
}
function readSubagentLatest(id: string) {
  return store.history.readLatest(conversation.value!, id)
}
function subagentCost(id: string) {
  return conversation.value ? store.costShown(conversation.value, id) : null
}

async function fork(request: MessageForkRequest): Promise<void> {
  const sourceId = conversation.value?.id
  if (!sourceId) {
    throw coded(new Error('The source conversation is unavailable.'), 'source_conversation_unavailable')
  }
  const id = await store.fork(sourceId, request)
  if (props.id === sourceId) {
    await router.push(`/chat/${id}`)
  }
}
</script>

<template>
  <ChatSession
    v-if="pageKind === 'session' && conversation"
    ref="session"
    :conversation="conversation"
    :work="sessionWork"
    :catching-up="catchingUp"
    :has-provider="hasProvider"
    :credential-kinds="credentialKinds"
    :resume-at-retry="preferences.resumeAtRetry"
    @update:resume-at-retry="preferences.update({ resumeAtRetry: $event })"
    :fork="fork"
    :share="share"
    :searchable="conversation.persistence === 'synced'"
    :find-shortcut="resources.keys.find((binding) => binding.id === 'find')?.keys"
    @find="emit('find')"
    :select-edit="selectEdit"
    :file-pills="conversation.projectId !== null"
    :commenting="conversation.archived ? undefined : commenting"
    :choosing="conversation.archived ? undefined : choosing"
    :suggested-replies="preferences.quickReplies === 'suggested' ? conversation.suggestedReplies : undefined"
    :output-speed="preferences.outputSpeed"
    @send-suggestion="(text: string) => conversation && store.sendSuggestion(conversation, text)"
    @edit-suggestion="(text: string) => conversation && store.reportSuggestion(conversation, text, 'edited')"
    :asking="asking"
    :files="files"
    :primary-device="primaryDevice"
    :credential-requests="credentialRequests.stateFor(conversation.id).requests"
    :answering-request="credentialRequests.stateFor(conversation.id).answering"
    :request-error="credentialRequests.stateFor(conversation.id).error"
    @answer-credential-request="(id, answer) => credentialRequests.answer(conversation!.id, id, answer)"
    :notifications-card="notificationsCard"
    @turn-on-notifications="void notifications.turnOnForAgent()"
    @dismiss-notifications-card="void notifications.dismissCard(conversation!.id)"
    :pins="conversation.metadata.shown.value?.pins"
    @unpin="void store.unpin(conversation!, $event)"
    :pending-submissions="pendingSubmissions"
    :removing="conversation.removing"
    @retry-undelivered="store.retrySend(conversation, $event)"
    @edit-submission="store.editSend(conversation, $event)"
    @delete-unsent="store.deleteUnsent(conversation, $event)"
    @retry="store.start(conversation)"
    @continue-with="(providerId, credentialId) => conversation && continueWith(conversation, providerId, credentialId)"
    @open-providers="void settingsAddress.open('models')"
    @rename="store.rename(conversation.id, $event)"
    :listed="listed"
    @pin="void store.pin([conversation.id], $event)"
    @archive="void store.archive([conversation.id])"
    @delete="void store.remove([conversation.id])"
    @retry-load="store.reloadSession(conversation.id)"
    :pool-mode="poolMode"
    :pool-member="poolMember"
    :pool-agents="poolAgents"
    :linked-title="store.titleOf"
    @abort-subagents="store.abortSubagents(conversation)"
    @abort-subagent="(id, round) => conversation && store.abortSubagent(conversation, id, round)"
    @abort-pool-worker="(workerId, round) => project && void resources.stopPoolWorker(project.id, workerId, round)"
    @find-pool-worker="findPoolWorker"
    :set-terminal-service="setTerminalService"
    @abort-terminal="store.abortTerminal(conversation, $event)"
    @read-output="store.history.readEndedOutput(conversation, $event)"
    @recall-queued="store.recall(conversation, $event)"
    @send-queued="store.sendQueued(conversation, $event)"
    @recall-steer="store.recall(conversation, $event)"
    @interrupt-pending-steer="store.interruptWithSteer(conversation, $event)"
    :edit-version="editVersion"
    :message-edit="conversation.messageEdit"
    @update:message-edit="conversation.messageEdit = $event"
    @regenerate="store.regenerate(conversation, $event)"
    @switch-version="(id, to) => store.switchVersion(conversation!, id, to)"
    @save-scroll="store.saveScroll"
    :reveal="store.reveal?.conversationId === conversation.id ? store.reveal : null"
    @revealed="store.reveal = null"
    @reveal="(at) => (store.reveal = { conversationId: conversation!.id, ...at })"
    @open-conversation="(at) => navigation.openAt(at.conversationId, at.node, at.blockId)"
    :read-block="readBlock"
    :read-around="(node, block, options) => store.history.readAround(conversation!, node, block, options)"
    :reveal-command="revealCommandOf"
    @read-before="readHistory(store.history.readBefore(conversation!, null))"
    @read-after="readHistory(store.history.readAfter(conversation!, null))"
    @show-latest="store.history.showAt(conversation!, null, null)"
    :read-subagent-latest="readSubagentLatest"
    :subagents-streamed="subagentsStreamed"
    :subagent-catching-up="subagentCatchingUp"
    @read-subagent="(id) => readHistory(store.history.readBefore(conversation!, id))"
    @read-subagent-after="(id) => readHistory(store.history.readAfter(conversation!, id))"
    @shown="(node, block, within) => store.history.showAt(conversation!, node, block, within)"
    @show-subagent="store.showSubagent(conversation!, $event)"
    :usage-limits="card.limitsOf"
    @compact-subagent="store.compact(conversation, $event)"
    :subagent-cost="subagentCost"
    @refresh-limits="card.refreshLimits"
    @open-instruction="card.openInstruction"
    :schedules="schedules"
    :board="board"
    :ended-terminals="endedTerminals"
    @pause-schedule="(schedule, paused) => store.pauseSchedule(conversation!.id, schedule, paused)"
    @delete-schedule="(schedule) => store.deleteSchedule(conversation!.id, schedule)"
    @sort-board="(sort) => store.sortBoard(conversation!.id, sort)"
  >
    <template #place
      ><ProjectInfo ref="place" :project="project" :conversation="conversation"
    /></template>
    <template #composer
      ><ConversationComposer
        :key="conversation.id"
        :conversation="conversation"
        :open-file="files?.open"
        @move-device="place?.choose($event)"
    /></template>
  </ChatSession>
  <section
    v-else
    class="flex min-h-0 flex-1 flex-col overflow-hidden rounded-tl-xl bg-surface"
  >
    <SessionStatus
      :kind="pageKind === 'session' ? 'missing' : pageKind"
      @retry="store.reloadList()"
      @create="navigation.create(null)"
    />
  </section>
</template>
