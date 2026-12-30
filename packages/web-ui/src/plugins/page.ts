import type { DeviceState } from '../devices/state'
import type { DeviceMark } from '../devices/mark'
import { t } from './locales/text'
import {
  computed,
  defineComponent,
  h,
  inject,
  onScopeDispose,
  provide,
  shallowRef,
  watch,
  type Component,
  type ComputedRef,
  type InjectionKey,
  type PropType,
} from 'vue'
import { schemaRefusal } from '@jush-ai/protocol'
import type { Pinia } from 'pinia'
import { z } from 'zod'
import { deviceWindowId, type BoundTabKind, type KindOpening, type WindowKind, type TabCommand } from '../agent/tab-kinds/kind'
import type { DeviceArtifact, DeviceDownload } from '../devices/installed'
import type { ChangeSetSource, ReadCallChange } from '../files/changes'
import type { CommitHistorySource } from '../files/history'
import type { Repositories } from '../files/repositories'
import type { TranscriptRequest } from '../files/request-changes'
import type { FileBrowserSource, FileDirectory } from '../files/types'
import { provideOnScreen } from '../files/on-screen'
import { reportDefect, reportError } from '../infra/errors'
import { showToast } from '../infra/toast'
import type { OverlayStore } from '../overlay/overlayStore'
import type { SettingsGroupId, SettingsNavGroup, SettingsNavItem } from '../settings/types'
import type { SidebarEntry } from '../sidebar/types'
import type { IntentName, IntentPayloads, IntentRequest } from './intents'
import { pluginCache, type PluginCache } from './cache'
import { pluginStore, type PluginStore } from './stores'
import type { OpenUserStream } from './streams'
import type { TabPlace } from './place'
import type { Operation } from '../ui/operations'
import type { HeadlineText, SentenceText } from '../ui/ui-text'

export type { KindOpening, WindowKind }

/**
 * A plugin's page: the object it declares with `definePage`, and the page
 * context every component of it reaches through `usePage()`.
 *
 * The shell knows a page only through this object, and a page knows the shell
 * only through its context, which `web` supplies over the backend and the gallery
 * over each specimen's fixtures. A component never names a plugin and cannot
 * reach another plugin's state or calls.
 *
 * Rules of a page:
 *
 * - Everything a page shows is pushed to it, or read when a pushed revision says
 *   it changed: no page polls, and none guesses when to read again.
 * - A state that does not read is reported, never thrown. A component that
 *   throws while it renders stops updating. In development Vue keeps the DOM of
 *   its last render, so a switch that showed its call pending stays pending; in
 *   a production build the component shows nothing. So the context keeps the
 *   last state that read and says why the latest did not. An answer that does
 *   not read fails its call.
 * - A control waits for its own call, and only for it, never for the state the
 *   call causes, and shows the plugin's state when the call succeeds. A call is
 *   an operation of the page, which goes on when the component that showed the
 *   control goes. A control that only sends input to what the user watches, such
 *   as a simulator's Home, waits for nothing: the picture shows the effect.
 * - Tab kinds are data on the page, so the conversation's windows know every
 *   kind of every page the user has on before any opens, and an intent can
 *   open a kind whose window is closed.
 * - Intents are the only way a page opens a tab. A control that opens one asks
 *   first whether any page does, and shows plain text otherwise.
 * - What follows from a tab being created or closed, such as the browser closing
 *   its own tab, is the plugin's work on the backend, never the page's.
 * - What a page keeps live, such as a device's connection and last picture,
 *   lives in its stores (`./stores.ts`), from the plugin's first use while the
 *   user has it on until it is turned off; a component that shows it only
 *   follows it. The windows bind only the pages' kinds and hold no session,
 *   each page's apart, so turning one plugin on or off touches no other's.
 *
 * `web-ui` knows no plugin, no plugin's kind and no plugin's types, imports no
 * Node module, and ships no control-plane transport of its own: it consumes an
 * injected `ConversationClient` and injected plugin services.
 */

/**
 * What came back for a call that failed, which a page says for a reason it has no
 * words for. It is one of:
 *
 * - the backend's answer, by its status line such as `500 Internal Server Error`,
 * - none, as for a network failure or a timeout, or
 * - an answer the page could not read.
 */
export type PluginCallAnswer =
  | { type: 'status'; status: string }
  | { type: 'none' }
  | { type: 'unreadable' }

/**
 * A call the plugin, or the host in front of it, refused: its reason word
 * and message, with the request it came from; or an answer the page could
 * not read, with what of it did not read.
 */
export class PluginCallError extends Error {
  /** The request the refusal answered, which the page shows with it. */
  readonly requestId: string | null
  /** What of an answer did not read, which the page's report carries (`schemaRefusal`). */
  readonly detail: string | undefined

  constructor(
    /** The plugin's snake_case reason, or the host's code when the plugin did not answer. */
    readonly reason: string,
    message: SentenceText,
    readonly answer: PluginCallAnswer = { type: 'none' },
    from: { requestId?: string | null; detail?: string } = {},
  ) {
    super(message)
    this.requestId = from.requestId ?? null
    this.detail = from.detail
  }
}

export interface PluginCallOptions {
  /** How long the call may take; the host's default otherwise. */
  timeoutMs?: number
  signal?: AbortSignal
}

/** Keep the device in a tab's file URL even if it happens to be primary now. */
export function tabFiles(files: ConversationFileService, device: string | null): FileBrowserSource | undefined {
  return device === null ? files.tree?.source : files.deviceSource(device)
}

