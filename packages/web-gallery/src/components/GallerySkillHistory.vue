<script setup lang="ts">
import { computed, reactive } from 'vue'
import SkillHistoryDialog from '@jush-ai/plugin-skills/SkillHistoryDialog.vue'
import { savedHistorySchema, versionFileSchema, type VersionState } from '@jush-ai/plugin-skills'
import type { SkillVersion, SkillVersionFile } from '@jush-ai/plugin-skills/types'
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'
import { skillsPlugin } from '../fixtures/plugins'
import { skillsShowcase } from '../fixtures/settings'
import { productWould } from '../product-would'

/**
 * The history of the showcase's label-printer, over a skills plugin of its own:
 * restoring a version adds one, as the backend's plugin would.
 */
defineProps<{ isOpen: boolean }>()
const emit = defineEmits<{ close: [] }>()

const state = reactive(skillsShowcase())
const plugin = skillsPlugin(state)
const skill = computed(() => state.saved[0]!)

function shown(version: VersionState): SkillVersion {
  return {
    number: version.number,
    savedAt: version.savedAt,
    by: version.by.kind,
    ...(version.by.kind === 'agent' ? { conversation: version.by.conversation } : {}),
    note: version.restores == null ? version.note : `Restored version ${version.restores}`,
    files: version.changes.map((change) => ({ path: change.path, kind: change.kind === 'removed' ? ('deleted' as const) : change.kind })),
  }
}

async function readHistory(): Promise<SkillVersion[]> {
  return savedHistorySchema.parse(await plugin.call('saved_history', { skill: skill.value.id }, null)).versions.map(shown)
}

async function readFile(number: number, path: string): Promise<SkillVersionFile> {
  return versionFileSchema.parse(await plugin.call('version_file', { skill: skill.value.id, number, path }, null))
}

async function restore(number: number): Promise<void> {
  await plugin.call('restore_version', { skill: skill.value.id, number }, null)
}
</script>

<template>
  <SkillHistoryDialog
    :is-open="isOpen"
    :overlay-store="appOverlayStore"
    :name="skill.name"
    :version="skill.version"
    :read-history="readHistory"
    :read-file="readFile"
    :conversation-title="(id) => (id === 'labels' ? 'Print shelf labels' : null)"
    :restoring="{ action: 'restore_version', target: `gallery/${skill.id}` }"
    @open-conversation="productWould('Open the Conversation')"
    @restore="restore"
    @close="emit('close')"
  />
</template>
