/** The file browser's pure state: what is shown in which order, and where Back and Forward go. */
import type { FileBrowserDrive, FileBrowserEntry } from './types'
import { isHiddenName } from './paths'

export type FileBrowserSortKey = 'name' | 'modifiedAt' | 'size'
export type FileBrowserDriveSortKey = 'name' | 'available' | 'size'

/** `key: null` is the default order: folders first, then names. */
export interface FileBrowserSort {
  key: FileBrowserSortKey | null
  direction: 'asc' | 'desc'
}

/** Folders first, then names: every listing without sort controls, and the file browser until a column is chosen. */
export const DEFAULT_SORT: Readonly<FileBrowserSort> = Object.freeze({ key: null, direction: 'asc' })

const fileNameCollator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' })

/**
 * Names in VS Code's explorer order: case ignored, numbers by value so
 * `file2` precedes `file10`, and punctuation first, so hidden names lead.
 * Names equal that way order by length, `foo1` before `foo01`.
 */
export function compareFileNames(a: string, b: string): number {
  return fileNameCollator.compare(a, b) || a.length - b.length
}

/** Directories first, then the chosen column, ties broken by name. */
export function sortEntries(entries: readonly FileBrowserEntry[], sort: FileBrowserSort): FileBrowserEntry[] {
  const sign = sort.direction === 'asc' ? 1 : -1
  return [...entries].sort((a, b) => {
    if (a.isDirectory !== b.isDirectory)
      return a.isDirectory ? -1 : 1
    let order = 0
    if (sort.key === null)
      return compareFileNames(a.name, b.name)
    if (sort.key === 'modifiedAt')
      order = (a.modifiedAt ?? '').localeCompare(b.modifiedAt ?? '')
    else if (sort.key === 'size')
      order = (a.size ?? -1) - (b.size ?? -1)
    if (order === 0)
      order = compareFileNames(a.name, b.name) * (sort.key === 'name' ? 1 : sign)
    return order * sign
  })
}

/** The rows a query and the hidden-files switch leave visible. */
export function filterEntries(
  entries: readonly FileBrowserEntry[],
  query: string,
  showHidden: boolean
): FileBrowserEntry[] {
  const needle = query.trim().toLowerCase()
  return entries.filter(
    (entry) =>
      (showHidden || !isHiddenName(entry.name)) &&
      (!needle || entry.name.toLowerCase().includes(needle))
  )
}

/** A header click cycles its column: ascending, descending, then back to the default order. Another column starts ascending. */
export function nextSort(current: FileBrowserSort, key: FileBrowserSortKey): FileBrowserSort {
  if (current.key !== key)
    return { key, direction: 'asc' }
  if (current.direction === 'asc')
    return { key, direction: 'desc' }
  return { key: null, direction: 'asc' }
}

/** Drives sorted by letter (default), free space, or total size; unknown sizes sort last, ties broken by drive path. */
export function sortDrives(
  drives: readonly FileBrowserDrive[],
  sort: { key: FileBrowserDriveSortKey | null; direction: 'asc' | 'desc' },
): FileBrowserDrive[] {
  const sign = sort.direction === 'asc' ? 1 : -1
  return [...drives].sort((a, b) => {
    if (sort.key === null)
      return compareFileNames(a.path, b.path)
    if (sort.key === 'available' || sort.key === 'size') {
      const av = a[sort.key]
      const bv = b[sort.key]
      if (av === undefined && bv === undefined)
        return compareFileNames(a.path, b.path)
      if (av === undefined)
        return 1
      if (bv === undefined)
        return -1
      const diff = (av - bv) * sign
      return diff !== 0 ? diff : compareFileNames(a.path, b.path)
    }
    return compareFileNames(a.path, b.path) * sign
  })
}

/** A history over visited locations, with Back and Forward as in a web browser. Navigating discards the forward stack. */
export interface FileBrowserHistory<T = string> {
  readonly current: T
  readonly canBack: boolean
  readonly canForward: boolean
  push(location: T): void
  back(): { value: T } | null
  forward(): { value: T } | null
  /** Replaces the whole history, for a new source. */
  reset(location: T): void
}

export function createFileBrowserHistory<T = string>(initial: T): FileBrowserHistory<T> {
  let entries: T[] = [initial]
  let index = 0
  return {
    get current() {
      return entries[index]!
    },
    get canBack() {
      return index > 0
    },
    get canForward() {
      return index < entries.length - 1
    },
    push(location) {
      if (location === entries[index])
        return
      entries = [...entries.slice(0, index + 1), location]
      index = entries.length - 1
    },
    back() {
      if (index === 0)
        return null
      index -= 1
      return { value: entries[index]! }
    },
    forward() {
      if (index >= entries.length - 1)
        return null
      index += 1
      return { value: entries[index]! }
    },
    reset(location) {
      entries = [location]
      index = 0
    },
  }
}