/** A conversation's files: a product service, whichever page shows them. */
export interface ConversationFileService {
  readonly primaryDevice: string | null
  /** The device's file tree and file contents, while the conversation's device is known. */
  readonly tree: { source: FileBrowserSource; root: string; name?: string } | null
  /** The files of `device`, another device the conversation reaches, as its attachment picker reads them. */
  deviceSource(device: string): FileBrowserSource
  /** Where the conversation's work runs, which a retained edit's paths are relative to. */
  readonly root: string | null
  /**
   * The directories the conversation's agents work in, each once: the main
   * agent's first, then each running subagent's in the order they were
   * spawned. Empty while the conversation's directory is not known.
   */
  readonly directories: readonly FileDirectory[]
  /**
   * The uncommitted changes of the working tree under `directory`, on the
   * conversation's device; the conversation's own without one.
   */
  changes(directory?: string): ChangeSetSource
  /**
   * The history of the repository the working tree under `directory` is
   * in, the conversation's without one (`packages/web-ui/src/files/history.ts`);
   * null while the conversation's device is not known.
   */
  history(directory?: string): CommitHistorySource | null
  /**
   * The repositories the conversation's directory is in or holds, and those
   * where its agents changed files (`packages/web-ui/src/files/repositories.ts`);
   * null until a component shows them and the device has answered. A device that
   * cannot list them lists none.
   */
  repositories(): Repositories | null
  /**
   * The calling component shows the repositories: the service asks the device
   * while the component is on screen, and again as the agents change files in
   * a folder it did not ask about, until the component's scope ends.
   */
  showRepositories(): void
  /** The two sides of one retained edit, by the blobs that hold them. */
  readonly edit: ReadCallChange
  /**
   * A request of the agent `node` (null for the conversation's own), with the files
   * its calls changed, as the agent's transcript holds it now. It is derived as it
   * is read, never stored (`crates/agent-store/src/changes.rs`).
   *
   * Null while the transcript does not hold it.
   */
  request(node: string | null, request: string): TranscriptRequest | null
  /**
   * The calling component shows the working tree under the directory `directory()`
   * names, read at each change, the conversation's when it names none, and none
   * while it is null, as while the view waits to learn which one it shows.
   *
   * The service follows the device's reports for it and keeps `changes` of it current
   * until the component's scope ends.
   */
  showChanges(directory?: () => string | undefined | null): void
}

/** Opening intents. */
export interface IntentService {
  /** Opens `request` in the window of the kind that opens it; what the windows already show stays as it is (`openIntent`). */
  open(conversation: string, request: IntentRequest): void
  /** Whether any page the user has on opens `intent`; a control that would open it shows only then. */
  canOpen(intent: IntentName): boolean
}

/** One plugin's state of one conversation, as the host follows it. */
export interface StateFeed {
  /** The state last read, read reactively; undefined before the first answer. */
  value(): unknown
  /** Why the last read failed, until one succeeds. */
  error(): PluginCallError | null
  /** Reads the state again now, as a Retry does. */
  read(): void
  stop(): void
}

/** What the page around the shell supplies for every page. */
/** A paired device of the user's, as a page draws it: as every device is, with its mark and state (`devices/DeviceIcon.vue`). */
export interface PageDevice {
  id: string
  name: string
  state: DeviceState
  mark: DeviceMark | null
  /** How far the download of its next runner has come, while one moves. */
  downloadPercent: number | null
  /** Restricted devices are attach-only and cannot fetch skills or run account RPCs. */
  restricted?: boolean
}

/** A workspace of the user's, as a page names it. */
export interface PageWorkspace {
  id: string
  /** Its name in the page's language. */
  name: string
}

export interface PageHost {
  /**
   * The product's pages, whichever plugins the user has on: a reply drawn
   * while a plugin is off still has its blocks' places, which the plugin's
   * component tells it is off.
   */
  pages(): readonly AnyPluginPage[]
  /**
   * Where `plugin`'s reply block `tag` of `id` loads as a page of its own, its
   * document in a sandboxed frame (`crates/backend-http/src/blocks.rs`).
   */
  blockDocument(plugin: string, tag: string, id: string): string
  /**
   * The block `plugin`'s page draws for a Markdown document's fenced block
   * `jush-<tag>` holding `source` (`crates/backend-http/src/sources.rs`);
   * null for a source the plugin does not draw, which the document shows as
   * its code.
   */
  sourceBlock(plugin: string, tag: string, source: string): Promise<DrawnSourceBlock | null>
  /** Where the block `sourceBlock` answered `id` for loads as a page of its own, as `blockDocument` says of a reply block. */
  sourceDocument(plugin: string, tag: string, id: string): string
  /** The plugin's user state as the product state holds it, read reactively; undefined while there is none. */
  userState(plugin: string): unknown
  /** Whether the user has `plugin` on, read reactively. */
  enabled(plugin: string): boolean
  /**
   * Whether the user has each of `plugin`'s features on, by its id, read
   * reactively; none until the product state names the plugin.
   */
  features(plugin: string): Readonly<Record<string, boolean>>
  /**
   * Turns `plugin`'s `feature` on or off: the switch shows the choice at
   * once, and a refusal turns it back and says so in a toast.
   */
  setFeature(plugin: string, feature: string, enabled: boolean): Promise<void>
  /** Follows the plugin's state of `conversation`, by its revision, until `stop`. */
  followState(plugin: string, conversation: string): StateFeed
  /**
   * Calls `method` of `plugin` for the user, or for `conversation` and its
   * `device`, and answers its JSON result. A refusal rejects with a
   * `PluginCallError`.
   *
   * - Server methods wait for the backend. A control of one device can use
   *   a direct channel; a write sent without an answer must never be repeated.
   * - An abort ends the call but cannot undo a write already sent.
   */
  call(
    plugin: string,
    method: string,
    params: object,
    conversation: DeviceScope | null,
    options?: PluginCallOptions,
  ): Promise<unknown>
  /** The user stream `name` on a device of a conversation. */
  stream(name: string, on: DeviceScope): OpenUserStream
  /** What a device of a conversation holds of `plugin`'s packages, read reactively. */
  installed(plugin: string, on: DeviceScope): readonly DeviceArtifact[]
  /** What a device of a conversation downloads of `plugin`'s packages now, read reactively. */
  downloading(plugin: string, on: DeviceScope): readonly DeviceDownload[]
  /** Whether a device of a conversation is the user's Cloud while it does not run, read reactively. */
  deviceStarting(on: DeviceScope): boolean
  /** What a device of a conversation is called, as the user's devices name it, read reactively. */
  deviceName(on: DeviceScope): string
  files(conversation: string): ConversationFileService
  intents: IntentService
  /** The work tabs of one conversation. */
  work: {
    /** The `data` of the work's tabs of `kind`, as saved, on `device` when it names one. */
    tabs(conversation: string, kind: string, device?: string | null): unknown[]
    /**
     * Brings the window of the tab `id` of `kind` to the front on it, as a
     * browser selects the tab a click opened; a tab the work does not have
     * yet is shown once it arrives.
     */
    select(conversation: string, kind: string, id: string): void
    /**
     * Whether the web browser's Back or Forward would stay in the
     * conversation's windows, read reactively: an address bar in a window
     * offers it only then.
     */
    canGo(conversation: string, direction: HistoryDirection): boolean
    /** The web browser's Back or Forward, as the work's address bar takes it. */
    go(direction: HistoryDirection): void
  }
  /** The user's workspaces, read reactively. */
  workspaces: {
    /** Every workspace, in the user's order. */
    list(): readonly PageWorkspace[]
    /** The workspace of the tab the page is in. */
    current(): string | null
  }
  /** The user's paired devices, read reactively. */
  devices: {
    /** Every paired device, in the user's order. */
    list(): readonly PageDevice[]
  }
  /** The user's conversations, read reactively. */
  conversations: {
    /** The conversation's title; null for one the sidebar does not list, such as a deleted one. */
    title(id: string): string | null
    /** Shows the conversation in place of the one shown, and closes the settings. */
    open(id: string): void
  }
  /** Opens a section of the settings dialog, such as `devices`. */
  openSettings(section: string): void
  /** The shell's Pinia, which holds the plugins' stores. */
  pinia: Pinia
  /**
   * Opens a web page in a new tab, such as a vendor's sign-in.
   *
   * Call it in the click's handler with the URL or a promise of the URL a call will
   * answer. The tab opens at once, so no popup blocker stops it, and goes to the URL
   * when it arrives, or closes when the call fails, whose failure the returned
   * promise carries.
   */
  openLink(url: string | Promise<string>): Promise<void>
  /**
   * Opens a link to an app, such as `chat://…`, on the computer or phone the user
   * looks from, as a page's link to one would. A link a page runs or loads itself,
   * such as `javascript:` or `https:`, is refused with an error.
   */
  openApp(url: string): void
  overlays: OverlayStore
}

