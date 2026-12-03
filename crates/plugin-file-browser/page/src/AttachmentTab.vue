<script setup lang="ts">
import { AttachmentView } from '@jush-ai/plugin-sdk'
import type { AttachmentData } from './attachment'

/** An attachment's tab: its stored copy, previewed as the File view previews a file. */
defineProps<{
  conversation: string
  tabId: string
  data: AttachmentData
  shown: boolean
}>()
</script>

<template>
  <AttachmentView :name="data.name" :size="data.size" :url="data.url" />
</template>
