import { computed, onScopeDispose, shallowRef, watch, type ComputedRef } from 'vue'
import type { BoardSort, ConversationBoard } from '@jush-agent/web-ui/board/types'
import { sameChoice, type WorkflowList } from '@jush-agent/web-ui/agent/workflow-menu'
import type { StateFeed } from '@jush-agent/web-ui/plugins/page'
import {
  PLUGIN,
  listedWorkflowsSchema,
  startingWorkflowsSchema,
  workflowsStateSchema,
  type KeptWorkflowList,
  type ListWorkflows,
  type SortBoard,
  type StartingWorkflows,
  type WorkflowChoice,
  type WorkflowsState,
} from '@jush-agent/plugin-workflows'
import type { PageState } from '@jush-agent/protocol'
import { t } from './locales/text'
import { ApiError } from '../api/client'
import { fileBrowserError } from '../api/files'
import { callPlugin } from '../plugins/host'
import { usePluginStates } from '../plugins/states'
import { executionFor } from '../targets/execution'
import { useProduct } from '../state/product'
import { useConversations } from './store'
import type { Conversation } from '../state/types'

export { PLUGIN as WORKFLOWS }

/** The Workflow menu's choice of a conversation and the workflows it lists. */
export interface ConversationWorkflows {
  choice: WorkflowChoice
  list: WorkflowList
}

/** Where a new conversation's workflows are: the device and directory it works in. */
interface WorkflowPlace {
  deviceId: string
  directory: string
}

/** The choices new conversations start with, as the workflows plugin's user state in `state` holds them; null before it is read. */
function startingWorkflows(state: PageState | null | undefined): StartingWorkflows | null {
  return startingWorkflowsSchema.safeParse(state?.pluginStates?.[PLUGIN]).data ?? null
}

/**
 * The choice a new conversation starts with in the project `project`, or
 * outside projects: the project's last, else the last outside projects.
 */
export function startingWorkflow(state: PageState | null | undefined, project: string | null): WorkflowChoice {
  const starting = startingWorkflows(state)
  return (project === null ? undefined : starting?.projects[project]) ?? starting?.outside ?? { type: 'none' }
}

/** `state` with `choice` as what the next conversation of `project`, or outside projects, starts with. */
export function withStartingWorkflow(state: PageState, project: string | null, choice: WorkflowChoice): PageState {
  const starting = startingWorkflows(state) ?? { outside: { type: 'none' }, projects: {} }
  const changed: StartingWorkflows = project === null
    ? { ...starting, outside: choice }
    : { ...starting, projects: { ...starting.projects, [project]: choice } }
  return { ...state, pluginStates: { ...state.pluginStates, [PLUGIN]: changed } }
}

/** The menu's list of what the plugin keeps. */
function listOf(kept: KeptWorkflowList): WorkflowList {
  switch (kept.state) {
    case 'unknown':
      return { state: 'reading' }
    case 'refused':
      return failed(new ApiError(kept.status, kept.code, kept.message))
    case 'read': {
      const { workflows, unavailable } = kept.list
      return unavailable === null ? { state: 'read', workflows } : { state: 'unavailable', reason: unavailable }
    }
  }
}

/** The menu's list of a read that failed with `error`, in the file browser's words. */
function failed(error: unknown): WorkflowList {
  const failure = fileBrowserError(error)
  return { state: 'failed', reason: failure instanceof Error ? failure.message : t('workflows.deviceSilent') }
}

/**
 * The workflows plugin's state of the conversation `shown` names, followed
 * while the calling scope lives; null for none, or before it is read.
 */
function useWorkflowsState(shown: () => string | null): ComputedRef<WorkflowsState | null> {
  const states = usePluginStates()
  const feed = shallowRef<StateFeed | null>(null)
  watch(shown, (conversation, _, onCleanup) => {
    const followed = conversation === null ? null : states.follow(PLUGIN, conversation)
    feed.value = followed
    onCleanup(() => followed?.stop())
  }, { immediate: true })
  return computed(() => workflowsStateSchema.safeParse(feed.value?.value()).data ?? null)
}

/**
 * The task board of the shown conversation: null for one without, and
 * undefined until the page knows.
 */
export function useConversationBoard(shown: () => Conversation | null | undefined): ComputedRef<ConversationBoard | null | undefined> {
  const state = useWorkflowsState(() => shown()?.id ?? null)
  return computed(() => state.value?.board)
}