/** A step of the web browser's history: Back or Forward. */
export type HistoryDirection = 'back' | 'forward'

/**
 * How a tab's content asks for its next `data`. By default the update is a
 * move to another place, such as another file, which is a step of the web
 * browser's history; `replace` says it changes only how the same place is
 * seen, such as Preview or Source, or what the tab holds beside its place,
 * and the address changes in place.
 */
export interface TabUpdate {
  replace?: boolean
}

/** A plugin's state, validated with the page's schema: null until it arrives. */
export interface PluginState<T> {
  /** The last state that read with the page's schema. */
  readonly value: ComputedRef<T | null>
  /** Why the last read failed, or the last state did not read, until one succeeds. */
  readonly error: ComputedRef<PluginCallError | null>
  /** Reads the state again now. */
  read(): void
}

/**
 * A conversation and the device of it a call, a stream or a package is of:
 * `device` null for its primary device, whichever that is now.
 */
export interface DeviceScope {
  conversation: string
  device: string | null
}

/** The page's plugin for one conversation, and one device of it. */
export interface ConversationPlugin {
  /** The conversation state, followed while the calling scope lives. */
  state<T>(schema: z.ZodType<T>): PluginState<T>
  /** Calls a method of the conversation scope. */
  call<T>(method: string, params: object, result: z.ZodType<T>, options?: PluginCallOptions): Promise<T>
  stream(name: string): OpenUserStream
  /** What the device holds of the plugin's packages, kept while it is offline. */
  readonly installed: ComputedRef<readonly DeviceArtifact[]>
  /** What the device downloads of the plugin's packages now, and how far each came. */
  readonly downloading: ComputedRef<readonly DeviceDownload[]>
  /**
   * Whether the device is the user's Cloud while it does not run: work the
   * user starts there waits for it to start first.
   */
  readonly deviceStarting: ComputedRef<boolean>
  /** What the conversation's primary device is called, such as its name or the Cloud. */
  readonly deviceName: ComputedRef<string>
}

/** The page's own plugin. */
export interface PagePlugin {
  /**
   * The user state, from the product state: the last one that read with
   * the page's schema. One that does not read is reported to the user.
   */
  state<T>(schema: z.ZodType<T>): ComputedRef<T | null>
  /** Whether the user has the plugin on, as a reply block that shows while it is off reads. */
  readonly enabled: ComputedRef<boolean>
  /** Whether the user has each of the plugin's features on, by its id; none until they arrive. */
  readonly features: ComputedRef<Readonly<Record<string, boolean>>>
  /** Turns one of the plugin's features on or off, as {@link PageHost.setFeature} does. */
  setFeature(feature: string, enabled: boolean): Promise<void>
  /** Calls a method of the user scope. */
  call<T>(method: string, params: object, result: z.ZodType<T>, options?: PluginCallOptions): Promise<T>
  /** The plugin for the conversation `id` and its `device`, its primary device without one. */
  conversation(id: string, device?: string | null): ConversationPlugin
  /** Where the page's reply block `tag` of `id` loads as a page of its own. */
  blockDocument(tag: string, id: string): string
}

/** What every component of a page reaches. */
export interface PageContext {
  readonly plugin: PagePlugin
  readonly intents: IntentService
  /** The work tabs of the page's own kinds. */
  readonly work: PageHost['work']
  readonly settings: { open(section: string): void }
  /** The user's workspaces and the tab's, read reactively. */
  readonly workspaces: PageHost['workspaces']
  /** The user's paired devices, read reactively. */
  readonly devices: PageHost['devices']
  /** The user's conversations: their titles, and opening one. */
  readonly conversations: PageHost['conversations']
  /** Opens a web page in a new tab, or a link to an app here, as {@link PageHost} does. */
  readonly links: { open(url: string | Promise<string>): Promise<void>; openApp(url: string): void }
  readonly errors: {
    /** An error the user sees; a call its caller dropped is none. */
    report(message: HeadlineText, error: unknown): void
    /** A defect of the page itself, which the console shows, and a toast does when the user chose to see defects; a call its caller dropped is none. */
    defect(message: string, error: unknown): void
  }
  readonly overlays: OverlayStore
  files(conversation: string): ConversationFileService
  /** The plugin's store `store`, made at its first use (`./stores.ts`). */
  store<T extends object>(store: PluginStore<T>): T
  /** The plugin's disk cache (`./cache.ts`). */
  readonly cache: PluginCache
  /**
   * The page's operation of the plugin's `action` on what `key` names, such as
   * `operation('set_source_enabled', source)` for a skill source's switch.
   *
   * A control given it shows the call working whenever it is drawn, its component
   * gone and drawn again included, and a press while it runs starts nothing.
   */
  operation(action: string, key: string): Operation
}

