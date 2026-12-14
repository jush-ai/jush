import { nextTick, onBeforeUnmount, onMounted, ref, watch, type Ref } from 'vue'
import { useEventListener } from '@vueuse/core'

/**
 * "Fit N, count the rest as +N": items that stand on one line, of which as many
 * show as leave room for the count of the others.
 *
 * The rule is `fitMore`, pure arithmetic on widths; `useFitMore` is what measures
 * a live box for it. How the count looks is each caller's: the row's pictures a
 * faint number, a tag line a Tag with a tooltip, the changed files a button.
 */

/** What a box holds, as widths in px. */
export interface FitMoreInput {
  /** The width of one line. */
  room: number
  /** The width of each item, in order (or of the leading candidates when `total` exceeds `widths.length`). */
  widths: readonly number[]
  /** Total item count when only a leading candidate window was measured; defaults to `widths.length`. */
  total?: number
  /** The space between neighbours. */
  gap: number
  /** How wide the count of `rest` hidden items is drawn. */
  countWidth: (rest: number) => number
}

/** How many items show, and how many the count after them names (0 for none). */
export interface FitMore {
  shown: number
  more: number
}

/**
 * Which of the items show, left to right with the gap between neighbours.
 *
 * - When all fit, all show.
 * - Otherwise as many show as leave room for the count of the rest after the
 *   last of them.
 * - When not even the count fits, nothing shows and nothing is counted.
 */
export function fitMore(input: FitMoreInput): FitMore {
  const { room, widths, gap, countWidth } = input
  const all = input.total ?? widths.length
  const maxShown = Math.min(all, widths.length)

  /** Whether the first `shown` items and then the count of the rest fit on the line. */
  function fits(shown: number): boolean {
    let used = 0
    for (let i = 0; i < shown; i += 1)
      used += widths[i]!
    const hasMore = shown < all
    if (hasMore)
      used += countWidth(all - shown)
    const count = hasMore ? shown + 1 : shown
    used += gap * Math.max(0, count - 1)
    return used <= room
  }

  for (let shown = maxShown; shown >= 0; shown -= 1) {
    if (fits(shown))
      return { shown, more: all - shown }
  }
  return { shown: 0, more: 0 }
}

export interface FitMoreOptions {
  /** The items the box holds; another list fits again. */
  items: () => readonly unknown[]
  /** The box whose width is the room; a change of its size fits again. */
  box: () => HTMLElement | null | undefined
  /**
   * Upper bound on how many leading items can fit on one line, so a box with
   * many items mounts only a single line's candidates to measure instead of
   * every item. If all candidates fit, the window doubles until the line fills
   * or every item is measured.
   */
  limit?: () => number
  /** The widths of the first `count` items as they stand shown; null when the box cannot be measured. */
  measure: (count: number) => FitMoreInput | null
}

/**
 * How many of a box's items show. The candidate items (all items, or up to
 * `limit()` when given) show first so `measure` reads their widths.
 *
 * Then the count settles, again whenever the box's width changes, the items change
 * or a web font finishes loading (it changes the widths without changing the box).
 * Only the width decides what fits: a height the items themselves give the box, as
 * a caller that shows every item on request does, fits nothing again, so the count
 * and the control beside it stay as they are.
 */
export function useFitMore(options: FitMoreOptions): Ref<number> {
  function candidateLimit(): number {
    const total = options.items().length
    if (!options.limit)
      return total
    return Math.min(total, Math.max(1, options.limit()))
  }

  const shown = ref(candidateLimit())
  let observer: ResizeObserver | undefined
  let current = 0

  async function fit(): Promise<void> {
    const mine = ++current
    if (options.items().length === 0) {
      shown.value = 0
      return
    }
    // A hidden box (such as a minimized window with `display: none`) has zero
    // width: mount no candidates now and let ResizeObserver fit once visible.
    const box = options.box()
    if (options.limit && box && box.clientWidth <= 0) {
      shown.value = 0
      return
    }
    let cap = candidateLimit()
    while (true) {
      shown.value = cap
      await nextTick()
      const total = options.items().length
      if (mine !== current || total === 0)
        return
      const measured = options.measure(Math.min(cap, total))
      if (!measured)
        return
      if (measured.room <= 0) {
        shown.value = 0
        return
      }
      const result = fitMore(measured)
      const all = measured.total ?? measured.widths.length
      if (result.shown < cap || cap >= all) {
        shown.value = result.shown
        return
      }
      cap = Math.min(all, cap * 2)
    }
  }

  onMounted(() => {
    let width: number | undefined
    observer = new ResizeObserver((entries) => {
      const now = entries.at(-1)?.contentRect.width
      if (now === width)
        return
      width = now
      void fit()
    })
    const box = options.box()
    if (box)
      observer.observe(box)
    void fit()
  })
  onBeforeUnmount(() => observer?.disconnect())
  useEventListener(document.fonts, 'loadingdone', () => { void fit() })
  watch(options.items, () => { void fit() })

  return shown
}
