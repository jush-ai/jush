<script setup lang="ts">
import { Download } from '@lucide/vue'
import IconButton from '../ui/IconButton.vue'
import Tooltip from '../ui/Tooltip.vue'
import { downloadUrl } from './download'
import { t } from './locales/text'
import type { MediumFile } from './media-viewer'

const props = defineProps<{
  source: { src: string; name: string; file?: never } | { file: MediumFile }
  size?: 'sm' | 'md'
  overContent?: boolean
}>()

function download(): void {
  const { source } = props
  if (source.file)
    downloadUrl(source.file.contents.url(source.file.path, { download: true }))
  else
    downloadUrl(source.src, source.name)
}
</script>

<template>
  <Tooltip :content="t('actions.download')">
    <IconButton
      :icon="Download"
      variant="ghost"
      :size="size"
      :class="overContent ? 'bg-surface-dialog' : undefined"
      :aria-label="t('actions.download')"
      @click.stop="download"
    />
  </Tooltip>
</template>
