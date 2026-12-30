<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import {
  Button,
  ChangeTree,
  Dialog,
  DiffEditor,
  errorMessage,
  formatMoment,
  RegionStatus,
  TreeFrame,
  TruncatedText,
  useEditor,
  type Action,
  type ChangeTreeFile,
  type Operation,
  type OverlayStore,
} from '@jush-ai/plugin-sdk'
import SkillVersionList from './SkillVersionList.vue'
import { t } from './locales/text'
import type { SkillVersion, SkillVersionFile } from './types'

/**
 * The history of a skill Jush keeps, laid out as the Changes window lays out a
 * branch's commits: the diff of a file, and beside it the files the version
 * changed over the list of versions.
 *
 * - It opens on the newest version and its first file. Another version shows
 *   the file that was shown if it changed that too.
 * - Restore This Version makes an old version's files the next version, which
 *   the list then shows and selects. It keeps its place, disabled, while the
 *   version in use is selected.
 * - A version saved while the dialog is open joins the list, and the
 *   selection stays where it is.
 */
const props = defineProps<{
  isOpen: boolean
  overlayStore: OverlayStore
  /** The skill's name now. */
  name: string
  /** The version in use; a new one reads the history again. */
  version: number
  readHistory: () => Promise<SkillVersion[]>
  readFile: (version: number, path: string) => Promise<SkillVersionFile>
  /** The title of the conversation an agent saved a version in; null once it is gone. */
  conversationTitle: (id: string) => string | null
  onOpenConversation?: (id: string) => void
  onRestore?: Action<[version: number]>
  restoring: Operation
}>()

const emit = defineEmits<{ close: [] }>()

/** What a read came to: on its way, there, or why not. */
type Read<T> = { phase: 'loading' } | { phase: 'ready'; value: T } | { phase: 'failed'; message: string }

const history = shallowRef<Read<SkillVersion[]>>({ phase: 'loading' })
const file = shallowRef<Read<SkillVersionFile>>({ phase: 'loading' })
const number = ref<number | null>(null)
const path = ref<string | null>(null)
const { load: editor, retry: retryEditor } = useEditor()

const versions = computed(() => (history.value.phase === 'ready' ? history.value.value : []))
const selected = computed(() => versions.value.find((version) => version.number === number.value))
const files = computed<ChangeTreeFile[]>(() =>
  (selected.value?.files ?? []).map((changed) => ({
    key: changed.path,
    path: changed.path,
    kind: changed.kind,
    status: { added: 'A', modified: 'M', deleted: 'D' }[changed.kind],
  })),
)

/** A version is being brought back here: the history read next shows it. */
let restored = false
async function restore(): Promise<void> {
  if (number.value === null) {
    return
  }
  restored = true
  await props.onRestore?.(number.value)
}

/** Counts the reads of the history: only the last one's answer shows. */
let histories = 0
/** Reads the history; what it shows stays until the answer comes. */
async function read(): Promise<void> {
  const reading = ++histories
  // The newest stays selected as a newer one comes.
  const followed = restored || number.value === null || number.value === versions.value[0]?.number
  restored = false
  try {
    const value = await props.readHistory()
    if (reading !== histories) {
      return
    }
    history.value = { phase: 'ready', value }
    if (followed || !value.some((version) => version.number === number.value)) {
      number.value = value[0]?.number ?? null
    }
  } catch (error) {
    if (reading === histories) {
      history.value = { phase: 'failed', message: errorMessage(error) }
    }
  }
}

watch(
  () => [props.isOpen, props.version] as const,
  ([open], before) => {
    if (!open) {
      return
    }
    if (!before?.[0]) {
      restored = false
      history.value = { phase: 'loading' }
      number.value = null
      path.value = null
    }
    void read()
  },
  { immediate: true },
)

watch(selected, (version) => {
  if (version && !version.files.some((changed) => changed.path === path.value)) {
    // SKILL.md says what a skill is, so it is what a version shows first.
    const first = version.files.find((changed) => changed.path === 'SKILL.md') ?? version.files[0]
    path.value = first?.path ?? null
  }
})

/** Counts the reads of a file: only the last one's answer shows. */
let reads = 0
async function readFile(): Promise<void> {
  const read = ++reads
  const version = number.value
  const shown = path.value
  file.value = { phase: 'loading' }
  if (version === null || shown === null) {
    return
  }
  let answer: Read<SkillVersionFile>
  try {
    answer = { phase: 'ready', value: await props.readFile(version, shown) }
  } catch (error) {
    answer = { phase: 'failed', message: errorMessage(error) }
  }
  if (read === reads) {
    file.value = answer
  }
}
watch([number, path], () => void readFile())

