<script setup lang="ts">
import AssistantTextBlock from '@jush-agent/web-ui/agent/blocks/AssistantTextBlock.vue'
import UserBlock from '@jush-agent/web-ui/agent/blocks/UserBlock.vue'
import { provideMessageFiles } from '@jush-agent/web-ui/markdown/message-files'
import type { ConversationFiles } from '@jush-agent/web-ui/markdown/types'
import type { CodeFile, ReplyPicture, UserContentBlock } from '@jush-agent/protocol'

/**
 * A message whose files open in the frame's windows: a reply naming files
 * or a message the user sent with attachments.
 */
const props = defineProps<{
  /** The gallery project, with its attachments. */
  files: ConversationFiles
  cwd: string
  content: string | UserContentBlock[]
  /** The files its inline code names, as the backend keeps them with the reply. */
  codeFiles?: readonly CodeFile[]
  /** The pictures of the device it shows, with their copies, as the backend keeps them with the reply. */
  pictures?: readonly ReplyPicture[]
}>()

provideMessageFiles(() => ({ ...props.files, cwd: props.cwd }))

const createdAt = new Date(Date.now() - 60_000).toISOString()
</script>

<template>
  <div v-if="typeof content !== 'string'" class="gallery-frame gallery-user-frame bg-surface">
    <UserBlock :content="content" />
  </div>
  <div v-else class="gallery-frame bg-surface py-3">
    <AssistantTextBlock :content="content" :code-files="codeFiles" :pictures="pictures" :created-at="createdAt" />
  </div>
</template>
