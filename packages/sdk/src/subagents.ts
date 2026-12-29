/** Private delegation. Each member runs in a conversation of its own. */
import { subagentMessageAnswerSchema, type SubagentConversationSummary } from '@jush-agent/protocol'
import { eventsOf, routesOf, viewOf, type Conversation } from './conversation'
import type { ConversationEvent } from './events'
import type { ConversationHistory } from './history'
import type { MessageOptions } from './input'
import { segment } from './routes'
import { subagentSettings } from './settings'

export interface Team {
  /** Members by number as of the last `get()` or lane update. Empty before either. */
  readonly agents: readonly SubagentConversationSummary[]
  /** A member at work takes a steer. An idle or ended one starts a turn. Reuse the message id to retry. */
  sendToAgent(id: string, text: string, messageId?: string, options?: MessageOptions): Promise<string>
  /** Follow the member's own conversation, including its commands. */
  events(id: string): AsyncGenerator<ConversationEvent, void, undefined>
  /** Read a member's history with its id as the main agent's node. */
  history(id: string): Promise<ConversationHistory>
}

export function team(conversation: Conversation): Team {
  const routes = routesOf(conversation)
  const member = async (id: string): Promise<Conversation> => {
    const { metadata } = await conversation.get()
    if (!metadata.subagents?.some((agent) => agent.id === id)) {
      // An absent extension can also mean the plugin is off. Return its
      // own refusal in that case instead of saying the member disappeared.
      if (!metadata.subagents) {
        await subagentSettings(routes).get()
      }
      throw new Error(`The conversation has no subagent ${id}`)
    }
    return viewOf(conversation).open(id)
  }
  return {
    get agents() {
      return viewOf(conversation).metadata?.subagents ?? []
    },
    async sendToAgent(id, text, messageId, options = {}) {
      const path = `/conversations/${segment(conversation.id)}/agents/${segment(id)}/messages`
      const answer = await routes.json('POST', path, subagentMessageAnswerSchema, {
        id: messageId,
        text,
        labels: options.labels,
        assignmentId: options.assignmentId,
      })
      return answer.id
    },
    events: (id) => eventsOf(() => member(id)),
    history: async (id) => (await member(id)).history,
  }
}
