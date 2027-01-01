<script setup lang="ts">
import { computed } from 'vue'
import { AppWindow } from '@lucide/vue'
import type { CommentOn } from '@jush-ai/protocol'
import { baseName } from '@jush-ai/utils'
import FileIcon from '../../files/FileIcon.vue'
import { ICON_PX } from '../../ui/icon-metrics'
import { useMessageFiles } from '../../markdown/message-files'
import { useCommentRevealer } from './comments'

/**
 * The reply block or document a sent message's comments stand on, over the run
 * of them, as a reply links a file: its icon and name, underlined, in a
 * `.markdown-body`; a block a document draws by its title, as a reply block.
 * A click opens a file or attachment in the windows, its block's comments
 * too, or scrolls to a reply block in the transcript; where nothing opens or
 * reveals it, its name stays text.
 */
const props = defineProps<{
  on: Exclude<CommentOn, { kind: 'reply' | 'choices' }>
  /** The first comment's ID in the run, used to reveal a reply block comment. */
  commentId?: string
}>()

const files = useMessageFiles()
const reveal = useCommentRevealer()
const name = computed(() => {
  switch (props.on.kind) {
    case 'file':
      return props.on.block?.title ?? baseName(props.on.path)
    case 'attachment':
      return props.on.block?.title ?? props.on.name
    case 'reply_block':
      return props.on.title
  }
})
/** Whether it names a block, a reply's or a document's, which shows a window's icon. */
const block = computed(() => props.on.kind === 'reply_block' || !!props.on.block)
/** What the click opens or reveals; none where the page cannot act. */
const open = computed<(() => void) | null>(() => {
  const on = props.on
  if (on.kind === 'reply_block') {
    if (!reveal || !props.commentId)
      return null
    const id = props.commentId
    return () => reveal({ id, on })
  }
  const shown = files()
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
      <span class="icon-lead">
        <span class="message-link-icon" aria-hidden="true">
          <AppWindow v-if="block" :size="ICON_PX.in28" />
          <FileIcon v-else :name="name" :is-directory="false" :size="ICON_PX.in28" />
        </span>{{ name }}
      </span>
    </a>
    <span v-else class="icon-lead">
      <span class="message-link-icon" aria-hidden="true">
        <AppWindow v-if="block" :size="ICON_PX.in28" />
        <FileIcon v-else :name="name" :is-directory="false" :size="ICON_PX.in28" />
      </span>{{ name }}
    </span>
  </p>
</template>
