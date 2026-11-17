<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { FileView, parentPath, provideCommentedDocument, treeLayout, usePage, type TabUpdate } from '@jush-agent/plugin-sdk'
import { deviceLineRevealed, type DeviceFileData } from './device-file'

/**
 * A file of another device the conversation reaches, beside that device's
 * tree from the file's folder: a file picked there, or a link in a Markdown
 * preview, replaces it, on the same device. A Markdown file's preview takes
 * comments on its words.
 */
const props = defineProps<{
  conversation: string
  tabId: string
  data: DeviceFileData
  shown: boolean
}>()
const emit = defineEmits<{ update: [data: DeviceFileData, how?: TabUpdate] }>()

const page = usePage()
const source = computed(() => page.files(props.conversation).deviceSource(props.data.device))
provideCommentedDocument(() => ({ kind: 'file', device: props.data.device }))

function open(path: string, line?: number): void {
  emit('update', { device: props.data.device, path, ...(line === undefined ? {} : { line }) })
}

const view = ref<InstanceType<typeof FileView> | null>(null)
// A second link to the line shown: once the view is there, it shows the line again.
watch([() => props.data.reveal, view], ([reveal, shown]) => {
  const line = props.data.line
  if (!reveal || !shown) {
    return
  }
  emit('update', deviceLineRevealed(props.data), { replace: true })
  if (line !== undefined) {
    shown.revealLine(line)
  }
}, { immediate: true, flush: 'post' })
</script>

<template>
  <FileView
    ref="view"
    v-model:tree="treeLayout.open.value"
    v-model:tree-width="treeLayout.width.value"
    :source="source"
    :root="parentPath(data.path)"
    :path="data.path"
    :line="data.line ?? null"
    @open="open"
  />
</template>
