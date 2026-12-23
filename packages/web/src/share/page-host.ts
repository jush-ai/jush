import type { PageHost } from '@jush-agent/web-ui/plugins/page'
import { viewOnlyPageHost } from '@jush-agent/web-ui/plugins/view-only-host'
import { BLOCK_PAGES } from '../plugins/generated/blocks'

/**
 * The plugin pages' host of the share `token`'s page: its routes serve the
 * documents of the blocks its text names
 * (`crates/backend-http/src/shares.rs`).
 */
export function sharePageHost(token: string): PageHost {
  return viewOnlyPageHost({
    pages: () => BLOCK_PAGES,
    blockDocument: (plugin, tag, id) =>
      `/api/shares/${encodeURIComponent(token)}/plugins/${encodeURIComponent(plugin)}/blocks/${encodeURIComponent(tag)}/${encodeURIComponent(id)}`,
  })
}
