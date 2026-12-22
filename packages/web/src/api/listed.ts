// The routes that answer a conversation as the page lists it. Jush's server
// answers with its list's entry. A program's core keeps no list, so what it
// answers takes an entry's form here: a conversation without a title, in no
// project, with nothing unread and no suggested replies.
import type { z } from 'zod'
import {
  conversationDetailSchema,
  conversationUpdateSchema,
  coreReadStateSchema,
  forkAnswerSchema,
  listedDetailSchema,
  listedForkSchema,
  listedUpdateSchema,
  readStateSchema,
  type ConversationSummary,
  type FieldResult,
  type ListedConversation,
  type ListedDetail,
  type ListedFieldResult,
  type ListedFork,
  type ListedUpdate,
  type PageState,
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

/** A conversation of a program's core as the page's views take one. */
export function listedOf({ model: _model, ...facts }: ConversationSummary): ListedConversation {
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
