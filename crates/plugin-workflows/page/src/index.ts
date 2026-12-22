// The `workflows` plugin's page (`packages/plugin-sdk/src/index.ts`): the
// types of its states, parameters and results, generated from the plugin's
// manifest. Its views, the composer's Workflow menu and the task board, are
// the web app's, which reads its states and calls its methods.
import { definePage } from '@jush-agent/plugin-sdk'
import { PLUGIN } from './generated/plugin'

export * from './generated/plugin'

export const workflowsPage = definePage({ plugin: PLUGIN })

/** The page the registry imports (`crates/xtask/src/contracts/registry.rs`). */
export default workflowsPage