/** A kind's tab as the page's functions see it. */
export interface KindTab {
  conversation: string
  /**
   * The device of a per-device window's kind (`WindowKind.perDevice`), whose
   * tabs alone it shows; null for any other kind, whose tabs follow the
   * conversation's primary device or name their own (`device` of a content).
   */
  device: string | null
  /** The page's context, whose stores hold what the page keeps live (`./stores.ts`). */
  page: PageContext
}

/**
 * A tab kind, declared once on its page. Its functions are methods, so kinds of different
 * data fit one list.
 */
export interface TabKind<Data, Opens = Data> {
  /** Its id, unique across plugins. */
  kind: string
  /** A tab's `data`, checked where saved state enters the page. */
  schema: z.ZodType<Data>
  /**
   * The window its tabs open in, which the kinds of one window share, as the
   * same object: Media's and an attachment's tabs open in Attachments.
   */
  window: WindowKind
  /**
   * The data of a new tab, which the window's + and the taskbar's + open;
   * without it the kind opens tabs only by intents. Never for a pinned kind.
   */
  start?(): Opens
  /**
   * Has the kind's plugin make the tab `opens` asks for, which the window's +
   * (`start`) or an intent (`intents`) gives, in place of the work creating
   * it: the kind of a device's live tabs, which only the device makes, and
   * whose `Opens` is what it asks the device for. The tab comes with the work
   * once the device has it; until then it is one of `openings`.
   */
  open?(opens: Opens, tab: KindTab): void
  /**
   * The tabs the kind's plugin opens for the user on this page, oldest first,
   * read reactively, each with the work tab it becomes once the device made
   * it. Each stands in its window's strip from the click, selected, as a web
   * browser's new tab does, and the work's tab takes its place once the work
   * holds it. One that ends without a tab, refused or closed, leaves it.
   */
  openings?(tab: KindTab): readonly KindOpening[]
  /** Ends the opening `key`, which its tab's Close does: it is `cancelled` from then on. */
  cancel?(key: string, tab: KindTab): void
  title(data: Data, tab: KindTab): string
  /**
   * What the tab's pane says it reads while it waits for what it shows
   * (`agent/pane-ready.ts`), such as a file's name; without it, its title.
   */
  subject?(data: Data, tab: KindTab): string
  /**
   * What makes a tab of a kind that is not pinned the one it is, such as an
   * attachment's number: an intent whose new data has the key of a tab the strip
   * holds selects that tab instead of adding another.
   *
   * Without it, each intent adds a tab, as a browser opens each link in a tab of its
   * own.
   */
  key?(data: Data): string
  /**
   * The device whose thing a tab an intent opens shows, which the work's tab
   * names, as a file of another device is; without it, the tab follows the
   * conversation's primary device. A kind of a device's own windows
   * (`WindowKind.perDevice`) has its plugin name the device instead.
   */
  deviceOf?(data: Data): string
  /** The strip's mark. Props: `data`. */
  mark: Component
  /**
   * A picture the strip shows in place of the mark, such as a web page's
   * icon, as an image URL; null while there is none. Read reactively.
   */
  icon?(data: Data, tab: KindTab, id: string): string | null
  /**
   * Whether the tab `id` is at work, such as a page that loads, read
   * reactively: the strip shows a spinner in place of its mark meanwhile.
   */
  busy?(data: Data, tab: KindTab, id: string): boolean
  /**
   * The tab's content.
   *
   * - Props: `conversation`, `device`, the tab's device or null for the
   *   primary device's, `tabId`, `data`, and `shown`, whether the tab is the
   *   one its window shows, on screen. What it keeps live beyond its mount is
   *   in its page's stores.
   * - Emits `update` with the tab's next `data` and, for a change that is no
   *   step of the history, a `TabUpdate` that says so; and `close` to have its
   *   window close the tab as its user would.
   */
  content: Component
  /**
   * The kind is its window's one view, such as Files, there in every
   * conversation, which is never created, closed or saved; its data starts
   * here and lives in the page's memory. Its id is the kind's id.
   */
  pinned?: { data(): Data }
  /**
   * Where the pinned tab is, which the page's address holds while its window
   * is in front (`./place.ts`); without it the address names the tab alone. A
   * tab that is not pinned is named by its id, which says where it is.
   */
  place?: TabPlace<Data>
  /**
   * What the tab's menu offers before its Close commands, such as a
   * browser tab's Reload, read when the menu opens.
   */
  commands?(data: Data, tab: KindTab, id: string): readonly TabCommand[]
  /**
   * How many times something asked that the user see the tab, from its
   * data. When the count rises above the one the page last applied for the
   * tab, its window comes to the front on it, open or closed before.
   */
  shows?(data: Data): number
  /** What the strip shows after a pinned tab's title, such as its counts. Props: `conversation`, `data`. */
  badge?: Component
  /**
   * The rows of its window's entry in the taskbar's Open, as a submenu's
   * `MenuItem`s, such as the simulators a device has. Props: `conversation`,
   * and `device` as `KindTab.device`. Emits `opened` once the user chose one,
   * which shows the window.
   */
  openMenu?: Component
  /**
   * The content of an opening's tab, such as a simulator that boots. Props:
   * `conversation`, `device` as `KindTab.device`, `opening`, its key, and
   * `shown`, whether its window is on screen.
   */
  opening?: Component
  /**
   * The intents it opens: for each, the data its tab shows next, from the
   * payload and what it shows now, or what `open` asks for.
   */
  intents?: {
    file?(payload: IntentPayloads['file'], current: Data | null): Opens
    deviceFile?(payload: IntentPayloads['deviceFile'], current: Data | null): Opens
    edit?(payload: IntentPayloads['edit'], current: Data | null): Opens
    commit?(payload: IntentPayloads['commit'], current: Data | null): Opens
    branch?(payload: IntentPayloads['branch'], current: Data | null): Opens
    attachment?(payload: IntentPayloads['attachment'], current: Data | null): Opens
    media?(payload: IntentPayloads['media'], current: Data | null): Opens
    web?(payload: IntentPayloads['web'], current: Data | null): Opens
  }
}

