<script setup lang="ts">
import { ref, watch } from 'vue'
import { coded } from '@jush-agent/web-ui/infra/errors'
import { appOverlayStore } from '@jush-agent/web-ui/overlay/appOverlay'
import SettingsProxies from '@jush-agent/web-ui/settings/SettingsProxies.vue'
import type { SettingsProxy, SettingsProxyPatch, SettingsProxyTested } from '@jush-agent/web-ui/settings/types'
import { simulatedRequestId } from '../fixtures/request-failures'
import { slow } from '../fixtures/slow'

/** Which moment of Settings › Proxies the specimen starts at. */
export type ProxiesMoment = 'proxies' | 'unavailable' | 'none'

/**
 * Settings › Proxies with a stand-in server, which takes and refuses what the
 * real one does: a server that is no host name or address, a sing-box
 * outbound that is no JSON object or lacks its server, a name another proxy
 * has, and the removal of a proxy accounts connect through. A SOCKS5 proxy
 * is complete with its server and port, a sing-box one with its outbound.
 * Test answers the address the internet saw, or, while the server can't
 * connect through proxies, says why.
 */
const props = withDefaults(defineProps<{ moment?: ProxiesMoment }>(), { moment: 'proxies' })

/** Why the stand-in can't connect through proxies, in the server's words. */
const UNAVAILABLE = 'the machine manager has no sing-box'

/** The address each proxy's test comes out at. */
const ADDRESSES: Record<string, string> = { tokyo: '203.0.113.7', frankfurt: '203.0.113.42' }

function proxies(): SettingsProxy[] {
  return [
    { id: 'tokyo', name: 'Tokyo', kind: 'socks5', server: 'proxy.example.com', port: 1080, user: 'alex', hasPassword: true, outbound: null, complete: true, accounts: 2 },
    { id: 'frankfurt', name: 'Frankfurt', kind: 'sing_box', server: null, port: null, user: null, hasPassword: false, outbound: 'vless example.com:443', complete: true, accounts: 1 },
    { id: 'proxy', name: 'Proxy', kind: 'socks5', server: null, port: null, user: null, hasPassword: false, outbound: null, complete: false, accounts: 0 },
  ]
}

const list = ref<SettingsProxy[]>([])
const unavailable = ref<string | null>(null)

watch(
  () => props.moment,
  (moment) => {
    list.value = moment === 'none' ? [] : proxies()
    unavailable.value = moment === 'unavailable' ? UNAVAILABLE : null
  },
  { immediate: true },
)

/** A refusal of the server's, in its own words, as the product's client gives it. */
function refused(code: string, message: string): Error {
  return Object.assign(coded(new Error(message), code), { requestId: simulatedRequestId(message) })
}

function completed(proxy: SettingsProxy): SettingsProxy {
  return {
    ...proxy,
    complete: proxy.kind === 'socks5' ? proxy.server !== null && proxy.port !== null : proxy.outbound !== null,
  }
}

/** As the server names a new proxy: Proxy, then Proxy 2, Proxy 3. */
function freeName(): string {
  const taken = new Set(list.value.map((proxy) => proxy.name.toLowerCase()))
  let name = 'Proxy'
  for (let number = 2; taken.has(name.toLowerCase()); number += 1) {
    name = `Proxy ${number}`
  }
  return name
}

async function createProxy(): Promise<string> {
  await slow(400)
  const id = `proxy-${Date.now()}`
  list.value = [...list.value, { id, name: freeName(), kind: 'socks5', server: null, port: null, user: null, hasPassword: false, outbound: null, complete: false, accounts: 0 }]
  return id
}

/** What a sing-box outbound connects to, as the server says it, or why it refuses it. */
function outboundSummary(text: string): string {
  let outbound: unknown
  try {
    outbound = JSON.parse(text)
  } catch (error) {
    throw refused('invalid_body', `The outbound isn’t one JSON object: ${error instanceof Error ? error.message : String(error)}`)
  }
  if (typeof outbound !== 'object' || outbound === null || Array.isArray(outbound)) {
    throw refused('invalid_body', 'The outbound isn’t one JSON object')
  }
  const { type, server, server_port: port } = outbound as Record<string, unknown>
  if (typeof type !== 'string' || typeof server !== 'string' || typeof port !== 'number') {
    throw refused('invalid_body', 'The outbound needs its type, server and server_port')
  }
  return `${type} ${server}:${port}`
}

async function changeProxy(id: string, patch: SettingsProxyPatch): Promise<void> {
  await slow(300)
  const proxy = list.value.find((candidate) => candidate.id === id)
  if (!proxy) {
    throw refused('proxy_not_found', 'The proxy doesn’t exist')
  }
  if (patch.name !== undefined && list.value.some((other) => other.id !== id && other.name.toLowerCase() === patch.name!.toLowerCase())) {
    throw refused('proxy_name_taken', `Another proxy is named ${patch.name}`)
  }
  if (patch.server && !/^[a-z0-9.-]+$/i.test(patch.server)) {
    throw refused('invalid_body', `${patch.server} is no host name or address`)
  }
  const { password, outbound, ...fields } = patch
  const next: SettingsProxy = { ...proxy, ...fields }
  if (password !== undefined) {
    next.hasPassword = password !== null
  }
  // As the server keeps the outbound and answers only what it connects to.
  if (outbound !== undefined) {
    next.outbound = outbound === null ? null : outboundSummary(outbound)
  }
  list.value = list.value.map((candidate) => (candidate.id === id ? completed(next) : candidate))
}

async function testProxy(id: string): Promise<SettingsProxyTested> {
  await slow(1200)
  if (unavailable.value) {
    throw refused('cloud_unavailable', `This server can’t connect through proxies: ${unavailable.value}`)
  }
  return { address: ADDRESSES[id] ?? '203.0.113.90', ms: 180 + Math.round(Math.random() * 200) }
}

async function removeProxy(id: string): Promise<void> {
  await slow(400)
  const accounts = list.value.find((proxy) => proxy.id === id)?.accounts ?? 0
  if (accounts === 1) {
    throw refused('proxy_in_use', '1 account connects through this proxy. Choose another for it first.')
  }
  if (accounts > 1) {
    throw refused('proxy_in_use', `${accounts} accounts connect through this proxy. Choose another for them first.`)
  }
  list.value = list.value.filter((proxy) => proxy.id !== id)
}
</script>

<template>
  <SettingsProxies
    :proxies="list"
    :unavailable="unavailable"
    :overlay-store="appOverlayStore"
    :create-proxy="createProxy"
    :change-proxy="changeProxy"
    :test-proxy="testProxy"
    :remove-proxy="removeProxy"
  />
</template>
