import { reactive } from 'vue'
import { createPinia } from 'pinia'
import { httpStatusLine } from '@jush-ai/utils'
import { BrowserTabsError } from '@jush-ai/plugin-browser/live/tabs'
import type { OpenUserStream } from '@jush-ai/web-ui/plugins/streams'
import type { DeviceArtifact, DeviceDownload } from '@jush-ai/web-ui/devices/installed'
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'
import { workspaceName } from '@jush-ai/web-ui/workspaces/workspaces'
import {
  PluginCallError,
  type AnyPluginPage,
  type ConversationFileService,
  type DeviceScope,
  type IntentService,
  type PageHost,
  type PluginCallOptions,
  type StateFeed,
  type PageDevice,
  type DrawnSourceBlock,
} from '@jush-ai/web-ui/plugins/page'
import { navigateTabSchema, openTabSchema, stopTabSchema, tabHistorySchema } from '@jush-ai/plugin-browser'
import {
  addSourceSchema,
  deleteSavedSchema,
  moveSavedSchema,
  restoreVersionSchema,
  savedCallSchema,
  switchSavedSchema,
  versionFileCallSchema,
  setEnabledSchema,
  setFetcherSchema,
  setSourceEnabledSchema,
  setDeviceSkillsSchema,
  sourceCallSchema,
  type SavedSkillState,
  type VersionState,
  type SkillsState,
  type SourceState,
} from '@jush-ai/plugin-skills'
import {
  FEATURES as WEB_FEATURES,
  removeKeySchema,
  saveKeySchema,
  signInSchema,
  signOutSchema,
  type WebState,
} from '@jush-ai/plugin-web'
import {
  connectPhoneSchema,
  disconnectPhoneSchema,
  pairPhoneSchema,
  phonesOnSchema,
  scanPhoneSchema,
  setHumanInputSchema,
  type MobileSettings,
  type PhoneLink,
  type Simulator,
} from '@jush-ai/plugin-mobile'
import { productWould } from '../product-would'
import { galleryWorkspaces } from './workspaces'
import { galleryDevices } from './devices'
import type { GalleryBrowser } from './live-browser'

/**
 * The plugins as the gallery's specimens answer them: each over the specimen's own state, so every
 * control of a plugin's page acts on it the way the backend's plugin would, after a beat where the
 * plugin would reach a device or git.
 */
export interface GalleryPlugin {
  /** The plugin's user state, read reactively. */
  state?(): unknown
  /** Whether the specimen's user has each of its features on, which a switch changes at once. */
  features?: Record<string, boolean>
  /** Follows the plugin's state of a conversation, as the product follows it by revision. */
  followState?(conversation: string): StateFeed
  call(method: string, params: object, conversation: DeviceScope | null, options?: PluginCallOptions): Promise<unknown>
  /**
   * The plugin on another of the conversation's devices, whose calls,
   * streams and packages are that device's; this one stands for the
   * gallery's own device and any device it has none for.
   */
  on?(device: string): GalleryPlugin | undefined
  /** Its user streams, by name. */
  streams?: Record<string, OpenUserStream>
  /** What the specimen's device holds of its packages, read reactively. */
  installed?(): readonly DeviceArtifact[]
  /** What the specimen's device downloads of its packages now, read reactively. */
  downloading?(): readonly DeviceDownload[]
  /** Where its reply block `tag` of `id` loads, as the backend's route would serve it. */
  blockDocument?(tag: string, id: string): string
  /**
   * What a document's fenced block of its `tag` holding `source` draws as, as
   * the backend would answer it; a plugin without one draws none.
   */
  sourceBlock?(tag: string, source: string): DrawnSourceBlock | null
  /** Where the block `sourceBlock` answered `id` for loads, as the backend's route would serve it. */
  sourceDocument?(tag: string, id: string): string
}

/**
 * The shell's side of a specimen: its conversation's files, its work and
 * its intents. A specimen without windows gives none, and a control that
 * reaches one says what the product would do.
 */