export interface PluginSettingsSection {
  /** The rail's group it joins. */
  group: SettingsGroupId
  item: SettingsNavItem
  component: Component
  /**
   * The section also has an entry in the sidebar's top group, with its
   * item's icon and label, that opens it.
   */
  sidebar?: true
}

/**
 * A comment mark a reply block paints on its own rendered text: offsets in
 * its text, its quote and the text around it, by which the block finds the
 * words again once its text changed (`matchQuote`), and whether the comment
 * has already been sent.
 */
export interface ReplyBlockMark {
  id: string
  start: number
  end: number
  quote: string
  prefix: string
  suffix: string
  sent: boolean
}

/**
 * A text selection reported by a reply block (for example from a sandboxed
 * frame whose selection the host document cannot read directly).
 */
export interface ReplyBlockSelection {
  /** Character offsets in the block's rendered text (`end > start`). */
  start: number
  end: number
  /** The selected text as the user reads it. */
  quote: string
  /**
   * The block's text just before and just after the selection, which the
   * comment keeps (`QUOTE_CONTEXT` characters each at most).
   */
  prefix: string
  suffix: string
  /** The block's title now, naming the block in the sent comment. */
  title: string
  /** Bounding box of the selection in host viewport coordinates. */
  rect: () => DOMRect
  /** Host element anchoring the floating comment field for updates. */
  element: Element
  /** Whether a pointer button is currently dragging the selection. */
  pressing: boolean
  /** Clears the selection inside the block. */
  clear: () => void
}

/**
 * Commenting bridge handed by the shell to a reply block's component while the
 * transcript takes comments: the shell owns the comment field and the boxes
 * under the block, and the block bridges only its selection and inline marks.
 */
export interface ReplyBlockCommenting {
  /** Waiting and sent comments standing on this reply block, in order. */
  readonly marks: ComputedRef<readonly ReplyBlockMark[]>
  /** The pending comment reveal for this reply block, cleared once consumed. */
  readonly revealed: ComputedRef<{ id: string; seq: number } | null>
  /** Marks reveal `seq` as handled so it does not replay on later updates or reloads. */
  consumeReveal: (seq: number) => void
  /** Reports the block's active text selection, or null when collapsed/cleared. */
  select: (selection: ReplyBlockSelection | null) => void
  /** Tells the shell whether a primary pointer press inside the block is down. */
  pointer: (down: boolean) => void
}

/**
 * A block a page draws in a reply: the reply's line `<tag id="w1" />`
 * (`markdown/reply-block.ts`) is the place of `component`, with the page's
 * context, and the props `id`, the line's id, and `facts`, what its plugin
 * answered for the block and the transcript brought with the reply, null for
 * a block the user does not have or whose facts did not come; `share`,
 * which opens the share dialog for the block alone under a title, absent
 * where the page cannot share, as on a share; `comments`, the commenting
 * bridge while the transcript takes comments and the block is not drawn
 * whole; and `whole`, true where the block is drawn alone filling its box,
 * as a reply block's share shows it.
 *
 * A Markdown document's fenced block `jush-<tag>` is the place of the same
 * component, for a tag whose plugin draws one from its source
 * (`SourceBlockScope`): `id` is the ID its source answered, `number` its
 * place among the document's blocks of its tag, from 1, which names it where
 * it has no title of its own, and it has no `share`.
 */
export interface ReplyBlock {
  /** A lowercase word that no HTML element and no other page's block has, such as `widget`. */
  tag: string
  component: Component
  /**
   * The title `facts` give the block, null for a block without one: a
   * comment on a block a document draws finds its block again by it, after
   * blocks were added or taken out before it.
   */
  title?: (facts: unknown) => string | null
}

/** What a page contributes to the shell. */
export interface PluginPage {
  /** Its plugin's id, imported from its generated module. */
  plugin: string
  /** A section of the settings dialog. */
  settings?: PluginSettingsSection
  /** The kinds of tab it shows in the conversation's windows. */
  kinds?: readonly TabKind<unknown>[]
  /** The blocks it draws in replies. */
  blocks?: readonly ReplyBlock[]
}

/** A page, checked: its kinds' ids and its blocks' tags are its own once. */
export function definePage(page: PluginPage): PluginPage {
  for (const [what, names] of [['kind', (page.kinds ?? []).map((kind) => kind.kind)], ['block', (page.blocks ?? []).map((block) => block.tag)]] as const) {
    const repeated = names.find((name, index) => names.indexOf(name) !== index)
    if (repeated !== undefined) {
      throw new Error(`the page of ${page.plugin} declares the ${what} ${repeated} twice`)
    }
  }
  return page
}

/** A reply block and the page it is of. */
export interface PageBlock {
  page: AnyPluginPage
  block: ReplyBlock
}

/**
 * The reply blocks of the product's pages, by their tags; none where no page
 * host is, as in a page without plugins.
 */
export function useReplyBlocks(): ComputedRef<ReadonlyMap<string, PageBlock>> {
  const host = inject(PAGE_HOST, null)
  return computed(() => new Map((host?.pages() ?? []).flatMap((page) => (page.blocks ?? []).map((block) => [block.tag, { page, block }] as const))))
}

/** What a source a Markdown document's block holds draws as: the ID its document loads by, and its facts, as a reply block's. */
export interface DrawnSourceBlock {
  id: string
  facts: unknown
}

/**
 * The reply blocks of the pages of the plugins the user has on, by their
 * tags, and what a Markdown document's fenced block `jush-<tag>` of one draws
 * as (`PageHost.sourceBlock`); none where no page host is. A document shows
 * the fences of a plugin that is off as their code, and draws them once it is
 * on again.
 */
export function useSourceBlocks(): {
  blocks: ComputedRef<ReadonlyMap<string, PageBlock>>
  read(plugin: string, tag: string, source: string): Promise<DrawnSourceBlock | null>
} {
  const host = inject(PAGE_HOST, null)
  const replyBlocks = useReplyBlocks()
  return {
    blocks: computed(() => new Map([...replyBlocks.value].filter(([, block]) => host?.enabled(block.page.plugin)))),
    read: (plugin, tag, source) => host?.sourceBlock(plugin, tag, source) ?? Promise.resolve(null),
  }
}

