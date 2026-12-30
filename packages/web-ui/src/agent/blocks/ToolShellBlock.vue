<script setup lang="ts">
import { computed, ref } from 'vue'
import { ICON_PX } from '@jush-ai/web-ui/ui/icon-metrics'
import CodeText from '@jush-ai/web-ui/ui/CodeText.vue'
import AnsiText from './AnsiText.vue'
import ShellEditPills from './ShellEditPills.vue'
import FunctionalBlock from './FunctionalBlock.vue'
import GoneMediaLines from './GoneMediaLines.vue'
import type { ToolCallBlock } from '../block-types'
import { getToolErrorText, shellTerminalOutputChunks, storedShellView } from '../block-helpers'
import { commandStatusLine } from '../command-end'
import ToolCallFace from './ToolCallFace.vue'
import { toolRowIcon } from './tool-row-icon'
import { useShellRow } from '../shell-row'
import { commandKindAction, useTerminalService } from '../live-calls'
import { shellDevice, shellTitle } from '../tool-rendering'
import { useDeviceNames, type DeviceName } from '../device-names'
import { deviceIcon } from '../../targets/icons'
import { splitMedia, toolMedia } from '../tool-media'
import { codeColor, codeRuns } from '../../markdown/highlight'
import { useMarkdownRenderVersion } from '../../markdown/render-version'

const props = defineProps<{
  block: ToolCallBlock
  input: Record<string, unknown>
}>()

const command = computed(() => (props.input['script'] as string) ?? '')
const renderVersion = useMarkdownRenderVersion()
/**
 * The script highlighted as Bash, in the colors all code shows in: its runs
 * once Bash's parser is there, and its text color, hidden while its region
 * waits (`markdown/highlight.ts`), again in each mode.
 */
const commandColors = computed(() => {
  void renderVersion.value
  return { runs: codeRuns(command.value, 'bash'), text: codeColor('bash') }
})
const title = computed(() => shellTitle(props.input))
const deviceNames = useDeviceNames()
/**
 * The device the call named, by the name and glyph the page gives it, on a
 * line of its own over the script: a device's id is no word to read, and a
 * name before the prompt would push the script's lines under it.
 */
const device = computed<DeviceName | null>(() => {
  const named = shellDevice(props.input)
  return named === undefined ? null : (deviceNames()?.(named) ?? { name: named, kind: 'device' })
})
const media = computed(() => splitMedia(toolMedia(props.block.output, title.value)))
// A call whose command ran says how it ended in its tag and above its output,
// so only a call that ran nothing, such as one the input check or the repeat
// guard refused, shows its result's text as the failure.
const errorText = computed(() => (storedShellView(props.block) ? undefined : getToolErrorText(props.block)))
const { started, end, elapsedMs, running } = useShellRow(() => props.block)
/**
 * Above the output: how long it has run, or how it ended and after how long.
 */
const statusLine = computed(() => commandStatusLine(end.value, elapsedMs.value))
const setService = useTerminalService()
const changeKind = computed(() => {
  const live = started.value
  // A provider can reuse a tool-use ID before this call's first frame.
  // Only the block or the command number proves which process we own.
  const stored = storedShellView(props.block)?.commandId
  const owns = stored !== undefined ? stored === live?.id : live?.blockId === props.block.id
  return owns ? commandKindAction(live, setService()) : undefined
})
/** While the call runs, its command's output as it comes. */
const liveOutput = computed(() =>
  props.block.status === 'executing' ? started.value?.output ?? '' : '',
)
// Once the call returned, the view its result stored.
const terminalOutputText = computed(
  () => liveOutput.value
    || shellTerminalOutputChunks(props.block).map((chunk) => chunk.text).join('')
)
// Only the user opens the row, while the call runs as after it returned.
const isOpen = defineModel<boolean>('open', { default: false })

/**
 * How many lines the command shows until a click shows it whole: the template's
 * `line-clamp-2`.
 */
const COMMAND_LINES = 2

