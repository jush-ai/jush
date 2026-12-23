// The routes that answer a conversation or a device as the page lists it, or
// the preferences as the page has them. Jush's server answers with its lists'
// entries and the web app's own preferences. A program's core keeps none of
// it, so what it answers takes the page's form here: a conversation without a
// title, in no project, with nothing unread and no suggested replies, a device
// without what pairing gave it, and preferences without a choice about the
// page. What the page sends of a conversation's place takes the core's form.
import type { z } from 'zod'
import {
  conversationDetailSchema,
  conversationUpdateSchema,
  coreReadStateSchema,
  forkAnswerSchema,
  listedDetailSchema,
  listedForkSchema,
  listedUpdateSchema,
  preferencesSchema,
  readStateSchema,
  type ConversationPatch,
  type ConversationSummary,
  type ConversationTarget,
  type DeviceDto,
  type FieldResult,
  type ListedConversation,
  type ListedDetail,
  type ListedDevice,
  type ListedFieldResult,
  type ListedFork,
  type ListedPatch,
  type ListedTarget,
  type ListedUpdate,
  type PagePreferences,
  type PageState,
  type PartEvent,
  type Preferences,
} from '@jush-agent/protocol'
import { programPage } from '../program-page'

/** What the page reads each answer with. */
interface ConversationAnswers {
  /** `GET /state`. */
  state: z.ZodType<PageState>
  /** `GET /conversations/:id`. */
  detail: z.ZodType<ListedDetail>
  /** `PATCH /conversations/:id`. */
  update: z.ZodType<Omit<ListedUpdate, 'results'> & { results: (ListedFieldResult | FieldResult)[] }>
  /** `POST /conversations/:id/fork`. */
  fork: z.ZodType<ListedFork>
}

const SERVER: ConversationAnswers = {
  state: readStateSchema,
  detail: listedDetailSchema,
  update: listedUpdateSchema,
  fork: listedForkSchema,
}

const PROGRAM: ConversationAnswers = {
  state: coreReadStateSchema.transform((state) => ({
    ...state,
    preferences: pagePreferencesOf(state.preferences),
    devices: state.devices.map(listedDeviceOf),
    conversations: state.conversations.map(listedOf),
    workspaces: [],
    projects: [],
    startingChoices: { outside: {}, projects: {} },
  })),
  detail: conversationDetailSchema.transform((detail) => ({
    ...detail,
    conversation: listedOf(detail.conversation),
    suggestedReplies: null,
  })),
  update: conversationUpdateSchema.transform((update) => ({ ...update, conversation: listedOf(update.conversation) })),
  fork: forkAnswerSchema.transform((fork) => ({ ...fork, conversation: listedOf(fork.conversation) })),
}

/** What this page reads the answers with, by where its views run. */
export function conversationAnswers(): ConversationAnswers {
  return programPage() ? PROGRAM : SERVER
}

/** What `PATCH /conversations/:id` takes of `changes`, by where this page's views run. */
export function conversationChanges({ target, ...changes }: ListedPatch): ListedPatch | ConversationPatch {
  return programPage() && target ? { ...changes, target: coreTargetOf(target) } : { ...changes, target }
}

/**
 * `event` as the page's state `state` takes it: a program's core sends its
 * conversations, devices and preferences bare, and the page keeps the choices about
 * itself that its views made.
 */
export function pagePartOf(event: PartEvent, state: PageState): PartEvent {
  switch (event.type) {
    case 'conversation':
      return { type: 'listed_conversation', conversation: listedOf(event.conversation) }
    case 'devices':
      return { type: 'listed_devices', devices: event.devices.map(listedDeviceOf) }
    case 'preferences': {
      const own = Object.entries(state.preferences ?? {}).filter(([key]) => !(key in preferencesSchema.shape))
      return { type: 'page_preferences', preferences: { ...pagePreferencesOf(event.preferences), ...Object.fromEntries(own) } }
    }
    default:
      return event
  }
}

/** The preferences of a program's core as the page's views take them. */
function pagePreferencesOf(preferences: Preferences): PagePreferences {
  return { ...preferences, appearance: {}, shortcuts: { mac: {}, pc: {} } }
}

/** A device of a program's core as the page's views take one: a computer that is no Cloud. */
function listedDeviceOf({ about: _about, logo, ...facts }: DeviceDto): ListedDevice {
  return {
    ...facts,
    kind: 'user',
    claimedAt: facts.lastSeenAt ?? new Date(0).toISOString(),
    downloadPercent: null,
    mark: { logo, number: null },
    startCommand: null,
    autostartUnavailable: null,
    elevation: null,
    elevationPrompt: false,
    ephemeral: false,
  }
}

/** Where a program's core works, as the page's views take it: a device's home is `~`. */
function listedTargetOf({ device, path }: ConversationTarget): ListedTarget {
  return { kind: 'device', deviceId: device, path: path ?? '~' }
}

/** Where the page moves a conversation of a program's core, which has neither a Cloud nor projects. */
function coreTargetOf(target: ListedTarget): ConversationTarget {
  if (target.kind !== 'device') {
    throw new Error(`A program's page moved a conversation to a ${target.kind}`)
  }
  return { device: target.deviceId, path: target.path }
}

/** A conversation of a program's core as the page's views take one. */
function listedOf({ model: _model, target, ...facts }: ConversationSummary): ListedConversation {
  return {
    ...facts,
    target: listedTargetOf(target),
    workspaceId: 'program',
    title: null,
    archived: false,
    archivedAt: null,
    pinned: false,
    readRevision: facts.revision,
    worktree: null,
    unread: null,
    unreadWaitsForUser: 0,
  }
}
