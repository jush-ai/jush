<script setup lang="ts">
import { t } from './locales/text'
import { computed, ref } from 'vue'
import { z } from 'zod'
import SettingsSkills from './SettingsSkills.vue'
import type { AddSourceAnswer, SettingsSavedSkill, SettingsSkill, SettingsSkillDevice, SettingsSkillDraft, SettingsSkillFetcher, SettingsSkillSource, SkillVersion, SkillVersionFile } from './types'
import { formatBytes, PluginCallError, usePage, type HeadlineText } from '@jush-ai/plugin-sdk'
import {
  addedSourceSchema,
  savedHistorySchema,
  skillsStateSchema,
  versionFileSchema,
  type DeleteSaved,
  type MoveSaved,
  type RestoreVersion,
  type SavedCall,
  type SavedSkillState,
  type SkillState,
  type SwitchSaved,
  type VersionState,
  type AddSource,
  type SourceState,
  type SetEnabled,
  type SetSourceEnabled,
  type SetFetcher,
  type SetDeviceSkills,
  type Failure,
  type SourceCall,
  type Skipped,
} from './generated/plugin'

/**
 * The skills plugin's settings section: its Skills page over the plugin's
 * state and methods, showing Global's sources and saved skills and those of the
 * tab's workspace; another workspace's stay out of sight. Every change comes back
 * with the state the plugin sends to each of the user's pages, an update the
 * backend found included (`crates/plugin-skills/plugin/src/heads.rs`):
 * opening it checks nothing.
 */
const props = defineProps<{
  /** The sources shown open at first. */
  open?: readonly string[]
}>()

const page = usePage()
const plugin = page.plugin
const state = plugin.state(skillsStateSchema)

/**
 * Why the last fetch failed, in the page's words: one of Jush's finds, or
 * git's or the system's own words, as they came.
 */
function fetchFailure(failure: Failure): string {
  const problem = failure.problem
  switch (problem?.code) {
    case 'no_commit':
    case 'no_skill':
      return t(`problems.fetch.${problem.code}`)
    case 'failed':
    case undefined:
      return failure.message
  }
}

/** Why a SKILL.md is not a skill, in the page's words; its English for one recorded before codes were. */
function skipReason(skipped: Skipped): string {
  const problem = skipped.problem
  if (!problem) {
    return skipped.reason
  }
  return problem.code === 'too_large'
    ? t('problems.skip.too_large', { limit: formatBytes(problem.limitBytes) })
    : t(`problems.skip.${problem.code}`)
}

/** A place's name: Global, or its workspace's in the page's language. */
function placeName(workspace: string | null | undefined): string {
  if (!workspace) {
    return t('places.global')
  }
  return page.workspaces.list().find((each) => each.id === workspace)?.name ?? ''
}

const devices = computed<SettingsSkillDevice[]>(() => [...page.devices.list()])

/** What fetches `source`, as the page shows it. */
function fetcherOf(source: SourceState): SettingsSkillFetcher {
  if (!source.fetcher) {
    return { kind: 'server' }
  }
  const device = devices.value.find((each) => each.id === source.fetcher)
  return device
    ? { kind: 'device', id: device.id, name: device.name, online: device.state === 'online', restricted: Boolean(device.restricted) }
    : { kind: 'removed', id: source.fetcher }
}

/** `skill` with the place of the skill that holds its name in the page's words. */
function shownSkill<Skill extends SkillState>(skill: Skill): Skill & SettingsSkill {
  return {
    ...skill,
    takenBy: skill.takenBy ?? undefined,
    takenIn: skill.takenBy ? placeName(skill.takenIn) : undefined,
  }
}

/** The saved skills of `workspace`, or Global's for null. */
function savedIn(workspace: string | null): SettingsSavedSkill[] {
  return (state.value?.saved ?? [])
    .filter((skill: SavedSkillState) => (skill.workspace ?? null) === workspace)
    .map(shownSkill)
}

/** A version of a saved skill as the page shows it: who saved it, and what it changed or brought back. */
function shownVersion(version: VersionState): SkillVersion {
  return {
    number: version.number,
    savedAt: version.savedAt,
    by: version.by.kind,
    ...(version.by.kind === 'agent' ? { conversation: version.by.conversation } : {}),
    note: version.restores == null ? version.note : t('history.restored', { number: version.restores }),
    files: version.changes.map((change) => ({
      path: change.path,
      kind: change.kind === 'removed' ? ('deleted' as const) : change.kind,
    })),
  }
}

async function readHistory(skill: string): Promise<SkillVersion[]> {
  const params: SavedCall = { skill }
  return (await plugin.call('saved_history', params, savedHistorySchema)).versions.map(shownVersion)
}

function readVersionFile(skill: string, number: number, path: string): Promise<SkillVersionFile> {
  return plugin.call('version_file', { skill, number, path }, versionFileSchema)
}

function shown(source: SourceState): SettingsSkillSource {
  return {
    id: source.id,
    origin: source.origin,
    fetcher: fetcherOf(source),
    commit: source.commit ?? undefined,
    fetching: source.fetching,
    failure: source.failure ? { at: source.failure.at, message: fetchFailure(source.failure) } : undefined,
    updateAvailable: source.updateAvailable,
    skills: source.skills.map(shownSkill),
    skipped: source.skipped.map((skipped) => ({ path: skipped.path, reason: skipReason(skipped) })),
  }
}

