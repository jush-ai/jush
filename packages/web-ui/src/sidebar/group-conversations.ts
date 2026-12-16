import type { SidebarGroup } from './list-model'
import type { SidebarConversation, SidebarProject } from './types'

export interface ProjectGroup {
  project: SidebarProject
  items: SidebarConversation[]
}

/**
 * How a group of the sidebar orders its rows, which its label's Sort By sets:
 *
 * - `manual`: the user's order, which a drag or Option+arrow changes.
 * - `recent`: the conversation the user last sent to first, and in Projects the
 *   project whose conversation that was. Pinned conversations keep the user's
 *   order above the others, so a drag still places them.
 */
export const SIDEBAR_SORTS = ['manual', 'recent'] as const
export type SidebarSort = (typeof SIDEBAR_SORTS)[number]

/** Each group's sort; a group absent is `manual`. */
export type SidebarSorts = Partial<Record<SidebarGroup, SidebarSort>>

/** When the user last acted in the conversation: sent to it or switched where it runs, never the agent's work. */
function activity(conversation: SidebarConversation): number {
  return Date.parse(conversation.updatedAt) || 0
}

/** Pinned first in the supplied order; the others in the supplied order, or by activity when `sort` is `recent`. */
export function sortConversations(
  conversations: readonly SidebarConversation[],
  sort: SidebarSort,
): SidebarConversation[] {
  // The sort is stable: rows that tie keep the supplied order.
  return [...conversations].sort((a, b) => {
    if (a.pinned !== b.pinned)
      return a.pinned ? -1 : 1
    if (sort === 'recent' && !a.pinned)
      return activity(b) - activity(a)
    return 0
  })
}

/** Conversations that run in no project. */
export function plainConversations(
  conversations: readonly SidebarConversation[],
  sort: SidebarSort,
): SidebarConversation[] {
  return sortConversations(
    conversations.filter((conversation) => conversation.projectId === null),
    sort,
  )
}

/**
 * The projects that hold a listed conversation, in the supplied project
 * order. A project with none has nothing to show, so it is not listed; the
 * open conversation is always listed, so a new conversation's project shows
 * from the moment it opens.
 */
export function projectGroups(
  projects: readonly SidebarProject[],
  conversations: readonly SidebarConversation[],
  sort: SidebarSort,
): ProjectGroup[] {
  const groups = projects.flatMap((project) => {
    const items = sortConversations(
      conversations.filter((conversation) => conversation.projectId === project.id),
      sort,
    )
    return items.length > 0 ? [{ project, items }] : []
  })
  if (sort === 'manual')
    return groups
  const latest = (group: ProjectGroup) => Math.max(...group.items.map(activity))
  return groups.sort((a, b) => latest(b) - latest(a))
}