/** What stands where the diff would. */
const region = computed(() => {
  if (history.value.phase === 'failed') {
    return { status: 'failed' as const, label: t('history.failed'), detail: history.value.message, retry: read }
  }
  if (editor.value.phase === 'failed') {
    return { status: 'failed' as const, label: t('history.fileFailed'), detail: editor.value.message, retry: retryEditor }
  }
  const shown = file.value
  if (shown.phase === 'failed') {
    return { status: 'failed' as const, label: t('history.fileFailed'), detail: shown.message, retry: readFile }
  }
  if (shown.phase === 'ready' && shown.value.kind !== 'text') {
    return { status: 'note' as const, label: t(`history.${shown.value.kind}`), detail: null, retry: undefined }
  }
  if (sameText.value) {
    return { status: 'note' as const, label: t('history.onlyMode'), detail: null, retry: undefined }
  }
  if (selected.value?.files.length === 0) {
    return { status: 'note' as const, label: t('history.noFiles'), detail: null, retry: undefined }
  }
  return { status: 'loading' as const, label: t('history.loading'), detail: null, retry: undefined }
})
/** A modified file's text can be the same on both sides: only whether it may run changed. */
const sameText = computed(() => {
  const changed = selected.value?.files.find((candidate) => candidate.path === path.value)
  const shown = file.value
  return changed?.kind === 'modified' && shown.phase === 'ready' && shown.value.kind === 'text' && shown.value.before === shown.value.after
})
const diff = computed(() =>
  history.value.phase === 'ready' && editor.value.phase === 'ready' && file.value.phase === 'ready' && file.value.value.kind === 'text' && !sameText.value ? file.value.value : null,
)

/** The conversation the version was saved in, while it is there to open. */
const conversation = computed(() => {
  const id = selected.value?.conversation
  const title = id === undefined ? null : props.conversationTitle(id)
  return id !== undefined && title !== null ? { id, title } : null
})
/** Which version is shown, who saved it, when, and in which conversation. */
const about = computed(() => {
  const version = selected.value
  if (!version) {
    return ''
  }
  const said = [t('history.version', { number: version.number }), t(`history.by.${version.by}`), formatMoment(version.savedAt)]
  return [...said, ...(conversation.value ? [conversation.value.title] : [])].join(' · ')
})

const inUse = computed(() => number.value === null || number.value === props.version)
</script>

<template>
  <Dialog
    :is-open="isOpen"
    :overlay-store="overlayStore"
    size="xl"
    :label="t('history.title', { name })"
    :scroll-content="false"
    @close="emit('close')"
  >
    <header class="shrink-0 select-none px-5 pt-5 pr-14">
      <h3 class="truncate text-[15px] font-medium text-fg-emphasis">{{ t('history.title', { name }) }}</h3>
      <!-- One line whatever the version, so choosing another moves nothing. -->
      <p class="mt-0.5 flex h-5 items-center gap-1 text-explanation leading-5 text-fg-muted">
        <template v-if="selected">
          <TruncatedText class="min-w-0" :text="about" />
          <Button v-if="conversation" size="xs" variant="ghost" class="shrink-0" @click="onOpenConversation?.(conversation.id)">
            {{ t('history.openConversation') }}
          </Button>
        </template>
      </p>
    </header>
    <div class="mx-5 mt-4 h-[min(36rem,calc(100dvh-15rem))] min-h-0 overflow-hidden rounded-lg border border-line phone:h-auto phone:flex-1">
      <TreeFrame tree="changes">
        <template #header>
          <TruncatedText class="min-w-0 flex-1 px-1 text-chrome text-fg-body" :text="path ?? ''" />
        </template>
        <template #default="{ overlap }">
          <DiffEditor
            v-if="diff && path"
            :key="`${number}:${path}`"
            :original="diff.before"
            :modified="diff.after"
            :path="path"
          />
          <div v-else class="h-full" :style="{ paddingInlineEnd: `${overlap}px` }">
            <RegionStatus
              class="h-full"
              :status="region.status"
              :label="region.label"
              :loading-label="t('history.loading')"
              :detail="region.detail"
              :on-retry="region.retry"
            />
          </div>
        </template>
        <template #tree>
          <div class="flex h-full min-h-0 flex-col">
            <ChangeTree
              :key="number ?? 0"
              class="min-h-0 flex-1"
              :files="files"
              root="/"
              :root-name="selected ? t('history.version', { number: selected.number }) : name"
              :selected="path"
              :empty-text="selected ? t('history.noFiles') : ''"
              @select="(key) => (path = key)"
            />
            <div class="h-1/2 shrink-0 border-t border-line">
              <SkillVersionList :versions="versions" :selected="number" @select="(chosen) => (number = chosen)" />
            </div>
          </div>
        </template>
      </TreeFrame>
    </div>
    <template #footer>
      <Button
        :disabled="inUse"
        :disabled-reason="t('history.inUse')"
        :operation="restoring"
        @click="restore"
      >
        {{ t('history.restore') }}
      </Button>
    </template>
  </Dialog>
</template>
