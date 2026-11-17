<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import type { ToolCallBlock } from '@jush-agent/web-ui/agent/block-types'
import AgentMessageList from '@jush-agent/web-ui/agent/AgentMessageList.vue'
import type { SessionLoad } from '@jush-agent/web-ui/agent/session-status'
import Button from '@jush-agent/web-ui/ui/Button.vue'
import { shellTool } from '../fixtures/blocks'

function check(number: number): ToolCallBlock {
  const id = `check-${number}`
  return {
    ...shellTool,
    id,
    run: id,
    toolUseId: id,
    input: JSON.stringify({ script: `cat log-${number}.txt`, description: `Read station log ${number}` }),
    view: shellTool.view?.kind === 'shell' ? {
      ...shellTool.view,
      commandId: String(number),
      chunks: [{ stream: 'stdout', text: 'All instruments online.' }],
    } : null,
  }
}

const earlier = [check(1), check(2)]
const history = [check(3), check(4), check(5)]
const showEarlier = ref(false)
const latest = ref(history)
const blocks = computed(() => showEarlier.value ? [...earlier, ...latest.value] : latest.value)
const load = ref<SessionLoad>('ready')

async function restore(): Promise<void> {
  load.value = 'loading'
  showEarlier.value = false
  latest.value = []
  await nextTick()
  latest.value = history
  load.value = 'ready'
}

const next = computed(() => earlier.length + latest.value.length + 1)
function append(): void {
  latest.value = [...latest.value, check(next.value)]
}

// The first of three parallel calls finishes after the other two.
const running = computed(() => latest.value.some((call) => call.status === 'executing'))
function parallel(): void {
  const first = running.value ? next.value - 3 : next.value
  const checks = [check(first), check(first + 1), check(first + 2)]
  for (const call of checks)
    call.run = checks[0]!.id
  if (running.value) {
    latest.value = [...latest.value.slice(0, -3), ...checks]
  } else {
    checks[0]!.status = 'executing'
    checks[0]!.endedAt = null
    latest.value = [...latest.value, ...checks]
  }
}
</script>

<template>
  <div class="flex flex-wrap gap-2 pb-3">
    <Button size="sm" @click="restore">Restore History</Button>
    <Button size="sm" @click="showEarlier = !showEarlier">
      {{ showEarlier ? 'Drop Earlier Page' : 'Load Earlier Page' }}
    </Button>
    <Button size="sm" :disabled="running" @click="append">Append Live Block</Button>
    <Button size="sm" @click="parallel">{{ running ? 'Finish First Call' : 'Start Parallel Calls' }}</Button>
  </div>
  <div class="gallery-frame h-[16rem] bg-surface">
    <AgentMessageList
      conversation-id="entrance-demo"
      :blocks="blocks"
      :load="load"
      :pending-steers="[]"
      :queue="[]"
      phase="idle"
      :bottom-offset="0"
      :persisted-scroll-state="undefined"
      read-only
    />
  </div>
</template>
