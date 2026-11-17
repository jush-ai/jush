// The `widget` plugin's page (`packages/plugin-sdk/src/index.ts`): the
// widget a reply's line `<widget id="w1" />` shows in place, and a widget's
// share shows alone.
import { definePage } from '@jush-agent/plugin-sdk'
import { PLUGIN, widgetFactsSchema } from './generated/plugin'
import WidgetBlock from './WidgetBlock.vue'

export const widgetPage = definePage({
  plugin: PLUGIN,
  blocks: [{
    tag: 'widget',
    component: WidgetBlock,
    // The page's own title; an untitled widget is named by its number.
    title: (facts) => widgetFactsSchema.safeParse(facts).data?.title ?? null,
  }],
})

/** The page the registry imports (`crates/xtask/src/contracts/registry.rs`). */
export default widgetPage
