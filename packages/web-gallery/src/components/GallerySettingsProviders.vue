<script setup lang="ts">
import { requestFailure } from '../fixtures/request-failures'
import type { ShownError } from '@jush-ai/web-ui/infra/errors'
import { computed, onScopeDispose, ref, toRaw } from 'vue'
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'
import ProviderLoginDialog, {
  type ProviderLoginPhase,
} from '@jush-ai/web-ui/settings/ProviderLoginDialog.vue'
import type { ProviderLoginMethod, ProviderLoginStage } from '@jush-ai/web-ui/settings/types'
import SettingsProvidersPage from '@jush-ai/web-ui/settings/SettingsProvidersPage.vue'
import {
  type SettingsAccountPlace,
  type SettingsModelDraft,
  type SettingsProviderAccount,
  type SettingsProviderEntry,
  type SettingsProviderModel,
  type SettingsThrough,
  type SettingsVendor,
} from '@jush-ai/web-ui/settings/types'
import {
  galleryCacheTtl,
  isIncomplete,
  mockCompatibleShapes,
  mockVendors,
  vendorMedia,
  provider,
  searchMockModels,
  type MockProvider,
  type SettingsState,
} from '../fixtures/settings'
import { slow } from '../fixtures/slow'
import { galleryShareKeys, useGalleryShareKeys } from '../fixtures/provider-sharing'
import { showToast } from '@jush-ai/web-ui/infra/toast'
import { operations } from '@jush-ai/web-ui/ui/operations'
import { providerOperation } from '@jush-ai/web-ui/settings/provider-operations'
import { DAY, HOUR, MINUTE, ahead } from '../fixtures/time'
import { galleryDevices } from '../fixtures/devices'
import type { MenuDevice } from '@jush-ai/web-ui/targets/types'
import type { SettingsDevice, SettingsQuotaWindow } from '@jush-ai/web-ui/settings/types'
import { onImages } from '@jush-ai/web-ui/settings/window-name'
import { HOUR_SECONDS, WEEK_SECONDS, reported, windowNamed } from '../fixtures/usage-limits'

/**
 * The shared providers page over the mock state. Everything the page emits is
 * answered here the way a host would, with timers standing in for the network.
 */
const props = defineProps<{
  state: SettingsState
  /** Whether the user infers with API keys the master shares, as a user of a shared server does. */
  sharedApiKeys?: boolean
  /**
   * The paired devices as Settings › Devices holds them, which a revoke or a
   * rename there changes; the gallery's own devices without them.
   */
  devices?: readonly SettingsDevice[]
}>()

const s = computed(() => props.state)

const ownDevices = galleryDevices().map((entry) => entry.device)

/** The devices Connect Through offers: the Cloud, then the paired devices, one of them offline. */
const offered = computed<MenuDevice[]>(() => [
  { id: 'cloud', name: 'Cloud', kind: 'cloud', state: 'online', mark: null },
  ...(props.devices ?? ownDevices).map((device) => ({
    id: device.id,
    name: device.name,
    kind: 'device' as const,
    state: device.state,
    restricted: device.restricted ?? false,
    mark: device.mark,
  })),
])

/**
 * As the product's page shows an entry from what it holds: it is incomplete,
 * with the yellow dot and nothing red, until the last part is saved.
 */
function settle(entry: SettingsProviderEntry): void {
  if (isIncomplete(entry)) {
    entry.state = 'setup'
  } else if (entry.state === 'setup') {
    entry.state = 'ready'
  }
}

/** Share's keys, which every entry shares here: the product lists each entry's own. */
const { service: shareService } = useGalleryShareKeys(galleryShareKeys())

/**
 * As the backend takes a borrowed entry's share key: it asks the lending
 * server, a beat, and names the entry as that server names its provider when
 * it still has its default name. A key that is not one is refused, as the
 * product's toast says. Any `jush-share-key-…` text stands for a key here.
 */