/** A sort in the window and in each reply is one change of the same feed. */
export function changeBoardSort(conversation: string, sort: BoardSort | null) {
  const states = usePluginStates()
  const held = workflowsStateSchema.safeParse(states.held(PLUGIN, conversation)).data
  if (!held?.board) return null
  const params: SortBoard = { choice: held.choice, sort }
  const change = states.change(PLUGIN, conversation, (read) => {
    const state = workflowsStateSchema.safeParse(read).data
    if (!state?.board || !sameChoice(held.choice, state.choice)) return read
    const { board } = state
    // Returning the original value releases a change already in the feed,
    // even when the state arrives before the answer to a later click.
    return board.sort?.columnId === sort?.columnId && board.sort?.direction === sort?.direction
      ? read
      : { ...state, board: { ...board, sort: sort ?? undefined } }
  })
  return { params, change }
}

/**
 * The conversation's choice in the Workflow menu and the workflows the menu
 * lists: for a recorded conversation, the workflows plugin's state of it, which
 * comes with its metadata; for a new one, its draft's choice and what the
 * plugin answers of its directory.
 *
 * - The page never follows the device for them: the plugin holds what it
 *   read, or that it has read nothing yet.
 * - A pick shows at once, over the plugin's state until that brings it.
 * - A new conversation that chose a workflow its directory does not have takes
 *   what the plugin says it starts with.
 */
export function useConversationWorkflows(conversation: () => Conversation): ComputedRef<ConversationWorkflows> {
  const product = useProduct()
  const store = useConversations()
  const recorded = computed(() => {
    const { id, persistence } = conversation()
    return persistence === 'synced' || (product.conversationSummaries?.some((item) => item.id === id) ?? false)
  })
  const state = useWorkflowsState(() => recorded.value ? conversation().id : null)
  // Once the plugin took the pick, the state that brings it, or a later one,
  // replaces it. Before that, a state may be of the pick before this one.
  const stopPicks = watch([state, () => conversation().workflowPick], ([held], [before]) => {
    const { workflowPick: pick } = conversation()
    if (held && pick?.landed && (held !== before || sameChoice(held.choice, pick.choice))) {
      conversation().workflowPick = null
    }
  })
  onScopeDispose(stopPicks)

  /**
   * Where a new conversation reads its workflows, the Cloud included: the
   * directory it chose or its project's; one outside projects on the Cloud
   * has none yet.
   */
  const place = (): WorkflowPlace | null => {
    const { deviceId, directory } = executionFor(conversation())
    return recorded.value || deviceId === null || directory === null ? null : { deviceId, directory }
  }
  /** One key per place, so the watch below sees a change only when it is one. */
  const placeKey = computed(() => {
    const at = place()
    return at && JSON.stringify([at.deviceId, at.directory])
  })
  /** The id of the workflow the new conversation chose, if it chose one. */
  const chosen = computed(() => {
    const { workflow } = conversation()
    return workflow.type === 'workflow' ? workflow.id : null
  })
  const read = shallowRef<WorkflowList>({ state: 'nowhere' })
  const stopReads = watch([placeKey, chosen, () => conversation().id], ([key, choice, id], [before], onCleanup) => {
    const at = place()
    if (key === null || at === null) {
      read.value = { state: 'nowhere' }
      return
    }
    // Another choice in the same place keeps the list shown while it is read.
    if (key !== before) {
      read.value = { state: 'reading' }
    }
    const abort = new AbortController()
    onCleanup(() => abort.abort())
    const params: ListWorkflows = { directory: at.directory, ...(choice === null ? {} : { chosen: choice }) }
    callPlugin(PLUGIN, 'list', params, { conversation: null, device: at.deviceId }, { signal: abort.signal })
      .then((answer) => listedWorkflowsSchema.parse(answer))
      .then(
        ({ list, starting }) => {
          read.value = listOf(list)
          if (choice !== null && starting) {
            store.settleStartingWorkflow(id, choice, starting)
          }
        },
        (error: unknown) => {
          // A read the next place replaced says nothing.
          if (!abort.signal.aborted) {
            read.value = failed(error)
          }
        },
      )
  }, { immediate: true })
  onScopeDispose(stopReads)

  const list = computed<WorkflowList>(() => {
    const shown = conversation()
    const execution = executionFor(shown)
    if (execution.deviceId === null) {
      return { state: 'nowhere' }
    }
    if (!recorded.value) {
      return read.value
    }
    if (!state.value) {
      return { state: 'reading' }
    }
    const project = listOf(state.value.list)
    // The worktree's, under its name, beside the project's while they differ.
    if (project.state !== 'read' || !state.value.worktree || !shown.worktree) {
      return project
    }
    const worktree = {
      project: execution.projectName ?? '',
      name: shown.worktree,
      list: listOf(state.value.worktree),
    }
    return { ...project, worktree }
  })
  return computed(() => {
    const { workflow, workflowPick } = conversation()
    return { choice: workflowPick?.choice ?? state.value?.choice ?? workflow, list: list.value }
  })
}
