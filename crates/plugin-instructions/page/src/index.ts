// The `instructions` plugin's page (`packages/plugin-sdk/src/index.ts`): the
// types of its state, parameters and results, generated from the plugin's
// manifest. Its views, Settings › Instructions and the context card's list of
// instruction files, are the web app's, which reads its state and the facts
// of its blocks, and calls its method.
import { definePage } from '@jush-agent/plugin-sdk'
import { PLUGIN } from './generated/plugin'

export * from './generated/plugin'

export const instructionsPage = definePage({ plugin: PLUGIN })

/** The page the registry imports (`crates/xtask/src/contracts/registry.rs`). */
export default instructionsPage