async function borrow(entry: SettingsProviderEntry, text: string): Promise<void> {
  await slow()
  if (!text.startsWith('jush-share-key-')) {
    showToast({ title: 'Could Not Save the Provider', message: 'The share key isn’t valid, or it was revoked.', tone: 'danger' })
    return
  }
  if (/^Another Jush( \(\d+\))?$/.test(entry.name)) {
    entry.name = 'Studio'
  }
  entry.lender = 'lab.example.com'
  entry.baseUrl = 'https://lab.example.com'
  entry.catalogFetched = new Date().toISOString()
  // What the lender has on: the studio specimen's models and media.
  const studio = s.value.providers.find((other) => other.id === 'studio-relay')!
  if (!entry.models.length) {
    entry.models = [{ ...studio.models[0]! }]
  }
  entry.media = structuredClone(toRaw(studio.media))
  settle(entry)
}

function changeProvider(
  entry: SettingsProviderEntry,
  patch: Partial<SettingsProviderEntry>,
): void {
  if (patch.shareKey !== undefined) {
    void borrow(entry, patch.shareKey)
    return
  }
  const kept = entry.cacheTtl?.value ?? null
  Object.assign(entry, patch)
  // As the backend does, a vendor entry's endpoint cleared returns to its vendor's.
  if (patch.baseUrl === '' && !entry.compatible && entry.vendorId) {
    entry.baseUrl = mockVendors.find((vendor) => vendor.id === entry.vendorId)?.baseUrl ?? ''
  }
  // A new protocol offers its own lifetimes, as the backend's families do.
  if (patch.wireApi !== undefined && patch.cacheTtl === undefined) {
    entry.cacheTtl = galleryCacheTtl(entry as MockProvider, kept)
  }
  if (patch.wireApi !== undefined && patch.wireApi !== 'openai-responses') {
    for (const model of entry.models) {
      model.efforts = model.efforts.filter((effort) => effort !== 'persistent')
    }
  }
  if (patch.apiKey !== undefined) {
    // As in the product, the page never gets a stored key back: only whether
    // one exists, none once the field was emptied.
    entry.apiKey = ''
    entry.configured = true
    entry.keyConfigured = patch.apiKey !== ''
  }
  settle(entry)
}

function select(id: string) {
  s.value.selectedProviderId = id
  s.value.providerDetailOpen = true
}

/** A vendor is picked alone: the entry joins the list at once, selected, with the vendor's own endpoint and catalog. */
function addProvider(vendor: SettingsVendor) {
  const id = `p-${Date.now()}`
  // A vendor of media alone, such as ElevenLabs or BytePlus ModelArk, makes no text: its entry has
  // its media sections and no Models. Volcengine Ark makes text and media both.
  const mediaOnly = vendor.wireApi === null
  const none = { shape: null, enabled: true }
  join(provider({
    id,
    name: vendor.name,
    kind: 'api_key',
    family: mediaOnly ? 'media' : vendor.id,
    vendorId: vendor.id,
    baseUrl: vendor.baseUrl ?? '',
    wireApi: vendor.wireApi ?? 'openai-responses',
    modelSource: 'catalog',
    catalogFetched: new Date().toISOString(),
    logo: vendor.logo,
    media: { image: none, video: none, audio: none, ...vendorMedia(vendor.id) },
    ...(mediaOnly ? { makesText: false } : {}),
  }))
}

/**
 * As the backend creates a compatible API: at once, as Anthropic Messages, with
 * no endpoint, key or model, named *Compatible API* or the first free *(2)*,
 * *(3)*; its page sets the rest.
 */
function addCompatible() {
  const taken = (name: string) => s.value.providers.some((entry) => entry.name === name)
  let name = 'Compatible API'
  for (let number = 2; taken(name); number += 1) {
    name = `Compatible API (${number})`
  }
  join(provider({
    id: `p-${Date.now()}`,
    name,
    kind: 'api_key',
    family: 'anthropic',
    vendorId: null,
    compatible: true,
    wireApi: 'anthropic-messages',
    baseUrl: '',
    keyConfigured: false,
    configured: true,
    modelSource: 'manual',
  }))
}

