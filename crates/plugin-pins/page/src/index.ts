// The `pins` plugin's page (`packages/plugin-sdk/src/index.ts`): the types of
// its state, parameters and results, generated from the plugin's manifest.
// Its view, the pinned documents over the composer, is the web app's, which
// reads its state and calls its method.
import { definePage } from '@jush-agent/plugin-sdk'
import { PLUGIN } from './generated/plugin'

export * from './generated/plugin'

export const pinsPage = definePage({ plugin: PLUGIN })

/** The page the registry imports (`crates/xtask/src/contracts/registry.rs`). */
export default pinsPage
