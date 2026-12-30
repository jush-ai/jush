<script setup lang="ts">
import { t } from './locales/text'
import { computed, ref } from 'vue'
import { Ellipsis, GitBranch, History, Library, RefreshCw, Trash2 } from '@lucide/vue'
import type { Action, OverlayStore, PageContext, SettingsRowStatus, TitleText } from '@jush-ai/plugin-sdk'
import { Fold } from '@jush-ai/plugin-sdk'
import { FoldChevron } from '@jush-ai/plugin-sdk'
import { IconButton } from '@jush-ai/plugin-sdk'
import { Switch } from '@jush-ai/plugin-sdk'
import { Tooltip } from '@jush-ai/plugin-sdk'
import { Button } from '@jush-ai/plugin-sdk'
import { ConfirmDialog } from '@jush-ai/plugin-sdk'
import { Dropdown, Menu, MenuDivider, MenuGroup, MenuItem } from '@jush-ai/plugin-sdk'
import { ScrollArea } from '@jush-ai/plugin-sdk'
import { ICON_PX } from '@jush-ai/plugin-sdk'
import AddSkillSourceDialog from './AddSkillSourceDialog.vue'
import FetcherMenu from './FetcherMenu.vue'
import SkillHistoryDialog from './SkillHistoryDialog.vue'
import { SettingsGroup } from '@jush-ai/plugin-sdk'
import { SettingsPage } from '@jush-ai/plugin-sdk'
import { SettingsRow } from '@jush-ai/plugin-sdk'
import type { AddSourceAnswer, SettingsSavedSkill, SettingsSkill, SettingsSkillDevice, SettingsSkillDraft, SettingsSkillSource, SkillVersion, SkillVersionFile } from './types'

/**
 * Skill sources: one git repository is a pack, pinned to a commit, whose state is a status
 * label after its name.
 *
 * - First, the switch of device skills: whether conversations also use the skills in
 *   `~/.agents/skills` of the device they run on, which no page lists, since no page state asks
 *   a device.
 * - Two groups: Global's packs, which every workspace's conversations are offered, and the
 *   packs of the tab's workspace, which only its conversations are. Each group adds a pack
 *   to itself.
 *
 * - The skills Jush keeps in a place are its first pack, there while it holds one: an agent
 *   saves them, so nothing here adds one. A skill's row opens its history, and its menu moves
 *   it to another place or deletes it, which asks first, since no version is left after.
 * - Packs start folded unless `open` names them. Opening a pack of more than six skills
 *   scrolls inside the pack.
 * - Each skill is a row you can turn on, with its own status labels. The SKILL.md files that
 *   are not skills follow, with why.
 * - The pack's switch is on when any skill is on; flipping it sets every skill in the pack.
 * - What fetches a pack, the server or one of the user's devices, is said under its origin when
 *   it is a device, and chosen in the first row of its fold. A device that is offline makes the
 *   pack wait for it; one no longer paired asks for another.
 * - Removing a source asks first, naming its skills, which go with it.
 * - Each control's call is an operation of the page, named by the plugin's method and what it
 *   acts on. The control shows it working whenever it is drawn and takes no input meanwhile.
 */
const SKILL_LIST_CAP = 6
/** What the plugin calls the source of the skills Jush keeps (`crates/plugin-skills/plugin/src/saved.rs`). */
const SAVED = 'jush'

