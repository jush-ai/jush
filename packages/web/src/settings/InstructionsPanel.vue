<script setup lang="ts">
import { storeToRefs } from 'pinia'
import SettingsInstructions from '@jush-agent/web-ui/settings/SettingsInstructions.vue'
import AsyncRegion from '@jush-agent/web-ui/ui/AsyncRegion.vue'
import { useInstructionSettings } from './instructions'

const instructions = useInstructionSettings()
const { text } = storeToRefs(instructions)
</script>

<template>
  <AsyncRegion :state="text === null ? 'loading' : 'ready'">
    <SettingsInstructions v-if="text !== null" :text="text" :save="instructions.save" />
  </AsyncRegion>
</template>
