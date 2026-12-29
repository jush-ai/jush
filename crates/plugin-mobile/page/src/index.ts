// The `mobile` plugin's page (`packages/plugin-sdk/src/index.ts`): its `mobile`
// tab kind (a device's live view), its store of each conversation's
// simulators, its Simulators settings section with the phones of the user's
// devices, under Agent in the settings dialog only, with no entry in the
// app's sidebar, and the types of
// its state, parameters, results and stream, generated from the plugin's
// manifest.
//
// The view is the browser's live view with a different source. Its pictures and
// its control are shared (`crates/live-view`, `@jush-agent/plugin-sdk`), and
// only what a source alone has stays here, the simulator's frame and buttons.
// The toolbar's controls each run the operation of the command that does the
// same and wait for nothing, the picture being the answer; a rotation turns
// the shown picture at once.
import { Smartphone } from '@lucide/vue'
import { definePage } from '@jush-agent/plugin-sdk'
import { PLUGIN } from './generated/plugin'
import { mobileDeviceKind } from './live/kind'
import { mobileStore } from './live/store'
import type { MobileControllerOptions } from './live/controller'
import { t } from './locales/text'
import SimulatorsSettings from './SimulatorsSettings.vue'

export * from './generated/plugin'
export { mobileApi, MobileError, type MobileApi } from './devices'
export { MobileDevicesController, type MobileControllerOptions } from './live/controller'
export { mobileDeviceKind, mobileTabDataSchema, type MobileTabData } from './live/kind'

/** The page, whose simulators take `options`: the pictures' support, the document's own unless the gallery gives it. */
export function mobilePage(options: MobileControllerOptions = {}) {
  return definePage({
    plugin: PLUGIN,
    kinds: [mobileDeviceKind(mobileStore(options))],
    settings: {
      group: 'agent',
      // The label and keywords are read where the settings list them, so a language chosen later words them too.
      item: {
        id: 'simulators',
        get label() {
          return t('window.name')
        },
        icon: Smartphone,
        get keywords() {
          return t('settings.keywords').split(', ')
        },
      },
      component: SimulatorsSettings,
    },
  })
}

/** The page the registry imports (`crates/xtask/src/contracts/registry.rs`). */
export default mobilePage()
