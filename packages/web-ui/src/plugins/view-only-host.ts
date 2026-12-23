import { createPinia } from 'pinia'
import { appOverlayStore } from '../overlay/appOverlay'
import { PluginCallError, type PageHost } from './page'

/**
 * The plugin pages' host of a page that shows a conversation and acts on
 * none, as a share's or a program's: `given` says which pages draw its reply
 * blocks, whose facts the transcript brings with its texts, and where each
 * block's document loads. Such a page has no account, device, work or plugin
 * calls, so whatever else a page asks of it is refused or empty, and a
 * document's fenced blocks show as their code; its plugins are on, as their
 * blocks' facts came.
 */
export function viewOnlyPageHost(given: Pick<PageHost, 'pages' | 'blockDocument'>): PageHost {
  const none = (what: string): never => {
    throw new PluginCallError('unavailable', `This page has no ${what}`)
  }
  return {
    ...given,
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
    openSettings: () => none('settings'),
    openLink: async (url) => {
      window.open(await url, '_blank', 'noopener,noreferrer')
    },
    openApp: () => none('apps'),
    overlays: appOverlayStore,
    pinia: createPinia(),
  }
}