/**
 * As the backend creates another Jush's provider: at once, named *Another
 * Jush* or the first free *(2)*, without its share key, which its page asks
 * for.
 */
function addBorrowed() {
  const taken = (name: string) => s.value.providers.some((entry) => entry.name === name)
  let name = 'Another Jush'
  for (let number = 2; taken(name); number += 1) {
    name = `Another Jush (${number})`
  }
  join(provider({
    id: `p-${Date.now()}`,
    name,
    kind: 'api_key',
    family: 'relay',
    vendorId: null,
    lender: null,
    wireApi: 'anthropic-messages',
    cacheTtl: undefined,
    configured: true,
  }))
}

function join(entry: MockProvider) {
  settle(entry)
  s.value.providers.push(entry)
  select(entry.id)
}

async function removeProvider(id: string) {
  await slow()
  const list = s.value.providers
  const index = list.findIndex((p) => p.id === id)
  if (index < 0) {
    return
  }
  list.splice(index, 1)
  if (s.value.selectedProviderId === id) {
    const next = list.find((p) => p.kind === 'api_key') ?? list[0]
    s.value.selectedProviderId = next?.id ?? null
  }
}

/**
 * The mock judges a connection by its inputs: a removed or offline device to
 * connect through fails, no key is rejected, and localhost is unreachable
 * from the server, while a device reaches its own. The test is the provider's
 * operation, as the product's store starts it (`provider-operations.ts`).
 */
function test(p: SettingsProviderEntry, accountId?: string) {
  void operations.start(
    providerOperation(p.id, accountId ? { kind: 'account', accountId, action: 'test' } : { kind: 'testing' }),
    () => slow(1200).then(() => {
      const through = p.throughDevice ? offered.value.find((device) => device.id === p.throughDevice) : null
      if (through === undefined) {
        p.state = 'error'
        p.detail = 'The device this provider connects through was removed. Choose another in Connect Through.'
      } else if (through && through.state !== 'online') {
        p.state = 'error'
        p.detail = `${through.name} is offline.`
      } else if (p.vendorId && !p.apiKey && !p.keyConfigured) {
        p.state = 'error'
        p.detail = '401 · No API key provided'
      } else if (!through && /localhost|127\.0\.0\.1/.test(p.baseUrl)) {
        p.state = 'unreachable'
        p.detail = `connect ECONNREFUSED ${p.baseUrl.replace(/^https?:\/\//, '').replace(/\/.*$/, '')}`
      } else {
        p.state = 'ready'
        p.detail = undefined
        p.testedIn = `${180 + Math.round(Math.random() * 400)} ms`
      }
    }),
  )
}

function refresh(p: SettingsProviderEntry) {
  void operations.start(providerOperation(p.id, { kind: 'refreshing' }), () =>
    slow(1400).then(() => {
      p.catalogFetched = new Date().toISOString()
    }),
  )
}

const usageTimers = ref<Record<string, Record<string, { timer: number }>>>({})
/** The vendor's words for a refresh that failed, by provider and account, until that account's next answer. */
const usageFailures = ref<Record<string, Record<string, ShownError>>>({})
/** Every other press fails, so the page shows both outcomes. */
let refreshes = 0
const refreshingUsage = computed(() => Object.fromEntries(
  Object.entries(usageTimers.value).map(([id, accounts]) => [id, Object.fromEntries(
    Object.keys(accounts).map((accountId) => [accountId, true as const]),
  )]),
))
function refreshUsage(p: SettingsProviderEntry, accountId: string) {
  usageTimers.value[p.id] ??= {}
  const timers = usageTimers.value[p.id]!
  if (timers[accountId]) {
    return
  }
  timers[accountId] = {
    timer: window.setTimeout(() => {
      const fails = ++refreshes % 2 === 1
      delete timers[accountId]
      if (!Object.keys(timers).length) {
        delete usageTimers.value[p.id]
      }
      if (fails) {
        usageFailures.value[p.id] = { ...usageFailures.value[p.id], [accountId]: requestFailure('Anthropic’s usage service is unavailable.') }
        return
      }
      delete usageFailures.value[p.id]?.[accountId]
      const account = p.accounts.find((candidate) => candidate.id === accountId)
      if (account) {
        account.quota = account.quota.map(refreshed)
        account.quotaAt = new Date().toISOString()
        readAtReset(p, account)
      }
    }, 1200),
  }
}

