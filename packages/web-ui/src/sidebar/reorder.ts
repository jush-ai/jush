import type { SidebarSorts } from './group-conversations'
import type { SidebarConversation, SidebarProject, SidebarReorder } from './types'

/**
 * The rows `source` moves among, in the user's order: none for a conversation
 * its group's sort places, which a drag or a key then leaves where it is.
 * Projects keep the user's order under every sort.
 */
export function reorderPeers(
  source: Pick<SidebarReorder, 'kind' | 'id'>,
  projects: readonly SidebarProject[],
  conversations: readonly SidebarConversation[],
  sorts: SidebarSorts,
): string[] {
  if (source.kind === 'project')
    return projects.map((project) => project.id)
  const item = conversations.find((conversation) => conversation.id === source.id)
  if (!item || item.pool)
    return []
  const sort = sorts[item.projectId === null ? 'conversations' : 'projects'] ?? 'manual'
  if (sort !== 'manual' && !item.pinned)
    return []
  return conversations
    .filter(
      (conversation) =>
        !conversation.pool && conversation.projectId === item.projectId && conversation.pinned === item.pinned,
    )
    .map((conversation) => conversation.id)
}

export function sidebarDrop(
  source: Pick<SidebarReorder, 'kind' | 'id'>,
  target: Pick<SidebarReorder, 'kind' | 'id'>,
  after: boolean,
  projects: readonly SidebarProject[],
  conversations: readonly SidebarConversation[],
  sorts: SidebarSorts,
): SidebarReorder | null {
  if (source.kind !== target.kind || source.id === target.id)
    return null
  const peers = reorderPeers(source, projects, conversations, sorts)
  if (!peers.includes(source.id) || !peers.includes(target.id))
    return null
  const remaining = peers.filter((id) => id !== source.id)
  const index = remaining.indexOf(target.id) + Number(after)
  const beforeId = remaining[index] ?? null
  if ((peers[peers.indexOf(source.id) + 1] ?? null) === beforeId)
    return null
  return { ...source, beforeId }
}
