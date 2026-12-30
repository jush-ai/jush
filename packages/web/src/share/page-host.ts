import { createPinia } from 'pinia'
import { PluginCallError, type PageHost } from '@jush-ai/web-ui/plugins/page'
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'
import { BLOCK_PAGES } from '../plugins/generated/blocks'

/**
 * The plugin pages' host of a shared conversation's page: the pages that draw
 * reply blocks, whose facts the share's pages bring with its texts and whose
 * documents its routes serve for the blocks its text names
 * (`crates/backend-http/src/shares.rs`). A shared page has no account, Device,
 * work or plugin calls, so whatever else a page asks of it is refused or
 * empty, and a document's fenced blocks show as their code; its plugins are
 * on, as their blocks' facts came.
 */
export function sharePageHost(token: string): PageHost {
  const none = (what: string): never => {
    throw new PluginCallError('unavailable', `A shared conversation has no ${what}`)
  }
  return {
    pages: () => BLOCK_PAGES,
    blockDocument: (plugin, tag, id) =>
      `/api/shares/${encodeURIComponent(token)}/plugins/${encodeURIComponent(plugin)}/blocks/${encodeURIComponent(tag)}/${encodeURIComponent(id)}`,
    sourceBlock: async () => null,
    sourceDocument: () => 'about:blank',
    userState: () => undefined,
    enabled: () => true,
    features: () => ({}),
    setFeature: async () => none('settings'),
    followState: () => none('conversation state'),
    call: async () => none('plugin calls'),
    stream: () => none('streams'),
    installed: () => [],
    downloading: () => [],
    deviceStarting: () => false,
    deviceName: () => none('devices'),
    files: () => none('files'),
    intents: { open: () => none('work'), canOpen: () => false },
    work: { tabs: () => [], select: () => none('work'), canGo: () => false, go: () => {} },
    workspaces: { list: () => [], current: () => null },
    devices: { list: () => [] },
    conversations: { title: () => null, open: () => none('conversations') },
    openSettings: () => none('settings'),
    openLink: async (url) => {
      window.open(await url, '_blank', 'noopener,noreferrer')
    },
    openApp: () => none('apps'),
    overlays: appOverlayStore,
    pinia: createPinia(),
  }
}
