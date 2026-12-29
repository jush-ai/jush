<script setup lang="ts">
import { reactive } from 'vue'
import simulatorsPage, { type MobileSettings } from '@jush-agent/plugin-mobile'
import SimulatorsSettings from '@jush-agent/plugin-mobile/SimulatorsSettings.vue'
import { PageScope, providePageHost } from '@jush-agent/web-ui/plugins/page'
import { galleryPageHost, simulatorsPlugin } from '../fixtures/plugins'

/** The Simulators page over a plugin of its own, whose controls wait for their calls. */
const props = defineProps<{
  humanInput?: boolean
  /** The devices whose phones cannot be read at first. */
  failing?: readonly string[]
}>()
const state = reactive<MobileSettings>({ humanInput: props.humanInput })
providePageHost(galleryPageHost({ mobile: simulatorsPlugin(state, { failing: props.failing }) }))
</script>

<template>
  <PageScope :page="simulatorsPage" :component="SimulatorsSettings" />
</template>
