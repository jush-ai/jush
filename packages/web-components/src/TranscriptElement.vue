<script setup lang="ts">
import { computed, ref, useHost, watch } from 'vue'
import type { ConversationHistory } from '@jush-agent/sdk'
import widgetPage from '@jush-agent/plugin-widget'
import AgentMessageList from '@jush-agent/web-ui/agent/AgentMessageList.vue'
import SessionDock from '@jush-agent/web-ui/agent/SessionDock.vue'
import SessionSurface from '@jush-agent/web-ui/agent/SessionSurface.vue'
import { findAgent, provideMessageAgents } from '@jush-agent/web-ui/agent/agent-links'
import { provideOriginRevealer } from '@jush-agent/web-ui/agent/agent-receipts'
import { shownWindow, windowEdges } from '@jush-agent/web-ui/agent/history'
import { provideHistoryReading } from '@jush-agent/web-ui/agent/history-reading'
import { provideLiveCalls } from '@jush-agent/web-ui/agent/live-calls'
import { provideBlobUrl } from '@jush-agent/web-ui/agent/media-source'
import { useCallTerminals } from '@jush-agent/web-ui/agent/terminals'
import { provideBlockReader } from '@jush-agent/web-ui/agent/whole-blocks'
import MediaViewer from '@jush-agent/web-ui/files/MediaViewer.vue'
import { provideMediaViewer } from '@jush-agent/web-ui/files/media-viewer'
import { errorFields } from '@jush-agent/web-ui/infra/errors'
import { pageLog } from '@jush-agent/web-ui/infra/log'
import { loadRegionRenderers } from '@jush-agent/web-ui/infra/region-load'
import { describedAttachment } from '@jush-agent/web-ui/markdown/described-attachment'
import { provideMessageFiles } from '@jush-agent/web-ui/markdown/message-files'
import { providePageHost } from '@jush-agent/web-ui/plugins/page'
import { viewOnlyPageHost } from '@jush-agent/web-ui/plugins/view-only-host'
import type { JushTranscript } from '.'

/**
 * The view of `<jush-transcript>`: what the element was shown, drawn with the
 * web app's own transcript, with nothing that acts on a conversation, and what
 * the program's functions give beside it.
 */
const props = defineProps<{
  history?: Pick<ConversationHistory, 'transcript' | 'block'>
  fileUrl?: (sha256: string, mediaType: string) => string
  widgetUrl?: (id: string) => string
}>()

const host = useHost() as JushTranscript
const { shown: transcript } = host
const { state, subagents, subagent, phase, activity, resuming } = transcript

const shown = computed(() => shownWindow(state.history, null))
const edges = computed(() => windowEdges(state.history, shown.value))
const loaded = computed(() => state.node !== null)
// What the rows need loads in the background once the transcript has shown.
watch(loaded, (now) => {
  if (now) {
    loadRegionRenderers()
  }
}, { immediate: true, flush: 'post' })

const fileUrl = (sha256: string, mediaType: string) => props.fileUrl?.(sha256, mediaType) ?? ''
provideBlobUrl(fileUrl)
// No device stands behind the page: a device's paths and commits stay text.
provideMessageFiles(() => ({
  cwd: '',
  // Without addresses, a reply's line that names an attachment stays its text.
  ...(props.fileUrl && {
    sentFileUrl: fileUrl,
    attachment: (id: string) => {
      const attachment = state.attachments[id]
      return attachment ? { state: 'found', attachment: describedAttachment(attachment, fileUrl) } : { state: 'missing' }
    },
  }),
  replyBlock: (tag, id) => {
    const facts = state.replyBlocks[`${tag}:${id}`]
    return facts === undefined ? { state: 'missing' } : { state: 'found', facts }
  },
}))
providePageHost(viewOnlyPageHost({
  pages: () => props.widgetUrl ? [widgetPage] : [],
  blockDocument: (_plugin, _tag, id) => props.widgetUrl?.(id) ?? 'about:blank',
}))
provideBlockReader(() => {
  const { history } = props
  return history && ((_node, id) => transcript.readBlock(history, id))
})
const commandOf = useCallTerminals(() => state.terminals)
provideLiveCalls((toolUseId) => commandOf(undefined, toolUseId))
provideHistoryReading(() => ({ before: state.readingBefore, after: false }))
const mediaViewer = provideMediaViewer()
// A picture of the agent shown before goes with its transcript.
watch(() => state.node, () => mediaViewer.close())

/** Tells the program that the reader chose the subagent `node`. */
function chooseAgent(node: string): void {
  host.dispatchEvent(new CustomEvent('agent', { detail: { node } }))
}
provideMessageAgents(() => ({
  find: (number) => findAgent(subagents.value, number),
  open: (number) => {
    const agent = subagents.value.find((candidate) => candidate.number === number)
    if (agent) {
      chooseAgent(agent.id)
    }
  },
}))
provideOriginRevealer(({ conversationId, node }) =>
  conversationId === null && node !== null ? () => chooseAgent(node) : undefined)

function readBefore(): void {
  if (props.history) {
    // A page that failed is read again as the reader scrolls back to its edge.
    transcript.readBefore(props.history).catch((error: unknown) => pageLog.warn('transcript_read.failed', errorFields(error)))
  }
}

const surface = ref<InstanceType<typeof SessionSurface>>()
const list = ref<InstanceType<typeof AgentMessageList>>()
</script>

<template>
  <SessionSurface ref="surface">
    <AgentMessageList
      :key="state.node ?? ''"
      ref="list"
      class="h-full"
      :conversation-id="state.node ?? ''"
      :node="subagent"
      :blocks="shown.blocks"
      :window-start="shown.start"
      :at-start="edges.atStart || !history"
      :at-end="edges.atEnd"
      :summaries="state.summaries"
      :activity="activity"
      :queue="subagent === null ? [...state.queue] : []"
      :starting="subagent === null ? state.starting : null"
      :pending-steers="subagent === null ? [...state.pendingSteers] : []"
      :phase="phase"
      :resuming="resuming"
      :failures="state.failures"
      :load="loaded ? 'ready' : 'loading'"
      :bottom-offset="surface?.dockHeight ?? 0"
      :persisted-scroll-state="undefined"
      read-only
      view-only
      @read-before="readBefore"
    />
    <template #dock>
      <SessionDock :show-scroll-to-bottom="!!list && !list.isAtBottom" @scroll-to-bottom="list?.scrollToBottom()" />
    </template>
  </SessionSurface>
  <MediaViewer :viewer="mediaViewer" />
</template>