/** Any page, as the registry lists them. */
export type AnyPluginPage = PluginPage

const PAGE_HOST: InjectionKey<PageHost> = Symbol('page-device')
const PAGE_CONTEXT: InjectionKey<PageContext> = Symbol('page-context')
/**
 * Whether the blocks below are those a Markdown document draws from their
 * sources (`SourceBlockScope`), whose documents load from where the backend
 * holds a source's, not from a reply block's.
 */
const FROM_SOURCES: InjectionKey<boolean> = Symbol('from-sources')

/** Gives the components below the host every page's context is made over. */
export function providePageHost(host: PageHost): void {
  provide(PAGE_HOST, host)
}

/** The host the page around the component supplied. */
export function usePageHost(): PageHost {
  const host = inject(PAGE_HOST, null)
  if (!host) {
    throw new Error('A plugin page is shown without a page host')
  }
  return host
}

/** Whether `error` is the abort of a call whose caller went away. */
function dropped(error: unknown): boolean {
  return error instanceof DOMException && error.name === 'AbortError'
}

/** The context of the page whose component calls it. */
export function usePage(): PageContext {
  const context = inject(PAGE_CONTEXT, null)
  if (!context) {
    throw new Error('usePage() is called outside a plugin page')
  }
  return context
}

/** Gives the components below the page's context. */
export function providePage(context: PageContext): void {
  provide(PAGE_CONTEXT, context)
}

/** The failure of a value that does not read with its schema: `reason`, and what did not read. */
function unreadable(reason: string, error: z.ZodError): PluginCallError {
  const refusal = schemaRefusal(error)
  return new PluginCallError(reason, refusal, { type: 'unreadable' }, { detail: refusal })
}

/**
 * `raw` read with `schema` while the calling scope lives: the last state that read,
 * null while there is none, and why the latest did not read, until one does.
 *
 * A state that does not read never reaches the page's components, and the last one
 * that read stays shown.
 */
function readState<T>(raw: () => unknown, schema: z.ZodType<T>) {
  const value = shallowRef<T | null>(null)
  const refusal = shallowRef<PluginCallError | null>(null)
  watch(
    raw,
    (next) => {
      if (next === undefined) {
        value.value = null
        refusal.value = null
        return
      }
      const read = schema.safeParse(next)
      if (read.success) {
        value.value = read.data
        refusal.value = null
        return
      }
      refusal.value = unreadable('unreadable_state', read.error)
    },
    { immediate: true, flush: 'sync' },
  )
  return { value, refusal }
}

/**
 * Calls `method` of `plugin` over `host` and validates its result: an
 * answer the page cannot read fails the call, as a refusal does.
 */
async function validatedCall<T>(
  host: PageHost,
  plugin: string,
  method: string,
  params: object,
  result: z.ZodType<T>,
  conversation: DeviceScope | null,
  options?: PluginCallOptions,
): Promise<T> {
  const read = result.safeParse(await host.call(plugin, method, params, conversation, options))
  if (!read.success) {
    throw unreadable('unreadable_answer', read.error)
  }
  return read.data
}

/** `plugin` for a device of a conversation, `on`, over `host`. */
function conversationPlugin(host: PageHost, plugin: string, on: DeviceScope): ConversationPlugin {
  return {
    state<T>(schema: z.ZodType<T>): PluginState<T> {
      const feed = host.followState(plugin, on.conversation)
      onScopeDispose(() => feed.stop())
      const state = readState(() => feed.value(), schema)
      return {
        value: computed(() => state.value.value),
        error: computed(() => feed.error() ?? state.refusal.value),
        read: () => feed.read(),
      }
    },
    call: (method, params, result, options) =>
      validatedCall(host, plugin, method, params, result, on, options),
    stream: (name) => host.stream(name, on),
    installed: computed(() => host.installed(plugin, on)),
    downloading: computed(() => host.downloading(plugin, on)),
    deviceStarting: computed(() => host.deviceStarting(on)),
    deviceName: computed(() => host.deviceName(on)),
  }
}

/**
 * The readers of one plugin's user state over one host that cannot read it now.
 *
 * The refusal is one fact however many components read the state. It is told once,
 * when the first reader stops reading, and told again only after every reader read
 * again or went.
 */
class UserStateRefusals {
  private refusing = 0

  constructor(private readonly plugin: string) {}

  begin(refusal: PluginCallError | null): void {
    this.refusing += 1
    if (this.refusing === 1) {
      // What did not read is for a developer, in the console.
      reportError(t('dataUnreadable'), refusal, {
        site: 'dataUnreadable',
        userVisible: true,
        message: t('reloadMayHelp'),
        detail: `the user state of the ${this.plugin} plugin`,
      })
    }
  }

  end(): void {
    this.refusing -= 1
  }
}

const refusalsByDevice = new WeakMap<PageHost, Map<string, UserStateRefusals>>()

/** The refusals of `plugin`'s user state over `host`, which all its readers share. */
function userStateRefusals(host: PageHost, plugin: string): UserStateRefusals {
  let byPlugin = refusalsByDevice.get(host)
  if (!byPlugin) {
    byPlugin = new Map()
    refusalsByDevice.set(host, byPlugin)
  }
  let refusals = byPlugin.get(plugin)
  if (!refusals) {
    refusals = new UserStateRefusals(plugin)
    byPlugin.set(plugin, refusals)
  }
  return refusals
}

/**
 * Each page host's number, which keeps its plugins' operations its own: the
 * product has one host, the gallery one for each specimen, which is a page
 * of its own.
 */
const hostNumbers = new WeakMap<PageHost, number>()
let devicesNumbered = 0

function deviceNumber(host: PageHost): number {
  let number = hostNumbers.get(host)
  if (number === undefined) {
    number = ++devicesNumbered
    hostNumbers.set(host, number)
  }
  return number
}

/**
 * The context of `page` over `host`: its own plugin, and the work tabs of its
 * own kinds. Its blocks' documents load as a reply's do, or, `fromSources`,
 * as the blocks a Markdown document draws from their sources do.
 */
