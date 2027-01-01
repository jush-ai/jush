<script setup lang="ts">
import { privateRole } from './activity'
import { referenced } from './uploads'
import { keptComputed } from '@jush-ai/web-ui/infra/keep-same'
import { computed, ref, watch } from 'vue'
import RemoteFilePicker from '@jush-ai/web-ui/files/RemoteFilePicker.vue'
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'

import SessionComposer from '@jush-ai/web-ui/agent/SessionComposer.vue'
import { loadedInstructions } from '@jush-ai/web-ui/agent/instructions'
import { latestBlocks } from '@jush-ai/web-ui/agent/history'
import CountPill from '@jush-ai/web-ui/agent/comments/CountPill.vue'
import { inReadingOrder, isAnswer } from '@jush-ai/web-ui/agent/comments/comments'
import { changeEditComments, editComments } from '@jush-ai/web-ui/agent/message-editing'
import { nothingToClear, refusedForSize } from '@jush-ai/web-ui/agent/session-status'
import { isCompacting } from '@jush-ai/web-ui/agent/conversation-status'

import { composerRemoteAttachment } from '@jush-ai/web-ui/agent/message-input/attachments'
import { composerCapsule } from '@jush-ai/web-ui/agent/message-editor/capsules'
import { savedParts, type SavedRow } from '@jush-ai/web-ui/agent/saved'
import type { DraftFile } from '../api/generated/web-api'
import { turnStartingMessage, type SendWay } from '@jush-ai/web-ui/agent/send-way'
import { executionFor, deviceOptions, moveLock, primaryDeviceOf, sessionDevices } from '../targets/execution'
import type { OfflineDevice } from '@jush-ai/web-ui/agent/offline-device'
import type { DeviceChoice } from '@jush-ai/web-ui/targets/types'
import type { MessageFileTarget } from '@jush-ai/web-ui/markdown/types'
import { useConversations } from './store'
import { useHeldList, useProduct } from '../state/product'
import { useResources } from '../state/resources'
import { targetKindOf } from '../state/devices'
import { usePreferences } from '../state/preferences'
import { glancingAt } from '../state/attention'
import { placesFor } from '../devices/files'
import { conversationDeviceSource } from './files'
import { claimStoredFile, uploadAttachment } from '../api/uploads'
import type { Conversation, ProductAttachment } from '../state/types'
import { cliNameOf } from '../state/catalog'
import { useSettingsAddress } from '../settings/address'
import { useContextCard } from './context-card'
import { useConversationWorkflows } from './workflows'
import { workflowProfiles, workflowShown, type WorkflowChoice } from '@jush-ai/web-ui/agent/workflow-menu'
import { usePoolSwitch } from '../state/pool-switch'
import { t } from './locales/text'

const props = defineProps<{
  conversation: Conversation
  /** Shows a device file in Files; absent while no plugin shows files. */
  openFile?: (target: MessageFileTarget) => void
}>()
const emit = defineEmits<{
  /** A Device the offline primary device's card chose to move the conversation to. */
  moveDevice: [device: DeviceChoice]
}>()
const store = useConversations()
const resources = useResources()
const preferences = usePreferences()
const product = useProduct()
const poolSwitch = usePoolSwitch()
// The Workflow menu's profiles come with the subagent settings, which the composer holds while it shows.
useHeldList('subagents')
const settings = useSettingsAddress()

const composer = ref<InstanceType<typeof SessionComposer>>()
// New pressed on this very draft: the message takes the focus again.
watch(() => store.composerFocusRequests, () => composer.value?.focusDraft())
/**
 * The message that starts a turn is on its way: the turn is as good as
 * running, so Stop shows from the send on, never a disabled Send first, and
 * a message sent meanwhile steers it or waits in the queue.
 */
const startingTurn = computed(() =>
  turnStartingMessage(props.conversation.phase, props.conversation.pendingSends) !== undefined,
)

/**
 * The composer's files, those of its comments, of the other open editors and
 * of a message on its way left out: each file is one message's.
 */