export interface GalleryShell {
  files?: ConversationFileService
  work?: PageHost['work']
  intents?: IntentService
  /** Whether the specimen's device is a Cloud that is starting; never, unless the specimen says. */
  deviceStarting?(): boolean
  /** What the specimen's device is called; alex-mbp, unless the specimen says. */
  deviceName?(): string
  /** What the specimen says the product would do with a page it opens in a new tab. */
  openLink?: PageHost['openLink']
  /** Whether the user has `plugin` on, read reactively; every plugin is, unless the specimen says. */
  enabled?(plugin: string): boolean
  /** The workspace of the specimen's tab; the gallery's first without one. */
  workspace?: string
  /** The user's paired devices; the gallery's without them. */
  devices?: readonly PageDevice[]
  /** The pages whose reply blocks the specimen's replies draw; none without them. */
  pages?: readonly AnyPluginPage[]
}

/**
 * A page host over `plugins` and the specimen's `shell`: a plugin it lacks
 * refuses as the backend would, and so does one the specimen has turned off,
 * its calls with `plugin_disabled` and its streams closed with it. Each host
 * holds a Pinia of its own, so a specimen's plugin stores are its alone.
 */
export function galleryPageHost(plugins: Record<string, GalleryPlugin>, shell: GalleryShell = {}): PageHost {
  const enabled = (plugin: string) => shell.enabled?.(plugin) ?? true
  const fixture = (plugin: string): GalleryPlugin => {
    const found = plugins[plugin]
    if (!found) {
      throw new PluginCallError('unknown_plugin', `No plugin "${plugin}"`)
    }
    if (!enabled(plugin)) {
      // As the backend's plugin call route answers it.
      throw new PluginCallError('plugin_disabled', `The plugin "${plugin}" is turned off`, {
        type: 'status',
        status: '409 Conflict',
      })
    }
    return found
  }
  /** `plugin` on the device `scope` names, as the backend routes a call to that device's runner. */
  const at = (plugin: GalleryPlugin, scope: DeviceScope | null): GalleryPlugin =>
    (scope?.device ? plugin.on?.(scope.device) : undefined) ?? plugin
  return {
    pages: () => shell.pages ?? [],
    blockDocument: (plugin, tag, id) => plugins[plugin]?.blockDocument?.(tag, id) ?? 'about:blank',
    // As the backend answers: a plugin that is off draws no block, and the document shows its code.
    sourceBlock: async (plugin, tag, source) => (enabled(plugin) ? plugins[plugin]?.sourceBlock?.(tag, source) ?? null : null),
    sourceDocument: (plugin, tag, id) => plugins[plugin]?.sourceDocument?.(tag, id) ?? 'about:blank',
    userState: (plugin) => (enabled(plugin) ? plugins[plugin]?.state?.() : undefined),
    enabled,
    features: (plugin) => plugins[plugin]?.features ?? {},
    setFeature: async (plugin, feature, on) => {
      const features = fixture(plugin).features
      if (!features || !(feature in features)) {
        throw new PluginCallError('unknown_plugin', `The plugin "${plugin}" has no feature "${feature}"`)
      }
      features[feature] = on
    },
    followState: (plugin, conversation) => {
      const follow = fixture(plugin).followState
      if (!follow) {
        throw new PluginCallError('unknown_plugin', `The plugin "${plugin}" has no conversation state`)
      }
      return follow(conversation)
    },
    call: async (plugin, method, params, conversation, options) => at(fixture(plugin), conversation).call(method, params, conversation, options),
    stream: (name, on) => {
      for (const [id, plugin] of Object.entries(plugins)) {
        const stream = at(plugin, on).streams?.[name]
        if (!stream) {
          continue
        }
        return (handlers, options) => {
          if (enabled(id)) {
            return stream(handlers, options)
          }
          // As the backend closes the stream of a plugin that is off, after the page has its stream.
          queueMicrotask(() => handlers.closed('plugin_disabled'))
          return { send: () => {}, watched: () => {}, close: () => {} }
        }
      }
      throw new PluginCallError('unknown_stream', `No user stream "${name}"`)
    },
    installed: (plugin, on) => {
      const found = plugins[plugin]
      return (found && at(found, on).installed?.()) ?? []
    },
    downloading: (plugin, on) => {
      const found = plugins[plugin]
      return (found && at(found, on).downloading?.()) ?? []
    },
    deviceStarting: () => shell.deviceStarting?.() ?? false,
    deviceName: () => shell.deviceName?.() ?? 'alex-mbp',
    files: () => {
      if (!shell.files) {
        throw new Error('The specimen shows no conversation files')
      }
      return shell.files
    },
    intents: shell.intents ?? {
      open: (_conversation, request) => productWould(`Open the ${request.intent} in Its Window`),
      canOpen: () => true,
    },
    work: shell.work ?? {
      tabs: () => [],
      select: (_conversation, kind) => productWould(`Show the ${kind} Tab in Its Window`),
      // A specimen without windows has no history of them.
      canGo: () => false,
      go: () => {},
    },
    workspaces: {
      list: () => galleryWorkspaces.list.map((workspace) => ({ id: workspace.id, name: workspaceName(workspace) })),
      current: () => shell.workspace ?? galleryWorkspaces.list[0]?.id ?? null,
    },
    devices: {
      list: () =>
        (shell.devices ?? galleryDevices().map((demo) => demo.device)).map((device) => ({
          id: device.id,
          name: device.name,
          state: device.state,
          mark: device.mark,
          downloadPercent: device.downloadPercent ?? null,
          restricted: device.restricted ?? false,
        })),
    },
    conversations: {
      title: (id) => (id === 'labels' ? 'Print shelf labels' : null),
      open: () => productWould('Open the Conversation'),
    },
    openSettings: (section) => productWould(`Open ${section} Settings`),
    openLink: shell.openLink ?? (async (url) => {
      await url
      productWould('Open the Page in a New Tab')
    }),
    openApp: () => productWould('Open the Link in Its App Here'),
    overlays: appOverlayStore,
    pinia: createPinia(),
  }
}

