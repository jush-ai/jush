<script setup lang="ts">
import { appOverlayStore } from '@jush-agent/web-ui/overlay/appOverlay'
import SettingsCredentials from '@jush-agent/web-ui/settings/SettingsCredentials.vue'
import AsyncRegion from '@jush-agent/web-ui/ui/AsyncRegion.vue'
import { useCredentialSettings } from './credentials'

const credentials = useCredentialSettings()
</script>

<template>
  <AsyncRegion :state="credentials.load">
    <SettingsCredentials
      :credentials="credentials.credentials"
      :overlay-store="appOverlayStore"
      :create-credential="credentials.createCredential"
      :change-credential="credentials.changeCredential"
      :delete-credential="credentials.deleteCredential"
    />
  </AsyncRegion>
</template>
