<script setup lang="ts">
import { t as uiText } from '../locales/text'
import { t } from './locales/text'
import { computed, nextTick, ref, watch } from 'vue'
import { Network, Plus, TriangleAlert } from '@lucide/vue'
import { errorCode, errorMessage, reportError } from '../infra/errors'
import { showToast } from '../infra/toast'
import type { OverlayStore } from '../overlay/overlayStore'
import Button from '../ui/Button.vue'
import CommitTextInput from '../ui/CommitTextInput.vue'
import ConfirmDialog from '../ui/ConfirmDialog.vue'
import IconButton from '../ui/IconButton.vue'
import InlineError from '../ui/InlineError.vue'
import Segmented, { type SegmentedOption } from '../ui/Segmented.vue'
import Tag from '../ui/Tag.vue'
import TextArea from '../ui/TextArea.vue'
import Tooltip from '../ui/Tooltip.vue'
import TruncatedText from '../ui/TruncatedText.vue'
import { ICON_PX } from '../ui/icon-metrics'
import type { SentenceText } from '../ui/ui-text'
import SettingsGroup from './SettingsGroup.vue'
import SettingsListItem from './SettingsListItem.vue'
import SettingsPage from './SettingsPage.vue'
import SettingsRow from './SettingsRow.vue'
import SettingsSplit from './SettingsSplit.vue'
import {
  PROXY_KINDS,
  type SettingsProxy,
  type SettingsProxyKind,
  type SettingsProxyPatch,
  type SettingsProxyTested,
} from './types'

/**
 * Settings › Proxies, the master's and admins': the server's proxies, which
 * subscription accounts on machines of their own connect through
 * (`crates/backend-http/src/proxies.rs`), in a rail beside the one selected,
 * which is edited in place.
 *
 * ```
 * 2 PROXIES          +   Tokyo
 * ▌Tokyo                 Name      [Tokyo              ]
 *  SOCKS5 · 2 accounts   Type      [SOCKS5 | sing-box  ]
 *  Proxy •               Server    [proxy.example.com  ]
 *  SOCKS5                Port      [1080               ]
 *                        Used by 2 accounts   Test  Remove…
 * ```
 *
 * - Add Proxy creates one at once, named Proxy and incomplete, and selects
 *   it. An incomplete proxy wears the yellow dot until its kind's settings are
 *   all there, and accounts are offered only complete ones.
 * - Every field saves as it is left. The password and the outbound never come
 *   back: the password field shows dots while one is stored, and Outbound
 *   says what the stored one connects to; typing replaces either.
 * - When the server can't connect through proxies, the page says why under
 *   its title.
 */
const props = defineProps<{
  proxies: readonly SettingsProxy[]
  /** Why the server can't connect through proxies, in its words; null when it can. */
  unavailable: string | null
  overlayStore: OverlayStore
  /** Adds a proxy with no settings and answers its id. */
  createProxy: () => Promise<string>
  /** Changes a proxy; a refusal is thrown. */
  changeProxy: (id: string, patch: SettingsProxyPatch) => Promise<void>
  /** Connects through the proxy and answers the address the internet saw; a failure is thrown. */
  testProxy: (id: string) => Promise<SettingsProxyTested>
  /** Removes a proxy; a refusal, as of one accounts still connect through, is thrown. */
  removeProxy: (id: string) => Promise<void>
}>()

const selectedId = ref<string | null>(props.proxies[0]?.id ?? null)
/** A narrow page shows the detail in the rail's place once an entry opens it. */
const open = ref(false)
const selected = computed(() => props.proxies.find((proxy) => proxy.id === selectedId.value) ?? null)

// The first proxy is selected while none is, as after the selected one goes.
watch(
  () => props.proxies.map((proxy) => proxy.id),
  (ids) => {
    if (selectedId.value === null || !ids.includes(selectedId.value)) {
      selectedId.value = ids[0] ?? null
    }
  },
)

function select(id: string): void {
  selectedId.value = id
  open.value = true
}

const KIND_OPTIONS = computed<readonly SegmentedOption<SettingsProxyKind>[]>(() =>
  PROXY_KINDS.map((kind) => ({ value: kind, label: t(`proxies.kinds.${kind}`) })),
)

/** An entry's second line: its kind, and how many accounts connect through it. */
function subtitle(proxy: SettingsProxy): string {
  return t('proxies.listDetail', { kind: t(`proxies.kinds.${proxy.kind}`), count: proxy.accounts }, proxy.accounts)
}

