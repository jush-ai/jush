/** Read source offsets, never parse a device document into the product DOM.
 * In particular, DOMParser can issue requests even for an inert document. */
import { parse, html, type DefaultTreeAdapterTypes } from 'parse5'
import { previewMediaType } from '@jush-ai/protocol'

export interface Reference {
  start: number
  end: number
  place: string
  type: string
}

/** Resolve as the browser will, then strip exactly this grant. No other
 * token, server route, or path supplied by the frame is a device name. */
function localImage(source: string, document: URL, grant: string): Pick<Reference, 'place' | 'type'> | null {
  if (!source || /^[\s/\\]|^[a-z][a-z0-9+.-]*:|[?#\\]|%(?:00|2f|5c)/i.test(source))
    return null
  try {
    const url = new URL(source, document)
    if (url.origin !== document.origin || !url.pathname.startsWith(grant))
      return null
    const place = decodeURIComponent(url.pathname.slice(grant.length))
    const type = previewMediaType(place)
    return type?.startsWith('image/') && type !== 'image/svg+xml' ? { place, type } : null
  } catch {
    return null
  }
}

// CSS can inspect the original spelling of src. Do not try to evaluate
// selectors, escapes, or imported stylesheets on the host page.
function dependsOnAttributes(css: string): boolean {
  return /\[|\\|@import|attr\(/i.test(css)
}

/** A script can inspect or replace an attribute, a base can change it, and
 * policy or a source selection can prevent the request altogether. In any
 * such case leave the URL and fetching to the browser. */
export function references(text: string, document: URL, grant: string): Reference[] {
  let malformed = false
  const root = parse(text, {
    sourceCodeLocationInfo: true,
    onParseError(error) {
      if (error.code !== 'missing-doctype')
        malformed = true
    },
  })
  if (malformed)
    return []
  const images: Reference[] = []
  const pending: DefaultTreeAdapterTypes.Node[] = [root]
  while (pending.length) {
    const node = pending.pop()!
    if ('childNodes' in node) {
      for (const child of node.childNodes)
        pending.push(child)
    }
    if (!('tagName' in node))
      continue
    const { tagName, attrs } = node
    if (node.namespaceURI !== html.NS.HTML || ['base', 'script', 'template', 'noscript'].includes(tagName)
      || attrs.some(({ name }) => name.startsWith('on') || name === 'http-equiv'))
      return []
    if ((tagName === 'link' && attrs.some(({ name, value }) => name === 'rel' && /stylesheet/i.test(value)))
      || (tagName === 'style' && node.childNodes.some(child => 'value' in child && dependsOnAttributes(child.value)))
      || attrs.some(({ name, value }) => name === 'style' && dependsOnAttributes(value)))
      return []
    if (tagName !== 'img' || (node.parentNode && 'tagName' in node.parentNode && node.parentNode.tagName === 'picture'))
      continue
    if (attrs.some(({ name }) => ['srcset', 'sizes', 'loading', 'crossorigin', 'integrity', 'referrerpolicy', 'attributionsrc'].includes(name)))
      continue
    const src = attrs.find(({ name }) => name === 'src')
    const span = node.sourceCodeLocation?.attrs?.src
    const image = src && localImage(src.value, document, grant)
    if (span && image)
      images.push({ ...image, start: span.startOffset, end: span.endOffset })
  }
  return images.sort((a, b) => a.start - b.start)
}