/** How long after a window's reset the backend reads its account again. */
const READ_AFTER_RESET_MS = 30_000
/** setTimeout's longest wait; a reset further off is not waited for. */
const LONGEST_TIMEOUT_MS = 2 ** 31 - 1
const resetReads = new Map<string, number>()
/**
 * A window as a usage read reports it: a little further used, but an image
 * window, which only an image's answer reports, as it was, as the product
 * keeps it.
 */
function refreshed(quota: SettingsQuotaWindow): SettingsQuotaWindow {
  return onImages(quota.name) ? quota : reported(quota, 1)
}
/**
 * The backend reads a signed-in account again 30 seconds after the earliest
 * reset of its windows with some use, as the product's does, and the page
 * shows the answer; here the answer is the vendor's next report.
 */
function readAtReset(p: SettingsProviderEntry, account: SettingsProviderAccount): void {
  const key = `${p.id}/${account.id}`
  window.clearTimeout(resetReads.get(key))
  resetReads.delete(key)
  const resets = account.quota
    .filter((quota) => !onImages(quota.name))
    .flatMap((window) => (window.resetsAt === null || window.used <= 0 ? [] : [Date.parse(window.resetsAt)]))
    .filter((at) => at > Date.now())
  if (account.signedOut || !resets.length) {
    return
  }
  const wait = Math.min(...resets) + READ_AFTER_RESET_MS - Date.now()
  if (wait > LONGEST_TIMEOUT_MS) {
    return
  }
  resetReads.set(key, window.setTimeout(() => {
    resetReads.delete(key)
    account.quota = account.quota.map(refreshed)
    account.quotaAt = new Date().toISOString()
    readAtReset(p, account)
  }, wait))
}
for (const p of s.value.providers) {
  for (const account of p.accounts) {
    readAtReset(p, account)
  }
}
onScopeDispose(() => {
  for (const timer of resetReads.values()) {
    window.clearTimeout(timer)
  }
  for (const timer of cliInstalls) {
    window.clearTimeout(timer)
  }
  for (const accounts of Object.values(usageTimers.value)) {
    for (const request of Object.values(accounts)) {
      window.clearTimeout(request.timer)
    }
  }
})

// The product asks the vendor and the machines; here each action shows its own outcome.
function checkCli(p: SettingsProviderEntry) {
  if (!p.cli) {
    return
  }
  void operations.start(providerOperation(p.id, { kind: 'cli' }), () =>
    slow(1200).then(() => {
      if (p.cli) {
        p.cli.newest = { version: '2.1.279' }
      }
    }),
  )
}

/** How long the Cloud takes to wake and read the release before the CLI's download starts. */
const CLI_WAKE_MS = 1500
/** The CLI's size, as its native build is. */
const CLI_SIZE = 213_909_504
/** How often the runner reports the download, at most four times a second. */
const CLI_REPORT_MS = 250
/** What a report adds, so the download takes about five seconds. */
const CLI_STEP_BYTES = 10_485_760
/** The specimen's CLI installs under way, which end when the page goes. */
const cliInstalls = new Set<number>()

