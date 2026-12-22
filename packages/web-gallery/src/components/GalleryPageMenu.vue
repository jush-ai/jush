<script setup lang="ts">
import { AppWindow } from '@lucide/vue'
import { appOverlayStore } from '@jush-agent/web-ui/overlay/appOverlay'
import { allowOperations, type PageOperation } from '@jush-agent/web-ui/agent/page-operations'
import Dropdown from '@jush-agent/web-ui/ui/Dropdown.vue'
import IconButton from '@jush-agent/web-ui/ui/IconButton.vue'
import Menu from '@jush-agent/web-ui/ui/Menu.vue'
import MenuDivider from '@jush-agent/web-ui/ui/MenuDivider.vue'
import MenuItem from '@jush-agent/web-ui/ui/MenuItem.vue'
import { galleryPage, type GalleryPage } from '../gallery-page'
import { t } from '../locales/text'

const OPERATIONS: Record<GalleryPage, readonly PageOperation[] | null> = {
  webApp: null,
  programNone: [],
  programSome: ['send', 'stop', 'files'],
}

function choose(chosen: GalleryPage, close: () => void): void {
  galleryPage.value = chosen
  allowOperations(OPERATIONS[chosen])
  close()
}
</script>

<template>
  <Dropdown :overlay-store="appOverlayStore">
    <template #trigger="{ isOpen }">
      <IconButton :icon="AppWindow" variant="ghost" :pressed="isOpen" :aria-label="t('chrome.page')" />
    </template>
    <template #content="{ close }">
      <Menu>
        <MenuItem :label="t('chrome.webApp')" choice :is-selected="galleryPage === 'webApp'" @select="choose('webApp', close)" />
        <MenuDivider />
        <MenuItem :label="t('chrome.programNone')" choice :is-selected="galleryPage === 'programNone'" @select="choose('programNone', close)" />
        <MenuItem :label="t('chrome.programSome')" choice :is-selected="galleryPage === 'programSome'" @select="choose('programSome', close)" />
      </Menu>
    </template>
  </Dropdown>
</template>