export function pageContext(host: PageHost, page: AnyPluginPage, fromSources = false): PageContext {
  const own = (kind: string) => {
    if (!(page.kinds ?? []).some((candidate) => candidate.kind === kind)) {
      throw new Error(`the page of ${page.plugin} has no kind ${kind}`)
    }
  }
  // A call its caller dropped, as a window that closed, failed nothing anyone
  // waits for: neither a toast nor the console says anything of it.
  const errors: PageContext['errors'] = {
    report: (message, error) => {
      if (!dropped(error)) {
        reportError(message, error, { site: `plugin.${page.plugin}.failed`, userVisible: true })
      }
    },
    defect: (message, error) => {
      if (!dropped(error)) {
        reportDefect(`plugin.${page.plugin}.defect`, message, error)
      }
    },
  }
  const context: PageContext = {
    plugin: {
      state<T>(schema: z.ZodType<T>) {
        const state = readState(() => host.userState(page.plugin), schema)
        // The user state has no place of its own on a page, so the page
        // says once, in a toast, that it stopped reading it, however many
        // components read it (`userStateRefusals`).
        const refusals = userStateRefusals(host, page.plugin)
        let counted = false
        const settle = (refused: boolean) => {
          if (refused === counted) {
            return
          }
          counted = refused
          if (refused) {
            refusals.begin(state.refusal.value)
          } else {
            refusals.end()
          }
        }
        watch(() => state.refusal.value !== null, settle, { immediate: true, flush: 'sync' })
        onScopeDispose(() => settle(false))
        return computed(() => state.value.value)
      },
      enabled: computed(() => host.enabled(page.plugin)),
      features: computed(() => host.features(page.plugin)),
      setFeature: (feature, enabled) => host.setFeature(page.plugin, feature, enabled),
      call: (method, params, result, options) =>
        validatedCall(host, page.plugin, method, params, result, null, options),
      conversation: (id, device = null) => conversationPlugin(host, page.plugin, { conversation: id, device }),
      blockDocument: (tag, id) =>
        fromSources ? host.sourceDocument(page.plugin, tag, id) : host.blockDocument(page.plugin, tag, id),
    },
    intents: host.intents,
    work: {
      tabs(conversation, kind, device) {
        own(kind)
        return host.work.tabs(conversation, kind, device)
      },
      select(conversation, kind, id) {
        own(kind)
        host.work.select(conversation, kind, id)
      },
      canGo: (conversation, direction) => host.work.canGo(conversation, direction),
      go: (direction) => host.work.go(direction),
    },
    settings: { open: (section) => host.openSettings(section) },
    workspaces: host.workspaces,
    devices: host.devices,
    conversations: host.conversations,
    links: { open: (url) => host.openLink(url), openApp: (url) => host.openApp(url) },
    errors,
    overlays: host.overlays,
    files: (conversation) => host.files(conversation),
    store: (store) => pluginStore(host.pinia, deviceNumber(host), page.plugin, store, context),
    cache: pluginCache(page.plugin),
    operation: (action, key) => ({ action, target: `plugin:${deviceNumber(host)}:${page.plugin}:${key}` }),
  }
  return context
}

/** The component of a page with the page's context below it, made once for the page it was given. */
const PageScopeBody = defineComponent({
  props: {
    page: { type: Object as PropType<AnyPluginPage>, required: true },
    component: { type: [Object, Function] as PropType<Component>, required: true },
    props: { type: Object as PropType<Record<string, unknown>>, default: () => ({}) },
  },
  setup(props) {
    providePage(pageContext(usePageHost(), props.page, inject(FROM_SOURCES, false)))
    return () => h(props.component, props.props)
  },
})

/**
 * Shows `component` of a page with the page's context below it. A scope
 * shown for another page is a new one, so a component never reads the
 * context, or keeps the effects, of the page that was shown before it.
 */
export const PageScope = defineComponent({
  props: {
    page: { type: Object as PropType<AnyPluginPage>, required: true },
    component: { type: [Object, Function] as PropType<Component>, required: true },
    props: { type: Object as PropType<Record<string, unknown>>, default: () => ({}) },
  },
  setup(props) {
    return () => h(PageScopeBody, { key: props.page.plugin, ...props })
  },
})

/**
 * Shows `component` of a page as a block a Markdown document draws from its
 * source, as `PageScope` shows it: its document loads from where the backend
 * holds a source's (`PageHost.sourceDocument`), not from a reply block's.
 */
export const SourceBlockScope = defineComponent({
  props: {
    page: { type: Object as PropType<AnyPluginPage>, required: true },
    component: { type: [Object, Function] as PropType<Component>, required: true },
    props: { type: Object as PropType<Record<string, unknown>>, default: () => ({}) },
  },
  setup(props) {
    provide(FROM_SOURCES, true)
    return () => h(PageScope, props)
  },
})

/** One page's kinds bound to a conversation, by the device each is bound to: `''` for the kinds of no one device. */
type BoundPage = Map<string, BoundTabKind[]>

/**
 * The work's kinds of `page` for `conversation` and the devices it reaches,
 * `devices`, its primary device first: each kind's functions and components
 * bound to the conversation and the page's context, a per-device window's
 * kinds once for each device, onto that device's copy of the window. `kept`
 * holds the kinds bound before, which a device still reached keeps.
 */
function bindPage(
  page: AnyPluginPage,
  host: PageHost,
  conversation: string,
  devices: readonly string[],
  kept: BoundPage | undefined,
  windows: Map<string, WindowKind>,
): BoundPage {
  const context = pageContext(host, page)
  const kinds = page.kinds ?? []
  const bound: BoundPage = new Map()
  const primary = devices[0]
  // Before the conversation's device exists, as a Cloud never started, a
  // per-device window is the primary device's, whichever comes.
  const once = kinds.filter((kind) => !kind.window.perDevice || primary === undefined)
  bound.set('', kept?.get('') ?? once.map((kind) => bindKind(kind, { conversation, device: null, page: context }, context, kind.window)))
  const perDevice = kinds.filter((kind) => kind.window.perDevice)
  if (perDevice.length > 0 && primary !== undefined) {
    for (const device of devices) {
      bound.set(device, kept?.get(device) ?? perDevice.map((kind) => {
        // The kinds of one window share its copy, as they share the window.
        const id = deviceWindowId(kind.window, device, primary)
        const key = `${id}\n${device}`
        let window = windows.get(key)
        if (!window) {
          window = { ...kind.window, id, device }
          windows.set(key, window)
        }
        return bindKind(kind, { conversation, device, page: context }, context, window)
      }))
    }
  }
  return bound
}

