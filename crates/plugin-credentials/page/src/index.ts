// The `credentials` plugin's page (`packages/plugin-sdk/src/index.ts`): the
// types of its states, parameters and results, generated from the plugin's
// manifest. Its views, Settings › Credentials, the card above the composer
// and a reply's credential block, are the web app's, which reads its states
// and calls its methods.
import { definePage } from '@jush-agent/plugin-sdk'
import { PLUGIN } from './generated/plugin'

export * from './generated/plugin'

export const credentialsPage = definePage({ plugin: PLUGIN })

/** The page the registry imports (`crates/xtask/src/contracts/registry.rs`). */
export default credentialsPage