const props = defineProps<{
  /** Whether conversations also use the skills of the device they run on. */
  deviceSkills: boolean
  /** Global's sources and saved skills, which every workspace's conversations are offered. */
  global: { sources: SettingsSkillSource[]; saved: SettingsSavedSkill[] }
  /** The tab's workspace, with its sources and saved skills; none while the tab has no workspace. */
  workspace?: { id: string; name: string; sources: SettingsSkillSource[]; saved: SettingsSavedSkill[] }
  /** The places a saved skill can move to: every workspace, besides Global. */
  workspaces: readonly { id: string; name: string }[]
  overlayStore: OverlayStore
  /** The user's paired devices, which can fetch a pack. */
  devices: readonly SettingsSkillDevice[]
  /** The page's operation of a method on what a key names (`PageContext.operation`). */
  operation: PageContext['operation']
  /**
   * Adds a source to `workspace`, the one whose group's Add Source… opened the dialog, or to
   * Global without one; the dialog stays open until it is added.
   */
  addSource: (draft: SettingsSkillDraft, workspace: string | null) => Promise<AddSourceAnswer>
  /** Every version of a saved skill, newest first. */
  readHistory: (skill: string) => Promise<SkillVersion[]>
  /** A file a version of a saved skill changed. */
  readVersionFile: (skill: string, version: number, path: string) => Promise<SkillVersionFile>
  /** The title of a conversation; null once it is gone. */
  conversationTitle: (id: string) => string | null
  onOpenConversation?: (id: string) => void
  /** Brings a version of a saved skill back as its newest. */
  onRestoreVersion?: Action<[skill: string, version: number]>
  /** Turns saved skills on or off; their switch works until it settles. */
  onSwitchSaved?: Action<[skills: string[], enabled: boolean]>
  /** Moves a saved skill to a workspace, or to Global for null. */
  onMoveSaved?: Action<[skill: string, workspace: string | null]>
  /** Deletes a saved skill with the versions the question counted; Delete in it works until it settles. */
  onDeleteSaved?: Action<[skill: string, versions: number]>
  /** Removes a source; Remove in the question works until it settles. */
  onRemove?: Action<[source: string]>
  /** Fetches a source again; its button works until it settles. */
  onUpdate?: Action<[source: string]>
  /** Turns one skill on or off; its switch works until it settles. */
  onSwitch?: Action<[source: string, skill: string, enabled: boolean]>
  /** Turns every skill of a source on or off; the source's switch works until it settles. */
  onSwitchSource?: Action<[source: string, enabled: boolean]>
  /** Has a device fetch a source, or the server for null; it fetches it again then. */
  onSetFetcher?: Action<[source: string, fetcher: string | null]>
  /** Turns device skills on or off; the switch works until it settles. */
  onSetDeviceSkills?: Action<[enabled: boolean]>
}>()

const addOpen = ref(false)
/** The workspace the open dialog adds to, as it was when its group's Add Source… was pressed; null for Global. */
const addTo = ref<string | null>(null)

function askAdd(workspace: string | null): void {
  addTo.value = workspace
  addOpen.value = true
}

/** Global's group, then the tab's workspace's. */
const groups = computed(() => [
  {
    key: 'global',
    title: t('places.global'),
    description: t('places.globalDescription'),
    sources: props.global.sources,
    saved: props.global.saved,
    workspace: null,
  },
  ...(props.workspace
    ? [{
        key: 'workspace',
        title: props.workspace.name as TitleText,
        description: t('places.workspaceDescription'),
        sources: props.workspace.sources,
        saved: props.workspace.saved,
        workspace: props.workspace.id,
      }]
    : []),
])
/** The packs shown open. */
const openIds = defineModel<string[]>('open', { default: () => [] })

/** The pack's name: its repository, the origin's last part. */
function name(source: SettingsSkillSource): string {
  const path = source.origin.replace(/\/+$/, '').replace(/\.git$/, '')
  return path.slice(path.lastIndexOf('/') + 1) || source.origin
}

/** The source's state: the fetch that runs, its device that is away, the last one's failure, or an update to fetch. */
function sourceStatuses(source: SettingsSkillSource): SettingsRowStatus[] {
  if (source.fetcher.kind === 'removed') {
    return [{ label: t('fetcher.removedLabel'), tone: 'warning', detail: t('fetcher.removedDetail') }]
  }
  if (source.fetcher.kind === 'device' && source.fetcher.restricted) {
    return [{ label: t('fetcher.restrictedLabel'), tone: 'warning', detail: t('fetcher.restrictedDetail', { name: source.fetcher.name }) }]
  }
  // An offline device fetches nothing: what it last answered no longer says what comes next.
  if (source.fetcher.kind === 'device' && !source.fetcher.online) {
    return [{ label: t('fetcher.waiting', { name: source.fetcher.name }) }]
  }
  if (source.fetching) {
    // A source with no commit and no failure has never been fetched: its first fetch adds it.
    return [{ label: !source.commit && !source.failure ? t('sources.adding') : t('sources.updating') }]
  }
  if (source.failure) {
    return [{ label: t('sources.failed'), tone: 'danger', detail: source.failure.message }]
  }
  if (source.updateAvailable) {
    return [{ label: t('sources.updateAvailable'), tone: 'accent' }]
  }
  return []
}

