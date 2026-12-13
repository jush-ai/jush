import { StateEffect, StateField, type Extension } from '@codemirror/state'
import { Decoration, EditorView, type DecorationSet } from '@codemirror/view'
import { revealOffset } from '../ui/reveal'

/** Marks the line that starts at a position, or ends the mark (null). */
const markLine = StateEffect.define<number | null>()

/** The line a link opened the file at, marked as a search result is (`found-highlight`), until its flash has played. */
const foundLine = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(marks, transaction) {
    let next = marks.map(transaction.changes)
    for (const effect of transaction.effects) {
      if (effect.is(markLine))
        next = effect.value === null ? Decoration.none : Decoration.set([Decoration.line({ class: 'found-highlight' }).range(effect.value)])
    }
    return next
  },
  provide: (field) => EditorView.decorations.from(field),
})

/**
 * Scrolls the code view alone to the line a link opened, and nothing around it.
 * CodeMirror's own scrolling also moves every scrolling ancestor, up to the page,
 * so that the line stands at the top of each. Other scrolling, such as the caret's
 * while typing, keeps CodeMirror's.
 *
 * The line's place is measured here, when CodeMirror scrolls, not when the
 * reveal is asked: a view in a window put away has no height until the window
 * is shown. While the window grows into place the view is drawn scaled, and
 * CodeMirror's heights are the drawn ones, at its `scaleY`.
 */
const revealInView = EditorView.scrollHandler.of((view, range, { y }) => {
  const marked = view.state.field(foundLine)
  let revealing = false
  marked.between(range.head, range.head, (from) => {
    revealing ||= from === range.head
  })
  if (!revealing || y !== 'start')
    return false
  const scroller = view.scrollDOM
  const block = view.lineBlockAt(range.head)
  const lineTop = (view.documentTop + block.top - scroller.getBoundingClientRect().top) / view.scaleY
  scroller.scrollTop += lineTop - revealOffset(block.height / view.scaleY, scroller.clientHeight)
  // The line opens at its start, at the left edge.
  scroller.scrollLeft = 0
  return true
})

/**
 * What lets a code view open at a line (`revealLine`): the mark goes once
 * its flash has played, so a line drawn again later does not flash again.
 */
export function foundLineExtension(): Extension {
  return [
    foundLine,
    revealInView,
    EditorView.domEventHandlers({
      animationend(event, view) {
        if (event.animationName === 'found-highlight' && view.state.field(foundLine).size > 0)
          view.dispatch({ effects: markLine.of(null) })
      },
    }),
  ]
}

/**
 * Brings line `line` (1-based, held to the text's lines) into view as every
 * reveal places its block (`revealOffset`), puts the cursor at its start,
 * and marks it for a moment, as a search result's block is.
 */
export function revealLine(view: EditorView, line: number): void {
  const doc = view.state.doc
  const at = doc.line(Math.min(Math.max(line, 1), doc.lines))
  view.dispatch({
    selection: { anchor: at.from },
    effects: [EditorView.scrollIntoView(at.from, { y: 'start' }), markLine.of(at.from)],
  })
  // CodeMirror keeps the scale it measured while the window grew, and when it
  // next measures at full size it takes the change of its heights for text
  // grown above and scrolls by it. Revealed again once the window stands, the
  // line is placed in that same measure.
  afterMotion(view.scrollDOM, () => {
    if (view.state.field(foundLine).size > 0)
      view.dispatch({ effects: EditorView.scrollIntoView(at.from, { y: 'start' }) })
  })
}

/**
 * Calls `then` when the animations of the elements around `element` end, such
 * as its window's growing into place; for a hidden element, once it is shown
 * and they have ended. Nothing around it moving, or it removed by then, it
 * calls nothing.
 */
function afterMotion(element: HTMLElement, then: () => void): void {
  const wait = () => {
    const moving = element.ownerDocument.getAnimations().filter(({ effect }) =>
      effect instanceof KeyframeEffect && effect.target !== null && effect.target.contains(element))
    if (moving.length === 0)
      return
    void Promise.allSettled(moving.map((motion) => motion.finished)).then(() => {
      if (element.isConnected)
        then()
    })
  }
  if (element.clientHeight > 0) {
    wait()
    return
  }
  const shown = new ResizeObserver(() => {
    if (element.clientHeight === 0)
      return
    shown.disconnect()
    wait()
  })
  shown.observe(element)
}