/** Installing while the Subscriptions machine wakes, then downloading with its sizes, then installed; Install works until the request is taken. */
async function installCli(p: SettingsProviderEntry) {
  const cli = p.cli
  if (!cli || cli.install?.state === 'installing') {
    return
  }
  await slow()
  cli.install = { state: 'installing', download: null }
  const woken = window.setTimeout(() => {
    cliInstalls.delete(woken)
    const reports = window.setInterval(() => {
      const install = cli.install
      const received = Math.min(CLI_SIZE, (install?.state === 'installing' ? install.download?.received ?? 0 : 0) + CLI_STEP_BYTES)
      if (received < CLI_SIZE) {
        cli.install = { state: 'installing', download: { received, size: CLI_SIZE } }
        return
      }
      window.clearInterval(reports)
      cliInstalls.delete(reports)
      cli.install = { state: 'installed' }
    }, CLI_REPORT_MS)
    cliInstalls.add(reports)
  }, CLI_WAKE_MS)
  cliInstalls.add(woken)
}

/** Whether the specimen's user went on past the warning about several accounts; a reload asks again. */
const multiAccountWarned = ref(false)

/** As the product's list shows the order of the entries the user dragged to, at once. */
function reorderProviders(ids: string[]) {
  s.value.providers = ids.flatMap((id) => s.value.providers.filter((entry) => entry.id === id))
}

/** As the product's list shows the order the user dragged to, at once. */
function reorderAccounts(p: SettingsProviderEntry, ids: string[]) {
  p.accounts = ids.flatMap((id) => p.accounts.filter((account) => account.id === id))
}

function activateAccount(p: SettingsProviderEntry, id: string) {
  for (const a of p.accounts) {
    a.active = a.id === id
  }
}

/** As the backend does: the active account's removal makes the first remaining one active, or leaves none. */
async function removeAccount(p: SettingsProviderEntry, id: string) {
  await slow()
  const wasActive = p.accounts.some((a) => a.id === id && a.active)
  p.accounts = p.accounts.filter((a) => a.id !== id)
  if (wasActive && p.accounts[0]) {
    p.accounts[0].active = true
  }
  if (!p.accounts.length) {
    p.state = 'signed-out'
  }
}

/**
 * As the product's store saves a model of the list: the edited one in its
 * place, a new one, whose id the page already freed, at the end. An entry that
 * follows its vendor's list starts its own from it, the vendor's copy of the
 * model giving way to the one added.
 */
async function saveModel(
  p: SettingsProviderEntry,
  draft: SettingsModelDraft,
  original: SettingsProviderModel | null,
) {
  const mock = p as MockProvider
  if (original && mock.models.some((m) => m.id === original.id)) {
    await slow()
    mock.models = mock.models.map((m) => (m.id === original.id ? { ...m, ...draft, enabled: m.enabled } : m))
  } else {
    add(mock, [draft], original?.enabled ?? true)
  }
  settle(p)
}

/** As the product's store adds several models: one write of the whole list. */
async function addModels(p: SettingsProviderEntry, drafts: SettingsModelDraft[]) {
  add(p as MockProvider, drafts, true)
  settle(p)
}

function add(mock: MockProvider, drafts: SettingsModelDraft[], enabled: boolean) {
  const ids = new Set(drafts.map((draft) => draft.id))
  if (mock.modelSource === 'catalog') {
    mock.models = mock.models.filter((m) => !ids.has(m.id))
  }
  mock.modelSource = 'manual'
  // As the backend answers: an audio model of an entry whose audio shape
  // is OpenAI Speech makes speech, which its row names.
  const kinds = (draft: SettingsModelDraft) =>
    draft.kind === 'audio' && mock.media.audio.shape === 'openai-speech' ? { kinds: ['speech' as const] } : {}
  mock.models = [...mock.models, ...drafts.map((draft) => ({ ...draft, tools: true, enabled, ...kinds(draft) }))]
}

async function removeModel(p: SettingsProviderEntry, m: SettingsProviderModel) {
  await slow()
  p.models = p.models.filter((x) => x.id !== m.id)
  settle(p)
}

/** The product asks the backend, which fills the match from the entry's vendor; here the fixtures answer. */
function searchModels(_providerId: string, query: string, signal: AbortSignal) {
  return searchMockModels(query, signal)
}

/**
 * As the backend sets what an account connects through, which the page
 * shows once its list is read again. The page asks for a sign-in first for
 * an account on the Subscriptions machine, so the server's refusal of it
 * never comes here.
 */
