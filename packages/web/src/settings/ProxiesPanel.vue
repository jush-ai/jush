<script setup lang="ts">
import { t } from './locales/text'
import { onMounted, ref } from 'vue'
import { appOverlayStore } from '@jush-agent/web-ui/overlay/appOverlay'
import { errorCode, errorMessage, reportError, shownError } from '@jush-agent/web-ui/infra/errors'
import { showToast } from '@jush-agent/web-ui/infra/toast'
import SettingsProxies from '@jush-agent/web-ui/settings/SettingsProxies.vue'
import type { SettingsProxy, SettingsProxyPatch, SettingsProxyTested } from '@jush-agent/web-ui/settings/types'
import AsyncRegion from '@jush-agent/web-ui/ui/AsyncRegion.vue'
import { apiRequest, jsonBody, readResponse } from '../api/client'
import {
  proxiesSchema,
  proxyAnswerSchema,
  proxyTestedSchema,
  type ProxyDto,
  type ProxyPatch,
} from '@jush-agent/protocol'

/**
 * Settings › Proxies for the product: the master's and admins'. Nothing
 * announces a proxy's change, so the list is read when the page opens and
 * again after each change the page makes, which also brings how many
 * accounts connect through each; meanwhile the page shows what each answer
 * says.
 */
const proxies = ref<SettingsProxy[]>([])
const unavailable = ref<string | null>(null)
const load = ref<'loading' | 'ready' | 'failed'>('loading')
const loadDetail = ref<string | null>(null)

/** A proxy as the page shows it. */
function shown(proxy: ProxyDto): SettingsProxy {
  return {
    id: proxy.id,
    name: proxy.name,
    kind: proxy.kind,
    server: proxy.server,
    port: proxy.port,
    user: proxy.user,
    hasPassword: proxy.hasPassword,
    outbound: proxy.outbound,
    complete: proxy.complete,
    accounts: proxy.accounts,
  }
}

/** How many answers of changes the list has taken: a read that began before one would undo it, so it is dropped. */
let changes = 0

async function read(): Promise<void> {
  const at = changes
  const listed = await readResponse(await apiRequest('/proxies'), proxiesSchema)
  if (at !== changes) {
    return
  }
  proxies.value = listed.proxies.map(shown)
  unavailable.value = listed.unavailable
}

async function open(): Promise<void> {
  load.value = 'loading'
  try {
    await read()
    load.value = 'ready'
  } catch (error) {
    loadDetail.value = shownError(error).message
    load.value = 'failed'
    reportError(t('proxies.loadFailed'), error, { site: 'proxies.loadFailed' })
  }
}

onMounted(open)

/** Reads the list again after a change; the change's own answer already shows, so a failure here only reaches the log. */
function refresh(): void {
  read().catch((error: unknown) => reportError(t('proxies.loadFailed'), error, { site: 'proxies.refreshFailed' }))
}

/** `proxy` in its place in the list, or added to it. */
function put(proxy: SettingsProxy): void {
  changes++
  proxies.value = proxies.value.some((candidate) => candidate.id === proxy.id)
    ? proxies.value.map((candidate) => (candidate.id === proxy.id ? proxy : candidate))
    : [...proxies.value, proxy]
}

async function createProxy(): Promise<string> {
  const response = await apiRequest('/proxies', { method: 'POST' })
  const created = shown((await readResponse(response, proxyAnswerSchema)).proxy)
  put(created)
  refresh()
  return created.id
}

async function changeProxy(id: string, patch: SettingsProxyPatch): Promise<void> {
  try {
    const response = await apiRequest(`/proxies/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      ...jsonBody(patch satisfies ProxyPatch),
    })
    put(shown((await readResponse(response, proxyAnswerSchema)).proxy))
  } catch (error) {
    // A change saved while a machine didn't stop is saved: the editor takes
    // the list as it now is, and a toast says what didn't stop.
    if (errorCode(error) !== 'machine_not_stopped') {
      throw error
    }
    showToast({ title: t('proxies.saved'), message: () => errorMessage(error), tone: 'neutral' })
  }
  refresh()
}

async function testProxy(id: string): Promise<SettingsProxyTested> {
  const response = await apiRequest(`/proxies/${encodeURIComponent(id)}/test`, { method: 'POST' })
  return readResponse(response, proxyTestedSchema)
}

async function removeProxy(id: string): Promise<void> {
  await apiRequest(`/proxies/${encodeURIComponent(id)}`, { method: 'DELETE' })
  changes++
  proxies.value = proxies.value.filter((proxy) => proxy.id !== id)
  refresh()
}
</script>

<template>
  <AsyncRegion :state="load" :label="t('proxies.loading')" :error="t('proxies.loadFailed')" :detail="loadDetail" :on-retry="open">
    <SettingsProxies
      :proxies="proxies"
      :unavailable="unavailable"
      :overlay-store="appOverlayStore"
      :create-proxy="createProxy"
      :change-proxy="changeProxy"
      :test-proxy="testProxy"
      :remove-proxy="removeProxy"
    />
  </AsyncRegion>
</template>