const attachments = keptComputed(() => {
  const beside = store.besideComposer(props.conversation)
  return props.conversation.files.filter((file) => !beside.has(file.id)).map(referenced)
})

/** The store takes the files; their capsules go into the message where the composer said they would land. */
function addFiles(files: File[]) {
  composer.value?.insertCapsules(store.addFiles(props.conversation, files).map(composerCapsule))
}

/** How a message pasted into the draft brings its files back, as the store takes them. */
const paste = computed(() => store.pasteHost(props.conversation))

/**
 * The messages saved for later as the list under the composer shows them,
 * newest first, each saved, or saving while the backend has not taken it or
 * its edit: the page's write of it is on its way, or waits in the queue the
 * web browser keeps, whose text the row shows.
 */
const savedRows = keptComputed(savedRowsNow)
function savedRowsNow(): SavedRow[] {
  const record = props.conversation.record
  const shown = record.shown.value?.saved ?? []
  const kept = new Set(record.read.value?.saved.map((message) => message.id))
  const queued = (id: string) => props.conversation.savedWrites.findLast((write) => write.id === id)
  const row = (id: string, text: string, files: DraftFile[], state: SavedRow['state'], cut = false): SavedRow => {
    const { capsules } = store.savedMessage(props.conversation, { text, files })
    return { id, parts: savedParts(text, capsules, cut), state }
  }
  // A saved message's row shows its opening, the start of its text, with its
  // files where their marks stand; an opening shorter than the message ends
  // in an ellipsis, the files past it after.
  return [
    // A save the page lists no more, as one whose write failed, still stands.
    ...props.conversation.savedWrites
      .filter((write) => write.kind === 'save' && !shown.some((message) => message.id === write.id))
      .reverse()
      .map((write) => row(write.id, write.text, write.files, 'saving')),
    ...shown.map((message) => {
      const write = queued(message.id)
      return write
        ? row(message.id, write.text, write.files, 'saving')
        : row(message.id, message.opening, message.files, kept.has(message.id) ? 'saved' : 'saving', message.length > [...message.opening].length)
    }),
  ]
}
/** The list stands open while this composer shows; another conversation's starts closed. */
const savedOpen = ref(false)
watch(() => props.conversation.id, () => {
  savedOpen.value = false
})

function openProviders() {
  void settings.open('models')
}
/** The composer sends only what can go: a message that waits for the models goes once they load. */
function send(way: SendWay) {
  void store.send(props.conversation, way)
}

/** The comments waiting in the draft, in the order the conversation reads them, as the pill lists them. */
const waitingComments = computed(() =>
  inReadingOrder(props.conversation.comments, latestBlocks(props.conversation.history)),
)

/**
 * The edit of a sent message the composer shows, whose own comments the pill
 * lists in place of the draft's; none while no such edit is shown.
 */
const sentEdit = computed(() => {
  const edit = props.conversation.messageEdit
  return edit?.kind === 'message' && edit.phase !== 'regenerating' ? edit : null
})
/** The comments the pill steps through: the shown edit's, else the draft's, in reading order. */
const carriedComments = keptComputed(() => {
  if (sentEdit.value) {
    return inReadingOrder(editComments(sentEdit.value), latestBlocks(props.conversation.history))
  }
  return props.conversation.messageEdit?.kind === 'saved' ? [] : waitingComments.value
})
/** What the message carries, a pill each: the comments on the conversation's text, and the answers to its questions. */
const carried = computed(() => [
  { kind: 'comments' as const, places: carriedComments.value.filter((comment) => !isAnswer(comment)) },
  { kind: 'answers' as const, places: carriedComments.value.filter(isAnswer) },
].filter(({ places }) => places.length > 0))
function clearCarried(kind: 'comments' | 'answers'): void {
  const goes = (comment: Parameters<typeof isAnswer>[0]) => isAnswer(comment) === (kind === 'answers')
  if (sentEdit.value)
    changeEdit((comments) => comments.filter((comment) => !goes(comment)))
  else
    store.clearComments(props.conversation, goes)
}
/** Changes the shown edit's comments by `change`. */
function changeEdit(change: Parameters<typeof changeEditComments>[1]): void {
  if (sentEdit.value) {
    props.conversation.messageEdit = changeEditComments(sentEdit.value, change)
  }
}