function setAccountThrough(p: SettingsProviderEntry, accountId: string, through: SettingsThrough) {
  return operations.start(providerOperation(p.id, { kind: 'account', accountId, action: 'through' }), () =>
    slow(600).then(() => {
      const account = p.accounts.find((candidate) => candidate.id === accountId)
      if (account?.place) {
        account.place = { ...account.place, through }
      }
    }),
  )
}

// Sign-in runs in its own dialog; the mock walks each flow to completion.
const login = ref<{
  provider: SettingsProviderEntry
  phase: ProviderLoginPhase
  method: ProviderLoginMethod
  /** What the account connects through, once chosen or given; null while the dialog asks. */
  through: SettingsThrough | null
  /** Whether the page gave `through`, as for an account it signs in again, rather than the dialog asking. */
  given: boolean
} | null>(null)
/** The ways the family signs in, as the product offers them: Antigravity's two, another family's one. */
const loginMethods = computed<ProviderLoginMethod[]>(() =>
  login.value && (login.value.provider as MockProvider).family === 'antigravity'
    ? ['browser', 'refreshToken']
    : ['browser'],
)
const loginOpen = ref(false)
let loginTimer = 0

/** Whether the family's CLI is Google's `agy`. */
function agy(family: string): boolean {
  return family === 'antigravity' || family === 'antigravity-compat'
}

/** Whether the family's CLI runs on the server's machines, whose accounts connect through the server or a proxy. */
function runsOnMachine(p: SettingsProviderEntry): boolean {
  const family = (p as MockProvider).family
  return family === 'claude-code' || agy(family)
}

/** A sign-in the page starts, through what the account connects through when it gives that. */
function signIn(p: SettingsProviderEntry, through?: SettingsThrough) {
  beginLogin(p, 'browser', through ?? null, through !== undefined)
}

/**
 * Claude Code and Antigravity sign in on their vendor's page, whose code the
 * user pastes back; Codex and Grok Build confirm a device code in a web
 * browser. Antigravity also takes a refresh token, pasted once its sign-in has
 * started. As the product's, a sign-in of Claude Code or Antigravity first
 * asks what the account connects through, while there are proxies and the
 * page did not say. The mock walks each to done.
 */
function beginLogin(p: SettingsProviderEntry, method: ProviderLoginMethod, through: SettingsThrough | null, given: boolean) {
  window.clearTimeout(loginTimer)
  loginOpen.value = true
  login.value = {
    provider: p,
    phase: { kind: 'starting', stage: 'preparing' },
    method,
    through,
    given,
  }
  if (through === null && runsOnMachine(p) && s.value.proxyChoices.length) {
    // The product reads the proxies first.
    loginTimer = window.setTimeout(() => {
      if (login.value) {
        login.value.phase = { kind: 'through', proxies: s.value.proxyChoices }
      }
    }, 300)
    return
  }
  walkLogin()
}

/** Starts the sign-in the dialog asked about, through what the user chose. */
function connectThrough(through: SettingsThrough) {
  if (login.value?.phase.kind !== 'through') {
    return
  }
  login.value.through = through
  login.value.phase = { kind: 'starting', stage: 'preparing' }
  walkLogin()
}

