<script setup lang="ts">
import { computed } from 'vue'
import QRCode from 'qrcode'

/**
 * `text` as a QR code a camera reads from the screen, in a square of 192 px.
 *
 * - The modules stay dark on light whatever the theme: a camera reads an
 *   inverted code poorly.
 * - It draws paths only, never the text, so nothing on the page repeats what
 *   the code holds; the caller names it with `aria-label`.
 */
const props = defineProps<{ text: string }>()

const code = computed(() => {
  const { modules } = QRCode.create(props.text, { errorCorrectionLevel: 'M' })
  let path = ''
  for (let row = 0; row < modules.size; row += 1) {
    for (let column = 0; column < modules.size; column += 1) {
      if (modules.get(row, column)) {
        path += `M${column} ${row}h1v1h-1z`
      }
    }
  }
  return { size: modules.size, path }
})
</script>

<template>
  <div class="flex size-48 items-center justify-center rounded-xl bg-white p-3 text-black" role="img">
    <svg class="size-full" :viewBox="`0 0 ${code.size} ${code.size}`" shape-rendering="crispEdges" aria-hidden="true">
      <path :d="code.path" fill="currentColor" />
    </svg>
  </div>
</template>
