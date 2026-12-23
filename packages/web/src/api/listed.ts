// The routes that answer a conversation as the page lists it, or the
// preferences as the page has them. Jush's server answers with its list's
// entry and the web app's own preferences. A program's core keeps neither, so
// what it answers takes the page's form here: a conversation without a title,
// in no project, with nothing unread and no suggested replies, and
// preferences without a choice about the page.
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
  type ConversationSummary,
  type FieldResult,
  type ListedConversation,
  type ListedDetail,
  type ListedFieldResult,
  type ListedFork,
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

/**
 * `event` as the page's state `state` takes it: a program's core sends its
 * conversations and preferences bare, and the page keeps the choices about
 * itself that its views made.
 */
export function pagePartOf(event: PartEvent, state: PageState): PartEvent {
  switch (event.type) {
    case 'conversation':
      return { type: 'listed_conversation', conversation: listedOf(event.conversation) }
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

/** A conversation of a program's core as the page's views take one. */
function listedOf({ model: _model, ...facts }: ConversationSummary): ListedConversation {
  return {
    ...facts,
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
