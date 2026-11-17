<script setup lang="ts">
import { computed } from 'vue'
import type { Block } from '@jush-agent/protocol'
import { provideTranscript } from '@jush-agent/web-ui/agent/edit-selection'
import { useMediaAddress } from '@jush-agent/web-ui/agent/media-source'
import { transcriptPictures } from '@jush-agent/web-ui/agent/transcript-pictures'
import { useMessageFiles } from '@jush-agent/web-ui/markdown/message-files'
import { storedRequests } from '@jush-agent/web-ui/files/request-changes'
import { useGalleryTranscripts } from '../fixtures/transcripts'

/**
 * A block shown on its own, standing in the request `blocks` make, as a
 * message list would place it: its file pills open the request's changes
 * in the gallery's windows.
 */
const props = defineProps<{ blocks: Block[] }>()
const requests = computed(() => storedRequests(props.blocks))
const files = useMessageFiles()
const address = useMediaAddress()
provideTranscript({
  node: null,
  liveStart: () => props.blocks[0]?.id ?? null,
  requests: () => requests.value,
  directory: () => null,
  pictures: () => transcriptPictures(props.blocks, { node: null, files, address }),
})
useGalleryTranscripts(() => ({ blocks: props.blocks, subagents: [] }))
</script>

<template>
  <slot />
</template>
