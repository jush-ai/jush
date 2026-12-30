import type { Component } from 'vue'
import type { ConversationStatus } from '@jush-ai/web-ui/agent/conversation-status'
import type { DeviceMark } from '@jush-ai/web-ui/devices/mark'
import type { DeviceState } from '@jush-ai/web-ui/devices/state'
import type { ListLoad } from '@jush-ai/web-ui/agent/session-status'

export type { ListLoad }

/** How a pool worker conversation ended. */
export type PoolOutcome = 'completed' | 'error' | 'aborted'

/** Active project-wide worker pool state carried on a project row. */
export interface SidebarProjectPool {
  workflowId: string
  workflowName?: string
  unavailable?: string
  runningCount: number
  working: boolean
  historyCount: number
}

/** Pool membership metadata carried on a pool worker conversation row. */
export interface SidebarPoolMember {
  round?: number
  projectId: string
  workflowId: string
  number: number
  profile?: string
  endedAt?: string
  outcome?: PoolOutcome
  error?: string
}

/** One finished worker shown in the Pool folder's History menu. */
export interface SidebarPoolHistoryEntry {
  conversationId: string
  number: number
  title: string
  profile?: string
  startedAt: string
  endedAt: string
  outcome: PoolOutcome
  error?: string
}

/** A checkout the agent works in, on the device that has it. Conversations that belong to one run there. */
export type SidebarProject = {
  id: string
  /** The checkout's folder name, which the project goes by. */
  name: string
  path: string
  /** How its conversations keep their messages saved for later: each its own, or one list for the project. */
  savedScope: SavedScope
  /** How many messages the project's own list keeps; 0 while each conversation keeps its own. */
  savedCount: number
  /** Active project-wide worker pool; absent when pool mode is off. */
  pool?: SidebarProjectPool
} & SidebarProjectDevice

/** How a project's conversations keep their messages saved for later. */
export type SavedScope = 'conversation' | 'project'

/** Where a project's checkout lives: the user's Cloud, which is woken when needed, or a device, which is connected or not. */
export type SidebarProjectDevice =
  | { targetKind: 'cloud' }
  | {
    targetKind: 'device'
    /** The device the row's end marks, with its state, or as one since removed. */
    device: SidebarDevice
  }

/** What makes a conversation unread: an answer, or a notification its agent sent, or a failure. */
export type UnreadEnd = 'answered' | 'failed'

export interface SidebarConversation {
  id: string
  /** Null for the placeholder, which shows as New conversation in the reader's language. */
  title: string | null
  /** Last activity metadata; display order follows the supplied array. */
  updatedAt: string
  status: ConversationStatus
  /** Null for a plain conversation that runs in no project. */
  projectId: string | null
  pinned: boolean
  /**
   * What makes it unread: green for an answer or a notification its agent sent, red for a
   * failure. Null once read; a turn another conversation or a quiet schedule started marks nothing.
   */
  unread: UnreadEnd | null
  /**
   * A credential request waits for the user's answer and has not been read: the yellow dot. A
   * request read but not answered still waits in the conversation, but its row is settled.
   */
  needsYou?: boolean
  /** A pool worker's execution target, or a plain conversation's paired device outside a project. */
  device?: SidebarRowDevice
  /** Whether it has schedules, paused ones included. */
  scheduled?: boolean
  /** The name git gives the linked worktree it works in, which a mark at its row's end shows. */
  worktree?: string
  /** Pool membership when this conversation belongs to a project worker pool. */
  pool?: SidebarPoolMember
}

/** The device mark at the end of a project or conversation row. */
export type SidebarRowDevice = SidebarDevice | { kind: 'cloud' }

/** A device as a row's mark shows it: by name, state and mark (`shownMark`), or as one since removed. */
export type SidebarDevice =
  | { kind: 'paired'; name: string; state: DeviceState; downloadPercent?: number | null; mark: DeviceMark | null }
  | { kind: 'removed' }

/** The signed-in account the sidebar's foot shows. */
export interface SidebarAccount {
  /** The account id, which the avatar's tone follows. */
  id: string
  name: string
  email: string
}

/** The server's update at the sidebar's foot: a release offered, or an update that runs. */
export type SidebarUpdate = { state: 'available', version: string } | { state: 'running' }

/** An entry of the sidebar's top group that opens a section of the settings dialog. */
export interface SidebarEntry {
  /** The settings section it opens. */
  section: string
  label: string
  icon: Component
}

/** Reordering stays within a project and pin partition; it never changes execution bindings. */
export interface SidebarReorder {
  kind: 'project' | 'conversation'
  id: string
  beforeId: string | null
}
