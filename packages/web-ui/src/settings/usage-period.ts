import { pageLanguage } from '../i18n/text'

/**
 * Settings › Usage's periods: a day, a week, a month or a year of the
 * calendar, in the page's time zone, as Health and Screen Time count them.
 *
 * The page owns the calendar. A period's bars are bounded by instants it
 * computes here with the browser's own time zone rules, so a day of 23 or 25
 * hours and a zone half an hour off UTC come out right, and the backend sums
 * the calls between them without knowing any zone:
 *
 * ```text
 *  M, December 2026:  Dec 1 00:00 ─ Dec 2 00:00 ─ … ─ Jan 1 00:00
 *                     └─ bar 1 ─┘                └ bar 31 ┘
 *  D: 24 hours (23 or 25 on a change of clock)   W: 7 days   Y: 12 months
 * ```
 */

export type UsageSpan = 'day' | 'week' | 'month' | 'year'

export const USAGE_SPANS: readonly UsageSpan[] = ['day', 'week', 'month', 'year']

/** One period: its span and its first instant, a local midnight. */
export interface UsagePeriod {
  span: UsageSpan
  start: Date
}

/** The first day of the page's language's week, 0 for Sunday; Monday where the browser does not say. */
export function weekStart(language: string = pageLanguage()): number {
  try {
    const locale = new Intl.Locale(language) as Intl.Locale & {
      getWeekInfo?: () => { firstDay: number }
      weekInfo?: { firstDay: number }
    }
    const first = locale.getWeekInfo?.().firstDay ?? locale.weekInfo?.firstDay
    // Intl numbers the days 1 for Monday to 7 for Sunday.
    return first === undefined ? 1 : first % 7
  } catch {
    return 1
  }
}

/** The period of `span` that holds `now`. */
export function periodOf(span: UsageSpan, now: Date, firstDay: number = weekStart()): UsagePeriod {
  const day = new Date(now.getFullYear(), now.getMonth(), now.getDate())
  switch (span) {
    case 'day':
      return { span, start: day }
    case 'week':
      return { span, start: new Date(day.getFullYear(), day.getMonth(), day.getDate() - ((day.getDay() - firstDay + 7) % 7)) }
    case 'month':
      return { span, start: new Date(day.getFullYear(), day.getMonth(), 1) }
    case 'year':
      return { span, start: new Date(day.getFullYear(), 0, 1) }
  }
}

/** The period `by` periods of the same span after `period`. */
export function stepPeriod(period: UsagePeriod, by: number): UsagePeriod {
  return { span: period.span, start: edgeAfter(period, by) }
}

/** Whether `period` holds `now`. */
export function holdsNow(period: UsagePeriod, now: Date): boolean {
  return period.start <= now && now < edgeAfter(period, 1)
}

/** The bounds of the period's bars: an hour's, a day's or a month's, n + 1 instants for n bars. */
export function periodEdges(period: UsagePeriod): Date[] {
  const { start } = period
  const [y, m, d] = [start.getFullYear(), start.getMonth(), start.getDate()]
  const end = edgeAfter(period, 1)
  const edges: Date[] = []
  for (let i = 0; ; i++) {
    const edge = period.span === 'day'
      ? hourAfter(start, i)
      : period.span === 'year'
        ? new Date(y, i, 1)
        : new Date(y, m, d + i)
    if (edge > end) break
    edges.push(edge)
    if (edge.getTime() === end.getTime()) break
  }
  return edges
}

/** The instant `hours` hours of the clock after `start`, a local midnight, on a day the clock may change. */
function hourAfter(start: Date, hours: number): Date {
  // Hours of elapsed time, not of the clock's face: a day of 23 or 25 hours
  // has as many bars, each an hour long.
  return new Date(start.getTime() + hours * 3_600_000)
}

function edgeAfter(period: UsagePeriod, by: number): Date {
  const { start } = period
  const [y, m, d] = [start.getFullYear(), start.getMonth(), start.getDate()]
  switch (period.span) {
    case 'day':
      return new Date(y, m, d + by)
    case 'week':
      return new Date(y, m, d + 7 * by)
    case 'month':
      return new Date(y, m + by, 1)
    case 'year':
      return new Date(y + by, 0, 1)
  }
}

/** The period's name: "Today", "December 17, 2026", "Dec 13 – 19, 2026", "December 2026", "2026". */
export function periodTitle(period: UsagePeriod, now: Date, today: string, language: string = pageLanguage()): string {
  const { start } = period
  switch (period.span) {
    case 'day':
      return holdsNow(period, now)
        ? today
        : new Intl.DateTimeFormat(language, { dateStyle: 'long' }).format(start)
    case 'week': {
      const last = new Date(start.getFullYear(), start.getMonth(), start.getDate() + 6)
      return new Intl.DateTimeFormat(language, { month: 'short', day: 'numeric', year: 'numeric' }).formatRange(start, last)
    }
    case 'month':
      return new Intl.DateTimeFormat(language, { month: 'long', year: 'numeric' }).format(start)
    case 'year':
      return new Intl.DateTimeFormat(language, { year: 'numeric' }).format(start)
  }
}

/** A bar's label under the chart: an hour "9 AM", a weekday "Mon", a day "17", a month "Jan". */
export function barLabel(period: UsagePeriod, bar: Date, language: string = pageLanguage()): string {
  const options: Intl.DateTimeFormatOptions = {
    day: { hour: 'numeric' },
    week: { weekday: 'short' },
    month: { day: 'numeric' },
    year: { month: 'short' },
  }[period.span] as Intl.DateTimeFormatOptions
  return new Intl.DateTimeFormat(language, options).format(bar)
}

/** A bar's name in its tip: "9 – 10 AM", "Monday, December 14", "December 14", "January 2026". */
export function barTitle(period: UsagePeriod, from: Date, to: Date, language: string = pageLanguage()): string {
  switch (period.span) {
    case 'day': {
      // Each end on its own, so the last hour reads "11 PM – 12 AM", not
      // as a range of two dates.
      const hour = new Intl.DateTimeFormat(language, { hour: 'numeric' })
      return `${hour.format(from)} – ${hour.format(to)}`
    }
    case 'week':
      return new Intl.DateTimeFormat(language, { weekday: 'long', month: 'long', day: 'numeric' }).format(from)
    case 'month':
      return new Intl.DateTimeFormat(language, { month: 'long', day: 'numeric' }).format(from)
    case 'year':
      return new Intl.DateTimeFormat(language, { month: 'long', year: 'numeric' }).format(from)
  }
}