/** Walks the dialog's sign-in to done, as its vendor's runs. */
function walkLogin() {
  if (!login.value) {
    return
  }
  const { provider: p, method } = login.value
  const mock = p as MockProvider
  // As the product's: a sign-in on the Subscriptions machine waits for it and the command-line tool's start first.
  const onMachine = runsOnMachine(p)
  const stages: ProviderLoginStage[] = onMachine ? ['waiting_for_machine', 'starting'] : []
  const next = () => {
    if (!login.value) {
      return
    }
    const stage = stages.shift()
    if (stage) {
      login.value.phase = { kind: 'starting', stage }
      loginTimer = window.setTimeout(next, 1200)
      return
    }
    if (method === 'refreshToken') {
      login.value.phase = { kind: 'token', expiresAt: Date.now() + 15 * 60_000, submitted: false }
      return
    }
    if (onMachine) {
      login.value.phase = {
        kind: 'code',
        url:
          agy(mock.family)
            ? 'https://accounts.google.com/o/oauth2/auth?access_type=offline'
            : 'https://claude.com/cai/oauth/authorize?code=true',
        expiresAt: Date.now() + 15 * 60_000,
        submitted: false,
      }
      return
    }
    const grok = mock.family === 'grok-build'
    login.value.phase = {
      kind: 'device',
      url: grok ? 'https://accounts.x.ai/device' : 'https://auth.openai.com/codex/device',
      code: grok ? 'QK4P-9TWD' : 'HXRV-7K2M',
      expiresAt: Date.now() + 10 * 60_000,
    }
    loginTimer = window.setTimeout(() => {
      if (!login.value) {
        return
      }
      login.value.phase = {
        kind: 'done',
        account: grok ? 'alex@example.com · SuperGrok' : 'alex@example.com · Plus',
        // As in the product: an account added beside another is not switched to.
        active: login.value.provider.accounts.length === 0,
      }
    }, 4000)
  }
  loginTimer = window.setTimeout(next, 900)
}

/**
 * As the product's sign-in does once it has the code: it signs in, then the account is there.
 * A code without the `#` Claude's page shows is refused in Claude Code's words, and the
 * sign-in waits for another. Antigravity takes Google's code, which starts with `4/`, or the
 * URL of the page the user lands on, and ends its sign-in on anything else, in its own words.
 */
function submitCode(code: string) {
  const phase = login.value?.phase
  if (phase?.kind === 'token') {
    submitToken(code, phase.expiresAt)
    return
  }
  if (phase?.kind !== 'code') {
    return
  }
  // The sign-in takes the code at once, as the product's answers its number.
  login.value!.phase = {
    kind: 'code',
    url: phase.url,
    expiresAt: phase.expiresAt,
    submitted: true,
    taken: (phase.taken ?? 0) + 1,
  }
  loginTimer = window.setTimeout(() => {
    if (login.value?.phase.kind !== 'code') {
      return
    }
    const family = (login.value.provider as MockProvider).family
    if (agy(family) && !code.startsWith('4/') && !code.startsWith('https://')) {
      login.value.phase = {
        kind: 'failed',
        ...requestFailure('couldn’t log in: token exchange failed: oauth2: "invalid_grant" "Malformed auth code."'),
      }
      return
    }
    if (family === 'claude-code' && !code.includes('#')) {
      login.value.phase = {
        ...login.value.phase,
        submitted: false,
        error: 'Invalid code. Please make sure the full code was copied.',
      }
      return
    }
    // The user signs in again to the account on the Subscriptions machine when the page
    // gave a proxy, as after Connect Through asked; else to the account the vendor signed
    // out, when there is one, as after Sign In Again.
    const accounts = login.value.provider.accounts
    const again = (login.value.given && login.value.through?.kind === 'proxy'
      ? accounts.find((a) => a.place && !a.place.ownMachine)
      : undefined) ?? accounts.find((a) => a.signedOut)
    const plan = agy(family) ? 'Google AI Pro' : 'max'
    finishLogin(again ? `${again.label} · ${again.plan}` : `alex@example.com · ${plan}`)
  }, 1500)
}

/**
 * As the product's token sign-in does: `agy` renews the token with Google, which refuses
 * one that does not start with `1//`, and the account it belongs to is there.
 */
function submitToken(token: string, expiresAt: number | undefined) {
  login.value!.phase = { kind: 'token', expiresAt, submitted: true }
  loginTimer = window.setTimeout(() => {
    if (login.value?.phase.kind !== 'token') {
      return
    }
    if (!token.startsWith('1//')) {
      login.value.phase = { kind: 'failed', ...requestFailure('Antigravity did not accept this refresh token.') }
      return
    }
    finishLogin('alex@example.com · Google AI Pro')
  }, 1500)
}

