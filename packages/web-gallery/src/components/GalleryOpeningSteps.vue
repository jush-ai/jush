<script setup lang="ts">
import { computed, reactive, shallowRef } from 'vue'
import ChatSession from '@jush-ai/web-ui/agent/ChatSession.vue'
import Button from '@jush-ai/web-ui/ui/Button.vue'
import { EMPTY_TRANSCRIPT, heldTranscript } from '@jush-ai/web-ui/transport/protocol'
import { wholeHistory } from '@jush-ai/web-ui/agent/history'
import type { ChatSessionState } from '@jush-ai/web-ui/agent/types'
import { requestPairsBlocks, shortTranscriptBlocks } from '../fixtures/blocks'
import { gallerySubagents } from '../fixtures/subagents'
import { runningRunCommand } from '../fixtures/terminals'
import { PROJECT_ROOT } from '../fixtures/project'
import { changeCommandKind, productWould } from '../product-would'
import GalleryComposer from './GalleryComposer.vue'

/**
 * A conversation the page opens, step by step, as the product's store sets
 * its state: the reads, then the transcript, which waits for nothing else, then
 * the session with its turn and its running command; the agents join whenever
 * their list arrives. The buttons stand in for the backend's answers.
 */
const session = reactive<ChatSessionState>({
  id: 'opening-steps',
  cwd: PROJECT_ROOT,
  title: 'Fix the login test',
  history: EMPTY_TRANSCRIPT,
  shownAt: null,
  summaries: {},
  queue: [],
  pendingSteers: [], starting: null,
  pendingCalls: [],
  waitingSince: null, requestOutputs: {}, turnSpeed: null,
  phase: 'idle',
  load: 'loading',
  lastError: null,
  pendingAction: null,
  resuming: false,
  failures: {},
  archived: false,
  scroll: null,
  subagents: [],
  terminals: [],
})

// Request 3 is on a page the browser no longer holds. The buttons simulate
// the two outcomes of reading that page.
const requests = requestPairsBlocks(30)
const earlier = shallowRef<((found: boolean) => void) | null>(null)
function reopen(): void {
  const index = 4
  const block = requests[index]!.id
  session.scroll = {
    anchor: { blockId: block, source: { block, index }, anchorIndex: index, offsetPx: 0, scrollTop: 0 },
    heightCache: new Map(),
  }
  session.history = heldTranscript(requests.length, [{ start: 30, blocks: requests.slice(30) }])
  session.load = 'ready'
}
function showAt(node: string | null, block: string | null): void {
  const agent = node === null ? session : session.subagents.find((child) => child.id === node)
  if (agent)
    agent.shownAt = block
}
function readAround(node: string | null, block: string): Promise<void> {
  showAt(node, block)
  if (node !== null)
    return Promise.resolve()
  return new Promise((resolve, reject) => {
    earlier.value = (found) => {
      earlier.value = null
      if (!found) {
        reject(new Error('Could not read the saved page.'))
        return
      }
      session.history = wholeHistory(requests)
      resolve()
    }
  })
}

/** Back to the moment the user opened it: its reads are on their way. */
function startOver(): void {
  earlier.value?.(false)
  Object.assign(session, {
    history: EMPTY_TRANSCRIPT,
    shownAt: null,
    scroll: null,
    phase: 'idle',
    load: 'loading',
    subagents: [],
    terminals: [],
  })
}

/** The first step: the transcript and the draft read, the session opening. */
function readHistory(): void {
  Object.assign(session, {
    history: wholeHistory(shortTranscriptBlocks()),
    load: 'opening',
  })
}

/** The agents' list arrives, at either step: what names them joins the conversation. */
function listAgents(): void {
  session.subagents = gallerySubagents().slice(0, 2)
}

/** The second step: the session's handshake, with its turn and its running command. */
function openSession(): void {
  Object.assign(session, {
    phase: 'running',
    terminals: [runningRunCommand()],
    load: 'ready',
  })
}

const step = computed(() => {
  switch (session.load) {
    case 'loading':
      return { label: 'Read History', next: readHistory }
    case 'opening':
    case 'connecting':
      return { label: 'Open Session', next: openSession }
    default:
      return null
  }
})
</script>

<template>
  <div class="space-y-2">
    <div class="flex h-[26rem] min-w-0 flex-col overflow-hidden rounded-xl border border-line bg-surface-base">
      <ChatSession @show-subagent="() => {}"
        :conversation="session"
        :read-around="readAround"
        @shown="showAt"
        @show-latest="session.shownAt = null"
        @read-before="session.history = wholeHistory(requests)"
        has-provider
        @retry="productWould('Resume the Turn')"
        @retry-load="productWould('Load the Conversation Again')"
        @rename="session.title = $event"
        @save-scroll="(_id, value) => (session.scroll = value)"
        @abort-subagents="productWould('Stop the Agents')"
        @abort-subagent="productWould('Stop the Agent')"
        :set-terminal-service="changeCommandKind"
        @abort-terminal="productWould('Stop the Command')"
        @pin="productWould('Pin the Conversation')"
        @archive="productWould('Archive the Conversation')"
        @delete="productWould('Delete the Conversation')"
        @retry-undelivered="productWould('Send the Message Again')"
        @edit-submission="productWould('Put the Message Back in the Composer')"
        @delete-unsent="productWould('Delete the Message')"
        @recall-queued="productWould('Edit the Queued Message')"
        @send-queued="productWould('Send the Queued Message Now')"
        @recall-steer="productWould('Edit the Steer')"
        @interrupt-pending-steer="productWould('Send the Steer Now')"
        @regenerate="productWould('Regenerate the Answer')"
        @answer-credential-request="productWould('Answer the Credential Request')"
        @reveal="productWould('Show the Message')"
        @read-subagent="productWould('Read the Agent’s Transcript')"
        @compact-subagent="productWould('Compact the Agent’s Context')"
        @refresh-limits="productWould('Read the Usage Limits Again')"
        @open-instruction="productWould('Open the Instructions')"
      >
        <template #place><span class="text-chrome text-fg-muted">Local project</span></template>
        <template #composer>
          <GalleryComposer
            :running="session.phase === 'running'"
            @send="productWould('Send the Message')"
            @stop="session.phase = 'idle'"
          />
        </template>
      </ChatSession>
    </div>
    <div class="flex flex-wrap items-center gap-2">
      <Button v-if="step" size="sm" @click="step.next">{{ step.label }}</Button>
      <Button v-if="session.load === 'loading'" size="sm" variant="ghost" @click="reopen">Reopen at Request 3</Button>
      <template v-if="earlier">
        <Button size="sm" @click="earlier(true)">Load Saved Page</Button>
        <Button size="sm" variant="ghost" @click="earlier(false)">Fail to Load</Button>
      </template>
      <Button v-if="session.load !== 'loading' && session.subagents.length === 0" size="sm" variant="ghost" @click="listAgents">
        List the Agents
      </Button>
      <Button v-if="session.load === 'opening'" size="sm" variant="ghost" @click="session.load = 'connecting'">
        Lose the Connection
      </Button>
      <Button v-if="session.load !== 'loading'" size="sm" variant="ghost" @click="startOver">Start Over</Button>
    </div>
  </div>
</template>
