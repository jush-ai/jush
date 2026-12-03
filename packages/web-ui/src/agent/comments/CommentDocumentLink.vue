<script setup lang="ts">
import { computed } from 'vue'
import type { CommentOn } from '@jush-ai/protocol'
import { baseName } from '@jush-ai/utils'
import FileIcon from '../../files/FileIcon.vue'
import { ICON_PX } from '../../ui/icon-metrics'
import { useMessageFiles } from '../../markdown/message-files'

/**
 * The document a sent message's comments stand on, over the run of them, as a
 * reply links a file: its icon and name, underlined, in a `.markdown-body`. A
 * click opens it in the windows as such a link opens a file, or as an
 * attachment's card opens one; where nothing opens it, its name stays text.
 */
const props = defineProps<{
  on: Exclude<CommentOn, { kind: 'reply' }>
}>()

const files = useMessageFiles()
const name = computed(() => (props.on.kind === 'file' ? baseName(props.on.path) : props.on.name))
/** What the click opens; none where the page opens nothing. */
const open = computed<(() => void) | null>(() => {
  const shown = files()
  const on = props.on
  if (on.kind === 'file') {
    const openFile = shown?.open
    if (!openFile)
      return null
    return () => openFile({ path: on.path, line: null, ...(on.device === shown.device ? {} : { device: on.device }) })
  }
  const lookup = shown?.attachment?.(on.id)
  const openAttachment = shown?.openAttachment
  if (lookup?.state !== 'found' || !openAttachment)
    return null
  return () => openAttachment(on.id, lookup.attachment)
})
const href = computed(() => (props.on.kind === 'file' ? props.on.path : `#${props.on.id}`))
</script>

<template>
  <p data-comment-document>
    <a v-if="open" :href="href" data-file-link class="icon-link" @click.prevent="open()">
      <span class="icon-lead"><span class="message-link-icon" aria-hidden="true"><FileIcon :name="name" :is-directory="false" :size="ICON_PX.in28" /></span>{{ name }}</span>
    </a>
    <span v-else class="icon-lead"><span class="message-link-icon" aria-hidden="true"><FileIcon :name="name" :is-directory="false" :size="ICON_PX.in28" /></span>{{ name }}</span>
  </p>
</template>
