import type { SidebarGroup } from './list-model'
import type { SidebarConversation, SidebarProject } from './types'

export interface ProjectGroup {
  project: SidebarProject
  items: SidebarConversation[]
  /** Active pool workers (plus the currently open finished pool worker, if any) owned by this project. */
  poolItems: SidebarConversation[]
}

/**
 * How a group of the sidebar orders its conversations, which its label's Sort By
 * sets; projects keep the user's order under either:
 *
 * - `manual`: the user's order, which a drag or Option+arrow changes.
 * - `recent`: the conversation the user last sent to first, the latest day of
 *   each list shown first (`recentShown`). Pinned conversations keep the user's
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

/** The span of activity Recent Activity shows of a list at a time. */
const DAY_MS = 24 * 60 * 60 * 1000

/**
 * How many of `items`, a list in Recent Activity's order, the first `days` days
 * show: the pinned rows, then each day the unpinned rows within 24 hours of the
 * latest one the days before left hidden. A list's day is measured from its own
 * latest row, so a list unused for a week shows the last day it was used.
 */
export function recentShown(items: readonly SidebarConversation[], days: number): number {
  let shown = items.findIndex((conversation) => !conversation.pinned)
  if (shown < 0)
    return items.length
  for (let day = 0; day < days && shown < items.length; day++) {
    const from = activity(items[shown]!) - DAY_MS
    while (shown < items.length && activity(items[shown]!) >= from)
      shown++
  }
  return shown
}

/** Conversations that run in no project. */
export function plainConversations(
  conversations: readonly SidebarConversation[],
  sort: SidebarSort,
): SidebarConversation[] {
  return sortConversations(
    conversations.filter((conversation) => conversation.projectId === null && !conversation.pool),
    sort,
  )
}

/**
 * The projects that hold a listed conversation or an active worker pool, in the
 * supplied project order, which no sort changes: the user finds a project where
 * it was put. Pool workers stay under their owning project's pool folder even if
 * they move execution target temporarily.
 */
export function projectGroups(
  projects: readonly SidebarProject[],
  conversations: readonly SidebarConversation[],
  sort: SidebarSort,
): ProjectGroup[] {
  // A read receipt can refresh the list. Scan it once, not once per project.
  const byProject = new Map<string, SidebarConversation[]>()
  const poolByProject = new Map<string, SidebarConversation[]>()
  for (const conversation of conversations) {
    if (conversation.pool) {
      const owner = conversation.pool.projectId
      const existing = poolByProject.get(owner)
      if (existing)
        existing.push(conversation)
      else
        poolByProject.set(owner, [conversation])
      continue
    }
    const { projectId } = conversation
    if (projectId === null)
      continue
    const items = byProject.get(projectId)
    if (items)
      items.push(conversation)
    else
      byProject.set(projectId, [conversation])
  }
  return projects.flatMap((project) => {
    const items = byProject.get(project.id) ?? []
    const poolItems = (poolByProject.get(project.id) ?? []).toSorted(
      (a, b) => (b.pool?.number ?? 0) - (a.pool?.number ?? 0),
    )
    if (items.length === 0 && poolItems.length === 0 && !project.pool)
      return []
    return [{ project, items: sortConversations(items, sort), poolItems }]
  })
}