/** The id of the device that fetches the source; null for the server. */
function fetcherId(source: SettingsSkillSource): string | null {
  return source.fetcher.kind === 'server' ? null : source.fetcher.id
}

/** What the origin's line says after it: a device that fetches the source. */
function via(source: SettingsSkillSource): string | undefined {
  return source.fetcher.kind === 'device' ? t('fetcher.via', { name: source.fetcher.name }) : undefined
}

/** What the skill's row says of it beside its switch. */
function skillStatuses(skill: SettingsSkill): SettingsRowStatus[] {
  const statuses: SettingsRowStatus[] = []
  if (skill.warnings.length) {
    statuses.push({ label: t('skill.warning'), tone: 'warning', detail: skill.warnings.join('\n') })
  }
  if (skill.takenBy) {
    statuses.push({
      label: t('skill.nameTaken'),
      detail: skill.takenBy === SAVED
        ? t('skill.nameTakenBySaved', { name: skill.name, place: skill.takenIn ?? '' })
        : t('skill.nameTakenDetail', { name: skill.name, origin: skill.takenBy, place: skill.takenIn ?? '' }),
    })
  }
  if (skill.disableModelInvocation) {
    statuses.push({
      label: t('skill.neverOffered'),
      detail: t('skill.neverOfferedDetail'),
    })
  }
  return statuses
}

function pack(source: { skills: readonly SettingsSkill[] }) {
  const total = source.skills.length
  const on = source.skills.filter((skill) => skill.enabled).length
  return {
    total,
    on,
    checked: on > 0,
    // Mixed: "4/6". All on or all off: nothing beside the switch.
    label: on > 0 && on < total ? `${on}/${total}` : undefined,
  }
}

/** The skill's key among the operations: its source and its name. */
function skillKey(source: SettingsSkillSource, skill: SettingsSkill): string {
  return `${source.id}/${skill.name}`
}

function isOpen(id: string) {
  return openIds.value.includes(id)
}

function toggle(id: string) {
  openIds.value = isOpen(id)
    ? openIds.value.filter((entry) => entry !== id)
    : [...openIds.value, id]
}

/** Every pack folds open: its first row chooses what fetches it. */
function foldable(_source: SettingsSkillSource): boolean {
  return true
}

/** The id of a place's pack of saved skills among the packs shown open. */
function savedPack(group: { key: string }): string {
  return `${SAVED}/${group.key}`
}

/** The saved skill whose history is shown; it stays shown while the dialog closes. */
const historyOf = ref<string | null>(null)
const historyOpen = ref(false)
const everySaved = computed(() => [...props.global.saved, ...(props.workspace?.saved ?? [])])
const history = computed(() => everySaved.value.find((skill) => skill.id === historyOf.value))

function showHistory(skill: SettingsSavedSkill): void {
  historyOf.value = skill.id
  historyOpen.value = true
}

/** The saved skill whose deletion is being asked about, as it is now: a version saved meanwhile is counted. */
const deletingId = ref<string | null>(null)
const deleting = computed(() => everySaved.value.find((skill) => skill.id === deletingId.value))
const deleteOpen = ref(false)

function askDelete(skill: SettingsSavedSkill): void {
  deletingId.value = skill.id
  deleteOpen.value = true
}

/** Delete confirmed: once it is done, the question closes, if it still asks about this skill. */
async function confirmDelete(): Promise<void> {
  const skill = deleting.value
  if (!skill) {
    return
  }
  try {
    await props.onDeleteSaved?.(skill.id, skill.version)
  } finally {
    if (deletingId.value === skill.id) {
      deleteOpen.value = false
    }
  }
}