/** What the model holds of the user's and the project's instructions, which the context card lists. */
const instructions = computed(() => loadedInstructions(latestBlocks(props.conversation.history), props.conversation.instructions))
/** The unfinished turn failed for its size: Compact is offered at any share. */
const sizeRefused = computed(() => refusedForSize(latestBlocks(props.conversation.history)))
/** Nothing was written since the last clear: Clear has nothing to do. */
const clearDone = computed(() => nothingToClear(latestBlocks(props.conversation.history)))

const card = useContextCard(() => props.openFile)
/** What the context card shows of the usage limits of the account the conversation's model runs on. */
const limits = keptComputed(() =>
  card.limitsOf(props.conversation.model.providerId, props.conversation.contextUsage?.account ?? null),
)
/** What the conversation cost, which the context card shows. */
const cost = keptComputed(() => store.costShown(props.conversation))

const execution = keptComputed(() => executionFor(props.conversation))

/**
 * The Workflow menu's choice, as the metadata shows it with the changes on
 * their way, and the project's workflows; none before the first send makes
 * the record.
 */
const record = computed(() => props.conversation.metadata.shown.value)
// Compact travels on the conversation lane, not the settings write's HTTP
// connection. It must not overtake the choice shown in the same card.
const compaction = computed(() => {
  const saved = props.conversation.metadata.read.value
  if (!record.value || !saved || props.conversation.archived) return undefined
  const method = record.value.compactionMethod
  return {
    method,
    defaultMethod: preferences.compactionMethod,
    saving: saved.compactionMethod !== method || (method === null && preferences.savingCompactionMethod),
  }
})
const workflowList = useConversationWorkflows(() => props.conversation)
/**
 * The record's choice, with the changes on their way; a new conversation's
 * own until its record is made, whatever the channel already brought of it.
 */
const conversationProject = computed(() => {
  const ownerId = props.conversation.pool?.projectId ?? props.conversation.projectId
  return ownerId ? resources.projects.find((project) => project.id === ownerId) ?? null : null
})
const workflow = keptComputed(() => {
  const baseChoice =
    props.conversation.persistence === 'synced' && record.value
      ? record.value.workflow
      : conversationProject.value?.pool
        ? ({ type: 'workflow', id: conversationProject.value.pool.workflowId } satisfies WorkflowChoice)
        : props.conversation.workflow
  return {
    choice: baseChoice,
    list: workflowList.value,
    canEnablePool: conversationProject.value !== null,
  }
})
/** Subagent and pool worker conversations inherit their workflow and do not expose the Workflow menu. */
const workflowMenu = computed(() =>
  props.conversation.pool || privateRole(props.conversation) ? undefined : workflow.value,
)

// If an unsynced draft inherited a remembered workflow whose YAML later gained
// `pool: true` while the project is not running that pool, normalize it to
// Global Workflow so the first send is never refused with 409.
watch(
  [() => props.conversation.persistence, () => props.conversation.workflow, workflowList, conversationProject],
  ([persistence, choice, list, project]) => {
    if (persistence === 'synced' || choice.type !== 'workflow' || choice.worktree) return
    if (list.state !== 'read') return
    const option = list.workflows.find((item) => item.id === choice.id)
    if (!option?.pool) return
    if (project?.pool?.workflowId === choice.id) return
    props.conversation.workflow = { type: 'default' }
  },
  { immediate: true },
)

function isPoolChoice(choice: WorkflowChoice): { id: string; name: string } | null {
  if (choice.type !== 'workflow' || choice.worktree) return null
  if (workflowList.value.state !== 'read') return null
  const found = workflowList.value.workflows.find((item) => item.id === choice.id)
  if (!found?.pool) return null
  return { id: found.id, name: found.name ?? found.id }
}

