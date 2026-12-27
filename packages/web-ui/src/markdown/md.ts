import DOMPurify from 'dompurify'
import { KEPT_ADDRESS_RE } from './filePath'
import { renderMarkdown } from './render'
import type { MarkdownRenderOptions } from './types'

// A web link opens in a new tab: the renderer gives it `target="_blank"` with
// `rel="noopener noreferrer nofollow"`, and `target` is the one attribute that
// needs adding to DOMPurify's defaults. KaTeX's inline styles and
// `data-file-link` pass them as they are; a file link's address on a Windows
// device needs `KEPT_ADDRESS_RE`.
const SANITIZE = { ADD_ATTR: ['target'], ALLOWED_URI_REGEXP: KEPT_ADDRESS_RE }

/** An agent's messages as the page shows them: rendered, then sanitized. */
export const md = {
  render(src: string, options?: MarkdownRenderOptions): string {
    return DOMPurify.sanitize(renderMarkdown(src, options), SANITIZE)
  },
}