function finishLogin(account: string) {
  if (!login.value) {
    return
  }
  window.clearTimeout(loginTimer)
  login.value.phase = {
    kind: 'done',
    account,
    active: login.value.provider.accounts.length === 0,
  }
}

function openUrl(url: string) {
  window.open(url, '_blank', 'noopener')
}

function closeLogin() {
  window.clearTimeout(loginTimer)
  const phase = login.value?.phase
  if (login.value && phase?.kind === 'done') {
    const p = login.value.provider
    // As the product's: the account added is the active one only when the
    // dialog said so, for the provider's first account.
    if (phase.active) {
      for (const a of p.accounts) {
        a.active = false
      }
    }
    const [label = phase.account, plan = ''] = phase.account.split(' · ')
    // As the backend places a sign-in: through a proxy on a machine of its own, from the
    // server on the Subscriptions machine, which Settings › Cloud shares by default.
    const through = login.value.through ?? { kind: 'server' as const }
    const place = (kept?: SettingsAccountPlace | null): SettingsAccountPlace | null =>
      runsOnMachine(p) ? { through, ownMachine: through.kind === 'proxy' || (kept?.ownMachine ?? false) } : null
    // As the product's: a sign-in to an account already there replaces its sign-in.
    const again = p.accounts.find((a) => a.label === label)
    if (again) {
      again.signedOut = false
      again.place = place(again.place)
    } else {
      p.accounts.push({
      id: `a-${Date.now()}`,
      label,
      plan,
      active: phase.active,
      place: place(),
      quota: [
        {
          id: 'hour',
          name: windowNamed('limit', 5 * HOUR_SECONDS),
          used: 4,
          max: 100,
          resetsAt: ahead(298 * MINUTE),
        },
        {
          id: 'week',
          name: windowNamed('limit', WEEK_SECONDS),
          used: 4,
          max: 100,
          resetsAt: ahead(3 * DAY + 4 * HOUR),
        },
      ],
      })
    }
    p.state = 'ready'
    settle(p)
  }
  loginOpen.value = false
}
</script>

<template>
  <SettingsProvidersPage
    v-model:selected-id="s.selectedProviderId"
    v-model:detail-open="s.providerDetailOpen"
    :providers="s.providers"
    :shared-api-keys="sharedApiKeys"
    :vendors="mockVendors"
    :compatible-shapes="mockCompatibleShapes"
    :overlay-store="appOverlayStore"
    :refreshing-usage="refreshingUsage"
    :usage-failures="usageFailures"
    @change="changeProvider"
    @toggle-model="(_provider, model, enabled) => (model.enabled = enabled)"
    @add="addProvider"
    @add-compatible="addCompatible"
    @add-borrowed="addBorrowed"
    :share-service="shareService"
    @remove="removeProvider"
    @sign-in="signIn"
    @test="test"
    :devices="offered"
    :proxy-choices="s.proxyChoices"
    @set-account-through="setAccountThrough"
    @refresh="refresh"
    @refresh-usage="refreshUsage"
    @check-cli="checkCli"
    @install-cli="installCli"
    @activate-account="activateAccount"
    @reorder-accounts="reorderAccounts"
    @reorder-providers="reorderProviders"
    :multi-account-warned="multiAccountWarned"
    @multi-account-warned="multiAccountWarned = true"
    @remove-account="removeAccount"
    :save-model="saveModel"
    :add-models="addModels"
    :search-models="searchModels"
    @remove-model="removeModel"
  />
  <ProviderLoginDialog
    v-if="login"
    :is-open="loginOpen"
    :overlay-store="appOverlayStore"
    :vendor-name="login.provider.name"
    :phase="login.phase"
    :methods="loginMethods"
    :method="login.method"
    @close="closeLogin"
    @open="openUrl"
    @retry="beginLogin(login.provider, login.method, login.through, login.given)"
    @submit-code="submitCode"
    @switch-method="(method) => beginLogin(login!.provider, method, login!.through, login!.given)"
    @connect-through="connectThrough"
  />
</template>
