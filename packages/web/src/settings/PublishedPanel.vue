<script setup lang="ts">
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'
import SettingsPublished from '@jush-ai/web-ui/settings/SettingsPublished.vue'
import { useProduct } from '../state/product'
import { usePublishedSettings } from './published'

const product = useProduct()
const settings = usePublishedSettings()
</script>

<template>
  <SettingsPublished
    :publications="settings.publications"
    :load="product.listLoad('publications')"
    :overlay-store="appOverlayStore"
    :read-versions="settings.readVersions"
    :on-restore="settings.restore"
    :on-reset="settings.reset"
    :on-remove="settings.remove"
    @retry="product.retryList('publications')"
  />
</template>