const commandText = ref<InstanceType<typeof CodeText>>()
// Whether the command takes more lines than it shows clamped; only then is it a
// toggle.
const commandOverflows = ref(false)
const commandWhole = ref(false)
/** Whether the command shows whole, a click having opened it. */
const commandOpen = computed(() => commandOverflows.value && commandWhole.value)

/**
 * How many characters of a clamped command are laid out word by word: more
 * than its two lines hold at the transcript's widths. The rest follows as one
 * plain run (`CodeText`'s `plainFrom`), so a command of thousands of words is
 * not laid out word by word behind the ellipsis, and still copies whole.
 */
const CLAMPED_WORDS_CHARS = 1000

// Measured each time the command is laid out anew, as its text streams in or
// the width changes. The element's scroll height is the command's full
// height, clamped or not.
function measureCommand(): void {
  const element = commandText.value?.element
  if (!element) {
    commandOverflows.value = false
    return
  }
  const line = Number.parseFloat(getComputedStyle(element).lineHeight) || 0
  commandOverflows.value = element.scrollHeight > COMMAND_LINES * line + 1
}

function toggleCommand(): void {
  if (!commandOverflows.value) {
    return
  }
  // A drag that selected part of the command is a selection, not a click.
  const selection = window.getSelection()
  if (selection && !selection.isCollapsed && commandText.value?.element?.contains(selection.anchorNode)) {
    return
  }
  commandWhole.value = !commandWhole.value
}
</script>

<template>
  <FunctionalBlock
    v-model:open="isOpen"
    :loading="running"
    :error-text="errorText"
    :stick-bottom="block.status === 'executing'"
    :pictures="media.pictures"
    framed
  >
    <template #icon>
      <component :is="toolRowIcon(block.toolName)" :size="ICON_PX.in28" />
    </template>

    <template #default>
      <ToolCallFace :block="block" />
    </template>

    <template #pinned>
      <div v-if="device" class="mb-0.5 flex items-center gap-1 px-3 text-xs leading-5 text-fg-subtle">
        <component :is="deviceIcon(device)" :size="ICON_PX.in24" class="shrink-0" aria-hidden="true" />
        <span class="min-w-0 truncate">{{ device.name }}</span>
      </div>
      <div class="flex px-3 font-mono text-xs leading-5 text-fg-subtle">
        <span class="mr-1 shrink-0 select-none text-fg-faint">$</span><!--
          A command longer than two lines shows two, the second ending in an
          ellipsis; a click shows it whole and another clamps it again. One
          that fits is no control: a click selects it whole for copying.
        --><CodeText
          ref="commandText"
          :text="command"
          :runs="commandColors.runs"
          :plain-from="commandOpen ? undefined : CLAMPED_WORDS_CHARS"
          class="min-w-0"
          :style="{ color: commandColors.text }"
          :class="[
            commandOverflows ? 'select-text' : 'select-all',
            commandOpen ? '' : 'line-clamp-2',
          ]"
          :role="commandOverflows ? 'button' : undefined"
          :tabindex="commandOverflows ? 0 : undefined"
          :aria-expanded="commandOverflows ? commandWhole : undefined"
          @click="toggleCommand"
          @keydown.enter.self.prevent="toggleCommand"
          @keydown.space.self.prevent="toggleCommand"
          @layout="measureCommand"
        />
      </div>
      <!--
        Above the output, which scrolls under it as it follows the newest line.
      -->
      <div v-if="statusLine" class="mt-1 flex items-center justify-between gap-2 px-3 text-xs leading-5 text-fg-subtle">
        <span :class="changeKind ? 'shrink-0' : ''">{{ statusLine }}</span>
        <button
          v-if="changeKind"
          type="button"
          class="min-w-0 truncate rounded-sm text-accent-fill hover:underline"
          :title="changeKind.label"
          @click="changeKind.run"
        >{{ changeKind.label }}</button>
      </div>
    </template>

    <template v-if="terminalOutputText" #body>
      <AnsiText class="px-3" :content="terminalOutputText" />
    </template>
  </FunctionalBlock>
  <GoneMediaLines :lines="media.gone" />
  <ShellEditPills :block="block" />
</template>