function handleChangeWorkflow(choice: WorkflowChoice): void {
  const project = conversationProject.value
  const currentPool = project?.pool ?? null
  const targetPool = isPoolChoice(choice)

  // Pool workflows require a project and cannot be selected outside one.
  if (targetPool && !project) {
    return
  }

  if (!project || (!currentPool && !targetPool)) {
    void store.changeWorkflow(props.conversation.id, choice)
    return
  }

  // Already on this pool workflow.
  if (currentPool && targetPool && currentPool.workflowId === targetPool.id) {
    return
  }

  const synced = props.conversation.persistence === 'synced'
  if (!currentPool && targetPool) {
    // Subagents already running under the target pool workflow seamlessly join
    // the pool; count every running subagent of any other workflow across the
    // whole project using the server-supplied breakdown (including conversations
    // never opened in this browser tab).
    const runningSubagentCount = (project.runningSubagents ?? [])
      .filter((entry) => (entry.workflowId ?? null) !== targetPool.id)
      .reduce((sum, entry) => sum + entry.count, 0)
    poolSwitch.open({
      mode: 'enable',
      projectId: project.id,
      projectName: project.name,
      targetWorkflowId: targetPool.id,
      targetWorkflowName: targetPool.name,
      runningSubagentCount,
    })
    return
  }

  if (currentPool && targetPool) {
    poolSwitch.open({
      mode: 'switch',
      projectId: project.id,
      projectName: project.name,
      currentWorkflowName: currentPool.workflowName ?? currentPool.workflowId,
      targetWorkflowId: targetPool.id,
      targetWorkflowName: targetPool.name,
      runningPoolCount: (project.runningSubagents ?? [])
        .filter((entry) => entry.workflowId !== targetPool.id)
        .reduce((sum, entry) => sum + entry.count, 0),
    })
    return
  }

  if (currentPool && !targetPool) {
    const shown = workflowShown(choice, workflowList.value)
    poolSwitch.open({
      mode: 'leave',
      projectId: project.id,
      projectName: project.name,
      currentWorkflowName: currentPool.workflowName ?? currentPool.workflowId,
      targetWorkflowId: null,
      runningPoolCount: currentPool.runningCount,
      initiating: {
        conversationId: props.conversation.id,
        choice,
        label: shown.label,
        synced,
      },
      onApplied: synced
        ? undefined
        : () => {
            void store.changeWorkflow(props.conversation.id, choice)
          },
    })
  }
}
/** The profiles the Workflow menu's choice offers now, whose subagents the cost's Profiles part shows. */
const costProfiles = keptComputed(() => workflowProfiles(
  workflow.value.choice,
  workflow.value.list,
  product.snapshot?.subagents ?? { enabled: false, profiles: [] },
))
// A reset holds the conversations that cannot work without the Cloud: it is
// their target, or where their provider's process runs. The account snapshot
// the page polls says when it ends, and the input returns by itself.
const usesCloud = computed(() =>
  execution.value.kind === 'cloud' ||
  cliNameOf(product.catalog, props.conversation.model.providerId) !== null,
)
const hold = computed(() =>
  usesCloud.value && product.snapshot?.cloud?.state === 'resetting'
    ? t('composer.cloudResetting')
    : null,
)
/**
 * The primary device when it is a paired device whose runner is not
 * connected, with what its card's Move to Another Device… lists once the
 * conversation's work is idle; a device chosen there is the header's to move
 * the conversation to.
 */
