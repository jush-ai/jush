<script setup lang="ts">
import { AttachmentView, provideCommentedDocument } from '@jush-agent/plugin-sdk'
import type { AttachmentData } from './attachment'

/**
 * An attachment's tab: its stored copy, previewed as the File view previews a
 * file, a Markdown file's words taking comments.
 */
const props = defineProps<{
  conversation: string
  tabId: string
  data: AttachmentData
  shown: boolean
}>()
provideCommentedDocument(() => ({ kind: 'attachment', id: props.data.id, name: props.data.name }))
</script>

<template>
  <AttachmentView :name="data.name" :size="data.size" :url="data.url" />
</template>
