<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { Layers } from '@lucide/vue'
import { ICON_PX } from '@jush-agent/web-ui/ui/icon-metrics'
import Fold from '@jush-agent/web-ui/ui/Fold.vue'
import { CHROME_ENTER_MS, chromeEntrance } from '@jush-agent/web-ui/ui/chrome-enter'
import FunctionalBlock from './FunctionalBlock.vue'
import StepRow from './StepRow.vue'
import CommandTimeTag from './CommandTimeTag.vue'
import FileChangePills from './FileChangePills.vue'
import GoneMediaLines from './GoneMediaLines.vue'
import { useLiveCalls } from '../live-calls'
import { runLabel, stepKey, stepsRunning, type WorkGroupBlock } from '../work-groups'
import { pillAction, useEditSelection, useFilePills, useTranscript } from '../edit-selection'
import { useMessageFiles } from '../../markdown/message-files'
import type { ChangedFile } from '@jush-agent/protocol'
import { requestPillSelection, runFiles, runPills } from '../../files/request-changes'
import { foldedMedia, splitMedia } from '../tool-media'

/**
 * The steps of a run the agent no longer waits for, as one row; a step it
 * waits for is a row of its own under it.
 *
 * - A lone step is that step's own row, which opens to the step.
 * - More steps read what they did, and open to every step, each as its own
 *   row. While commands of it still run after their calls returned, as one the
 *   agent left running, the row says how many, shimmers and wears the time of
 *   the one that has run longest; otherwise it is done, no shimmer.
 * - A step that joins never changes whether the row is open. One that joins
 *   while it is open enters as a row joining the transcript does, and a lone
 *   step's row that a step joins turns into the stack, open if the reader
 *   opened the step.
 * - Folded, the row wears the pictures its steps returned, and the files they
 *   changed show under it. Open, each step has its own.
 */
const props = defineProps<{ group: WorkGroupBlock }>()
/** The row is open: the transcript's (`useOpenRuns`). */
const isOpen = defineModel<boolean>('open', { default: false })

const lone = computed(() => (props.group.steps.length === 1 ? props.group.steps[0]! : null))
/** What the run did and the time its steps took. */
const liveCalls = useLiveCalls()
const label = computed(() => runLabel(props.group, liveCalls))
const calls = computed(() => props.group.steps.filter((step) => step.type === 'tool_call'))
// A command whose stop waits for its runner says Stopping on its own row, with
// no time, so the run's time tag leaves it out.
const timed = computed(() => calls.value.filter((call) => !liveCalls(call.toolUseId)?.stopping))
const loading = computed(() => {
  const { running, stopping } = stepsRunning(props.group, liveCalls)
  return running + stopping > 0
})
const select = useEditSelection()
const transcript = useTranscript()
const messageFiles = useMessageFiles()
const pillsShown = useFilePills()
// Folded, each file the run changed shows once, newest first, with its lines
// from before the run to after its latest call, as that call stored them. A
// file whose ends were not kept is named alone. A conversation outside a
// project shows none.
const changed = computed(() => runFiles(calls.value))
const changedByPath = computed(() => {
  const byPath = new Map<string, ChangedFile>()
  for (const file of changed.value) {
    if (!byPath.has(file.path))
      byPath.set(file.path, file)
  }
  return byPath
})
const files = computed(() => pillsShown() ? runPills(calls.value) : [])
const media = computed(() => splitMedia(foldedMedia(props.group.steps)))
// Scoped to this run's own request so updates to later requests leave this row's pills idle.
const request = computed(() => {
  const call = calls.value.at(-1)
  return transcript && call ? transcript.requests().requestOf.get(call.id) ?? null : null
})

// A step enters once, as it joins, the way a row joining the transcript does:
// one that joins while the row is open slides in. Opening the row shows the
// steps that were there, still.
const entering = ref(new Set<string>())
const timers = new Set<ReturnType<typeof setTimeout>>()
const keys = computed(() => props.group.steps.map(stepKey))
watch(keys, (now, before) => {
  const joined = now.filter((key) => !before.includes(key))
  if (joined.length === 0)
    return
  entering.value = new Set([...entering.value, ...joined])
  const timer = setTimeout(() => {
    timers.delete(timer)
    entering.value = new Set([...entering.value].filter((key) => !joined.includes(key)))
  }, CHROME_ENTER_MS)
  timers.add(timer)
})
onBeforeUnmount(() => {
  for (const timer of timers)
    clearTimeout(timer)
  timers.clear()
})

/**
 * A summed pill opens its file at the first of the run's calls that
 * changed it, under the name the file has in the request now.
 */
function selection(path: string, root: string | null) {
  const first = changedByPath.value.get(path)?.edits[0]
  const req = request.value
  return transcript && first && req
    ? requestPillSelection(transcript.node, req, first.call, first.path, root)
    : null
}
/** Whether a pill opens anything; avoids reading per-block working directories during render. */
function selectable(path: string): boolean {
  const req = request.value
  if (!req)
    return false
  const picked = selection(path, null)
  return picked !== null && pillAction(select(), req, messageFiles(), picked) !== null
}
function pick(path: string): void {
  const req = request.value
  const call = calls.value.at(-1)
  if (!req || !call || !transcript)
    return
  const picked = selection(path, transcript.directory(call.id))
  if (picked)
    pillAction(select(), req, messageFiles(), picked)?.()
}
</script>

<template>
  <!-- A lone step is its own row, in the list's column already. -->
  <div v-if="lone" class="[--agent-pad-x:0px]">
    <StepRow v-model:open="isOpen" :step="lone" />
  </div>
  <template v-else>
    <FunctionalBlock
      v-model:open="isOpen"
      expandable
      flow
      :loading="loading"
      :pictures="isOpen ? undefined : media.pictures"
    >
      <template #icon>
        <Layers :size="ICON_PX.in28" />
      </template>
      <span class="min-w-0 truncate">{{ label }}</span>
      <CommandTimeTag :calls="timed" />
      <template #body>
        <div class="[--agent-pad-x:0px]">
          <!--
            Open, each step's row is named, so a block brought into view inside
            the run marks its own row; the row stands in the column already, and
            its icon gives the mark room at its start.
          -->
          <div
            v-for="(step, index) in group.steps"
            :key="stepKey(step)"
            class="[--found-inset-x:0px]"
            :data-step-id="isOpen ? step.id : undefined"
            v-bind="chromeEntrance(entering.has(stepKey(step)))"
          >
            <StepRow :step="step" />
          </div>
        </div>
      </template>
    </FunctionalBlock>
    <!--
      The lines of gone media fold away as the row opens to show each under its
      own call, so none shows twice.
    -->
    <Fold :open="!isOpen && media.gone.length > 0">
      <GoneMediaLines :lines="media.gone" />
    </Fold>
    <!--
      The summed pills fold in as the first file changes, and away as the row
      opens to show each call's own.
    -->
    <Fold :open="!isOpen && files.length > 0">
      <FileChangePills
        v-if="files.length > 0"
        class="py-1"
        :style="{ paddingLeft: `${ICON_PX.in28 + 8}px` }"
        :files="files"
        :selectable="selectable"
        @select="pick"
      />
    </Fold>
  </template>
</template>