const creating = ref(false)

async function create(): Promise<void> {
  creating.value = true
  try {
    const id = await props.createProxy()
    select(id)
    await nextTick()
    document.querySelector(`[data-proxy="${CSS.escape(id)}"]`)?.scrollIntoView({ block: 'nearest' })
  } catch (error) {
    reportError(t('proxies.addFailed'), error, { site: 'proxies.addFailed', userVisible: true })
  } finally {
    creating.value = false
  }
}

/**
 * The server's own words for a value it could not take, which name what of
 * it, such as the outbound's fault; the catalogue's for any other refusal.
 */
function serverWords(error: unknown): SentenceText {
  const code = errorCode(error)
  return (code === 'invalid_body' || code === 'cloud_unavailable') && error instanceof Error
    ? error.message
    : errorMessage(error)
}

/** Saves a change and answers why it was refused, or null once saved. */
async function change(proxy: SettingsProxy, patch: SettingsProxyPatch): Promise<SentenceText | null> {
  try {
    await props.changeProxy(proxy.id, patch)
    return null
  } catch (error) {
    return serverWords(error)
  }
}

/** A change no field shows the refusal of, such as Type: its failure is a toast. */
async function changeOrReport(proxy: SettingsProxy, patch: SettingsProxyPatch): Promise<void> {
  try {
    await props.changeProxy(proxy.id, patch)
  } catch (error) {
    reportError(t('proxies.saveFailed'), error, { site: 'proxies.saveFailed', userVisible: true, message: serverWords(error) })
  }
}

/** Each field's problem, by `proxyId/field`, while the field keeps the refused value. */
const problems = ref<Record<string, SentenceText | undefined>>({})

/** Whether a field Test connects with shows a value the proxy didn't take, so a test would try the saved one instead. */
function connectionRefused(proxy: SettingsProxy): boolean {
  return ['server', 'port', 'user', 'password', 'outbound'].some((field) => problems.value[`${proxy.id}/${field}`] !== undefined)
}

function nameProblem(value: string): SentenceText | null {
  return value.trim() ? null : t('proxies.nameMissing')
}

function portProblem(value: string): SentenceText | null {
  const text = value.trim()
  if (text === '') {
    return null
  }
  const port = Number(text)
  return /^\d+$/.test(text) && port >= 1 && port <= 65535 ? null : t('proxies.portProblem')
}

/** A field's text as the patch sends it: empty clears it. */
function cleared(value: string): string | null {
  return value.trim() === '' ? null : value.trim()
}

/** The outbound typed into each proxy's field and not yet saved, by proxy. */
const outbounds = ref<Record<string, string>>({})

/** Saves the outbound typed once the field is left; an empty field keeps the one stored. */
async function saveOutbound(proxy: SettingsProxy): Promise<void> {
  const typed = outbounds.value[proxy.id] ?? ''
  if (typed.trim() === '') {
    problems.value[`${proxy.id}/outbound`] = undefined
    return
  }
  const refusal = await change(proxy, { outbound: typed })
  problems.value[`${proxy.id}/outbound`] = refusal ?? undefined
  if (refusal === null && outbounds.value[proxy.id] === typed) {
    delete outbounds.value[proxy.id]
  }
}

/** Testing, as an operation: Test shows it while it runs. */
function testing(proxy: SettingsProxy) {
  return { action: 'test', target: `proxy:${proxy.id}` }
}

async function test(proxy: SettingsProxy): Promise<void> {
  try {
    const tested = await props.testProxy(proxy.id)
    showToast({
      title: t('proxies.works', { name: proxy.name }),
      message: t('proxies.address', { address: tested.address }),
      tone: 'success',
    })
  } catch (error) {
    reportError(t('proxies.testFailed'), error, { site: 'proxies.testFailed', userVisible: true, message: serverWords(error) })
  }
}

/** The proxy Remove… asks about, while it asks. */
const removing = ref<SettingsProxy | null>(null)
const removeOpen = ref(false)

function askRemove(proxy: SettingsProxy): void {
  removing.value = proxy
  removeOpen.value = true
}

const removal = computed(() => ({ action: 'remove', target: `proxy:${removing.value?.id ?? ''}` }))

