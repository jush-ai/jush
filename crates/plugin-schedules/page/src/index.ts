// The `schedules` plugin's page (`packages/plugin-sdk/src/index.ts`): the
// types of its states, parameters and results, generated from the plugin's
// manifest. Its views, the sidebar's mark and a conversation's Schedules
// menu, are the web app's, which reads its state and calls its methods.
import { definePage } from '@jush-agent/plugin-sdk'
import { PLUGIN } from './generated/plugin'

export * from './generated/plugin'

export const schedulesPage = definePage({ plugin: PLUGIN })

/** The page the registry imports (`crates/xtask/src/contracts/registry.rs`). */
export default schedulesPage
