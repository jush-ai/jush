<script setup lang="ts">
import { computed } from 'vue'
import { ICON_PX } from '../../ui/icon-metrics'
import type { ToolCallBlock } from '../block-types'
import { storedShellView } from '../block-helpers'
import { pillAction, useEditSelection, useFilePills, useTranscript } from '../edit-selection'
import { useMessageFiles } from '../../markdown/message-files'
import { callPills, requestPillSelection } from '../../files/request-changes'
import FileChangePills from './FileChangePills.vue'

/**
 * The files a shell call changed, as pills under its row, as the call's view
 * stores them: what it wrote, removed (struck through) and renamed, but for a
 * file outside its agent's working directory. A pill opens its file in the
 * call's request, at the call's first edit of it. A conversation outside a
 * project shows none (`crates/agent-store/src/changes.rs`).
 */
const props = defineProps<{ block: ToolCallBlock }>()
const select = useEditSelection()
const transcript = useTranscript()
const messageFiles = useMessageFiles()
const pillsShown = useFilePills()
const files = computed(() => pillsShown() ? callPills(props.block) : [])
// Scoped to this call's own request so updates to later requests leave this row's pills idle.
const request = computed(() =>
  transcript ? transcript.requests().requestOf.get(props.block.id) ?? null : null,
)

/**
 * What each pill opens, by path; none while the call belongs to no request,
 * for a file it only removed or renamed, or once a later call removed it.
 */
function selection(path: string, root: string | null) {
  const call = storedShellView(props.block)?.commandId
  const req = request.value
  return transcript && call && req
    ? requestPillSelection(transcript.node, req, call, path, root)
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
  if (!req || !transcript)
    return
  const picked = selection(path, transcript.directory(props.block.id))
  if (picked)
    pillAction(select(), req, messageFiles(), picked)?.()
}
</script>

<template>
  <FileChangePills
    v-if="files.length > 0"
    class="py-1"
    :style="{ paddingLeft: `${ICON_PX.in28 + 8}px` }"
    :files="files"
    :selectable="selectable"
    @select="pick"
  />
</template>
