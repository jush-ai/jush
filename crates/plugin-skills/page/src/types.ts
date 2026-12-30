import type { DeviceMark, DeviceState } from '@jush-ai/plugin-sdk'

/** One skill of a source, as the Skills page shows it. */
export interface SettingsSkill {
  name: string
  description: string
  /** What its SKILL.md breaks of the format; it loads all the same. */
  warnings: string[]
  /** Off keeps the files but hides them from the agent. */
  enabled: boolean
  /** The skill is never offered to the agent, even on. */
  disableModelInvocation: boolean
  /** While off, the origin of the source whose skill that is on has its name. */
  takenBy?: string
  /** The place of that source: Global or its workspace, by name. */
  takenIn?: string
}

/** A skill Jush keeps. */
export interface SettingsSavedSkill extends SettingsSkill {
  id: string
  /** The version in use, which is also how many there are. */
  version: number
  savedAt: string
}

/** A version of a saved skill, as its history shows it. */
export interface SkillVersion {
  number: number
  savedAt: string
  /** Who saved it: the user, or an agent. */
  by: 'user' | 'agent'
  /** The conversation the agent saved it in. */
  conversation?: string
  /** What it changed, in its author's words, or what it brought back. */
  note: string
  files: { path: string; kind: 'added' | 'modified' | 'deleted' }[]
}

/** The two sides of a file a version changed, or why they are not shown. */
export type SkillVersionFile =
  | { kind: 'text'; before: string; after: string }
  | { kind: 'binary' }
  | { kind: 'too_large' }

/** A SKILL.md of a source that is not a skill, and why. */
export interface SettingsSkippedSkill {
  path: string
  reason: string
}

/** A paired device that can fetch a source, drawn as every device is: by its mark and state. */
export interface SettingsSkillDevice {
  id: string
  name: string
  state: DeviceState
  mark: DeviceMark | null
  downloadPercent: number | null
  /** Restricted devices cannot fetch skills and are omitted from the fetcher menu. */
  restricted?: boolean
}

/** What fetches a source: the server, or a paired device; a device no longer paired is `removed`. */
export type SettingsSkillFetcher =
  | { kind: 'server' }
  | { kind: 'device'; id: string; name: string; online: boolean; restricted?: boolean }
  | { kind: 'removed'; id: string }

/** A git repository the user added, pinned to one commit. */
export interface SettingsSkillSource {
  id: string
  origin: string
  fetcher: SettingsSkillFetcher
  /** The pinned commit; none until a fetch succeeded. */
  commit?: string
  fetching: boolean
  /** The last fetch's failure, shown until a fetch succeeds. */
  failure?: { at: string; message: string }
  /** The repository's default branch points to another commit than the pinned one. */
  updateAvailable: boolean
  skills: SettingsSkill[]
  skipped: SettingsSkippedSkill[]
}

export interface SettingsSkillDraft {
  origin: string
  /** The device that fetches it; null for the server. */
  fetcher: string | null
}

/**
 * How adding a source ended, as one of:
 *
 * - Added, which closes the dialog.
 * - Refused for its input, which the dialog says under the field, keeping what
 *   was typed.
 * - Failed for another reason, which the host has already reported.
 */
export type AddSourceAnswer =
  | { kind: 'added' }
  | { kind: 'refused'; message: string }
  | { kind: 'failed' }