/**
 * The work's kinds of the pages `pages()` names now, in their order, for
 * `conversation()` and the devices it reaches, `devices()`, its primary
 * device first. Each page is bound apart (`bindPage`): a page that joins is
 * bound, and the others keep the kinds they had, so turning one plugin on or
 * off remounts no other's tab, and a device that comes or goes binds or drops
 * only its own; a change of conversation or of its primary device, whose
 * window takes the window's own id, binds every page anew.
 */
export function useBoundKinds(
  pages: () => readonly AnyPluginPage[],
  host: PageHost,
  conversation: () => string | null,
  devices: () => readonly string[],
): ComputedRef<BoundTabKind[]> {
  const bound = shallowRef(new Map<string, BoundPage>())
  const windows = new Map<string, WindowKind>()
  let boundFor: string | null = null
  watch(
    [() => pages().map((page) => page.plugin).join(), conversation, () => devices().join()],
    () => {
      const now = conversation()
      const at = now === null ? null : `${now}\n${devices()[0] ?? ''}`
      const kept = at === boundFor ? bound.value : new Map<string, BoundPage>()
      const next = new Map<string, BoundPage>()
      if (now !== null) {
        for (const page of pages()) {
          next.set(page.plugin, bindPage(page, host, now, devices(), kept.get(page.plugin), windows))
        }
      }
      boundFor = at
      bound.value = next
    },
    { immediate: true },
  )
  return computed(() => [...bound.value.values()].flatMap((page) => [...page.values()].flat()))
}

/** `kind` as the windows show it for one conversation, in `window`. */
function bindKind(kind: TabKind<unknown>, tab: KindTab, context: PageContext, window: WindowKind): BoundTabKind {
  const content = defineComponent({
    props: {
      tabId: { type: String, required: true },
      /** The tab's device; absent for one that follows the primary device. */
      device: { type: String, default: null },
      data: { required: true },
      shown: { type: Boolean, required: true },
    },
    emits: { update: (_data: unknown, _how?: TabUpdate) => true, close: () => true },
    setup(props, { emit }) {
      providePage(context)
      // A tab that is not the selected one keeps its views but follows nothing.
      provideOnScreen(() => props.shown)
      return () =>
        h(kind.content, {
          conversation: tab.conversation,
          device: props.device,
          tabId: props.tabId,
          data: props.data,
          shown: props.shown,
          onUpdate: (data: unknown, how?: TabUpdate) => emit('update', data, how),
          onClose: () => emit('close'),
        })
    },
  })
  const { badge, icon, busy, commands, subject, openMenu, opening } = kind
  /** `component` with the page around it and the tab's conversation and device as its props. */
  const inConversation = (component: Component) => defineComponent({
    inheritAttrs: false,
    setup(_props, { attrs }) {
      providePage(context)
      return () => h(component, { ...attrs, conversation: tab.conversation, device: tab.device })
    },
  })
  return {
    kind: kind.kind,
    schema: kind.schema,
    ...(tab.device === null ? {} : { device: tab.device }),
    window,
    start: kind.start,
    open: kind.open && ((data) => kind.open?.(data, tab)),
    openings: kind.openings && (() => kind.openings?.(tab) ?? []),
    cancel: kind.cancel && ((key) => kind.cancel?.(key, tab)),
    title: (data) => kind.title(data, tab),
    subject: subject && ((data) => subject(data, tab)),
    mark: kind.mark,
    icon: icon && ((data, id) => icon(data, tab, id)),
    busy: busy && ((data, id) => busy(data, tab, id)),
    content,
    pinned: kind.pinned,
    commands: commands && ((data, id) => commands(data, tab, id)),
    badge: badge
      ? defineComponent({
          props: { data: { required: true } },
          setup(props) {
            providePage(context)
            return () => h(badge, { conversation: tab.conversation, data: props.data })
          },
        })
      : undefined,
    openMenu: openMenu && inConversation(openMenu),
    opening: opening && inConversation(opening),
  }
}

/** The kind of the first page the user has on that opens `intent`, or null. */
export function intentKind(
  pages: readonly AnyPluginPage[],
  enabled: (plugin: string) => boolean,
  intent: IntentName,
): TabKind<unknown> | null {
  for (const page of pages) {
    if (!enabled(page.plugin)) {
      continue
    }
    const kind = (page.kinds ?? []).find((candidate) => candidate.intents?.[intent])
    if (kind) {
      return kind
    }
  }
  return null
}

/**
 * The settings rail with each enabled page's section joined to its group,
 * at the group's end; a group the rail lacks is added at the end.
 */
export function withPluginSections(
  groups: readonly SettingsNavGroup[],
  pages: readonly AnyPluginPage[],
  enabled: (plugin: string) => boolean,
): SettingsNavGroup[] {
  const joined = groups.map((group) => ({ ...group, items: [...group.items] }))
  for (const page of pages) {
    if (!page.settings || !enabled(page.plugin)) {
      continue
    }
    const group = joined.find((candidate) => candidate.id === page.settings!.group)
    if (group) {
      group.items.push(page.settings.item)
    } else {
      joined.push({ id: page.settings.group, items: [page.settings.item] })
    }
  }
  return joined
}

/** The sidebar entries of the enabled pages whose settings section asks for one, in page order. */
export function sidebarEntries(
  pages: readonly AnyPluginPage[],
  enabled: (plugin: string) => boolean,
): SidebarEntry[] {
  const entries: SidebarEntry[] = []
  for (const page of pages) {
    if (!page.settings?.sidebar || !enabled(page.plugin)) {
      continue
    }
    const { id, label, icon } = page.settings.item
    entries.push({ section: id, label, icon })
  }
  return entries
}

/** The page whose settings section is `tab`, if a plugin fills it. */
export function settingsPage(pages: readonly AnyPluginPage[], tab: string): AnyPluginPage | null {
  return pages.find((page) => page.settings?.item.id === tab) ?? null
}