/** The source whose removal is being asked about; it stays shown while the dialog closes. */
const removing = ref<SettingsSkillSource | null>(null)
const removeOpen = ref(false)
/** At most this many of the source's skills are named in the question; the rest are counted. */
const NAMED_SKILLS = 8

function askRemove(source: SettingsSkillSource): void {
  removing.value = source
  removeOpen.value = true
}

/** The skills that go with the source, as the question names them. */
const removedSkills = computed(() => {
  const names = (removing.value?.skills ?? []).map((skill) => skill.name)
  if (names.length <= NAMED_SKILLS) {
    return names
  }
  return [...names.slice(0, NAMED_SKILLS), t('removeSource.more', { count: names.length - NAMED_SKILLS })]
})

/** Remove confirmed: once it is done, the question closes, if it still asks about this source. */
async function confirmRemove(): Promise<void> {
  const source = removing.value
  if (!source) {
    return
  }
  try {
    await props.onRemove?.(source.id)
  } finally {
    if (removing.value?.id === source.id) {
      removeOpen.value = false
    }
  }
}
</script>

<template>
  <SettingsPage
    :title="t('title')"
    :description="t('description')"
  >
    <SettingsGroup>
      <SettingsRow :label="t('deviceSkills.label')" :description="t('deviceSkills.description')">
        <Switch
          :model-value="deviceSkills"
          size="sm"
          :operation="operation('set_device_skills', 'device_skills')"
          :aria-label="t('deviceSkills.label')"
          @update:model-value="(on) => onSetDeviceSkills?.(on)"
        />
      </SettingsRow>
    </SettingsGroup>
    <SettingsGroup
      v-for="group in groups"
      :key="group.key"
      :title="group.title"
      :description="group.description"
    >
      <template #actions>
        <Button size="sm" @click="askAdd(group.workspace)">{{ t('sources.add') }}</Button>
      </template>
      <div v-if="group.saved.length">
        <SettingsRow
          :label="t('saved.title')"
          :description="t('saved.description')"
          interactive
          :aria-expanded="isOpen(savedPack(group))"
          @click="toggle(savedPack(group))"
        >
          <template #leading>
            <Library :size="ICON_PX.in28" />
          </template>
          <div class="flex items-center gap-2" @click.stop>
            <span class="tabular-nums text-[12px] leading-4 text-fg-subtle" :class="pack({ skills: group.saved }).label ? '' : 'invisible'">{{ pack({ skills: group.saved }).label || '0/0' }}</span>
            <Switch
              :model-value="pack({ skills: group.saved }).checked"
              size="sm"
              :operation="operation('switch_saved', savedPack(group))"
              :aria-label="t('sources.enableAll', { name: t('saved.title') })"
              @update:model-value="(on) => onSwitchSaved?.(group.saved.map((skill) => skill.id), on)"
            />
          </div>
          <FoldChevron :open="isOpen(savedPack(group))" visible class="text-fg-subtle" />
        </SettingsRow>
        <Fold :open="isOpen(savedPack(group))">
          <ScrollArea
            class="skill-list"
            :class="group.saved.length > SKILL_LIST_CAP ? 'skill-list-scroll' : ''"
            viewport-class="skill-list-rows"
          >
            <SettingsRow
              v-for="skill in group.saved"
              :key="skill.id"
              inset
              interactive
              :label="skill.name"
              :muted="!skill.enabled"
              :statuses="skillStatuses(skill)"
              @click="showHistory(skill)"
            >
              <template #description>
                <span class="block truncate">{{ t('history.version', { number: skill.version }) }} · {{ skill.description }}</span>
              </template>
              <div class="flex items-center gap-2" @click.stop>
                <Dropdown :overlay-store="overlayStore">
                  <template #trigger="{ isOpen: shown }">
                    <Tooltip :content="t('saved.more')">
                      <IconButton
                        size="sm"
                        :icon="Ellipsis"
                        variant="ghost"
                        :pressed="shown"
                        :aria-label="t('saved.moreFor', { name: skill.name })"
                      />
                    </Tooltip>
                  </template>
                  <template #content="{ close }">
                    <Menu>
                      <MenuItem :icon="History" :label="t('saved.history')" @select="showHistory(skill); close()" />
                      <MenuGroup :label="t('saved.moveTo')">
                        <MenuItem
                          :label="t('places.global')"
                          choice
                          :is-selected="group.workspace === null"
                          @select="group.workspace !== null && onMoveSaved?.(skill.id, null); close()"
                        />
                        <MenuItem
                          v-for="place in workspaces"
                          :key="place.id"
                          :label="place.name"
                          choice
                          :is-selected="group.workspace === place.id"
                          @select="group.workspace !== place.id && onMoveSaved?.(skill.id, place.id); close()"
                        />
                      </MenuGroup>
                      <MenuDivider />
                      <MenuItem :icon="Trash2" is-danger :label="t('saved.delete')" @select="askDelete(skill); close()" />
                    </Menu>
                  </template>
                </Dropdown>
                <Switch
                  :model-value="skill.enabled"
                  size="sm"
                  :operation="operation('switch_saved', skill.id)"
                  :aria-label="skill.name"
                  @update:model-value="(on) => onSwitchSaved?.([skill.id], on)"
                />
              </div>
            </SettingsRow>
          </ScrollArea>
        </Fold>
      </div>
      <div v-for="source in group.sources" :key="source.id">
        <SettingsRow
          :label="name(source)"
          :interactive="foldable(source)"
          :statuses="sourceStatuses(source)"
          :aria-expanded="foldable(source) ? isOpen(source.id) : undefined"
          @click="toggle(source.id)"
        >
          <template #leading>
            <GitBranch :size="ICON_PX.in28" />
          </template>
          <template #description>
            <span class="block truncate"><span class="font-mono">{{ source.origin }}<template v-if="source.commit"> · {{ source.commit.slice(0, 7) }}</template></span><template v-if="via(source)"> · {{ via(source) }}</template></span>
          </template>
          <div class="flex items-center gap-2" @click.stop>
            <template v-if="pack(source).total">
              <span
                class="inline-grid h-4 grid-cols-1 grid-rows-1 items-center justify-items-end tabular-nums text-[12px] leading-4 text-fg-subtle"
              >
                <span
                  class="invisible col-start-1 row-start-1"
                  aria-hidden="true"
                >00/00</span>
                <span
                  class="col-start-1 row-start-1"
                  :class="pack(source).label ? '' : 'invisible'"
                >{{ pack(source).label || '00/00' }}</span>
              </span>
              <Switch
                :model-value="pack(source).checked"
                size="sm"
                :operation="operation('set_source_enabled', source.id)"
                :aria-label="t('sources.enableAll', { name: name(source) })"
                @update:model-value="(on) => onSwitchSource?.(source.id, on)"
              />
            </template>
            <Tooltip :content="t('sources.update')">
              <IconButton
                size="sm"
                :icon="RefreshCw"
                spin-on-click
                :spinning="source.fetching"
                :disabled="source.fetching || (source.fetcher.kind === 'device' && (!source.fetcher.online || source.fetcher.restricted)) || source.fetcher.kind === 'removed'"
                :operation="operation('update_source', source.id)"
                :aria-label="t('sources.update')"
                @click="onUpdate?.(source.id)"
              />
            </Tooltip>
            <Tooltip :content="t('sources.remove')">
              <IconButton
                size="sm"
                :icon="Trash2"
                variant="danger"
                :aria-label="t('sources.remove')"
                :operation="operation('remove_source', source.id)"
                @click="askRemove(source)"
              />
            </Tooltip>
          </div>
          <FoldChevron
            :open="isOpen(source.id)"
            :visible="foldable(source)"
            class="text-fg-subtle"
          />
        </SettingsRow>
        <Fold :open="isOpen(source.id) && foldable(source)">
          <ScrollArea
            v-if="foldable(source)"
            class="skill-list"
            :class="source.skills.length + source.skipped.length + 1 > SKILL_LIST_CAP ? 'skill-list-scroll' : ''"
            viewport-class="skill-list-rows"
          >
            <SettingsRow inset :label="t('fetcher.label')" :description="t('fetcher.hint')">
              <FetcherMenu
                :overlay-store="overlayStore"
                :devices="devices"
                :fetcher="fetcherId(source)"
                :disabled="source.fetching"
                @choose="(chosen) => chosen !== fetcherId(source) && onSetFetcher?.(source.id, chosen)"
              />
            </SettingsRow>
            <SettingsRow
              v-for="skill in source.skills"
              :key="skill.name"
              inset
              :label="skill.name"
              :muted="!skill.enabled"
              :statuses="skillStatuses(skill)"
            >
              <template #description>
                <span class="block truncate">{{ skill.description }}</span>
              </template>
              <Switch
                :model-value="skill.enabled"
                size="sm"
                :operation="operation('set_enabled', skillKey(source, skill))"
                :aria-label="skill.name"
                @update:model-value="(on) => onSwitch?.(source.id, skill.name, on)"
              />
            </SettingsRow>
            <SettingsRow
              v-for="skipped in source.skipped"
              :key="skipped.path"
              inset
              muted
              :label="skipped.path"
            >
              <template #description>
                <span class="block truncate">{{ t('skill.notASkill', { reason: skipped.reason }) }}</span>
              </template>
            </SettingsRow>
          </ScrollArea>
        </Fold>
      </div>
      <div
        v-if="group.sources.length === 0 && group.saved.length === 0"
        class="select-none px-4 py-6 text-center text-[13px] text-fg-subtle"
      >
        {{ t('sources.none') }}
      </div>
    </SettingsGroup>
    <SkillHistoryDialog
      v-if="history"
      :key="history.id"
      :is-open="historyOpen"
      :overlay-store="overlayStore"
      :name="history.name"
      :version="history.version"
      :read-history="() => readHistory(history!.id)"
      :read-file="(version, path) => readVersionFile(history!.id, version, path)"
      :conversation-title="conversationTitle"
      :restoring="operation('restore_version', history.id)"
      @open-conversation="(id) => onOpenConversation?.(id)"
      @restore="(version) => onRestoreVersion?.(history!.id, version)"
      @close="historyOpen = false"
    />
    <ConfirmDialog
      v-if="deleting"
      :is-open="deleteOpen"
      :overlay-store="overlayStore"
      :title="t('deleteSaved.title', { name: deleting.name })"
      :action="t('deleteSaved.action')"
      :operation="operation('delete_saved', deleting.id)"
      @confirm="confirmDelete"
      @close="deleteOpen = false"
    >
      <p>{{ t('deleteSaved.body', { count: deleting.version }, deleting.version) }}</p>
    </ConfirmDialog>
    <AddSkillSourceDialog
      :is-open="addOpen"
      :overlay-store="overlayStore"
      :devices="devices"
      :add-source="(draft) => addSource(draft, addTo)"
      @close="addOpen = false"
    />
    <ConfirmDialog
      :is-open="removeOpen"
      :overlay-store="overlayStore"
      :title="t('removeSource.title', { name: removing ? name(removing) : '' })"
      :action="t('sources.remove')"
      :goes="removedSkills"
      :operation="removing ? operation('remove_source', removing.id) : undefined"
      @close="removeOpen = false"
      @confirm="confirmRemove"
    >
      <p>
        {{ removing?.skills.length
          ? t('removeSource.withSkills')
          : t('removeSource.empty') }}
      </p>
    </ConfirmDialog>
  </SettingsPage>
</template>

<style scoped>
.skill-list {
  border-top: 1px solid var(--line-subtle);
}

.skill-list-rows > :where(:not(:first-child)) {
  border-top: 1px solid var(--line-subtle);
}

/* Six inset rows (label + one-line description). More than six scrolls inside the pack. */
.skill-list-scroll {
  max-height: calc(6 * 3.125rem);
}

.skill-list-scroll :deep(.skill-list-rows) {
  overscroll-behavior: contain;
}
</style>