async function remove(): Promise<void> {
  const proxy = removing.value
  if (!proxy) {
    return
  }
  try {
    await props.removeProxy(proxy.id)
  } catch (error) {
    // Accounts that still connect through it, or a sign-in that does: the server says which.
    reportError(t('proxies.removeFailed'), error, { site: 'proxies.removeFailed', userVisible: true })
  } finally {
    removeOpen.value = false
  }
}
</script>

<template>
  <SettingsPage wide fill :title="t('proxies.title')">
    <template #description>
      <p>{{ t('proxies.description') }}</p>
      <p v-if="unavailable" class="mt-2 flex items-start gap-1.5 text-fg-body">
        <span class="flex h-5 shrink-0 items-center">
          <TriangleAlert :size="ICON_PX.in20" class="text-on-warning" aria-hidden="true" />
        </span>
        <span class="min-w-0">{{ t('proxies.unavailable', { reason: unavailable }) }}</span>
      </p>
    </template>
    <SettingsSplit v-model:detail-open="open" :detail-title="selected?.name">
      <template #listHeader>
        <div class="flex h-8 select-none items-center pl-1">
          <span class="min-w-0 truncate text-[11px] font-medium uppercase tracking-[0.04em] text-fg-subtle">
            {{ t('proxies.count', { count: proxies.length }, proxies.length) }}
          </span>
          <Tooltip :content="t('proxies.add')" class="ml-auto">
            <IconButton :icon="Plus" size="xs" variant="ghost" :aria-label="t('proxies.add')" :loading="creating" @click="create" />
          </Tooltip>
        </div>
      </template>

      <template #list>
        <SettingsListItem
          v-for="proxy in proxies"
          :key="proxy.id"
          :data-proxy="proxy.id"
          :label="proxy.name"
          :detail="subtitle(proxy)"
          :selected="proxy.id === selectedId"
          :badge="proxy.complete ? undefined : 'attention'"
          :badge-label="proxy.complete ? undefined : t('proxies.incomplete')"
          @select="select(proxy.id)"
        >
          <template #leading>
            <span class="flex size-6 items-center justify-center rounded-md bg-surface-float text-fg-muted ring-1 ring-line">
              <Network :size="ICON_PX.in24" />
            </span>
          </template>
        </SettingsListItem>
        <div v-if="!proxies.length" class="select-none px-2 py-6 text-center text-[13px] text-fg-subtle">
          {{ t('proxies.none') }}
        </div>
      </template>

      <template #detail>
        <div v-if="selected" :key="selected.id" class="flex flex-col gap-6">
          <SettingsGroup>
            <template #header>
              <header class="flex min-h-8 select-none flex-col justify-center gap-0.5">
                <span class="flex min-w-0 items-center gap-x-2">
                  <h3 class="min-w-0 text-[15px] font-medium text-fg-emphasis">
                    <TruncatedText :text="selected.name" />
                  </h3>
                  <Tag v-if="!selected.complete" tone="warning">{{ t('proxies.incomplete') }}</Tag>
                </span>
                <span v-if="!selected.complete" class="text-detail text-fg-subtle">{{ t('proxies.incompleteHint') }}</span>
              </header>
            </template>
            <SettingsRow :label="t('proxies.name')">
              <template v-if="problems[`${selected.id}/name`]" #detail>
                <InlineError :message="problems[`${selected.id}/name`]!" />
              </template>
              <CommitTextInput
                :model-value="selected.name"
                :aria-label="t('proxies.name')"
                :validate="nameProblem"
                :save="(value) => change(selected!, { name: value.trim() })"
                class="w-64 max-w-full phone:w-full"
                @problem="problems[`${selected.id}/name`] = $event ?? undefined"
              />
            </SettingsRow>
            <SettingsRow :label="t('proxies.type')">
              <Segmented
                :model-value="selected.kind"
                size="sm"
                :options="KIND_OPTIONS"
                :aria-label="t('proxies.type')"
                @update:model-value="changeOrReport(selected!, { kind: $event })"
              />
            </SettingsRow>
          </SettingsGroup>

          <SettingsGroup v-if="selected.kind === 'socks5'">
            <SettingsRow :label="t('proxies.server')">
              <template v-if="problems[`${selected.id}/server`]" #detail>
                <InlineError :message="problems[`${selected.id}/server`]!" />
              </template>
              <CommitTextInput
                :model-value="selected.server ?? ''"
                :aria-label="t('proxies.server')"
                placeholder="proxy.example.com"
                trim
                :save="(value) => change(selected!, { server: cleared(value) })"
                class="w-64 max-w-full phone:w-full"
                @problem="problems[`${selected.id}/server`] = $event ?? undefined"
              />
            </SettingsRow>
            <SettingsRow :label="t('proxies.port')">
              <template v-if="problems[`${selected.id}/port`]" #detail>
                <InlineError :message="problems[`${selected.id}/port`]!" />
              </template>
              <CommitTextInput
                :model-value="selected.port === null ? '' : String(selected.port)"
                :aria-label="t('proxies.port')"
                placeholder="1080"
                inputmode="numeric"
                trim
                :validate="portProblem"
                :save="(value) => change(selected!, { port: value.trim() === '' ? null : Number(value.trim()) })"
                class="w-28 max-w-full"
                @problem="problems[`${selected.id}/port`] = $event ?? undefined"
              />
            </SettingsRow>
            <SettingsRow :label="t('proxies.user')" :description="t('proxies.userDescription')">
              <template v-if="problems[`${selected.id}/user`]" #detail>
                <InlineError :message="problems[`${selected.id}/user`]!" />
              </template>
              <CommitTextInput
                :model-value="selected.user ?? ''"
                :aria-label="t('proxies.user')"
                literal
                :save="(value) => change(selected!, { user: cleared(value) })"
                class="w-64 max-w-full phone:w-full"
                @problem="problems[`${selected.id}/user`] = $event ?? undefined"
              />
            </SettingsRow>
            <SettingsRow :label="t('proxies.password')">
              <template v-if="problems[`${selected.id}/password`]" #detail>
                <InlineError :message="problems[`${selected.id}/password`]!" />
              </template>
              <CommitTextInput
                model-value=""
                :stored="selected.hasPassword"
                masked="secret"
                literal
                :aria-label="t('proxies.password')"
                :save="(value) => change(selected!, { password: value === '' ? null : value })"
                class="w-64 max-w-full phone:w-full"
                @problem="problems[`${selected.id}/password`] = $event ?? undefined"
              />
            </SettingsRow>
          </SettingsGroup>

          <SettingsGroup v-else>
            <!-- The stored outbound never comes back: the row says what it connects to, and
                 what is pasted below replaces it once the field is left. -->
            <SettingsRow
              :label="t('proxies.outbound')"
              :description="selected.outbound ? t('proxies.outboundStored', { summary: selected.outbound }) : t('proxies.outboundDescription')"
            >
              <template #below>
                <TextArea
                  :model-value="outbounds[selected.id] ?? ''"
                  :rows="8"
                  mono
                  :aria-label="t('proxies.outbound')"
                  spellcheck="false"
                  autocapitalize="off"
                  autocorrect="off"
                  @update:model-value="outbounds[selected!.id] = $event"
                  @blur="saveOutbound(selected!)"
                />
              </template>
              <template v-if="problems[`${selected.id}/outbound`]" #problem>
                <InlineError :message="problems[`${selected.id}/outbound`]!" />
              </template>
            </SettingsRow>
          </SettingsGroup>

          <SettingsGroup>
            <SettingsRow :label="t('proxies.usedBy', { count: selected.accounts }, selected.accounts)">
              <Button
                size="sm"
                :operation="testing(selected)"
                :disabled="!selected.complete || connectionRefused(selected)"
                :disabled-reason="t('proxies.testIncomplete')"
                @click="test(selected!)"
              >{{ t('proxies.test') }}</Button>
              <Button size="sm" variant="danger" @click="askRemove(selected!)">{{ t('proxies.remove') }}</Button>
            </SettingsRow>
          </SettingsGroup>
        </div>

        <div v-else class="flex h-full min-h-80 select-none items-center justify-center text-[13px] text-fg-subtle">
          {{ t('proxies.none') }}
        </div>
      </template>
    </SettingsSplit>

    <ConfirmDialog
      :is-open="removeOpen"
      :overlay-store="overlayStore"
      :title="t('proxies.removeTitle', { name: removing?.name ?? '' })"
      :action="uiText('common.remove')"
      :operation="removal"
      @close="removeOpen = false"
      @confirm="remove"
    >
      <p>{{ t('proxies.removeBody') }}</p>
    </ConfirmDialog>
  </SettingsPage>
</template>
