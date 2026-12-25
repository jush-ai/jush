import { computed, type ComputedRef } from 'vue'
import { REPLY_BLOCKS_PER_READ } from '@jush-ai/protocol'
import type { ReplyBlockLookup } from '@jush-ai/web-ui/markdown/types'
import { pageLog } from '@jush-ai/web-ui/infra/log'
import { errorFields } from '@jush-ai/web-ui/infra/errors'
import { apiRequest, jsonBody, readResponse } from '../api/client'
import { replyBlocksAnswerSchema } from '../api/generated/web-api'
import { describeReplyBlocks, replyBlockKey } from './activity'
import { useConversations } from './store'

/**
 * The reply blocks each conversation's page asked the backend for, by
 * `tag:id`, so a block is asked for once in the page's life.
 */
const asked = new Map<string, Set<string>>()
/** The reply blocks each conversation's page asks for at its next read. */
const waiting = new Map<string, Map<string, { tag: string, id: string }>>()

/**
 * The facts of the plugins' reply blocks that the messages of the
 * conversation `conversationId` name, as its page gives them to its
 * messages, from those the conversation holds
 * (`Conversation.replyBlockFacts`): what its transcript's frames and pages
 * brought with the messages that name them.
 *
 * A block with none held, which a copy of the conversation the page kept
 * shows without a read, or a tag that came in pieces before the lane knew the
 * text, is asked for once, with every other one its page lacks then; it is
 * missing until its facts come, and so is one whose facts are null. None
 * while no conversation shows.
 */
export function useReplyBlockFacts(
  conversationId: () => string | undefined,
): ComputedRef<((tag: string, id: string) => ReplyBlockLookup) | undefined> {
  const conversations = useConversations()
  return computed(() => {
    const shown = conversationId()
    if (shown === undefined) {
      return undefined
    }
    const conversation = conversations.items.find((item) => item.id === shown)
    return (tag, id) => {
      const facts = conversation?.replyBlockFacts[replyBlockKey(tag, id)]
      if (facts === undefined && conversation) {
        ask(shown, undefined, tag, id)
      }
      return facts === undefined || facts === null ? { state: 'missing' } : { state: 'found', facts }
    }
  })
}

/**
 * Reply-block facts lookup scoped to an independent subagent conversation shown
 * inside `conversationId`'s Agents window.
 */
export function useSubagentReplyBlockFacts(
  conversationId: () => string | undefined,
): ComputedRef<((agentId: string, tag: string, id: string) => ReplyBlockLookup) | undefined> {
  const conversations = useConversations()
  return computed(() => {
    const shown = conversationId()
    if (shown === undefined) {
      return undefined
    }
    const conversation = conversations.items.find((item) => item.id === shown)
    return (agentId, tag, id) => {
      const facts = conversation?.subagentReplyBlocks[agentId]?.[replyBlockKey(tag, id)]
      if (facts === undefined && conversation) {
        ask(shown, agentId, tag, id)
      }
      return facts === undefined || facts === null ? { state: 'missing' } : { state: 'found', facts }
    }
  })
}

function scopeKey(conversation: string, subagentId?: string): string {
  return subagentId ? `${conversation}:${subagentId}` : conversation
}

/** Asks for the facts of the block `id` of `tag`, once per conversation/subagent scope. */
function ask(conversation: string, subagentId: string | undefined, tag: string, id: string): void {
  const scope = scopeKey(conversation, subagentId)
  const key = replyBlockKey(tag, id)
  const done = asked.get(scope) ?? new Set<string>()
  if (done.has(key)) {
    return
  }
  done.add(key)
  asked.set(scope, done)
  const next = waiting.get(scope)
  if (next) {
    next.set(key, { tag, id })
    return
  }
  waiting.set(scope, new Map([[key, { tag, id }]]))
  queueMicrotask(() => void read(conversation, subagentId))
}

/** Reads the facts of the blocks waiting in `(conversation, subagentId)` and stores them. */
async function read(conversation: string, subagentId: string | undefined): Promise<void> {
  const scope = scopeKey(conversation, subagentId)
  const blocks = [...(waiting.get(scope)?.values() ?? [])]
  waiting.delete(scope)
  for (let start = 0; start < blocks.length; start += REPLY_BLOCKS_PER_READ) {
    await readSome(conversation, subagentId, blocks.slice(start, start + REPLY_BLOCKS_PER_READ))
  }
}

async function readSome(
  conversation: string,
  subagentId: string | undefined,
  blocks: { tag: string, id: string }[],
): Promise<void> {
  try {
    const response = await apiRequest('/reply-blocks', { method: 'POST', ...jsonBody({ blocks }) })
    const answer = await readResponse(response, replyBlocksAnswerSchema)
    const held = useConversations().items.find((item) => item.id === conversation)
    if (held) {
      if (subagentId) {
        const map = (held.subagentReplyBlocks[subagentId] ??= {})
        describeReplyBlocks({ replyBlockFacts: map }, answer.replyBlocks)
      } else {
        describeReplyBlocks(held, answer.replyBlocks)
      }
    }
  } catch (error) {
    // The blocks stay missing; a page opened again asks again.
    pageLog.warn('reply_blocks.read_failed', { blocks: blocks.length, ...errorFields(error) }, subagentId ?? conversation)
  }
}
