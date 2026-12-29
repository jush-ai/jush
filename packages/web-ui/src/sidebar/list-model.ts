import type { ProjectGroup } from './group-conversations'
import type { SidebarConversation } from './types'

/**
 * One navigable line of the list, in display order: a conversation row, a project
 * header, a project's pinned Worker Pool folder, or the Show More that ends a
 * list Recent Activity cut (`recentShown`).
 */
export type ListEntry =
  | {
    kind: 'conversation';
    id: string;
    projectId: string | null;
    /** True when this conversation is a worker inside its project's Worker Pool. */
    pool?: boolean
  }
  | {
    kind: 'project';
    id: string
  }
  | {
    kind: 'pool';
    id: string;
    projectId: string
  }
  | {
    kind: 'more';
    id: string;
    /** The list it ends: the project's, or the plain conversations' (null). */
    projectId: string | null
  }

/** The id of the Show More that ends the list of `projectId`, or of the plain conversations. */
export function moreLineId(projectId: string | null): string {
  return `more:${projectId ?? ''}`
}

/** The id of the Worker Pool folder line for `projectId`. */
export function poolLineId(projectId: string): string {
  return `pool:${projectId}`
}

/** The sidebar's two groups, each folding under its label. */
export const SIDEBAR_GROUPS = ['conversations', 'projects'] as const
export type SidebarGroup = (typeof SIDEBAR_GROUPS)[number]

/** A line of the list, and whether its group's fold hides it under the group's label. */
export type ListLine = ListEntry & { hidden: boolean }

/**
 * Every line the list holds, in display order: plain rows, then each project header
 * and its rows.
 *
 * A fold, of a project or of a group, keeps the conversation open in the page in
 * sight, so its place still shows: a folded project lists only that row under its
 * header, and a folded group shows it under the label, in Projects with its
 * project's header above it. A folded group's hidden lines stay listed so their fold
 * can animate. The keyboard reaches the lines that are not hidden.
 *
 * `shown` cuts a list, by project id or null for the plain conversations, to its
 * first rows: the rest are listed only as the Show More after them, but the open
 * conversation, which the cut keeps in sight as a fold does.
 */
export function listLines(
  plain: readonly SidebarConversation[],
  groups: readonly ProjectGroup[],
  foldedProjects: ReadonlySet<string>,
  foldedGroups: ReadonlySet<SidebarGroup>,
  openId: string | null,
  shown: ReadonlyMap<string | null, number>,
  expandedPools: ReadonlySet<string> = new Set(),
): ListLine[] {
  const conversationsFolded = foldedGroups.has('conversations')
  const projectsFolded = foldedGroups.has('projects')
  const lines: ListLine[] = []
  /** The rows of one list the cut leaves, then its Show More while it hides any. */
  const list = (items: readonly SidebarConversation[], projectId: string | null, hidden: (open: boolean) => boolean) => {
    const count = shown.get(projectId) ?? items.length
    items.forEach((conversation, index) => {
      const open = conversation.id === openId
      if (index < count || open)
        lines.push({ kind: 'conversation', id: conversation.id, projectId, hidden: hidden(open) })
    })
    if (items.slice(count).some((conversation) => conversation.id !== openId))
      lines.push({ kind: 'more', id: moreLineId(projectId), projectId, hidden: hidden(false) })
  }
  list(plain, null, (open) => conversationsFolded && !open)
  for (const group of groups) {
    const openPoolItem = group.poolItems.find((conversation) => conversation.id === openId)
    const holdsOpenTop = group.items.some((conversation) => conversation.id === openId)
    const holdsOpen = holdsOpenTop || openPoolItem !== undefined
    lines.push({ kind: 'project', id: group.project.id, hidden: projectsFolded && !holdsOpen })
    if (foldedProjects.has(group.project.id)) {
      if (holdsOpenTop)
        lines.push({ kind: 'conversation', id: openId!, projectId: group.project.id, hidden: false })
      else if (openPoolItem)
        lines.push({ kind: 'conversation', id: openPoolItem.id, projectId: group.project.id, pool: true, hidden: false })
      continue
    }
    if (group.project.pool) {
      const poolExpanded = expandedPools.has(group.project.id)
      lines.push({
        kind: 'pool',
        id: poolLineId(group.project.id),
        projectId: group.project.id,
        hidden: projectsFolded && !openPoolItem,
      })
      const visiblePool = group.poolItems.filter(
        (conversation) => !conversation.pool?.endedAt || conversation.id === openId,
      )
      if (poolExpanded) {
        for (const conversation of visiblePool) {
          const open = conversation.id === openId
          lines.push({
            kind: 'conversation',
            id: conversation.id,
            projectId: group.project.id,
            pool: true,
            hidden: projectsFolded && !open,
          })
        }
      } else if (openPoolItem) {
        lines.push({
          kind: 'conversation',
          id: openPoolItem.id,
          projectId: group.project.id,
          pool: true,
          hidden: false,
        })
      }
    } else if (openPoolItem) {
      lines.push({
        kind: 'conversation',
        id: openPoolItem.id,
        projectId: group.project.id,
        pool: true,
        hidden: false,
      })
    }
    list(group.items, group.project.id, (open) => projectsFolded && !open)
  }
  return lines
}

export function entryIndex(entries: readonly ListEntry[], id: string | null): number {
  return id === null ? -1 : entries.findIndex((entry) => entry.id === id)
}

/** The conversation ids between two entries inclusive, in display order; headers and pool rows are skipped. */
export function conversationIdsBetween(
  entries: readonly ListEntry[],
  fromId: string,
  toId: string
): string[] {
  const from = entryIndex(entries, fromId)
  const to = entryIndex(entries, toId)
  if (from < 0 || to < 0)
    return []
  const [start, end] = from <= to ? [from, to] : [to, from]
  return entries.slice(start, end + 1).flatMap(
    (entry) => (entry.kind === 'conversation' && !entry.pool ? [entry.id] : [])
  )
}

export function conversationIds(entries: readonly ListEntry[]): string[] {
  return entries.flatMap((entry) => (entry.kind === 'conversation' && !entry.pool
    ? [entry.id]
    : []))
}

/** The entry `delta` lines away, clamped to the ends; from nowhere, the first or last line. */
export function stepEntry(
  entries: readonly ListEntry[],
  fromId: string | null,
  delta: number
): ListEntry | undefined {
  if (entries.length === 0)
    return undefined
  const index = entryIndex(entries, fromId)
  if (index < 0)
    return delta > 0 ? entries[0] : entries[entries.length - 1]
  return entries[Math.min(entries.length - 1, Math.max(0, index + delta))]
}
