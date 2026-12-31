<script setup lang="ts">
import ContextUsageIndicator from '@jush-ai/web-ui/agent/ContextUsageIndicator.vue'
import { useGalleryCompaction } from '../fixtures/send-while-running'

const compaction = useGalleryCompaction()
</script>

<template>
  <ContextUsageIndicator v-bind="compaction" />
</template>
