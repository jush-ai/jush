import { keptComputed } from '../infra/keep-same'
import { computed, nextTick, onScopeDispose, readonly, ref, type Ref, watch } from 'vue'
import { elementScroll, measureElement as measureRow, observeElementOffset, useVirtualizer, type Range, type VirtualItem, type Virtualizer } from '@tanstack/vue-virtual'
import { AT_END_PX, BOTTOM_THRESHOLD_PX, distanceFromBottom, sameEnd } from './scroll-bottom'
import { FOLD_MS } from '../ui/fold'
import { pageLog } from '../infra/log'
import { deviceSystem } from '../auth/device-unlock'
import { drawnScale, revealOffset } from '../ui/reveal'
import { windowHeight } from '../ui/window-height'
import { prefersReducedMotion } from '../ui/stream-reveal'
import { keptStill, moveRows, rowsBefore, rowTails, scrolledRows, stopRowMoves, tailDisplaced, type KeptRow, type RowsBefore, type RowTail } from './row-motion'

type ScrollIntent = 'up' | 'down' | null
interface VirtualizedBlock {
  id: string
  type: string
}

/**
 * How many rows the list draws beyond each edge of the view, at most, so a
 * row is drawn before it scrolls in; `drawnRows` draws only those within a
 * view's height of the edge.
 */
const OVERSCAN = 8

/**
 * The rows the list draws: those in view, and beyond each edge up to
 * `OVERSCAN` rows that start or end within a view's height of it. A
 * transcript of long answers then draws no screens of them beyond the
 * next, which nobody sees as the list opens, while a run of short rows,
 * many to a screen, still has its rows ready.
 */
function drawnRows(range: Pick<Range, 'startIndex' | 'endIndex'>, rows: readonly VirtualItem[], offset: number, height: number): VirtualItem[] {
  let first = range.startIndex
  while (first > 0 && range.startIndex - first < OVERSCAN && rows[first - 1]!.end > offset - height)
    first -= 1
  let last = range.endIndex
  while (last < rows.length - 1 && last - range.endIndex < OVERSCAN && rows[last + 1]!.start < offset + 2 * height)
    last += 1
  return Array.from({ length: last - first + 1 }, (_, index) => rows[first + index]!)
}

/** Whether a control or a <details> is open: its `aria-expanded`, or its `open`. */
function openState(element: Element): string | null {
  return element instanceof HTMLDetailsElement ? String(element.open) : element.getAttribute('aria-expanded')
}

/** What a row's controls and <details> hold open, each by its element. */
function disclosures(row: HTMLElement): Map<Element, string | null> {
  return new Map([...row.querySelectorAll('[aria-expanded], details')].map((element) => [element, openState(element)]))
}

/** Space between transcript rows; a row placed after the list keeps it too. */
export const BLOCK_GAP = 4
/** A row the reader acted on changed its height by more than rounding. */
const RESIZED_PX = 1
/**
 * How long a click or key press in the list holds the view still: a row the
 * reader opens or folds changes its height over a fold, and what they acted
 * on stays where it is meanwhile.
 */
const READER_LAYOUT_MS = FOLD_MS + 150

const BLOCK_HEIGHT_ESTIMATES: Record<string, number> = {
  user: 40,
  steer: 40,
  agent_message: 28,
  pending_steer: 40,
  queue_divider: 36,
  queued_message: 40,
  resume: 0,
  thinking: 20,
  opaque: 28,
  text: 40,
  response: 24,
  tool_call: 28,
  pending_call: 28,
  // A run's row folded is its 28px face, as the tail row it takes over from is.
  work_group: 28,
  activity_slot: 28,
  error: 28,
  abort: 28,
  compaction_boundary: 36,
  compaction_marker: 36,
  compaction_progress: 36,
  clear: 36,
  history_edge: 36,
  session_failure: 52,
}

/** A paragraph's place among the row's children and across the top of the view. */
interface ParagraphPlace {
  path: number[]
  offset: number
  above: number
}

export interface ScrollAnchor {
  blockId: string
  /** A block of the row and its index in the transcript, for reading a missing page. */
  source?: { block: string, index: number }
  /** At another width the same pixel offset can fall past the end of the reply. */
  paragraph?: ParagraphPlace & { width: number }
  anchorIndex: number
  offsetPx: number
  scrollTop: number
}

/**
 * The row in view as the list follows it: where it starts in the list, which
 * rows added or removed above it move.
 */
interface ViewAnchor extends ScrollAnchor {
  start: number
  /** Its row's key, which a row keeps across the forms its block takes. */
  key: string
  type: string
}

export interface PersistedScrollState {
  /**
   * The row the reader left in view, where the list opens again; null when
   * the reader followed the end, where it opens again with what arrived
   * meanwhile, as a chat app reopens a conversation left at its latest.
   */
  anchor: ScrollAnchor | null
  /**
   * Where the transcript ended when the reader left (`transcriptEnd`): one
   * that ends elsewhere now opens at its end, with what arrived, rather than
   * at `anchor`.
   */
  end?: string
  heightCache: Map<string, number>
}

/**
 * How many `row.missing` lines one list writes, since a list that drew a row it
 * does not hold draws it again in every frame.
 */
const MISSING_LINES = 5
/**
 * How quickly the view glides to the end it follows: the distance left
 * shrinks by e in this many milliseconds, so most of a new line is scrolled
 * in within about 150 ms, as long as text streams, without a step.
 */
