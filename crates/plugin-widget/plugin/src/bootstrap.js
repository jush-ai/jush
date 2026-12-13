// A widget's bootstrap script, a function of the default look's root
// attributes and the address of html-to-image (`page.rs`): the reply's
// appearance on the page's root, as the frame's name gives it, the page's
// height for a frame that follows it, text selection and CSS highlight marks
// bridged with its parent frame for comments, and a picture of the page as it
// shows now, which the frame's parent asks for to copy it.
(defaultLook, pictureLibrary) => {
  const root = document.documentElement
  const apply = (look) => {
    for (const [name, value] of Object.entries(look.attributes ?? {})) root.setAttribute(name, value)
    for (const [name, value] of Object.entries(look.properties ?? {})) root.style.setProperty(name, value)
  }
  // How many characters of the text around a selection its comment keeps,
  // which the frame's name gives with the appearance, before the page loads.
  let contextLength = 0
  try {
    const named = JSON.parse(window.name)
    apply(named)
    if (Number.isInteger(named.context)) contextLength = named.context
  } catch {
    // A page named nothing, as its screenshots' page, draws in the
    // default look and the system's light or dark, on the surface a reply
    // would give it.
    const theme = matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
    apply({ attributes: { ...defaultLook, 'data-theme': theme } })
    root.style.background = 'var(--surface)'
  }
  // The lowest bottom of the body and of every element in it, which holds
  // what is positioned out of the flow; what an element that clips holds,
  // a scroller's rows, is its own and counts no further than it does.
  const clips = (element) => getComputedStyle(element).overflowY !== 'visible'
  // The content's height, with the viewport it was measured in, as the page
  // lays out at the frame's whole width. A scrollbar that takes room, as one
  // does with a mouse, narrows the page while it is taller than the frame,
  // and a page that fits once narrowed would report that it fits and keep a
  // scrollbar that scrolls nothing. Laid out without one, the page decides
  // its scrollbar again as it shows it.
  const measure = () => {
    const scrollbar = innerWidth > root.clientWidth
    const overflow = root.style.getPropertyValue('overflow-y')
    const priority = root.style.getPropertyPriority('overflow-y')
    const top = scrollY
    if (scrollbar) root.style.setProperty('overflow-y', 'hidden', 'important')
    try {
      let bottom = document.body.getBoundingClientRect().bottom
      const walk = (element) => {
        for (const child of element.children) {
          bottom = Math.max(bottom, child.getBoundingClientRect().bottom)
          if (!clips(child)) walk(child)
        }
      }
      // The body's overflow is the viewport's, which clips nothing it holds.
      walk(document.body)
      const viewport = window.visualViewport
      return {
        height: Math.ceil(bottom + scrollY),
        width: viewport?.width ?? innerWidth,
        viewport: viewport?.height ?? innerHeight,
      }
    } finally {
      if (scrollbar) {
        root.style.setProperty('overflow-y', overflow, priority)
        // A layout without the scrollbar may be lower, which moves the
        // scroll back up.
        if (scrollY !== top) scrollTo(scrollX, top)
      }
    }
  }
  // Reported in a task of its own, once for what asked in the same task:
  // a measure inside a ResizeObserver's callback that drops a scrollbar
  // would change the size the callback observed.
  let queued = false
  const report = () => {
    if (queued) return
    queued = true
    setTimeout(() => {
      queued = false
      parent.postMessage({ widget: 'height', ...measure() }, '*')
    })
  }
  // Reported as the page loads, as its body changes size, and as its frame
  // does, which can leave a scrollbar the page no longer needs. A body of
  // no height, whose content is all positioned, gets no first observation.
  addEventListener('DOMContentLoaded', () => {
    report()
    new ResizeObserver(report).observe(document.body)
    paintMarks()
  })
  addEventListener('load', () => {
    report()
    paintMarks()
  })
  addEventListener('resize', () => {
    report()
    if (hasSelection) scheduleSelection()
  })

  // Text comments inside the sandboxed frame: the host owns the comment field
  // and the comment boxes outside the card; this script bridges only the
  // selection (offsets, quote, line bounds and pointer state) and paints the
  // yellow CSS highlights inside the widget without mutating its DOM.
  const SKIP = 'script, style, noscript, template, defs, title, desc, input, textarea, select, option, [hidden], [data-no-anchor]'
  const EDITABLE = 'input, textarea, select, [contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"]'
  const SVG_NS = 'http://www.w3.org/2000/svg'

  /**
   * Walks rendered text nodes once, rejecting hidden subtrees in O(1) and
   * marking block/table-cell/`<br>`/`<svg><text>` boundaries between adjacent
   * text nodes so quotes read by `Selection.toString()` (which inserts spaces,
   * tabs or newlines across cells/blocks and applies CSS `text-transform`)
   * match DOM text reliably.
   */
  const collectText = () => {
    const nodes = []
    const breaks = []
    if (!document.body) return { nodes, breaks }
    const blockCache = new Map()
    const blockBox = (element) => {
      if (!element || element === document.body) return document.body
      const cached = blockCache.get(element)
      if (cached !== undefined) return cached
      const style = getComputedStyle(element)
      const isSvgText = element.namespaceURI === SVG_NS && element.localName === 'text'
      const box = isSvgText || (!style.display.startsWith('inline') && style.display !== 'contents')
        ? element
        : blockBox(element.parentElement)
      blockCache.set(element, box)
      return box
    }
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT, {
      acceptNode: (node) => {
        if (node.nodeType === Node.ELEMENT_NODE) {
          if (node.matches?.(SKIP)) return NodeFilter.FILTER_REJECT
          const style = getComputedStyle(node)
          if (style.display === 'none' || style.visibility === 'hidden') return NodeFilter.FILTER_REJECT
          return node.nodeName === 'BR' ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP
        }
        return node.data.length > 0 ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP
      },
    })
    let prevBlock = null
    let sawBreak = false
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (node.nodeType === Node.ELEMENT_NODE) {
        sawBreak = true
        continue
      }
      const box = blockBox(node.parentElement)
      breaks.push(nodes.length > 0 && (sawBreak || box !== prevBlock))
      nodes.push(node)
      prevBlock = box
      sawBreak = false
    }
    return { nodes, breaks }
  }

  /**
   * Builds the whitespace-collapsed text over `nodes`, `shown`, with
   * synthetic spaces at block/`<br>` boundaries, and the raw character index
   * in `nodes` for each of its characters.
   */
  const buildTextIndex = (nodes, breaks) => {
    let shown = ''
    const map = []
    let inSpace = true
    let raw = 0
    for (let n = 0; n < nodes.length; n++) {
      const data = nodes[n].data
      if (breaks[n] && !inSpace) {
        shown += ' '
        map.push(raw)
        inSpace = true
      }
      for (let i = 0; i < data.length; i++, raw++) {
        const ch = data[i]
        if (/\s/.test(ch)) {
          if (!inSpace) {
            shown += ' '
            map.push(raw)
            inSpace = true
          }
        } else {
          shown += ch
          map.push(raw)
          inSpace = false
        }
      }
    }
    if (shown.endsWith(' ')) {
      shown = shown.slice(0, -1)
      map.pop()
    }
    return { shown, map }
  }

  /** The index in `index.shown` of the first character at or after the raw offset `raw`. */
  const shownAt = (index, raw) => {
    let low = 0
    let high = index.map.length
    while (low < high) {
      const middle = (low + high) >> 1
      if (index.map[middle] < raw) low = middle + 1
      else high = middle
    }
    return low
  }

  /**
   * The text before and after the raw offsets `start` to `end`, as a comment
   * keeps it: `contextLength` characters each of `index.shown` at most,
   * never half of a character a surrogate pair writes.
   */
  const contextAround = (index, start, end) => {
    const isLow = (at) => {
      const code = index.shown.charCodeAt(at)
      return code >= 0xdc00 && code <= 0xdfff
    }
    const from = shownAt(index, start)
    const to = shownAt(index, end)
    let before = Math.max(0, from - contextLength)
    if (before > 0 && isLow(before)) before += 1
    let after = Math.min(index.shown.length, to + contextLength)
    if (after < index.shown.length && isLow(after)) after -= 1
    return { prefix: index.shown.slice(before, from), suffix: index.shown.slice(to, after) }
  }

  const offsetOf = (nodes, container, offset) => {
    const probe = document.createRange()
    probe.selectNodeContents(document.body)
    probe.setEnd(container, offset)
    let count = 0
    for (const node of nodes) {
      if (node === container) return count + offset
      if (!probe.intersectsNode(node)) break
      count += node.length
    }
    return count
  }

  const rangeOf = (nodes, start, end) => {
    const range = document.createRange()
    let count = 0
    let started = false
    for (const node of nodes) {
      const next = count + node.length
      if (!started && start < next) {
        range.setStart(node, start - count)
        started = true
      }
      if (started && end <= next) {
        range.setEnd(node, end - count)
        return range
      }
      count = next
    }
    return null
  }

  const selectionBounds = (nodes, range) => {
    let left = Infinity
    let top = Infinity
    let right = -Infinity
    let bottom = -Infinity
    const part = document.createRange()
    for (const node of nodes) {
      if (!range.intersectsNode(node)) continue
      const from = node === range.startContainer ? range.startOffset : 0
      const to = node === range.endContainer ? range.endOffset : node.length
      if (to <= from) continue
      part.setStart(node, from)
      part.setEnd(node, to)
      for (const rect of part.getClientRects()) {
        if (rect.width === 0 || rect.height === 0) continue
        left = Math.min(left, rect.left)
        top = Math.min(top, rect.top)
        right = Math.max(right, rect.right)
        bottom = Math.max(bottom, rect.bottom)
      }
    }
    if (left === Infinity) {
      const fallback = range.getBoundingClientRect()
      if (fallback.width === 0 && fallback.height === 0) return null
      return { left: fallback.left, top: fallback.top, width: fallback.width, height: fallback.height }
    }
    return { left, top, width: right - left, height: bottom - top }
  }

  const insideEditable = (node) => {
    const element = node instanceof Element ? node : node?.parentElement
    return element?.closest?.(EDITABLE) != null
  }

  let pressing = false
  let hasSelection = false
  let selectionFrame = 0

  const sendSelection = () => {
    selectionFrame = 0
    if (!document.body) return
    const sel = getSelection()
    if (!sel || sel.isCollapsed || sel.rangeCount === 0) {
      if (hasSelection) {
        hasSelection = false
        parent.postMessage({ widget: 'selection', selection: null, pressing }, '*')
      }
      return
    }
    const range = sel.getRangeAt(0)
    if (insideEditable(range.startContainer) || insideEditable(range.endContainer)) {
      if (hasSelection) {
        hasSelection = false
        parent.postMessage({ widget: 'selection', selection: null, pressing }, '*')
      }
      return
    }
    const quote = sel.toString().trim()
    if (!quote) {
      if (hasSelection) {
        hasSelection = false
        parent.postMessage({ widget: 'selection', selection: null, pressing }, '*')
      }
      return
    }
    const { nodes, breaks } = collectText()
    const start = offsetOf(nodes, range.startContainer, range.startOffset)
    const end = offsetOf(nodes, range.endContainer, range.endOffset)
    const rect = end > start ? selectionBounds(nodes, range) : null
    if (!rect) {
      if (hasSelection) {
        hasSelection = false
        parent.postMessage({ widget: 'selection', selection: null, pressing }, '*')
      }
      return
    }
    hasSelection = true
    const { prefix, suffix } = contextAround(buildTextIndex(nodes, breaks), start, end)
    parent.postMessage({ widget: 'selection', pressing, selection: { start, end, quote, prefix, suffix, rect } }, '*')
  }

  const scheduleSelection = () => {
    if (selectionFrame) return
    selectionFrame = requestAnimationFrame(sendSelection)
  }

  document.addEventListener('pointerdown', (event) => {
    if (event.button !== 0) return
    pressing = true
    parent.postMessage({ widget: 'pointer', down: true }, '*')
  }, true)

  const endPress = () => {
    if (!pressing) return
    pressing = false
    parent.postMessage({ widget: 'pointer', down: false }, '*')
    sendSelection()
  }
  document.addEventListener('pointerup', endPress, true)
  document.addEventListener('pointercancel', endPress, true)
  addEventListener('blur', endPress)
  document.addEventListener('selectionchange', sendSelection)
  document.addEventListener('scroll', () => {
    if (hasSelection) scheduleSelection()
  }, { capture: true, passive: true })
  const onDomToggle = () => {
    if (currentMarks.length > 0) scheduleMarks()
  }
  // Catches pure-CSS `:checked` tabs and `<details>` / `[popover]` toggles
  // that change visibility without mutating element attributes.
  document.addEventListener('change', onDomToggle, { capture: true, passive: true })
  document.addEventListener('toggle', onDomToggle, { capture: true, passive: true })

  let currentMarks = []
  const markRanges = new Map()
  // Where the page found each mark's words in the frame's text, by the
  // mark's id, with the text it searched (`shown`); the text it was last
  // asked about, so the page searches a text once; and whether its answer
  // is still to come.
  let found = { text: null, at: new Map() }
  let asked = null
  let answering = false
  // The mark the page asked to show, until its words are found.
  let revealing = null
  let marksObserver = null
  let marksFrame = 0

  const scheduleMarks = () => {
    if (marksFrame) return
    marksFrame = requestAnimationFrame(() => {
      marksFrame = 0
      paintMarks()
    })
  }

  const paintMarks = () => {
    markRanges.clear()
    if (!document.body || typeof Highlight === 'undefined' || !('highlights' in CSS)) return
    if (currentMarks.length === 0) {
      CSS.highlights.delete('comment')
      CSS.highlights.delete('comment-sent')
      if (marksObserver) {
        marksObserver.disconnect()
        marksObserver = null
      }
      return
    }
    const { nodes, breaks } = collectText()
    const index = buildTextIndex(nodes, breaks)
    // The page finds each mark's words in the text as it shows now, by their
    // quote and the text around them, as it finds its own text's, and
    // answers `found`; until it does, the marks stay as they were painted.
    if (found.text !== index.shown || currentMarks.some((mark) => !found.at.has(mark.id))) {
      if (asked !== index.shown) {
        asked = index.shown
        answering = true
        const marks = currentMarks.map((mark) => ({ id: mark.id, hint: shownAt(index, mark.start) }))
        parent.postMessage({ widget: 'find', text: index.shown, marks }, '*')
      }
    } else {
      const waiting = []
      const sent = []
      for (const mark of currentMarks) {
        const at = found.at.get(mark.id)
        const range = at ? rangeOf(nodes, index.map[at.start], index.map[at.end - 1] + 1) : null
        if (!range) continue
        markRanges.set(mark.id, range)
        ;(mark.sent ? sent : waiting).push(new StaticRange(range))
      }
      const sentHighlight = new Highlight(...sent)
      sentHighlight.priority = 0
      const waitingHighlight = new Highlight(...waiting)
      waitingHighlight.priority = 1
      CSS.highlights.set('comment-sent', sentHighlight)
      CSS.highlights.set('comment', waitingHighlight)
      // A mark whose words the text no longer holds has nothing to show.
      const id = revealing
      revealing = null
      if (id) revealMark(id)
    }
    if (!marksObserver) {
      marksObserver = new MutationObserver(scheduleMarks)
      marksObserver.observe(document.body, {
        childList: true,
        subtree: true,
        characterData: true,
        attributes: true,
      })
    }
  }

  const revealMark = (id) => {
    const range = markRanges.get(id)
    if (!range) {
      if (answering) revealing = id
      return
    }
    // Scroll only inside the widget's own scrollers so the outer transcript's
    // reveal scroll is never disturbed.
    let node = range.startContainer instanceof Element ? range.startContainer : range.startContainer.parentElement
    while (node && node !== document.body && node !== root) {
      const style = getComputedStyle(node)
      if (/(auto|scroll)/.test(style.overflowY) && node.scrollHeight > node.clientHeight) {
        const box = node.getBoundingClientRect()
        const rect = range.getBoundingClientRect()
        if (rect.top < box.top || rect.bottom > box.bottom) {
          node.scrollTo({
            top: Math.max(0, node.scrollTop + (rect.top - box.top) - node.clientHeight / 2 + rect.height / 2),
            behavior: 'smooth',
          })
        }
      }
      node = node.parentElement
    }
    if (root.scrollHeight > root.clientHeight) {
      const rect = range.getBoundingClientRect()
      if (rect.top < 0 || rect.bottom > innerHeight) {
        scrollTo({
          top: Math.max(0, scrollY + rect.top - innerHeight / 2 + rect.height / 2),
          behavior: 'smooth',
        })
      }
    }
  }

  // The picture: the frame's box as the page draws it now, at twice its CSS
  // pixels, on the surface the page draws on. The frame's parent cannot draw
  // it, since it cannot read an opaque origin. The library loads at the first
  // ask, and again at the next after one that failed. It runs with the page's
  // own `define`, `exports` and `module` out of its sight, so an AMD loader
  // or a CommonJS shim of the page does not take its exports from `window`.
  let library = null
  const load = async () => {
    const answer = await fetch(pictureLibrary).catch(() => undefined)
    if (!answer?.ok)
      throw new Error(`the image library did not load${answer ? `: ${answer.status}` : ''}`)
    new Function('define', 'exports', 'module', await answer.text()).call(window)
    if (!window.htmlToImage)
      throw new Error('the image library did not load')
    return window.htmlToImage
  }
  const surface = () => {
    const probe = document.createElement('div')
    probe.style.background = 'var(--color-surface, var(--surface))'
    document.body.append(probe)
    const color = getComputedStyle(probe).backgroundColor
    probe.remove()
    return color
  }
  addEventListener('message', async (event) => {
    if (event.source !== parent || !event.data)
      return
    if (event.data.widget === 'marks' && Array.isArray(event.data.marks)) {
      currentMarks = event.data.marks
      asked = null
      paintMarks()
      return
    }
    if (event.data.widget === 'found' && typeof event.data.text === 'string' && Array.isArray(event.data.found)) {
      found = { text: event.data.text, at: new Map(event.data.found.map((each) => [each.id, each.at ?? null])) }
      answering = event.data.text !== asked
      // Painted at once: a text that changes each frame, as a clock's,
      // would otherwise have changed again by the next one.
      paintMarks()
      return
    }
    if (event.data.widget === 'clearSelection') {
      hasSelection = false
      getSelection()?.removeAllRanges()
      return
    }
    if (event.data.widget === 'reveal' && typeof event.data.id === 'string') {
      revealMark(event.data.id)
      return
    }
    if (event.data.widget !== 'picture')
      return
    const { request } = event.data
    try {
      library ??= load().catch((error) => {
        library = null
        throw error
      })
      const { toBlob } = await library
      const picture = await toBlob(root, {
        pixelRatio: 2,
        width: root.clientWidth,
        height: root.clientHeight,
        backgroundColor: surface(),
      })
      if (!picture)
        throw new Error('the page drew no picture')
      parent.postMessage({ widget: 'picture', request, picture }, '*')
    } catch (error) {
      parent.postMessage({ widget: 'picture', request, error: String(error?.message ?? error) }, '*')
    }
  })
}