const offlineDevice = keptComputed<OfflineDevice | null>(() => {
  const primary = execution.value
  if (primary.kind !== 'device' || primary.state !== 'offline') {
    return null
  }
  const device = resources.deviceById(primary.deviceId)
  const start = device?.start
  return start
    ? {
        name: primary.name,
        seen: device.seen,
        start,
        primaryDevice: primaryDeviceOf(primary),
        devices: deviceOptions(resources.devices),
        chooseDirectory: props.conversation.target.kind === 'project',
        locked: moveLock(props.conversation, store.pendingChanges),
      }
    : null
})
const remoteDevices = keptComputed(() => {
  return sessionDevices(props.conversation).flatMap(({ id, name, cwd }) => {
    const device = resources.deviceById(id)
    if (!device)
      return []
    return [{
      id,
      label: name,
      state: device.state,
      canWake: targetKindOf(device) === 'cloud',
      kind: targetKindOf(device),
      source: conversationDeviceSource(props.conversation.id, id),
      places: placesFor(device, resources.projects),
      cwd: cwd ?? undefined,
    }]
  })
})
const remotePicker = ref<InstanceType<typeof RemoteFilePicker>>()
function attachRemote(file: { deviceId: string; device: string; path: string }) {
  const item = { ...composerRemoteAttachment(file), deviceId: file.deviceId }
  props.conversation.files.push(item)
  composer.value?.insertCapsules([composerCapsule(item)])
}
</script>

<template>
  <div>
    <SessionComposer
      ref="composer"
      :model-load="product.catalogLoad"
      v-model:draft="conversation.draft"
      v-model:message-edit="conversation.messageEdit"
      :upload="uploadAttachment"
      :claim="claimStoredFile"
      :paste="paste"
      @submit-edit="store.submitEdit(conversation, $event)"
      @save-edit="store.saveSavedEdit(conversation)"
      :focus-on-show="!glancingAt(conversation.id)"
      :running="conversation.phase === 'running' || startingTurn"
      :compacting="isCompacting(conversation.phase)"
      :send-while-running="preferences.sendWhileRunning"
      :can-configure="resources.canConfigure"
      :attachments="attachments"
      :providers="resources.providerInfos"
      :models="resources.models"
      :model-settings="conversation.model"
      :usage="conversation.contextUsage"
      :compaction="compaction"
      @change-compaction-method="store.changeCompactionMethod(conversation, $event)"
      :size-refused="sizeRefused"
      :nothing-to-clear="clearDone"
      :instructions="instructions"
      :limits="limits"
      :cost="cost"
      :cost-profiles="costProfiles"
      @refresh-limits="card.refreshLimits(conversation.model.providerId, conversation.contextUsage?.account ?? null)"
      :remote-files="remoteDevices.length > 0"
      :archived="conversation.archived"
      :hold="hold"
      :offline-device="offlineDevice"
      @move-device="emit('moveDevice', $event)"
      :draft-shown="conversation.draftShown"
      :saved="savedRows"
      :workflow="workflowMenu"
      v-model:saved-open="savedOpen"
      @save-for-later="store.saveForLater(conversation)"
      @edit-saved="store.editSaved(conversation, $event)"
      @send-saved="(id, way) => store.sendSaved(conversation, id, way)"
      @delete-saved="store.deleteSaved(conversation, $event)"
      @submit="send"
      @configure="openProviders"
      @restore="store.restore([conversation.id])"
      @add-files="addFiles"
      @attach-remote="remotePicker?.open()"
      @arrange-attachments="store.arrangeFiles(conversation, $event)"
      @retry-attachment="store.retryFile(conversation, $event)"
      @change-model="store.changeModel(conversation, $event)"
      @change-workflow="handleChangeWorkflow($event)"
      @change-context-limit="preferences.setContextLimit($event)"
      :conversation-id="conversation.id"
      @stop="store.stop(conversation)"
      @compact="store.compact(conversation)"
      @clear="store.clear(conversation)"
      @open-instruction="card.openInstruction"
    >
      <template v-if="carried.length > 0" #carried>
        <CountPill
          v-for="{ kind, places } in carried"
          :key="kind"
          :kind="kind"
          :places="places"
          :readonly="sentEdit !== null && sentEdit.phase !== 'editing'"
          @clear="clearCarried(kind)"
        />
      </template>
    </SessionComposer>
    <RemoteFilePicker
      ref="remotePicker"
      :overlay-store="appOverlayStore"
      :devices="remoteDevices"
      @select="attachRemote"
    />
  </div>
</template>