const GLIDE_MS = 50
/** The keys that scroll a focused list. */
const SCROLL_KEYS = new Set(['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' '])
/** How long the scroll stays still before the list writes where it stopped. */
const SCROLL_SETTLE_MS = 250
/**
 * How long after its last scroll event, or the finger's lifting, a scroll
 * has ended, momentum included, which goes on sending scroll events while it
 * runs. Longer than the 150 ms the virtualizer holds its own corrections back
 * on iOS after either, so none it holds back is left to it.
 */
const MOMENTUM_END_MS = 200

export interface BlockVirtualizerOptions<Block extends VirtualizedBlock> {
  /** The conversation and agent the list shows, which its lines are written under. */
  log?: { conversation: () => string | undefined, node: () => string | null | undefined }
  /**
   * What names a row across the forms its block takes; the block's id by
   * default. A row named the same is kept, with its measured height, rather
   * than built anew and laid out at a guess for a frame.
   */
  keyOf?: (block: Block) => string
  /** The scroller moved, before the list measures its rows, including a move the list made in this frame. */
  onScrollTop?: (top: number) => void
  /**
   * Whether what the list shows still catches up with its source, as a
   * conversation opened from its copy on disk does until its session has
   * told what changed since: what joins or grows meanwhile is no content
   * arriving, and the list takes it in place, as it does its first
   * measurements. Never, by default.
   */
  behind?: () => boolean
  /** Whether the list reaches the transcript's end, not just the end of a page. */
  latest?: () => boolean
  /** Where the shown transcript ends (`transcriptEnd`), while the list shows its latest window. */
  end?: () => string | undefined
}

export function useBlockVirtualizer<Block extends VirtualizedBlock>(
  scrollContainer: Readonly<Ref<HTMLElement | undefined>>,
  blocks: Ref<Block[]>,
  persistedState: () => PersistedScrollState | undefined,
  options: BlockVirtualizerOptions<Block> = {},
) {
  const keyOf = options.keyOf ?? ((block: Block) => block.id)
  /** Writes a line of the list under its conversation, with its agent and size. */
  function logList(level: 'debug' | 'info' | 'error', event: string, fields: Record<string, unknown> = {}): void {
    const node = options.log?.node()
    pageLog[level](event, { ...(node ? { node } : {}), rows: blocks.value.length, ...fields }, options.log?.conversation())
  }
  /** What the virtualizer moved the view by to keep the row in view, since the last line of the scroll. */
  let resizeCorrections = 0
  let resizeCorrectedPx = 0
  /** Lines written of rows the list drew and does not hold, by their count (`MISSING_LINES`). */
  let missingLines = 0
  const scrollOffset = ref(0)
  /**
   * Where the list last scrolled itself to, by the virtualizer or here: a scroll
   * event that stands elsewhere is the reader's.
   */
  let scrolledTo = Number.NaN
  // A move the list makes during layout or a glide sends its scroll event
  // only next frame. The rows must already stand at the new position now.
  function scrolledByList(el: HTMLElement | undefined): void {
    scrolledTo = el?.scrollTop ?? Number.NaN
    if (el)
      options.onScrollTop?.(scrolledTo)
  }
  /**
   * How far the list's end lies below the view, as of the last scroll or
   * growth.
   */
  const endDistance = ref(0)
  /**
   * How far below the view's top the last block brought into view starts
   * (`revealOffset`): the virtualizer's room above a row it scrolls to the
   * start, which only `reveal` asks for.
   */
  let revealRoom = 0
  /**
   * The row `reveal` placed at a guess of its height, until the list
   * measures it; or the row a part of which it placed, such as a step of a
   * run that opens to show it, placed again as each measurement of the row
   * comes until `until`, while the row grows over its fold.
   */
  let revealing: { key: string, coveredBottom: number, part: { selector: string, until: number } | null } | null = null
  const isRestored = ref(false)

  /**
   * Rows above the view that change height move the rows in view, and the
   * view moves by as much to keep them still. The list makes each such
   * correction itself, never the virtualizer, which scrolls as the row is
   * measured: the list's box has not grown yet then, so near the end the
   * browser clamps the position, and the rows in view are pushed down by
   * what it cut off. The list scrolls once the update that lays the rows out
   * by their heights has run, before the frame is painted.
   *
   * iOS stops a scroll's momentum when a page writes the scroll position, so
   * while the reader scrolls there the rows are drawn `rowsShift` px above
   * their places instead, the view's own position unwritten; once the scroll
   * ends, the view takes the shift over in one step that moves nothing on
   * screen. Virtuoso keeps a list still on iOS the same way.
   */
  const shiftsRows = typeof navigator !== 'undefined'
    && deviceSystem({ userAgent: navigator.userAgent, maxTouchPoints: navigator.maxTouchPoints }) === 'ios'
  /** How far above their places the rows are drawn, with the list's box. */
  const rowsShift = ref(0)
  /**
   * Where the view starts in the list while a settled shift is written: the
   * update that draws the rows at their places runs before the scroller
   * takes the shift over.
   */
  let settlingTop: number | null = null
  /**
   * What the rows above the view moved the rows in view by, unless the rows
   * are shifted for it: the view scrolls by as much once the update that
   * lays the rows out by their heights has run, when the list is tall enough
   * for it.
   */
  let pendingScrollBy = 0
  /**
   * Where the scroller stood when the first of those moves came: the view
   * scrolls from there, as the update that lays the rows out can clamp the
   * position when the list gets shorter.
   */
  let pendingFrom: number | null = null
  /**
   * The rows whose change of height the view followed since the rows were
   * last laid out: the rows below each stood still, so their moves start
   * from there (`keptStill`).
   */
  let keptRows: KeptRow[] = []
  /** A finger is on the list. */
  let touching = false
  /** Ends the reader's scroll `MOMENTUM_END_MS` after its last scroll event. */
  let momentumEnd: ReturnType<typeof setTimeout> | undefined
  /** Where the view starts in the list: the scroller's position, and the rows' shift below it. */
  function viewTop(el: HTMLElement): number {
    return settlingTop ?? el.scrollTop + rowsShift.value
  }
  /** The reader scrolls the list now: a finger is on it, or its scroll has not ended. */
  function readerScrolls(): boolean {
    return touching || momentumEnd !== undefined
  }
  /**
   * The rows above the view moved the rows in view by `by` px: the view
   * follows them, by the rows' shift while the reader scrolls on iOS, by a
   * scroll after the update otherwise. The virtualizer's place for the view
   * moves at once, so the update draws the rows the view will show.
   */
  function followRowsAbove(by: number, row?: { key: string, index: number }): void {
    virtualizer.value.scrollOffset = (virtualizer.value.scrollOffset ?? 0) + by
    scrollOffset.value = virtualizer.value.scrollOffset
    if (row) {
      keptRows.push({ ...row, by })
      // A page can change again before the next layout reads the anchor.
      // Count this resize once. A paragraph moving inside the anchor row
      // moves the view but not the start of the row.
      if (lastAnchor && row.index < lastAnchor.anchorIndex)
        lastAnchor.start += by
    }
    if (shiftsRows && readerScrolls()) {
      rowsShift.value += by
      return
    }
    pendingFrom ??= scrollContainer.value?.scrollTop ?? null
    pendingScrollBy += by
  }
  /** Scrolls the view by what `followRowsAbove` held for the update that has now run. */
  function scrollPending(): void {
    const el = scrollContainer.value
    const by = pendingScrollBy
    const from = pendingFrom
    pendingScrollBy = 0
    pendingFrom = null
    if (!el || from === null || by === 0)
      return
    el.scrollTop = from + by
    scrolledByList(el)
    // The scroller takes the view no further than its end, and a list
    // shorter than the view nowhere: the rows the view was to follow stood
    // still only by what it did scroll, and the virtualizer's place for the
    // view is where the view is.
    const short = from + by - el.scrollTop
    if (Math.abs(short) >= 1) {
      // A taller view can leave too little below the paragraph to keep it
      // at the top. Don't ask for the same unreachable position again.
      reflowAt = null
      const share = (by - short) / by
      keptRows = keptRows.map((row) => ({ ...row, by: row.by * share }))
      virtualizer.value.scrollOffset = (virtualizer.value.scrollOffset ?? 0) - short
      scrollOffset.value = virtualizer.value.scrollOffset
    }
    // The list's own scroll is no move of any row, as `keptStill` says of the rows it kept.
    if (seen)
      seen = { ...seen, scrollTop: seen.scrollTop + el.scrollTop - from }
  }
  /**
   * The view takes the rows' shift over: the rows are drawn at their places
   * and, once that update has run, the scroller moves by as much, which moves
   * nothing on screen. It waits while the reader scrolls, and while iOS
   * bounces the list past an edge, where a written position ends the bounce
   * early, unless `now` asks for it, as when the list scrolls itself or the
   * view reaches an edge the shift keeps it from passing.
   */
  function settleShift(now = false): Promise<void> | undefined {
    const el = scrollContainer.value
    if (!el || rowsShift.value === 0)
      return undefined
    if (!now && (readerScrolls() || el.scrollTop < 0 || el.scrollTop > el.scrollHeight - el.clientHeight))
      return undefined
    // Taken before the box changes height, which would clamp the position.
    const target = viewTop(el)
    const by = rowsShift.value
    settlingTop = target
    rowsShift.value = 0
    return nextTick(() => {
      settlingTop = null
      el.scrollTop = target
      scrolledByList(el)
      // The rows stand where the reader saw them: no row moved.
      if (seen)
        seen = { ...seen, scrollTop: seen.scrollTop + by }
      logList('debug', 'list.anchor_corrected', { reason: 'rows_shift_settled', delta_px: Math.round(by) })
    })
  }

  const rowKeys = keptComputed(() => blocks.value.map(keyOf))
  // The virtualizer looks up keys lazily. Its measurements must keep the
  // order they were made in, even after a page changed the rows at those
  // indexes and before the virtualizer took the new options.
  const keyAt = computed(() => {
    const keys = rowKeys.value
    return (index: number) => keys[index] ?? index
  })
  // The loading row can stay first while a whole page joins below it.
  function prefixChanged(now: readonly string[], before: readonly string[]): boolean {
    return now[0] !== before[0] || (blocks.value[0]?.type === 'history_edge' && now[1] !== before[1])
  }

  // Until the scroller is measured, as tall as the window, which it never
  // exceeds: the first render covers the view, at worst a little more. Read
  // once: the options would be made anew at every change of the window's
  // height, and the virtualizer would place every row again.
  const initialRect = { width: 0, height: windowHeight.value }
  const virtualizer = useVirtualizer<HTMLElement, HTMLElement>(
    computed(() => ({
      count: rowKeys.value.length,
      // An empty list has no place yet: once it has rows, it starts at
      // `placement()`, so its first render is of the rows it will show.
      enabled: rowKeys.value.length > 0,
      initialOffset: placement,
      initialRect,
      getScrollElement: () => scrollContainer.value ?? null,
      // The virtualizer places the view in the list: on the scroller, below
      // the rows' shift. The position is read when it is reported: the
      // virtualizer also reports, once a scroll ends, the one it read last.
      observeElementOffset: (instance, report) =>
        observeElementOffset(instance, (offset, isScrolling) => {
          // A scroll can settle after the window disappears. A hidden
          // scroller reads as zero, but keeps its offset when it returns.
          if (instance.scrollRect?.height === 0) {
            report(instance.scrollOffset ?? offset, false)
            return
          }
          report(scrollContainer.value ? viewTop(scrollContainer.value) : offset + rowsShift.value, isScrolling)
          // Read the anchor after the virtualizer has the same offset.
          if (isScrolling)
            onScroll()
        }),
      scrollToFn: (offset, options, instance) => {
        // The list scrolls itself: what it held for the reader's scroll is
        // superseded, and the rows go back to their places first, as the
        // position it writes is theirs.
        pendingScrollBy = 0
        pendingFrom = null
        keptRows = []
        const settled = settleShift(true)
        if (settled) {
          void settled.then(() => {
            elementScroll(offset, options, instance)
            scrolledByList(scrollContainer.value)
          })
          return
        }
        // The virtualizer scrolls to follow a row's growth or shrinking inside
        // the observer's callback, before the list is updated: the rows are
        // read before the scroll moves them.
        seeRows()
        elementScroll(offset, options, instance)
        scrolledByList(scrollContainer.value)
      },
      estimateSize,
      // A row is measured only in the document (`measureElement` below), as
      // the observer reports only rows there.
      measureElement: (element, entry, instance) => {
        const index = instance.indexFromElement(element)
        const key = instance.options.getItemKey(index)
        const known = instance.itemSizeCache.get(key)
        // A hidden list can report a line for every letter. Keep its last
        // measurements until the rows have a width to wrap at again.
        // Both widths are layout pixels. A window scaling into place does
        // not rewrap the text, even though its drawn width changes.
        const width = entry?.borderBoxSize?.[0]?.inlineSize ?? element.offsetWidth
        if (width <= 0)
          return known ?? estimateSize(index)
        noteRowWidth(element, width)
        const size = measureRow(element, entry, instance)
        if (known !== undefined && size < known)
          keepReaderControl(element)
        // The virtualizer records a measurement only when it differs from the
        // estimate. A row measured as estimated is a size too: kept by its key,
        // it stays when the row's kind changes under the key, instead of
        // falling back to the estimate of the new kind, which is another size.
        if (known === undefined && size === estimateSize(index))
          instance.itemSizeCache.set(key, size)
        revealMeasured(index, size)
        return size
      },
      scrollPaddingStart: revealRoom,
      overscan: OVERSCAN,
      gap: BLOCK_GAP,
      getItemKey: keyAt.value,
    })),
  )

  /** A row's height until it is measured: as last measured, or by its kind. */
  function estimateSize(index: number): number {
    const block = blocks.value[index]
    if (!block)
      return 40
    return persistedState()?.heightCache.get(keyOf(block)) ?? (BLOCK_HEIGHT_ESTIMATES[block.type] ?? 40)
  }

  /**
   * Where the list starts when it first has rows, before any is measured: where
   * the reader left it, or its end. `restoreScroll` then puts the scroller
   * there and corrects for the rows' real heights. A list that rendered at its
   * top first would mount a screen of rows only to replace them, which costs as
   * much as the rows the reader sees.
   */
  function placement(): number {
    const size = virtualizer.value.getTotalSize()
    const place = savedPlace()
    if (place) {
      const row = virtualizer.value.measurementsCache[place.index]
      // Draw the saved row even if it is now much shorter. Only the row
      // itself can tell where its paragraph stands after wrapping anew.
      if (row)
        return Math.max(0, row.start - Math.max(-row.size + 1, place.anchor.offsetPx))
    }
    return Math.max(0, size - initialRect.height)
  }

  // The list can mount empty, before the draft supplies the saved place.
  // Read it when the first rows arrive, never to move an already placed
  // view. Pages can come and go, so the row's ID, not its index, names it.
  function savedPlace() {
    const saved = persistedState()
    const anchor = saved?.anchor
    if (!anchor || !sameEnd(saved.end, options.end?.()))
      return null
    const index = blocks.value.findIndex((block) => block.id === anchor.blockId)
    return index < 0 ? null : { anchor, index }
  }

  const virtualItems = keptComputed(() => {
    // The visible range comes from the virtualizer's binary search. What to
    // draw beyond it changes even within a tall row. Derive that here instead
    // of replacing the options, which invalidates every row's measurements.
    void scrollOffset.value
    const instance = virtualizer.value
    const range = instance.calculateRange()
    if (!range)
      return []
    return drawnRows(range, instance.measurementsCache, instance.scrollOffset ?? 0, instance.scrollRect?.height ?? initialRect.height)
  })
  const totalSize = computed(() => virtualizer.value.getTotalSize())

  /**
   * The row elements the virtualizer watches, whose later changes of size its
   * resize observer reports.
   */
  const watched = new WeakSet<HTMLElement>()

  /**
   * Hands the virtualizer a row as it mounts, which it measures once the
   * update that mounts it has run, and then watches. Vue calls a row's ref
   * while it mounts the row, before the row's own components have run their
   * mounted hooks, where a long message folds: measured then, the row would
   * be known by a height it never shows, which a row that leaves the list
   * before the observer reports again keeps. The measure still comes before
   * the frame is painted, so the row is never drawn at a guess.
   *
   * Vue calls a row's ref again at every update of the list, as a turn
   * streams; measuring each row again there would read its height while the
   * styles the update changed are not yet computed, so the browser would
   * recompute them for each row. A row's later sizes come from the observer,
   * after the browser laid the frame out.
   */
  function measureElement(el: Element | null) {
    if (!(el instanceof HTMLElement) || watched.has(el))
      return
    watched.add(el)
    void nextTick(() => {
      // By then the list that mounted the row is in the document, where the
      // row has its height; a row the same update mounted and removed again
      // was never shown.
      if (el.isConnected)
        virtualizer.value.measureElement(el)
    })
  }

  // Reaching a temporary edge asks for the next page, not a jump over it.
  // Once the page arrives, the reader still has to scroll to the real end.
  const latest = options.latest ?? (() => true)
  const shouldAutoScroll = ref(latest())
  watch(latest, (atEnd) => {
    if (!atEnd)
      follow(false, 'reading_history')
  }, { flush: 'sync' })
  /** Whether the list follows its end, as `shouldAutoScroll` says; every change is a line, with its cause. */
  function follow(following: boolean, cause: string): void {
    if ((following && !latest()) || shouldAutoScroll.value === following)
      return
    shouldAutoScroll.value = following
    if (following)
      followedFrom = scrollContainer.value?.scrollTop ?? 0
    logList('info', 'list.follow_changed', { following, cause, end_distance_px: Math.round(endDistance.value) })
  }
  /**
   * The list follows its end, or its end is in view: otherwise the reader is
   * offered the way back to it. One rule for every way of leaving the end,
   * a small scroll up as much as a row opened at the end.
   */
  const isAtBottom = computed(() => latest() && (shouldAutoScroll.value || endDistance.value < AT_END_PX))
  let isProgrammaticScroll = false
  let pendingIntent: ScrollIntent = null
  /**
   * Where the view stood when the list last had it at its place while it
   * followed its end: where the list itself last put it, or where the reader
   * joined the end. The reader leaves the end by how far above this their
   * scrolls have taken the view, however many they were, never by how far
   * the end lies below the view, which is also what a glide has not caught
   * up with yet.
   */
  let followedFrom = 0
  /** Where the view stood at the last scroll event. */
  let eventTop: number | undefined
  let touchStartY = 0
  let furthestDistanceSinceDisengage = 0

  // The reader opened or folded something. Until the fold ends, the view
  // neither follows the end nor corrects for the row's new height, so the row
  // they acted on stays put and what follows it moves, as a browser keeps a
  // <details> the reader opens in place. A row that gets shorter, such as a
  // long message folded from Show Less at its end, keeps the control the
  // reader used where it was instead, its Show More where the Show Less
  // stood, as chat apps keep a message folded back in view: kept by its top,
  // the view would land on whatever follows the row, or at the list's end.
  //
  // Then the list is at its end or not by where it is: it follows only when its
  // end is in view, as scrolling there re-engages it. The nearness that keeps
  // following while the reader scrolls does not decide it, since a row opened
  // at the end grows below the view by less than that, and following would pull
  // its steps up under the reader the next time the list grows.
  //
  // A click that opened or folded nothing leaves following as it was, and the
  // view catches up with what arrived while it held: a click on a copy button,
  // or on a reply's text while it streams, which grows the row by itself. The
  // reader changed a row when it changed height and a control or a <details>
  // it held then opened or folded (`aria-expanded`, `open`), or the control
  // they clicked gave way to what it opened, as Edit gives way to its editor;
  // never by the row's height alone, nor by controls that came since, as the
  // steps that join a run. An act the list does not see, as a comment or a
  // side question sent from the field that floats over a reply, says itself
  // that it changes its row (`holdForReader`).
  let readerLayoutUntil = 0
  let readerLayoutTimer: ReturnType<typeof setTimeout> | undefined
  /**
   * The rows the reader acted on while the view holds, each with its height
   * and what it held open (`disclosures`) when first acted on.
   */
  const readerRows = new Map<HTMLElement, { height: number, disclosures: Map<Element, string | null>, controls: Set<Element>, changes: boolean }>()
  /**
   * The control the reader last acted on while the view holds, and how far
   * below the view's top it stood then.
   */
  let readerControl: { element: Element, top: number } | null = null
  function holdsView(): boolean {
    return performance.now() < readerLayoutUntil
  }
  function readerChangesLayout(event: Event): void {
    readerActsOn(event.target instanceof Element ? event.target : null, false)
  }
  /** The reader acted on `target`, an act that `changes` its row when it says so. */
  function readerActsOn(target: Element | null, changes: boolean): void {
    const row = target?.closest<HTMLElement>('[data-index]') ?? null
    // A click that can change no row holds nothing: one on a row with nothing
    // to open or fold, and on no control of it, as a click on a reply's text
    // is. The list goes on following through it, where a hold would leave
    // the end out of view for its length while a reply streams.
    if (!changes && !target?.closest('button, summary, a, [role="button"]') && !row?.querySelector('[aria-expanded], details'))
      return
    if (row && !readerRows.has(row))
      readerRows.set(row, { height: row.getBoundingClientRect().height, disclosures: disclosures(row), controls: new Set(), changes })
    else if (row && changes)
      readerRows.get(row)!.changes = true
    const clicked = target?.closest('button, summary, [role="button"]')
    if (row && clicked)
      readerRows.get(row)!.controls.add(clicked)
    const control = target?.closest('button, summary, a, [role="button"]') ?? target
    readerControl = control ? { element: control, top: control.getBoundingClientRect().top } : null
    readerLayoutUntil = performance.now() + READER_LAYOUT_MS
    clearTimeout(readerLayoutTimer)
    readerLayoutTimer = setTimeout(() => {
      readerLayoutTimer = undefined
      const el = scrollContainer.value
      const resized = [...readerRows].some(([row, was]) =>
        Math.abs(row.getBoundingClientRect().height - was.height) > RESIZED_PX
        && (was.changes
          || [...was.disclosures].some(([element, state]) => element.isConnected && openState(element) !== state)
          || [...was.controls].some((control) => !control.isConnected)))
      readerRows.clear()
      readerControl = null
      // A fold can finish after the reader minimized the window. Its
      // hidden scroll range is zero, not a return to the end.
      if (!el?.clientHeight)
        return
      const dist = distanceFromBottom(el)
      endDistance.value = dist
      if (resized || !shouldAutoScroll.value)
        follow(dist < AT_END_PX, 'reader_changed_layout')
      else
        glideToEnd()
    }, READER_LAYOUT_MS)
  }
  /**
   * The view stops holding for what the reader opened, as when they then go
   * to the end: their later act decides where the view is.
   */
  function endHold(): void {
    clearTimeout(readerLayoutTimer)
    readerLayoutTimer = undefined
    readerLayoutUntil = 0
    readerRows.clear()
    readerControl = null
  }
  onScopeDispose(endHold)

  /**
   * While the view holds, scrolls it by as much as the control the reader
   * acted on in `row` moved, so it stands where it stood. It runs as the
   * shorter row is measured, before the list lays the rows out by its new
   * height: a row above the view by then would leave the list, and the
   * control with it.
   */
  function keepReaderControl(row: HTMLElement): void {
    const el = scrollContainer.value
    const control = readerControl
    if (!el || !holdsView() || !control || !row.contains(control.element))
      return
    const moved = control.element.getBoundingClientRect().top - control.top
    if (Math.abs(moved) <= RESIZED_PX)
      return
    // The virtualizer's offset moves with the scroller's in the same step, as
    // it does when rows are added above the view.
    virtualizer.value.scrollOffset = viewTop(el) + moved
    el.scrollTop += moved
    scrolledByList(el)
    scrollOffset.value = viewTop(el)
    logList('debug', 'list.anchor_corrected', { reason: 'reader_control', delta_px: Math.round(moved) })
  }

  // Place the scroller and its virtual rows together. Scrolling to an index
  // would keep chasing it in later frames, undoing the reader's first scroll.
  function placeView(el: HTMLElement, top: number): void {
    pendingScrollBy = 0
    pendingFrom = null
    keptRows = []
    el.scrollTop = top
    scrolledByList(el)
    scrollOffset.value = viewTop(el)
    virtualizer.value.scrollOffset = scrollOffset.value
    endDistance.value = distanceFromBottom(el)
  }

  function scrollToBottom() {
    const el = scrollContainer.value
    if (!el)
      return
    const settled = settleShift(true)
    if (settled) {
      void settled.then(scrollToBottom)
      return
    }
    placeView(el, el.scrollHeight)
    followedFrom = el.scrollTop
    furthestDistanceSinceDisengage = 0
  }

  /**
   * Brings the block `id` into view where `revealOffset` places it, in the part
   * of the view `coveredBottom` pixels of the dock leave visible, and stops
   * following the end, as a search result opened at a message asks. False while
   * the list has no such block, such as before its history arrives.
   *
   * A row not measured yet is placed by its estimated height, and placed again
   * by its real one once it is measured. With `part`, a selector of an element
   * inside the row, such as a step of an open run, that element is what
   * `revealOffset` places, once the row draws it.
   */
  function reveal(id: string, coveredBottom = 0, part?: string): boolean {
    const index = blocks.value.findIndex((block) => block.id === id)
    if (index < 0) {
      logList('info', 'list.revealed', { block: id, row: -1, part: part !== undefined })
      return false
    }
    // The list is placed: the restore of a saved position no longer applies.
    isRestored.value = true
    follow(false, 'reveal')
    logList('info', 'list.revealed', { block: id, row: index, part: part !== undefined })
    const key = keyOf(blocks.value[index]!)
    if (part !== undefined)
      revealing = { key, coveredBottom, part: { selector: part, until: performance.now() + READER_LAYOUT_MS } }
    else
      revealing = virtualizer.value.itemSizeCache.has(key) ? null : { key, coveredBottom, part: null }
    placeRevealed(index, virtualizer.value.measurementsCache[index]?.size ?? estimateSize(index), coveredBottom, part)
    return true
  }

  /** A reveal places a part of a row whose fold may still be opening. */
  function placingPart(): boolean {
    return !!revealing?.part && performance.now() <= revealing.part.until
  }

  /**
   * Where the element `part` names stands inside the row at `index` as drawn;
   * null while the row does not draw it.
   */
  function partBox(el: HTMLElement, index: number, part: string): { top: number, height: number } | null {
    const row = el.querySelector(`[data-index="${index}"]`)
    const found = row?.querySelector(part)
    if (!row || !found)
      return null
    const box = found.getBoundingClientRect()
    const scale = drawnScale(el)
    return { top: (box.top - row.getBoundingClientRect().top) / scale, height: box.height / scale }
  }

  function placeRevealed(index: number, size: number, coveredBottom: number, part?: string): void {
    const el = scrollContainer.value
    if (!el)
      return
    const view = el.clientHeight - coveredBottom
    const box = part === undefined ? null : partBox(el, index, part)
    // A part stands where the rule places it, its row starting above it by as
    // much.
    revealRoom = box ? revealOffset(box.height, view) - box.top : revealOffset(size, view)
    // The room applies at once, to this scroll and to the virtualizer's
    // corrections of it while the rows around it are measured.
    virtualizer.value.setOptions({ ...virtualizer.value.options, scrollPaddingStart: revealRoom })
    isProgrammaticScroll = true
    virtualizer.value.scrollToIndex(index, { align: 'start' })
    isProgrammaticScroll = false
  }

  /**
   * The row `reveal` placed at a guess measured `size`: placed again when
   * its real height places it elsewhere. A row whose part it placed is
   * placed again at each measurement until its fold has had time to end,
   * as the list's room below grows with it.
   */
  function revealMeasured(index: number, size: number): void {
    const block = blocks.value[index]
    if (!revealing || !block || keyOf(block) !== revealing.key)
      return
    const { coveredBottom, part } = revealing
    if (part) {
      if (performance.now() > part.until) {
        revealing = null
        return
      }
      // After the measure returns, as below.
      queueMicrotask(() => placeRevealed(index, size, coveredBottom, part.selector))
      return
    }
    revealing = null
    const el = scrollContainer.value
    if (el && revealOffset(size, el.clientHeight - coveredBottom) !== revealRoom)
      // After the measure returns, so the list holds the height it places by.
      queueMicrotask(() => placeRevealed(index, size, coveredBottom))
  }

  /** The reader goes to the end, by the arrow or by sending: the list follows it from there, and glides to it. */
  function scrollToBottomExplicit() {
    endHold()
    follow(true, 'jump_to_end')
    glideToEnd()
  }

  /**
   * What covers the list's end grew, or the list got shorter, as the dock or
   * an on-screen keyboard does: the view stays at the end in the same frame,
   * so the latest line is never hidden for one.
   */
  function keepEnd() {
    // The dock can resize between the wheel and the scroll event. Don't
    // erase the reader's first step while the event is still on its way.
    const el = scrollContainer.value
    if (!el || !latest() || (pendingIntent === 'up' && leftEnd(el)))
      return
    follow(true, 'jump_to_end')
    scrollToBottom()
  }

  function leftEnd(el: HTMLElement): boolean {
    return Math.min(followedFrom, el.scrollHeight - el.clientHeight) - el.scrollTop >= AT_END_PX
  }

  /**
   * A scroll event's part in whether the list follows its end: `dist` is how
   * far the end now lies below the view, `rose` how far up the list the view
   * went since the scroll event before, and `readers` whether the view
   * stands elsewhere than the list last put it.
   */
  function updateAutoScrollState(el: HTMLElement, dist: number, threshold: number, rose: number, readers: boolean) {
    if (pendingIntent === 'up' || !shouldAutoScroll.value) {
      furthestDistanceSinceDisengage = Math.max(furthestDistanceSinceDisengage, dist)
    }
    // A part placed while its row opens can land at the list's end before
    // the row has grown below it: the reveal ended following, and the list
    // does not take that end for the reader's.
    if (isProgrammaticScroll || placingPart())
      return
    // The reader's scroll: one the list heard an input of, or one that left
    // the view elsewhere than the list last put it, as a dragged scrollbar's
    // or a key's pressed with the focus outside the list.
    const theirs = pendingIntent !== null || readers
    if (shouldAutoScroll.value) {
      if (!theirs)
        return
      if (dist < 1) {
        // At the very end the view stands where the list has it, whoever put it there.
        followedFrom = el.scrollTop
        return
      }
      // The reader leaves the end once their scrolls have taken the view up
      // by as much as brings the end out of view: less, as a wheel's small
      // turn or a trackpad's settling, leaves them at the end, also while a
      // reply streams and the end already lies a line or two below the
      // view. The list's place for the view is never past the end, where a
      // bounce at the end takes the view.
      if (leftEnd(el))
        follow(false, 'reader_scrolled_up')
      // Nothing else ends following: not a scroll down, and not the list's
      // own scroll that comes after an input which scrolled nothing, as a
      // wheel turned down at the end, however far below the view the end
      // lies then.
      return
    }
    // The way the reader scrolls: their input's, or the way the view went
    // for a scroll the list hears no input of.
    const way: ScrollIntent = pendingIntent ?? (rose > 0 ? 'up' : rose < 0 ? 'down' : null)
    if (theirs && way === 'down' &&
      dist <= threshold &&
      furthestDistanceSinceDisengage > threshold) {
      follow(true, 'reader_scrolled_to_end')
      furthestDistanceSinceDisengage = 0
    } else if (dist < AT_END_PX) {
      follow(true, 'end_in_view')
      furthestDistanceSinceDisengage = 0
    }
  }

  watch(
    scrollContainer,
    (el, _, onCleanup) => {
      if (!el)
        return
      // The rows still sliding to their places go there at once when the
      // reader scrolls: a slide that ran on would carry what they scroll to
      // against their scroll. Where the rows stood meanwhile is forgotten
      // with it, so the next update slides no row from there.
      const stopSlides = () => {
        stopRowMoves(el)
        seen = null
      }
      const onWheel = (e: WheelEvent) => {
        readerTakes()
        stopSlides()
        if (e.deltaY < 0)
          pendingIntent = 'up'
        if (e.deltaY > 0)
          pendingIntent = 'down'
      }
      // A touch's later events go to the element it began on, and to that
      // element alone once the page has removed it, as a reply that streams
      // draws its text anew under the finger: an element out of the document
      // passes its events to no listener of the scroller or the window. So
      // the list listens on that element too, until the fingers have lifted.
      const touched = new Set<EventTarget>()
      const forgetTouched = () => {
        for (const target of touched) {
          target.removeEventListener('touchmove', onTouchMove as EventListener)
          target.removeEventListener('touchend', onTouchEnd as EventListener)
          target.removeEventListener('touchcancel', onTouchEnd as EventListener)
        }
        touched.clear()
      }
      const onTouchStart = (e: TouchEvent) => {
        touchStartY = e.touches[0]?.clientY ?? 0
        touching = true
        readerTakes()
        // The scroller hears its own touches already.
        if (e.target && e.target !== el && !touched.has(e.target)) {
          touched.add(e.target)
          e.target.addEventListener('touchmove', onTouchMove as EventListener, { passive: true })
          e.target.addEventListener('touchend', onTouchEnd as EventListener, { passive: true })
          e.target.addEventListener('touchcancel', onTouchEnd as EventListener, { passive: true })
        }
      }
      const onTouchEnd = (e: TouchEvent) => {
        if (!touching || e.touches.length > 0)
          return
        touching = false
        forgetTouched()
        // A touch that scrolled nothing sends no scroll event to settle the shift.
        endMomentumLater()
      }
      const onTouchMove = (e: TouchEvent) => {
        stopSlides()
        const touchY = e.touches[0]?.clientY ?? touchStartY
        if (touchY > touchStartY)
          pendingIntent = 'up'
        if (touchY < touchStartY)
          pendingIntent = 'down'
        touchStartY = touchY
      }
      const onKeydown = (e: KeyboardEvent) => {
        if (SCROLL_KEYS.has(e.key))
          readerTakes()
        if (e.key === 'Enter' || e.key === ' ')
          readerChangesLayout(e)
      }
      // A mouse or a pen held on the list or on its scrollbar, which stands
      // beside the scroller in its scroll area (`ScrollArea`), holds the
      // list as a finger does: the reader drags the bar or selects text.
      const area = el.parentElement ?? el
      const onPointerDown = (e: PointerEvent) => {
        if (e.pointerType === 'touch')
          return
        touching = true
        readerTakes()
        window.addEventListener('pointerup', onPointerUp, { capture: true })
        window.addEventListener('pointercancel', onPointerUp, { capture: true })
      }
      const onPointerUp = () => {
        window.removeEventListener('pointerup', onPointerUp, { capture: true })
        window.removeEventListener('pointercancel', onPointerUp, { capture: true })
        touching = false
        endMomentumLater()
      }
      area.addEventListener('pointerdown', onPointerDown, { capture: true })
      el.addEventListener('click', readerChangesLayout, { capture: true })
      el.addEventListener('keydown', onKeydown, { capture: true })
      el.addEventListener('wheel', onWheel, { passive: true })
      el.addEventListener('touchstart', onTouchStart, { passive: true })
      el.addEventListener('touchmove', onTouchMove, { passive: true })
      // The window hears the lift of every touch whose element is in the
      // document; one whose element left it is heard on that element
      // (`touched`).
      window.addEventListener('touchend', onTouchEnd, { passive: true, capture: true })
      window.addEventListener('touchcancel', onTouchEnd, { passive: true, capture: true })
      onCleanup(() => {
        area.removeEventListener('pointerdown', onPointerDown, { capture: true })
        window.removeEventListener('pointerup', onPointerUp, { capture: true })
        window.removeEventListener('pointercancel', onPointerUp, { capture: true })
        window.removeEventListener('touchend', onTouchEnd, { capture: true })
        window.removeEventListener('touchcancel', onTouchEnd, { capture: true })
        forgetTouched()
        el.removeEventListener('click', readerChangesLayout, { capture: true })
        el.removeEventListener('keydown', onKeydown, { capture: true })
        el.removeEventListener('wheel', onWheel)
        el.removeEventListener('touchstart', onTouchStart)
        el.removeEventListener('touchmove', onTouchMove)
      })
    },
    { immediate: true },
  )

  /**
   * The list grew or shrank at its end: a reader who follows it sees the view
   * glide to its end from the next frame (`glideToEnd`). Rows the virtualizer measures change
   * its total size, which it reports in the same frame; what follows the
   * rows reports its own size, as a resize observer does after layout and
   * before paint.
   */
  function followEnd(): void {
    // When the list has no layout, keep the last visible distance. The
    // viewport's resize observer places a following list when it returns.
    if (virtualizer.value.scrollRect?.height === 0)
      return
    if (!isRestored.value || !shouldAutoScroll.value || holdsView()) {
      // The list grew or shrank without following: its end moved off or
      // into the view with no scroll to say so.
      if (scrollContainer.value)
        endDistance.value = distanceFromBottom(scrollContainer.value)
      return
    }
    glideToEnd(!shownCaughtUp)
  }

  /**
   * The list has been painted where it was placed: from then on, what it
   * grows by at its end is content that arrived, which the view glides to,
   * while before it the rows' first measurements only correct the place.
   */
  let shownPlaced = false
  watch(isRestored, (placed) => {
    shownPlaced = false
    if (placed)
      requestAnimationFrame(() => requestAnimationFrame(() => {
        shownPlaced = isRestored.value
      }))
  }, { flush: 'sync' })

  /**
   * The list has been painted where it was placed, caught up with its source
   * (`behind`): from then on, what joins it or grows at its end arrived, and
   * the view glides to it and the rows slide for it (`moveRows`), while what
   * catching up brings before is taken in place at once. What lands in the
   * frame the catching up ends, as the first changes a session tells do,
   * is taken in place too. What the reader does, such as going to the end,
   * glides as ever.
   */
  let shownCaughtUp = false
  let catchUps = 0
  watch(() => isRestored.value && !(options.behind?.() ?? false), (caughtUp) => {
    shownCaughtUp = false
    const catchUp = ++catchUps
    if (caughtUp)
      requestAnimationFrame(() => requestAnimationFrame(() => {
        shownCaughtUp = catchUp === catchUps
      }))
  }, { flush: 'sync' })

  /**
   * The view following the end scrolls to it a little in each frame, the
   * scroll alone moving the rows, as use-stick-to-bottom does. Rows drawn
   * from where they stood while the view jumps under them would have to
   * land in the same frame as the jump, which iOS Safari paints a frame
   * apart: the rows drop by the growth for a frame, then come back.
   *
   * The glide is the list's own scroll: it ends no following, and moves no
   * row (`seen` goes with it). It stops when the reader touches the list,
   * scrolls it, or stops following, and resumes when their scroll ends.
   */
  let glideFrame = 0
  let glideAt = 0
  /**
   * The glide runs: every scroll meanwhile is the list's own, its glide or
   * its corrections, until the reader acts on the list (`readerTakes`).
   */
  let gliding = false
  function glideToEnd(jump = false): void {
    furthestDistanceSinceDisengage = 0
    // An end further than a view away is jumped to, as nobody follows a
    // glide that long (`moveRows` moves no row that far either), even while
    // a glide waits for its frame: a hidden page's frames do not come, and
    // the glide would run the whole way once it shows again.
    const el = scrollContainer.value
    if (!el || jump || !shownPlaced || prefersReducedMotion() || document.hidden || distanceFromBottom(el) > el.clientHeight) {
      cancelAnimationFrame(glideFrame)
      glideFrame = 0
      gliding = false
      scrollToBottom()
      return
    }
    if (glideFrame !== 0)
      return
    glideAt = performance.now()
    gliding = true
    glideFrame = requestAnimationFrame(glide)
  }
  function glide(now: number): void {
    glideFrame = 0
    gliding = false
    const el = scrollContainer.value
    if (!el || !shouldAutoScroll.value || holdsView() || readerScrolls())
      return
    if (rowsShift.value !== 0) {
      void settleShift(true)
      glideAt = now
      gliding = true
      glideFrame = requestAnimationFrame(glide)
      return
    }
    const end = el.scrollHeight - el.clientHeight
    const left = end - el.scrollTop
    if (left < 1)
      return
    gliding = true
    const step = Math.min(left, Math.max(1, Math.round(left * (1 - Math.exp(-(now - glideAt) / GLIDE_MS)))))
    glideAt = now
    el.scrollTop += step
    scrolledByList(el)
    if (seen)
      seen = scrolledRows(seen, el.scrollTop)
    glideFrame = requestAnimationFrame(glide)
  }
  /** The reader acts on the list: the glide stops, and what scrolls next is theirs. */
  function readerTakes(): void {
    cancelAnimationFrame(glideFrame)
    glideFrame = 0
    gliding = false
  }
  onScopeDispose(() => cancelAnimationFrame(glideFrame))
  // Dropping a row at the start can exactly offset one added at the end.
  // The anchor moved with the remaining rows, but the end still went on.
  watch([totalSize, rowKeys], followEnd, { flush: 'post' })

  // Content that comes or goes moves the rows to their places over
  // `ROW_MOVE_MS`, not in one frame (`moveRows`). They move from where the
  // reader saw them: the rows are read before the first update since the last
  // frame was painted, and later updates before the next paint, such as the
  // measure of rows that just mounted, move them from there too, so a place
  // the reader never saw is never the start of a move. What the reader scrolls
  // in between moves no row (`onScroll`), nor does a row they opened or a list
  // not yet placed.
  let seen: RowsBefore | null = null
  let unpainted = false
  // How tall the list placed each row, by key, when it last settled.
  const placedHeights = () => new Map(virtualItems.value.map((item) => [String(item.key), item.size]))
  let settled = new Map<string, number>()
  // Where each row's text ended in it then, for a row that grew above its end.
  let settledTails = new Map<string, RowTail>()
  const layout = [totalSize, virtualItems, rowKeys] as const
  let contentMeasured = false
  function seeRows(): void {
    const el = scrollContainer.value
    if (reflowing) {
      seen = null
      placeAcrossReflow()
      return
    }
    if (!shouldAutoScroll.value)
      remeasureReadAt()
    if (unpainted) {
      if (!el || !shownCaughtUp || holdsView())
        seen = null
      return
    }
    seen = el && shownCaughtUp && !holdsView() ? rowsBefore(el, settled, settledTails) : null
    unpainted = true
    // The frame that follows is painted at the end of the second callback.
    requestAnimationFrame(() => requestAnimationFrame(() => {
      unpainted = false
    }))
  }
  watch(layout, ([, items, keys], [, , before]) => {
    // Check the window about to render, not an earlier layout read while
    // the rows are changing.
    const missing = items.find((item) => item.index >= keys.length)
    if (missing && missingLines < MISSING_LINES) {
      missingLines += 1
      logList('error', 'row.missing', {
        index: missing.index,
        window_first: items[0]?.index ?? null,
        window_last: items.at(-1)?.index ?? null,
        lines_written: missingLines,
      })
    }
    // A scroll mounts rows and replaces estimates with measurements. Neither
    // changes the transcript. A page added or dropped above the view moves
    // the row positions and the scroller together, never the rows on screen.
    const changed = keys !== before
    const history = changed && before.length > 0 && keys.length > 0 && prefixChanged(keys, before)
    if (reflowing || (!history && (changed || contentMeasured)))
      seeRows()
    else
      seen = null
    contentMeasured = false
  }, { flush: 'pre' })
  watch(layout, ([size, , keys], [previousSize, , previousKeys]) => {
    const el = scrollContainer.value
    // A fold can clamp the scroller without the list scrolling it. Use the
    // new position before measuring a move or saving the reader's place.
    if (el && size < previousSize)
      options.onScrollTop?.(el.scrollTop)
    if (reflowing && el) {
      scrollPending()
      stopRowMoves(el)
      if (keepsEnd)
        scrollToBottom()
      endDistance.value = distanceFromBottom(el)
      // The reader's paragraph wrapped anew in its row, and stands there now.
      if (!keepsEnd)
        remeasureReadAt()
    } else {
      scrollPending()
      if (el && seen) {
        // Kept in `seen` itself: a later update before the next paint moves
        // the rows from there too, and must not read the follow as a move.
        const indexOf = new Map(virtualItems.value.map((item) => [String(item.key), item.index]))
        seen = keptStill(seen, keptRows, (key) => indexOf.get(key))
        moveRows(el, seen, placedHeights(), shouldAutoScroll.value)
      }
    }
    keptRows = []
    settled = placedHeights()
    settledTails = el && (shouldAutoScroll.value || seen) ? rowTails(el) : new Map()
    // A long scroll can land in a reply that mounts in this update. Its
    // paragraphs arrive in the mounted hook, after this watch: the empty
    // row would put the reader many times its own height down the reply.
    if (isRestored.value && (size !== previousSize || keys !== previousKeys || lastAnchor?.scrollTop !== scrollOffset.value))
      void nextTick(updateAnchor)
  }, { flush: 'post' })

  // The virtualizer reports several resizes against the same row positions
  // before it lays the rows out again. Compare them all with the view in
  // that layout. Using the offset that followRowsAbove just updated would
  // count rows below the reader as soon as the ones above grew enough.
  const topByLayout = new WeakMap<VirtualItem[], number>()
  watch(
    virtualizer,
    (instance) => {
      instance.shouldAdjustScrollPositionOnItemSizeChange = (
        item,
        _delta,
        currentInstance
      ) => {
        // A new message can be taller than its estimate. Finish placing the
        // rows that moved for it from the same starting point before paint.
        // A first measurement on a scroll has no move to finish.
        if (currentInstance.itemSizeCache.has(item.key) || (unpainted && seen))
          contentMeasured = true
        if (reflowing || holdsView())
          return false
        // The row whose part a reveal placed grows below that part, as its
        // fold opens: the reveal places the part again instead.
        if (placingPart() && item.key === revealing?.key)
          return false
        const positions = currentInstance.measurementsCache
        let offset = topByLayout.get(positions)
        if (offset === undefined) {
          offset = currentInstance.scrollOffset ?? 0
          topByLayout.set(positions, offset)
        }
        // Following, a row that reaches into the view grows below what the
        // reader sees of it, as streamed text does: the view glides to the
        // end instead (followEnd). What a row across the view's top grew
        // above the text it ends with, as a formula drawn late, would push
        // what the reader reads down; what any row in view shrank above it,
        // as a video's box once the video tells its size, would pull it up.
        // Either is made up at once, as for a row above the view.
        if (shouldAutoScroll.value && shownPlaced && item.start + item.size > offset) {
          // A row that grows with rows after it, as a reply over the
          // messages that wait below its turn, would push them down at
          // every line it grows by, for the glide to bring back: the view
          // follows it at once instead, so they stand still, and the text
          // above them goes up a line at a time. A row that gets shorter is
          // not followed: that would bring the rows above it down. Nor is
          // any row while the reader holds the list, when the view stands
          // still for them, as it does for the glide.
          if (_delta > 0 && item.index < blocks.value.length - 1 && !readerScrolls()) {
            resizeCorrections += 1
            resizeCorrectedPx += Math.round(_delta)
            followRowsAbove(_delta, { key: String(item.key), index: item.index })
            return false
          }
          const row = currentInstance.elementsCache.get(item.key)
          const above = row ? tailDisplaced(row, settledTails.get(String(item.key))) : 0
          if ((above > RESIZED_PX && item.start < offset) || above < -RESIZED_PX) {
            resizeCorrections += 1
            resizeCorrectedPx += Math.round(above)
            followRowsAbove(above, { key: String(item.key), index: item.index })
          }
          return false
        }
        if (item.start >= offset)
          return false
        // Not following, a row across the view's top moves what the reader
        // reads only by what it grew above the reader's paragraph: a reply
        // that streams grows below it, and the paragraph stays still, as a
        // browser keeps a page's place by the element at its top (CSS scroll
        // anchoring). A row wholly above the view moves it by all it grew.
        const across = !shouldAutoScroll.value && item.start + item.size > offset
        const by = across ? readerMovedIn(item.key, currentInstance) ?? (item.index === blocks.value.length - 1 ? 0 : _delta) : _delta
        if (Math.abs(by) > 0) {
          // Many a second as rows are measured: counted, and told with the scroll that follows.
          resizeCorrections += 1
          resizeCorrectedPx += Math.round(by)
          followRowsAbove(by, { key: String(item.key), index: item.index })
        }
        return false
      }
    },
    { immediate: true },
  )

  // The list got wider or narrower, as when a panel beside it opens or the
  // window is resized: its text wraps anew and every row changes height at
  // once. That is no content coming or going, so no row moves, and the
  // reader's place holds in the same frame, as a browser keeps a page's
  // place through a resize (CSS scroll anchoring): the end for a reader who
  // follows it, otherwise the paragraph at the view's top, where it stood. A
  // paragraph the view's top cuts keeps the same share of it above the view,
  // so the words at the top stay about the same as it wraps into more lines
  // or fewer. A row's own growth would not do: a long reply that starts
  // above the view grows below it too, which would carry the view past what
  // the reader read.
  //
  // Every row spans the list's width, so a row measured at another width
  // than before says the list's width changed. The paragraph's place in its
  // row is read then, at the new width, before the update moves any row: the
  // update may draw it no more. Its row's new start then places the view
  // before the update draws the rows (`seeRows`), so the update draws the
  // rows the view will show. It holds for the frame: the rows that the new
  // places bring into view are measured in it too.
  /** The width each row was last measured at. */
  const rowWidths = new WeakMap<Element, number>()
  /** The list's width changed in this frame, and its rows are laid out anew. */
  let reflowing = false
  /** The reader follows the end through the reflow. */
  let keepsEnd = false
  /**
   * The paragraph, or other block of a row, at the view's top, as of the last
   * scroll or placing: its row's key and its place among the children at
   * each depth (a message drawn anew as it streams replaces its elements,
   * not their places), the element itself, how far below the view's top it
   * stood, the share of it above the view's top, when the view's top cut it,
   * and how far below its row's top it stands.
   */
  let readAt: (ParagraphPlace & { key: string, element: Element, inRow: number }) | null = null
  /**
   * The reader's paragraph in `row`: the element itself while the row holds
   * it, since a step that comes before it in a run moves it to another place
   * among its siblings; otherwise the element at its place, as a paragraph
   * that streams is drawn anew there. Null when the row has no such place.
   */
  function readBlock(row: Element, at: NonNullable<typeof readAt>): { element: Element, path: number[] } | null {
    if (at.element.isConnected && row.contains(at.element))
      return { element: at.element, path: pathOf(row, at.element) }
    const { block, reached } = blockOf(row, at.path)
    return reached ? { element: block, path: at.path } : null
  }
  /** The place of `element` among the children at each depth below `row`. */
  function pathOf(row: Element, element: Element): number[] {
    const path: number[] = []
    for (let at = element; at !== row && at.parentElement; at = at.parentElement)
      path.unshift([...at.parentElement.children].indexOf(at))
    return path
  }
  /**
   * How far the reader's paragraph moved down in `key`'s row since it was
   * last read, which now holds that place; null when the paragraph is not in
   * that row, or the row no longer holds it.
   */
  function readerMovedIn(key: VirtualItem['key'], instance: Virtualizer<HTMLElement, HTMLElement>): number | null {
    const at = readAt
    const row = at && at.key === String(key) ? instance.elementsCache.get(key) : undefined
    const read = at && row ? readBlock(row, at) : null
    const el = scrollContainer.value
    if (!at || !row || !read || !el?.clientHeight)
      return null
    const inRow = (read.element.getBoundingClientRect().top - row.getBoundingClientRect().top) / drawnScale(el)
    readAt = { ...at, ...read, inRow }
    return inRow - at.inRow
  }
  /**
   * Where the reader's paragraph is to stand through the reflow: below its
   * row's start, with the rows' box's own place, and below the view's top.
   */
  let reflowAt: { key: string, inRow: number, offset: number } | null = null
  function noteRowWidth(row: Element, width: number): void {
    const was = rowWidths.get(row)
    rowWidths.set(row, width)
    if (was === undefined || Math.abs(width - was) <= 0.5 || !isRestored.value || reflowing)
      return
    reflowing = true
    keepsEnd = shouldAutoScroll.value && !holdsView()
    reflowAt = keepsEnd ? null : readingPlace()
    requestAnimationFrame(() => {
      reflowing = false
      reflowAt = null
    })
  }
  /** Where the reader's paragraph stands in its row now, at the new width, and where it is to stand in the view. */
  function readingPlace(): { key: string, inRow: number, offset: number } | null {
    const el = scrollContainer.value
    const at = readAt
    const row = el && at ? el.querySelector<HTMLElement>(`[data-row-key="${CSS.escape(at.key)}"]`) : null
    if (!row || !at || !el?.clientHeight)
      return null
    const scale = drawnScale(el)
    const { top, offset } = paragraphPlace(row, at, scale)
    // The rows stand in a box that may start below the scrolled content's top.
    const rowsTop = (row.offsetParent ?? el).getBoundingClientRect().top - el.getBoundingClientRect().top
    return { key: at.key, inRow: (rowsTop + top - row.getBoundingClientRect().top) / scale + el.scrollTop, offset }
  }
  /** Where the paragraph stands now and where to keep it in the view. */
  function paragraphPlace(row: HTMLElement, at: ParagraphPlace, scale: number): { top: number, offset: number } {
    const { block, reached } = blockOf(row, at.path)
    const { top, height } = block.getBoundingClientRect()
    // A paragraph that is gone leaves its nearest block in its place.
    return { top, offset: reached && at.above > 0 ? -at.above * height / scale : at.offset }
  }
  /** Keeps the reader's paragraph in view before the update draws the rows. */
  function placeAcrossReflow(): void {
    // The end is placed only after layout: the rows' total omits the space
    // for the composer. Following both ends would alternate between them.
    const el = scrollContainer.value
    const at = reflowAt
    if (!el || !at)
      return
    const instance = virtualizer.value
    const index = blocks.value.findIndex((block) => keyOf(block) === at.key)
    const start = instance.measurementsCache[index]?.start
    if (start === undefined)
      return
    const now = instance.scrollOffset ?? viewTop(el)
    const target = start + at.inRow - at.offset
    if (Math.abs(target - now) >= 0.5)
      followRowsAbove(target - now)
  }
  /**
   * The deepest block of `row` that reaches below `y`, the view's top, by its
   * place among the children at each depth: a paragraph, an item or a code
   * block of a message, never a run of text inside one, which wraps
   * elsewhere at another width, nor what stands out of the flow, as a
   * message's actions over its foot. When the view's top leaves less than
   * half of that block in view and what follows it starts above `bottom`, the
   * view's bottom, the reader reads what follows: the next block at the
   * deepest depth that has one, or, with `last`, the next row. The children
   * of a block follow one another down the page, so each depth is searched
   * by halves.
   */
  function blockAt(row: HTMLElement, y: number, bottom: number): { path: number[], last: boolean } {
    const path: number[] = []
    const chain: Element[] = [row]
    let at: Element = row
    for (;;) {
      const children = at.children
      let low = 0
      let high = children.length
      while (low < high) {
        const middle = (low + high) >> 1
        if (children[middle]!.getBoundingClientRect().bottom > y)
          high = middle
        else
          low = middle + 1
      }
      const index = inFlow(children, low)
      const next = children[index]
      if (!next || getComputedStyle(next).display.startsWith('inline'))
        break
      path.push(index)
      chain.push(next)
      at = next
    }
    const box = at.getBoundingClientRect()
    if (at === row || box.top >= y || box.bottom - y >= box.height / 2 || box.bottom >= bottom)
      return { path, last: false }
    for (let depth = path.length - 1; depth >= 0; depth -= 1) {
      const siblings = chain[depth]!.children
      const after = inFlow(siblings, path[depth]! + 1)
      if (after < siblings.length)
        return { path: [...path.slice(0, depth), after], last: false }
    }
    return { path, last: true }
  }
  /** The block of `row` at `path`, or how far the path still leads. */
  function blockOf(row: Element, path: number[]): { block: Element, reached: boolean } {
    let block = row
    for (const index of path) {
      const child = block.children[index]
      if (!child)
        return { block, reached: false }
      block = child
    }
    return { block, reached: true }
  }
  /**
   * Reads again where the reader's block stands, as content arrives while
   * the reader does not scroll: a paragraph that streams grows below the
   * view's top, and its share above it shrinks.
   */
  function remeasureReadAt(): void {
    const el = scrollContainer.value
    const at = readAt
    const row = el && at ? el.querySelector<HTMLElement>(`[data-row-key="${CSS.escape(at.key)}"]`) : null
    const read = row && at ? readBlock(row, at) : null
    if (!el?.clientHeight || !at || !row || !read)
      return
    readAt = { ...at, ...read, ...paragraphOffsets(row, read.element, el.getBoundingClientRect().top, drawnScale(el)) }
  }
  /** Keep both offsets in scroll coordinates, even while the window scales. */
  function paragraphOffsets(row: Element, element: Element, viewTop: number, scale: number) {
    const box = element.getBoundingClientRect()
    const offset = box.top - viewTop
    return {
      offset: offset / scale,
      above: offset < 0 && box.height > 0 ? -offset / box.height : 0,
      inRow: (box.top - row.getBoundingClientRect().top) / scale,
    }
  }
  /** The first of `children` from `from` on that stands in the flow and has a height. */
  function inFlow(children: HTMLCollection, from: number): number {
    let index = from
    while (index < children.length) {
      const style = getComputedStyle(children[index]!)
      if (style.position !== 'absolute' && style.position !== 'fixed' && children[index]!.getBoundingClientRect().height > 0)
        break
      index += 1
    }
    return index
  }

  let lastAnchor: ViewAnchor | null = null

  function updateAnchor() {
    const el = scrollContainer.value
    // A page can arrive before a previous layout's nextTick runs. Keep the
    // old anchor for the page correction. The new layout reads it again.
    if (!el || !blocks.value.length || virtualizer.value.options.getItemKey !== keyAt.value)
      return
    const st = viewTop(el)
    const view = el.getBoundingClientRect()
    if (!view.height)
      return
    const scale = drawnScale(el)
    const containerTop = view.top
    for (const item of virtualItems.value) {
      // The loading row at an edge is no content: a page that arrives above
      // it moves what the reader reads, and an anchor on the row would leave
      // the view at the top of the list, on the row, where the next page is
      // asked for again.
      if (blocks.value[item.index]?.type === 'history_edge')
        continue
      if (item.start + item.size > st) {
        const block = blocks.value[item.index]
        const anchorEl = el.querySelector<HTMLElement>(`[data-index="${item.index}"]`)
        if (!block || anchorEl?.dataset['rowKey'] !== item.key)
          return
        const box = anchorEl.getBoundingClientRect()
        const offsetPx = (box.top - containerTop) / scale
        const samePlace = lastAnchor?.key === item.key && Math.abs(lastAnchor.offsetPx - offsetPx) < 1
        lastAnchor = {
          blockId: block.id,
          anchorIndex: item.index,
          offsetPx,
          scrollTop: st,
          start: item.start,
          key: item.key,
          type: block.type,
        }
        // A page can move the row just as an image above the paragraph
        // grows. Until the observer measures that growth, keep the paragraph
        // the reader saw, not the one that has moved into its place.
        if (samePlace && readAt?.key === item.key && !shouldAutoScroll.value && Math.round(box.height / scale) !== item.size)
          return
        const bottom = view.bottom
        let read = anchorEl
        let found = blockAt(read, containerTop, bottom)
        const next = found.last ? el.querySelector<HTMLElement>(`[data-index="${item.index + 1}"]`) : null
        if (next) {
          read = next
          found = blockAt(read, containerTop, bottom)
        }
        const path = found.path
        const element = blockOf(read, path).block
        readAt = {
          key: read.dataset['rowKey']!,
          path,
          element,
          ...paragraphOffsets(read, element, containerTop, scale),
        }
        return
      }
    }
  }

  /**
   * The first and last row that lie within `reach` px of the view, above its
   * top and below its bottom; none while the list has no row. Rows are read
   * from the virtualizer's measurements, drawn or not.
   */
  function rowsNear(reach: number): { first: number, last: number } | null {
    const el = scrollContainer.value
    if (!el)
      return null
    const top = viewTop(el)
    const from = top - reach
    const to = top + el.clientHeight + reach
    const start = virtualizer.value.getVirtualItemForOffset(from)
    const end = virtualizer.value.getVirtualItemForOffset(to)
    if (!start || !end)
      return null
    const first = start.end > from ? start.index : start.index + 1
    const last = end.start < to ? end.index : end.index - 1
    return first <= last ? { first, last } : null
  }

  function onScroll() {
    const el = scrollContainer.value
    if (el) {
      options.onScrollTop?.(el.scrollTop)
      scrollOffset.value = viewTop(el)
      // Before the list has scrolled itself, every scroll is the reader's.
      const readers = !(Math.abs(el.scrollTop - scrolledTo) < 1)
      // The list's own scroll while it glides: the reader neither scrolls nor
      // leaves the end. A view that stands elsewhere than the glide put it
      // was scrolled by the reader, whose wheel's event may come a frame
      // after the scroll it made.
      const glided = gliding && pendingIntent === null && !readers
      // A scroll of the reader's that the list heard no input of stops the
      // glide, as a wheel's turn does: a glide that ran on would take the
      // view back as fast as a key's scroll moves it.
      if (readers)
        readerTakes()
      if (shiftsRows && !glided) {
        endMomentumLater()
        // The view reached the scroller's top while rows are shifted: above
        // it are rows it cannot scroll to, or a gap where they are drawn
        // below their places. The reader's scroll stops there in any case.
        const top = el.scrollTop
        if (top >= 0 && (rowsShift.value > 0 ? top < 1 : top + rowsShift.value < 0))
          void settleShift(true)
      }
      // What the reader scrolled is no move of any row: a place kept from before
      // it stands further along.
      if (seen && Math.abs(el.scrollTop - scrolledTo) >= 1)
        seen = scrolledRows(seen, el.scrollTop)
      const dist = distanceFromBottom(el)
      endDistance.value = dist
      const rose = eventTop === undefined ? 0 : eventTop - el.scrollTop
      eventTop = el.scrollTop
      // The list's own scroll, a glide's step among them, is where it has the view.
      if (!readers && pendingIntent === null && shouldAutoScroll.value)
        followedFrom = el.scrollTop
      if (!glided || pendingIntent !== null)
        updateAutoScrollState(el, dist, BOTTOM_THRESHOLD_PX, rose, readers)
      pendingIntent = null
      if (scrollSettle === undefined)
        scrolledFrom = scrollOffsetAtStart(el)
      clearTimeout(scrollSettle)
      scrollSettle = setTimeout(() => {
        scrollSettle = undefined
        writeScrolled()
      }, SCROLL_SETTLE_MS)
    }
    updateAnchor()
  }

  /** Ends the reader's scroll once no scroll event came for `MOMENTUM_END_MS`, and settles the rows' shift then. */
  function endMomentumLater(): void {
    clearTimeout(momentumEnd)
    momentumEnd = setTimeout(() => {
      momentumEnd = undefined
      settleShift()
      if (shouldAutoScroll.value && shownPlaced)
        glideToEnd()
    }, MOMENTUM_END_MS)
  }
  onScopeDispose(() => clearTimeout(momentumEnd))

  /** Where the current scroll began, and the timer that ends it once the view stays still. */
  let scrolledFrom = 0
  let scrollSettle: ReturnType<typeof setTimeout> | undefined
  function scrollOffsetAtStart(el: HTMLElement): number {
    return lastScrollTop ?? viewTop(el)
  }
  /** The scroll position the list last wrote a line at, or knew at the last settle. */
  let lastScrollTop: number | undefined
  /** Writes where a scroll stopped: from and to, the rows in view, and what the list corrected by itself meanwhile. */
  function writeScrolled(): void {
    const el = scrollContainer.value
    if (!el)
      return
    const to = Math.round(viewTop(el))
    const from = Math.round(scrolledFrom)
    lastScrollTop = viewTop(el)
    const inView = rowsNear(0)
    if (from !== to || resizeCorrections > 0) {
      logList('debug', 'list.scrolled', {
        from_px: from,
        to_px: to,
        first: inView?.first ?? null,
        last: inView?.last ?? null,
        following: shouldAutoScroll.value,
        resize_corrections: resizeCorrections,
        resize_corrected_px: resizeCorrectedPx,
        total_px: Math.round(virtualizer.value.getTotalSize()),
      })
    }
    resizeCorrections = 0
    resizeCorrectedPx = 0
  }
  onScopeDispose(() => clearTimeout(scrollSettle))

  function restoreScroll() {
    const el = scrollContainer.value
    if (!el || blocks.value.length === 0 || isRestored.value || !el.clientHeight)
      return
    isRestored.value = true

    const place = savedPlace()
    if (place) {
      const { anchor, index } = place
      // The first render puts the row in view. Include the space above the
      // rows now that the box exists, before paint. Later measurements follow
      // the same rule as while reading, not the position we just restored.
      const row = el.querySelector<HTMLElement>(`[data-index="${index}"]`)
      if (row) {
        const box = row.getBoundingClientRect()
        const view = el.getBoundingClientRect()
        const scale = drawnScale(el)
        const { top, offset } = anchor.paragraph && Math.abs(anchor.paragraph.width - box.width / scale) > 0.5
          ? paragraphPlace(row, anchor.paragraph, scale)
          : { top: box.top, offset: anchor.offsetPx }
        placeView(el, (top - view.top) / scale + el.scrollTop - offset)
      } else {
        placeView(el, placement())
      }
      follow(false, 'saved_place')
      logList('info', 'list.placed', { how: 'saved_place', saved: true, saved_row_held: true, row: index, scroll_top_px: Math.round(el.scrollTop) })
    } else {
      scrollToBottom()
      const saved = persistedState()
      const changed = !sameEnd(saved?.end, options.end?.())
      logList('info', 'list.placed', { how: 'end', saved: saved !== undefined, changed, saved_row_held: false, scroll_top_px: Math.round(el.scrollTop) })
    }
    lastScrollTop = el.scrollTop
    nextTick(updateAnchor)
  }

  watch(
    () => [blocks.value.length, scrollContainer.value] as const,
    ([len, el]) => {
      // A list that empties loses its place, and places itself again when
      // rows come, as the virtualizer then starts it at `placement()` again.
      if (len === 0)
        isRestored.value = false
      if (!isRestored.value && len > 0 && el) {
        // The row refs measure on the next tick. Read their positions after
        // Vue applies those heights, still before paint: the saved heights
        // can be from a wider view, or missing on a page read again.
        void nextTick(() => nextTick(restoreScroll))
      }
    },
    { immediate: true, flush: 'post' },
  )

  // Move the virtual view before Vue shrinks the list. Once the browser
  // clamps the scroller to the new end, subtracting the discarded page
  // from that position would take the reader back by the page a second time.
  // A row that changed form under the same key still holds the place.
  watch(
    rowKeys,
    (ids, was) => {
      // The virtualizer remembers a size by key even after the row is gone.
      // Bound the measurements to the window, not the entire scroll history.
      if (was.length > ids.length || was.some((key, index) => ids[index] !== key)) {
        const held = new Set(ids)
        const measured = virtualizer.value.itemSizeCache
        for (const key of was) {
          if (!held.has(key))
            measured.delete(key)
        }
      }
      const el = scrollContainer.value
      const anchor = lastAnchor
      if (!el || !anchor || !isRestored.value)
        return
      const index = ids.indexOf(anchor.key)
      if (index < 0) {
        if (!shouldAutoScroll.value) {
          const now = new Set(ids)
          const kept = was.filter((id) => now.has(id))
          logList('info', 'list.place_lost', {
            row: anchor.anchorIndex,
            block: anchor.blockId,
            type: anchor.type,
            rows_before: was.length,
            rows_kept: kept.length,
            first_kept_before: kept.length > 0 ? was.indexOf(kept[0]!) : null,
            first_kept_now: kept.length > 0 ? ids.indexOf(kept[0]!) : null,
            first_key_before: was[0] ?? null,
            first_key_now: ids[0] ?? null,
            last_key_before: was.at(-1) ?? null,
            last_key_now: ids.at(-1) ?? null,
            scroll_top_px: Math.round(el.scrollTop),
          })
        }
        lastAnchor = null
        return
      }
      // A page can replace the loading row with a single shorter row.
      // The anchor then changes height above it without changing index.
      if (!prefixChanged(ids, was) && (index === anchor.anchorIndex || shouldAutoScroll.value))
        return
      const instance = virtualizer.value
      // Refresh positions with the new keys even when the count is unchanged.
      instance.getTotalSize()
      const moved = instance.measurementsCache[index]?.start
      if (moved === undefined || (moved === anchor.start && index === anchor.anchorIndex))
        return
      seen = null
      instance.scrollOffset = viewTop(el) + pendingScrollBy
      followRowsAbove(moved - anchor.start)
      logList('debug', 'list.anchor_corrected', {
        reason: moved > anchor.start ? 'rows_added_above' : 'rows_removed_above',
        delta_px: Math.round(moved - anchor.start),
        row_from: anchor.anchorIndex,
        row_to: index,
      })
      lastAnchor = { ...anchor, anchorIndex: index, start: moved, scrollTop: scrollOffset.value }
    },
    { flush: 'pre' },
  )

  function savedParagraph(anchor: ViewAnchor): ScrollAnchor['paragraph'] {
    const at = readAt
    if (!at || at.key !== anchor.key || !at.path.length)
      return undefined
    const row = virtualizer.value.elementsCache.get(at.key)
    const width = row && rowWidths.get(row)
    return width ? { width, path: at.path, offset: at.offset, above: at.above } : undefined
  }

  function getPersistedState(heights: 'window' | 'anchor' = 'window'): PersistedScrollState | undefined {
    const following = isRestored.value && shouldAutoScroll.value
    if (!lastAnchor && !following)
      return undefined
    // The draft can remember rows from a different window. Carry over only
    // the ones still held, preferring this list's measurements.
    const previous = persistedState()?.heightCache
    const measured = virtualizer.value.itemSizeCache
    const heightCache = new Map<string, number>()
    const keys = heights === 'window' ? rowKeys.value : lastAnchor && !following ? [lastAnchor.key] : []
    for (const key of keys) {
      const size = measured.get(key) ?? previous?.get(key)
      if (size !== undefined)
        heightCache.set(key, size)
    }
    return {
      end: options.end?.(),
      anchor: following || !lastAnchor ? null : {
        blockId: lastAnchor.blockId,
        paragraph: savedParagraph(lastAnchor),
        anchorIndex: lastAnchor.anchorIndex,
        offsetPx: lastAnchor.offsetPx,
        scrollTop: scrollContainer.value ? viewTop(scrollContainer.value) : lastAnchor.scrollTop
      },
      heightCache,
    }
  }

  return {
    virtualizer,
    virtualItems,
    totalSize,
    measureElement,
    scrollOffset,
    /** Whether the list placed itself, at the end or where it was left or a reveal put it: before, `scrollOffset` is its first layout's, not the reader's. */
    placed: isRestored,
    restoreScroll,
    isAtBottom,
    scrollToBottom: scrollToBottomExplicit,
    keepEnd,
    /**
     * The reader changes the row that holds `element` from outside the list,
     * as the comment field over a reply does, under the line whose bottom is
     * at `lineBottom` in the viewport: the row stays put and what follows it
     * moves, as for a row they opened. A line the reader scrolled above the
     * view grows there, which the list makes up for as for any row above it,
     * so what they read stays put.
     */
    holdForReader: (element: Element, lineBottom: number): void => {
      const el = scrollContainer.value
      if (el && lineBottom > el.getBoundingClientRect().top)
        readerActsOn(element, true)
    },
    reveal,
    rowsNear,
    /** Where the view starts in the list, as `scrollOffset` says after a scroll. */
    viewTop: (): number => (scrollContainer.value ? viewTop(scrollContainer.value) : 0),
    /** How far above their places the rows and their box are drawn (iOS, while the reader scrolls). */
    rowsShift: readonly(rowsShift),
    getPersistedState,
    /**
     * The id of the row at the top of the view now, none before the list has
     * a row in view. It is read from the rows as drawn, not from the last
     * scroll: rows that changed under a view that did not scroll, as a
     * folded run does when a page arrives above it, are not the ones the last
     * scroll saw.
     */
    anchorId: (): string | undefined => {
      updateAnchor()
      return lastAnchor?.blockId
    },
  }
}
