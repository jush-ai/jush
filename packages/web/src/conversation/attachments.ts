import { computed, watch, type ComputedRef } from 'vue'
import { directRouteOn } from '../direct'
import { describeDirect, eitherPath } from '../direct/operations'
import { executionFor } from '../targets/execution'
import type { AttachmentLookup, MessageAttachment } from '@jush-ai/web-ui/markdown/types'
import { apiRequest } from '../api/client'
import { describedAttachment } from '../api/attachments'
import { blobUrl } from '../api/blobs'
import { useConversations } from './store'

/**
 * The attachments that the messages of the conversation `conversationId` names
 * show, as its page gives them to its messages, from the descriptions the
 * conversation holds (`Conversation.attachmentDescriptions`): those its
 * transcript's frames and pages brought with the messages that name them.
 * An attachment belongs to the conversation, so a reply of any of its agents
 * shows any of them, whoever uploaded it.
 *
 * A name with no description is missing: one above the conversation's
 * latest attachment may still come, and shows once the lane brings its
 * description as it is uploaded. Nothing is asked of the backend. None while
 * no conversation shows.
 */
export function useMessageAttachments(
  conversationId: () => string | undefined,
): ComputedRef<((id: string) => AttachmentLookup) | undefined> {
  const conversations = useConversations()
  return computed(() => {
    const shown = conversationId()
    const conversation = shown === undefined ? undefined : conversations.items.find((item) => item.id === shown)
    if (shown === undefined) {
      return undefined
    }
    return (id) => {
      const described = conversation?.attachmentDescriptions[id]
      return described ? { state: 'found', attachment: describedAttachment(described, blobUrl) } : { state: 'missing' }
    }
  })
}

/**
 * Attachment lookup scoped to a specific independent subagent conversation
 * shown inside `conversationId`'s Agents window.
 */
export function useSubagentMessageAttachments(
  conversationId: () => string | undefined,
): ComputedRef<((agentId: string, id: string) => AttachmentLookup) | undefined> {
  const conversations = useConversations()
  return computed(() => {
    const shown = conversationId()
    const conversation = shown === undefined ? undefined : conversations.items.find((item) => item.id === shown)
    if (shown === undefined) {
      return undefined
    }
    return (agentId, id) => {
      const described = conversation?.subagentAttachments[agentId]?.[id]
      return described ? { state: 'found', attachment: describedAttachment(described, blobUrl) } : { state: 'missing' }
    }
  })
}

/** The conversation's device as a file card's opening asks it. */
export interface OpeningDevice {
  /** The conversation whose windows open the card, and the child that owns it if different. */
  conversation: string
  agent?: string
  /** The device it runs on; null while it is not known. */
  device: string | null
  /** Whether the page knows it is online; a stopped Cloud is not. */
  online: boolean
}

/** A file card opens today's file only on its original primary device. Otherwise it opens the snapshot. */
export async function attachmentOrigin(id: string, { source }: MessageAttachment, device: OpeningDevice): Promise<string | null> {
  if (!source || source.device !== device.device || !device.online)
    return null
  const conversations = useConversations()
  const current = () => {
    const item = conversations.items.find((entry) => entry.id === device.conversation)
    if (!item || item.archived)
      return false
    const execution = executionFor(item)
    return execution.deviceId === source.device && execution.state === 'online'
  }
  if (!current())
    return null
  const direct = () => {
    const route = directRouteOn(device.conversation, null)
    if (!route || !device.agent)
      return route
    const agrees = () => conversations.items.find((item) => item.id === device.conversation)
      ?.subagents.some((child) => child.id === device.agent && child.deviceId === source.device) ?? false
    // Only the relay can confirm the primary device of an ended or unknown child.
    return agrees() ? { ...route, current: () => route.current() && agrees() } : null
  }
  const stop = new AbortController()
  const unwatch = watch(current, () => stop.abort(), { flush: 'sync' })
  try {
    await eitherPath(
      direct,
      async (peer, route) => {
        await describeDirect(peer, route, source.path, stop.signal)
      },
      async () => {
        const owner = encodeURIComponent(device.agent ?? device.conversation)
        await apiRequest(`/conversations/${owner}/attachments/${encodeURIComponent(id)}/file`, { waits: false, signal: stop.signal })
      },
      'describe',
    )
    return !stop.signal.aborted && current() ? source.path : null
  } catch {
    return null
  } finally {
    unwatch()
  }
}