/** The status the backend answers a plugin's failure with, which a specimen's failure without a reason stands for. */
export const SERVER_FAILED = httpStatusLine(500)

function unknownMethod(method: string): never {
  throw new PluginCallError('unknown_method', `No method "${method}"`)
}

/**
 * A beat, as long as the backend's plugin would take. Not cancelled with
 * the specimen: what follows it changes only the specimen's own state.
 */
function beat(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/**
 * The conversation browser's plugin over the gallery's `browser`, and over
 * `others` on the conversation's other devices: the tab list of each, and
 * each one's tab methods on its own device.
 */
export function browserPlugin(browser: GalleryBrowser, others: readonly GalleryBrowser[] = []): GalleryPlugin {
  const elsewhere = new Map(others.map((other) => [other.device, browserPlugin(other)]))
  async function call(method: string, params: object): Promise<unknown> {
    switch (method) {
      case 'open': {
        const { url } = openTabSchema.parse(params)
        const tab = await browser.newTab(url ?? null)
        // The list that named it, which the work followed by now.
        return { tab: tab.id, list: browser.listed.value.list }
      }
      case 'navigate': {
        const { tab, url } = navigateTabSchema.parse(params)
        return { list: await browser.navigate(tab, url) }
      }
      case 'history': {
        const { tab, action } = tabHistorySchema.parse(params)
        return { list: await browser.history(tab, action) }
      }
      case 'stop': {
        const { tab } = stopTabSchema.parse(params)
        return { list: await browser.stop(tab) }
      }
    }
    return unknownMethod(method)
  }
  return {
    downloading: () => browser.downloading.value,
    followState: () => ({
      // A browser held while the page connects has brought no list yet, as before a feed's first answer.
      value: () => (browser.held.value === 'connecting'
        ? undefined
        : { devices: [browser, ...others].map((each) => each.listed.value) }),
      error: () => null,
      read: () => {},
      stop: () => {},
    }),
    call: async (method, params) => {
      try {
        return await call(method, params)
      } catch (error) {
        // A refusal with its reason, as the backend answers one with 409; one without, as it answers the
        // plugin's own failure.
        if (error instanceof BrowserTabsError) {
          throw error.reason === null
            ? new PluginCallError('plugin_failed', error.message, { type: 'status', status: SERVER_FAILED })
            : new PluginCallError(error.reason, error.message, { type: 'status', status: '409 Conflict' })
        }
        throw error
      }
    },
    streams: { browser: browser.stream },
    on: (device) => elsewhere.get(device),
  }
}

/** The skills a fetch of `origin` finds in the gallery: three, named after the repository, and `review`. */
function fetchedSkills(origin: string): Omit<SourceState['skills'][number], 'enabled'>[] {
  const name = origin.replace(/\/+$/, '').replace(/\.git$/, '').split('/').at(-1) ?? 'skills'
  return [
    { name: `${name}-review`, description: 'Review a change before it lands.', warnings: [], disableModelInvocation: false },
    { name: `${name}-release`, description: 'Cut a release: bump, tag and publish the changelog.', warnings: [], disableModelInvocation: false },
    { name: `${name}-notes`, description: 'Write release notes the user asks for.', warnings: [], disableModelInvocation: true },
    { name: 'review', description: 'Review a change, the way this repository reviews.', warnings: [], disableModelInvocation: false },
  ]
}

/** `state` as the backend's plugin sends it: each skill that is off names the source whose skill of its name is on. */
function withTakenNames(state: SkillsState): SkillsState {
  const on = new Map<string, { origin: string; workspace?: string | null }>()
  for (const source of state.sources) {
    for (const skill of source.skills.filter((candidate) => candidate.enabled)) {
      on.set(skill.name, source)
    }
  }
  for (const skill of state.saved.filter((candidate) => candidate.enabled)) {
    on.set(skill.name, { origin: 'jush', workspace: skill.workspace })
  }
  return {
    ...state,
    saved: state.saved.map((skill) => {
      const taker = skill.enabled ? undefined : on.get(skill.name)
      return { ...skill, takenBy: taker?.origin, takenIn: taker?.workspace ?? undefined }
    }),
    sources: state.sources.map((source) => ({
      ...source,
      skills: source.skills.map((skill) => {
        const taker = skill.enabled ? undefined : on.get(skill.name)
        return { ...skill, takenBy: taker?.origin, takenIn: taker?.workspace ?? undefined }
      }),
    })),
  }
}

/**
 * A repository in the one form the backend's plugin keys sources by: the
 * URL, `owner/repo` on GitHub, with its host in lowercase and without a
 * trailing slash or `.git`.
 */
function galleryRepository(origin: string): string {
  const text = origin.trim()
  const rest = (text.startsWith('https://') ? text : `https://github.com/${text}`).slice('https://'.length)
  const slash = rest.indexOf('/')
  const host = (slash < 0 ? rest : rest.slice(0, slash)).toLowerCase()
  const path = (slash < 0 ? '' : rest.slice(slash + 1)).replace(/\/+$/, '').replace(/\.git$/, '')
  return `https://${host}/${path}`
}

/** A place's name as the backend's plugin says it: Global, or its workspace's. */
function galleryPlace(workspace: string | null | undefined): string {
  return workspace ? workspaceName(galleryWorkspaces.list.find((each) => each.id === workspace) ?? { name: null }) : 'Global'
}

/** A commit id for the gallery's fetches and skill sources. */
export function commitOf(seed: string): string {
  let hash = 0x811c9dc5
  for (const character of seed) {
    hash = Math.imul(hash ^ character.charCodeAt(0), 0x01000193) >>> 0
  }
  return hash.toString(16).padStart(8, '0').repeat(5)
}

/** The shortest key the gallery's Exa accepts: a shorter one is refused, as Exa refuses a key copied in part. */
export const GALLERY_EXA_KEY_LENGTH = 16

/**
 * The web plugin over `state`:
 *
 * - Sign In answers Exa's sign-in page, which the page opens in a new tab, and
 *   the user is signed in as alex@example.com a moment later, as Exa's callback
 *   would.
 * - Sign Out forgets the sign-in.
 * - A key is checked with one search, a beat long: one shorter than {@link
 *   GALLERY_EXA_KEY_LENGTH} is refused, as Exa refuses a key copied in part.
 * - The key in use follows: the key over the sign-in over neither.
 * - Search and fetch switch as the backend would, from their defaults.
 */
export function webPlugin(state: WebState): GalleryPlugin {
  const inUse = (): void => {
    state.inUse = state.key ? 'key' : state.account ? 'account' : 'anonymous'
  }
  return {
    features: reactive({ ...WEB_FEATURES }),
    // A new object at each change, as the backend sends the state anew.
    state: () => ({
      account: state.account ? { ...state.account } : null,
      key: state.key ? { ...state.key } : null,
      inUse: state.inUse,
    }),
    call: async (method, params) => {
      switch (method) {
        case 'sign_in':
          signInSchema.parse(params)
          await beat(300)
          // The tab the page opened comes back signed in.
          void beat(1500).then(() => {
            state.account = { email: 'alex@example.com' }
            inUse()
          })
          return { url: 'https://auth.exa.ai/authorize?client_id=jush&state=gallery' }
        case 'sign_out':
          signOutSchema.parse(params)
          await beat(400)
          state.account = null
          inUse()
          return null
        case 'save_key': {
          const { key } = saveKeySchema.parse(params)
          await beat(900)
          if (key.trim().length < GALLERY_EXA_KEY_LENGTH) {
            throw new PluginCallError('key_refused', 'Exa refused this key')
          }
          state.key = { lastFour: key.trim().slice(-4), unchecked: null }
          inUse()
          return null
        }
        case 'remove_key':
          removeKeySchema.parse(params)
          await beat(300)
          state.key = null
          inUse()
          return null
        default:
          return unknownMethod(method)
      }
    },
  }
}

/** A phone of a gallery device's adb; one it cannot use says neither its system nor its model. */
function phone(nativeId: string, link: PhoneLink, about?: { name: string; os: string }): Simulator {
  return {
    name: about?.name ?? nativeId,
    kind: 'phone',
    platform: 'android',
    model: about?.name ?? '',
    os: about?.os ?? 'Android',
    state: link.trouble ? 'booting' : 'booted',
    nativeId,
    link,
    elsewhere: false,
  }
}

/** What the adb of each gallery device knows: the Mac's phones in each state, one on the PC, and none on the others. */
function galleryPhones(): Map<string, readonly Simulator[]> {
  return new Map([
    ['mac', [
      phone('192.0.2.10:5555', { network: true }, { name: 'Pixel 9', os: 'Android 16' }),
      phone('R5CT60ABCDE', { network: false }, { name: 'Galaxy S25', os: 'Android 16' }),
      phone('192.0.2.11:5555', { network: true, trouble: 'unauthorized' }),
      phone('192.0.2.12:5555', { network: true, trouble: 'offline' }),
    ]],
    ['studio', [phone('192.0.2.20:5555', { network: true }, { name: 'Pixel 8a', os: 'Android 15' })]],
  ])
}

/**
 * The simulators plugin over the settings `state`: human input turns on or
 * off after a beat, and a phone disconnects from its device after one. Reading
 * the phones of the devices of `failing` fails the first time.
 *
 * A phone reads each QR code five seconds after it shows. The PC's network
 * carries no discovery, so a phone paired with it is yet to be connected by its
 * address. The pairing code 000000 has expired, and nothing answers at a port 9.
 */
export function simulatorsPlugin(state: MobileSettings, { failing = [] }: { failing?: readonly string[] } = {}): GalleryPlugin {
  const phones = galleryPhones()
  const fails = new Set(failing)
  /** The phone at `address`, now on the list of the device `on`. */
  function connected(on: string, address: string): object {
    const about = { name: 'Pixel 10', os: 'Android 16' }
    phones.set(on, [...(phones.get(on) ?? []).filter((each) => each.nativeId !== address), phone(address, { network: true }, about)])
    return { nativeId: address, model: about.name, ...about }
  }
  return {
    state: () => ({ ...state }),
    call: async (method, params, _conversation, options) => {
      switch (method) {
        case 'set_human_input': {
          const { enabled } = setHumanInputSchema.parse(params)
          await beat(400)
          state.humanInput = enabled
          return null
        }
        case 'phones': {
          const { on } = phonesOnSchema.parse(params)
          await beat(600)
          if (fails.delete(on)) {
            throw new PluginCallError('device_offline', 'the device is offline', { type: 'status', status: '409 Conflict' })
          }
          return { phones: phones.get(on) ?? [] }
        }
        case 'scan_phone': {
          const { on } = scanPhoneSchema.parse(params)
          await beat(5000)
          options?.signal?.throwIfAborted()
          return on === 'studio' ? { paired: true } : { paired: true, phone: connected(on, '192.0.2.13:41235') }
        }
        case 'pair_phone': {
          const { on, code } = pairPhoneSchema.parse(params)
          await beat(1200)
          if (code === '000000') {
            throw new PluginCallError('pairing_failed', 'adb did not pair', { type: 'status', status: '409 Conflict' })
          }
          return on === 'studio' ? {} : { phone: connected(on, '192.0.2.13:41235') }
        }
        case 'connect_phone': {
          const { on, address } = connectPhoneSchema.parse(params)
          await beat(1200)
          if (address.endsWith(':9')) {
            throw new PluginCallError('phone_unreachable', 'nothing answered', { type: 'status', status: '409 Conflict' })
          }
          return connected(on, address)
        }
        case 'disconnect_phone': {
          const { on, phone: serial } = disconnectPhoneSchema.parse(params)
          await beat(400)
          phones.set(on, (phones.get(on) ?? []).filter((each) => each.nativeId !== serial))
          return { phone: serial }
        }
      }
      return unknownMethod(method)
    },
  }
}

/** Opens Exa's sign-in as the product would: a toast says so. */
export async function openExaSignIn(url: string | Promise<string>): Promise<void> {
  await url
  productWould('Open Exa’s Sign-In Page in a New Tab')
}

/** A version of a saved skill, with each file's text in it. */
type GalleryVersion = VersionState & { texts: Record<string, string> }

function savedVersion(
  number: number,
  name: string,
  savedAt: string,
  by: VersionState['by'],
  note: string,
  before: Record<string, string>,
  texts: Record<string, string>,
  restores?: number,
): GalleryVersion {
  const paths = [...new Set([...Object.keys(before), ...Object.keys(texts)])].sort()
  return {
    number,
    name,
    savedAt,
    by,
    note,
    restores,
    texts,
    changes: paths
      .filter((path) => before[path] !== texts[path])
      .map((path) => ({
        path,
        kind: before[path] === undefined ? ('added' as const) : texts[path] === undefined ? ('removed' as const) : ('modified' as const),
      })),
  }
}

/** The history the gallery gives a saved skill: as many versions as it has, by an agent and by the user, the newest first. */
function savedVersions(skill: SavedSkillState): GalleryVersion[] {
  const text = (steps: readonly string[]) =>
    `---\nname: ${skill.name}\ndescription: ${skill.description}\n---\n\n${steps.map((step, index) => `${index + 1}. ${step}`).join('\n')}\n`
  const steps = ['Read the CSV file.', 'Print the first page.', 'Print the next page.', 'Tell the user how many pages were printed.']
  const script = '#!/bin/sh\nlp -d "$PRINTER" "$1"\n'
  const waits = `${script}until lpstat -p "$PRINTER" | grep -q idle; do sleep 1; done\n`
  const slow = [steps[0]!, steps[1]!, 'Wait until the printer reports idle.', ...steps.slice(2)]
  const kept: { note: string; by: VersionState['by']; texts: Record<string, string>; restores?: number }[] = [
    { note: 'Print shelf labels from a CSV file', by: { kind: 'agent', conversation: 'labels' }, texts: { 'SKILL.md': text(steps.slice(0, 2)), 'scripts/print.sh': script } },
    { note: 'Print every page, and say how many', by: { kind: 'agent', conversation: 'labels' }, texts: { 'SKILL.md': text(steps), 'scripts/print.sh': script, 'assets/sample.png': 'sample' } },
    { note: 'Print without waiting', by: { kind: 'agent', conversation: 'deleted' }, texts: { 'SKILL.md': text(steps.slice(0, 3)), 'scripts/print.sh': script } },
    { note: '', by: { kind: 'user' }, texts: { 'SKILL.md': text(steps), 'scripts/print.sh': script, 'assets/sample.png': 'sample' }, restores: 2 },
    { note: 'Wait for the printer between pages', by: { kind: 'agent', conversation: 'labels' }, texts: { 'SKILL.md': text(slow), 'scripts/print.sh': waits, 'assets/sample.png': 'sample' } },
  ]
  const shown = kept.slice(-skill.version)
  return shown
    .map((version, index) =>
      savedVersion(
        index + 1,
        skill.name,
        new Date(Date.parse(skill.savedAt) - (shown.length - 1 - index) * 26 * 3_600_000).toISOString(),
        version.by,
        version.note,
        shown[index - 1]?.texts ?? {},
        version.texts,
        version.restores,
      ),
    )
    .reverse()
}

/**
 * The skills plugin over `state`:
 *
 * - Adding a source fetches it after a beat, and updating fetches it again.
 * - A skill turns on unless another on has its name, as the backend's plugin
 *   refuses it.
 * - A fetch keeps each known skill on or off and starts a new one on, unless
 *   another skill on has its name or it is never offered to the agent.
 * - A switch is answered after a beat, as the backend writes the change first.
 * - Checking for updates finds none: the fixture's repositories never move.
 * - Device skills turn on or off after a beat; no device is searched.
 * - A saved skill's history is `savedVersions`; a version brought back joins it as the newest.
 */
export function skillsPlugin(state: SkillsState): GalleryPlugin {
  const histories = new Map(state.saved.map((skill) => [skill.id, savedVersions(skill)]))
  const saved = (id: string): SavedSkillState => {
    const found = state.saved.find((candidate) => candidate.id === id)
    if (!found) {
      throw new PluginCallError('skill_not_found', `Jush keeps no skill named "${id}"`)
    }
    return found
  }
  /** Refuses `fetcher` for `origin` as the backend's plugin does. */
  const checkFetcher = (origin: string, fetcher: string | null | undefined): void => {
    if (!fetcher) {
      if (/^[^/:]+@|^ssh:\/\//.test(origin.trim())) {
        throw new PluginCallError('ssh_needs_device', 'An SSH address needs a device to fetch it, with its own keys')
      }
      return
    }
    const device = galleryDevices().find((demo) => demo.device.id === fetcher)?.device
    if (!device) {
      throw new PluginCallError('fetcher_not_found', 'The device that fetches the source is not paired')
    }
    if (device.state !== 'online') {
      throw new PluginCallError('fetcher_offline', `${device.name} is offline`)
    }
  }
  const source = (id: string): SourceState => {
    const found = state.sources.find((candidate) => candidate.id === id)
    if (!found) {
      throw new PluginCallError('source_not_found', `No skill source "${id}"`)
    }
    return found
  }
  async function fetch(id: string): Promise<void> {
    const fetching = source(id)
    fetching.fetching = true
    await beat(900)
    const fetched = state.sources.find((candidate) => candidate.id === id)
    if (!fetched) {
      return
    }
    const known = new Map(fetched.skills.map((skill) => [skill.name, skill.enabled]))
    const taken = new Set(
      state.sources
        .filter((other) => other.id !== id)
        .flatMap((other) => other.skills.filter((skill) => skill.enabled).map((skill) => skill.name)),
    )
    fetched.skills = fetchedSkills(fetched.origin).map((skill) => {
      const wanted = known.get(skill.name) ?? !skill.disableModelInvocation
      const enabled = wanted && !taken.has(skill.name)
      if (enabled) {
        taken.add(skill.name)
      }
      return { ...skill, enabled }
    })
    fetched.commit = commitOf(`${fetched.origin}${Date.now()}`)
    fetched.fetchedAt = new Date().toISOString()
    fetched.failure = null
    fetched.updateAvailable = false
    fetched.fetching = false
  }
  function taken(id: string, names: readonly string[]): void {
    for (const skill of state.saved) {
      if (skill.enabled && names.includes(skill.name) && skill.id !== id) {
        throw new PluginCallError('skill_name_taken', `A skill named “${skill.name}” from jush, in ${galleryPlace(skill.workspace)}, is on. Turn it off first.`)
      }
    }
    for (const other of state.sources) {
      for (const skill of other.skills) {
        if (skill.enabled && names.includes(skill.name) && other.id !== id) {
          throw new PluginCallError('skill_name_taken', `A skill named “${skill.name}” from ${other.origin}, in ${galleryPlace(other.workspace)}, is on. Turn it off first.`)
        }
      }
    }
  }
  return {
    state: () => withTakenNames(state),
    call: async (method, params) => {
      switch (method) {
        case 'add_source': {
          const { origin, workspace, fetcher } = addSourceSchema.parse(params)
          if (!/^(https:\/\/\S+\/\S+|ssh:\/\/\S+\/\S+|[^\s/:@]+@[^\s/:]+:\S+|[\w.-]+\/[\w.-]+)$/.test(origin.trim())) {
            throw new PluginCallError('invalid_origin', `"${origin}" is neither owner/repo, an https URL nor an SSH address`)
          }
          const existing = state.sources.find((candidate) => galleryRepository(candidate.origin) === galleryRepository(origin))
          if (existing) {
            throw new PluginCallError('source_exists', `${origin} is added already, in ${galleryPlace(existing.workspace)}`)
          }
          checkFetcher(origin, fetcher)
          const id = commitOf(origin).slice(0, 12)
          state.sources.push({ id, origin: origin.trim(), workspace, fetcher, fetching: true, updateAvailable: false, skills: [], skipped: [] })
          void fetch(id)
          return { source: id }
        }
        case 'set_fetcher': {
          const { source: id, fetcher } = setFetcherSchema.parse(params)
          checkFetcher(source(id).origin, fetcher)
          source(id).fetcher = fetcher
          void fetch(id)
          return null
        }
        case 'update_source': {
          const { source: id } = sourceCallSchema.parse(params)
          checkFetcher(source(id).origin, source(id).fetcher)
          if (!source(id).fetching) {
            void fetch(id)
          }
          return null
        }
        case 'remove_source': {
          const { source: id } = sourceCallSchema.parse(params)
          source(id)
          state.sources = state.sources.filter((candidate) => candidate.id !== id)
          return null
        }
        case 'set_enabled': {
          const { source: id, skill: name, enabled } = setEnabledSchema.parse(params)
          await beat(400)
          const skill = source(id).skills.find((candidate) => candidate.name === name)
          if (!skill) {
            throw new PluginCallError('skill_not_found', `The source has no skill "${name}"`)
          }
          if (enabled) {
            taken(id, [name])
          }
          skill.enabled = enabled
          return null
        }
        case 'set_source_enabled': {
          const { source: id, enabled } = setSourceEnabledSchema.parse(params)
          await beat(400)
          const skills = source(id).skills
          if (enabled) {
            taken(id, skills.map((skill) => skill.name))
          }
          for (const skill of skills) {
            skill.enabled = enabled
          }
          return null
        }
        case 'set_device_skills': {
          const { enabled } = setDeviceSkillsSchema.parse(params)
          await beat(400)
          state.deviceSkills = enabled
          return null
        }
        case 'saved_history': {
          const { skill } = savedCallSchema.parse(params)
          saved(skill)
          await beat(200)
          return { versions: (histories.get(skill) ?? []).map(({ texts: _texts, ...version }) => version) }
        }
        case 'version_file': {
          const { skill, number, path } = versionFileCallSchema.parse(params)
          saved(skill)
          await beat(200)
          const versions = histories.get(skill) ?? []
          if (path.endsWith('.png')) {
            return { kind: 'binary' }
          }
          const text = (at: number) => versions.find((version) => version.number === at)?.texts[path] ?? ''
          return { kind: 'text', before: text(number - 1), after: text(number) }
        }
        case 'restore_version': {
          const { skill: id, number } = restoreVersionSchema.parse(params)
          const skill = saved(id)
          await beat(400)
          const versions = histories.get(id) ?? []
          const old = versions.find((version) => version.number === number)
          if (!old || number === skill.version) {
            return null
          }
          const before = versions[0]?.texts ?? {}
          skill.version += 1
          skill.savedAt = new Date().toISOString()
          histories.set(id, [
            savedVersion(skill.version, skill.name, skill.savedAt, { kind: 'user' }, '', before, old.texts, number),
            ...versions,
          ])
          return null
        }
        case 'switch_saved': {
          const { skills, enabled } = switchSavedSchema.parse(params)
          await beat(400)
          const found = skills.map(saved)
          if (enabled) {
            for (const skill of found) {
              taken(skill.id, [skill.name])
            }
          }
          for (const skill of found) {
            skill.enabled = enabled
          }
          return null
        }
        case 'move_saved': {
          const { skill, workspace } = moveSavedSchema.parse(params)
          await beat(400)
          saved(skill).workspace = workspace ?? undefined
          return null
        }
        case 'delete_saved': {
          const { skill, versions } = deleteSavedSchema.parse(params)
          if (saved(skill).version !== versions) {
            throw new PluginCallError('version_outdated', `${saved(skill).name}@${saved(skill).version} was saved meanwhile`)
          }
          await beat(400)
          state.saved = state.saved.filter((candidate) => candidate.id !== skill)
          return null
        }
      }
      return unknownMethod(method)
    },
  }
}
