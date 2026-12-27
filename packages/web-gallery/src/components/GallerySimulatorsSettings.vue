<script setup lang="ts">
import simulatorsPage from '@jush-ai/plugin-mobile'
import SimulatorsSettings from '@jush-ai/plugin-mobile/SimulatorsSettings.vue'
import { PageScope, providePageHost } from '@jush-ai/web-ui/plugins/page'
import { galleryPageHost, simulatorsPlugin } from '../fixtures/plugins'

/** The Simulators page over a plugin of its own, whose controls wait for their calls. */
const props = defineProps<{
  /** The devices whose phones cannot be read at first. */
  failing?: readonly string[]
}>()
providePageHost(galleryPageHost({ mobile: simulatorsPlugin({ failing: props.failing }) }))
</script>

<template>
  <PageScope :page="simulatorsPage" :component="SimulatorsSettings" />
</template>