const all = computed(() => state.value?.sources ?? [])
const global = computed(() => ({
  sources: all.value.filter((source) => !source.workspace).map(shown),
  saved: savedIn(null),
}))
const workspace = computed(() => {
  const current = page.workspaces.current()
  return current
    ? { id: current, name: placeName(current), sources: all.value.filter((source) => source.workspace === current).map(shown), saved: savedIn(current) }
    : undefined
})

const openIds = ref<string[]>([...(props.open ?? [])])

/**
 * Calls `method`, which answers nothing; a refusal says why in a toast. Its
 * control's operation (`page.operation`) runs until the call is answered.
 */
function change(
  method: string,
  params: SourceCall | SetEnabled | SetSourceEnabled | SetFetcher | SetDeviceSkills | DeleteSaved | RestoreVersion | SwitchSaved | MoveSaved,
  couldNot: HeadlineText,
): Promise<void> {
  return plugin.call(method, params, z.null()).then(
    () => {},
    (error: unknown) => page.errors.report(couldNot, error),
  )
}

/**
 * A repository as the user may spell it, `owner/repo` or an https URL, in the
 * one form the plugin keys sources by (`crates/plugin-skills/plugin/src/origin.rs`):
 * the URL with its host in lowercase, without a trailing slash or `.git`.
 */
function repository(origin: string): string {
  const text = origin.trim()
  const url = text.startsWith('https://') ? text : `https://github.com/${text}`
  const rest = url.slice('https://'.length)
  const slash = rest.indexOf('/')
  const host = (slash < 0 ? rest : rest.slice(0, slash)).toLowerCase()
  const path = (slash < 0 ? '' : rest.slice(slash + 1)).replace(/\/+$/, '').replace(/\.git$/, '')
  return `https://${host}/${path}`
}

/** Why `origin` is added already, naming the place of the source the page lists for it. */
function exists(draft: SettingsSkillDraft): string {
  const origin = draft.origin.trim()
  const listed = all.value.find((source) => repository(source.origin) === repository(origin))
  return listed
    ? t('refusals.source_exists_in', { origin, place: placeName(listed.workspace) })
    : t('refusals.source_exists', { origin })
}

/** The name of the device `draft` chose to fetch it. */
function chosenName(draft: SettingsSkillDraft): string {
  return devices.value.find((device) => device.id === draft.fetcher)?.name ?? ''
}

/**
 * The refusals that are about what the dialog holds, which it says under its
 * fields, in the page's words.
 */
const ORIGIN_REFUSALS = new Map<string, (draft: SettingsSkillDraft) => string>([
  ['invalid_origin', () => t('refusals.invalid_origin')],
  ['source_exists', exists],
  ['workspace_not_found', () => t('refusals.workspace_not_found')],
  ['ssh_needs_device', () => t('refusals.ssh_needs_device')],
  ['fetcher_offline', (draft) => t('refusals.fetcher_offline', { name: chosenName(draft) })],
  ['fetcher_not_found', () => t('refusals.fetcher_not_found')],
  ['restricted_device', (draft) => t('refusals.restricted_device', { name: chosenName(draft) })],
])

async function add(draft: SettingsSkillDraft, workspace: string | null): Promise<AddSourceAnswer> {
  const params: AddSource = { origin: draft.origin }
  if (workspace) {
    params.workspace = workspace
  }
  if (draft.fetcher) {
    params.fetcher = draft.fetcher
  }
  try {
    await plugin.call('add_source', params, addedSourceSchema)
    return { kind: 'added' }
  } catch (error) {
    const refusal = error instanceof PluginCallError ? ORIGIN_REFUSALS.get(error.reason) : undefined
    if (refusal) {
      return { kind: 'refused', message: refusal(draft) }
    }
    page.errors.report(t('failures.add'), error)
    return { kind: 'failed' }
  }
}
</script>

<template>
  <SettingsSkills
    v-model:open="openIds"
    :device-skills="state?.deviceSkills ?? false"
    :global="global"
    :workspace="workspace"
    :workspaces="page.workspaces.list()"
    :devices="devices"
    :operation="page.operation"
    :overlay-store="page.overlays"
    :add-source="add"
    :read-history="readHistory"
    :read-version-file="readVersionFile"
    :conversation-title="page.conversations.title"
    @open-conversation="(id) => page.conversations.open(id)"
    @restore-version="(skill, number) => change('restore_version', { skill, number }, t('failures.restoreVersion'))"
    @switch-saved="(skills, enabled) => change('switch_saved', { skills, enabled }, skills.length === 1 ? t('failures.switchSkill') : t('failures.switchSkills'))"
    @move-saved="(skill, workspace) => change('move_saved', workspace ? { skill, workspace } : { skill }, t('failures.moveSaved'))"
    @delete-saved="(skill, versions) => change('delete_saved', { skill, versions }, t('failures.deleteSaved'))"
    @update="(source) => change('update_source', { source }, t('failures.update'))"
    @remove="(source) => change('remove_source', { source }, t('failures.remove'))"
    @switch="(source, skill, enabled) => change('set_enabled', { source, skill, enabled }, t('failures.switchSkill'))"
    @switch-source="(source, enabled) => change('set_source_enabled', { source, enabled }, t('failures.switchSkills'))"
    @set-fetcher="(source, fetcher) => change('set_fetcher', fetcher ? { source, fetcher } : { source }, t('failures.setFetcher'))"
    @set-device-skills="(enabled) => change('set_device_skills', { enabled }, t('failures.setDeviceSkills'))"
  />
</template>
