import { computed, reactive, ref, type Ref } from 'vue'
import { activeRow } from '../ui/active-row'
import { matchesShortcut, shortcutFor, withCommandKey } from '../ui/shortcut'
import {
  conversationIds,
  conversationIdsBetween,
  entryIndex,
  poolLineId,
  stepEntry,
  type ListEntry
} from './list-model'
import { pinKeys } from './selection-menu'

export interface SidebarListActions {
  open: (id: string) => void
  toggleFold: (projectId: string) => void
  fold: (projectId: string, folded: boolean) => void
  togglePool?: (projectId: string) => void
  expandPool?: (projectId: string, expanded: boolean) => void
  isPoolExpanded?: (projectId: string) => boolean
  rename: (id: string) => void
  togglePin: (ids: string[]) => void
  /** Show More at the end of the list of `projectId`, or of the plain conversations. */
  showMore: (projectId: string | null) => void
}

/**
 * Selection, focus, and keys for the list.
 *
 * Pointer:
 *
 * - A click selects and opens.
 * - A click with the command key toggles (`withCommandKey`).
 * - Shift-click ranges over rows.
 *
 * Keyboard:
 *
 * - The arrows move the focus and the selection with it. Shift+arrows extend.
 * - Space toggles.
 * - Enter opens (or folds a project, or shows more of a list).
 * - ←/→ fold and unfold.
 * - ⌘A (Ctrl+A on a PC) selects all; ⌘↑ and ⌘↓ go to the ends.
 * - Esc collapses the selection to the open conversation.
 * - F2 renames.
 * - `pinKeys` pins.
 *
 * Focus shows only after keyboard use: Tab into the list or a key in it.
 */
export function useSidebarList(
  entries: Ref<ListEntry[]>,
  openId: Ref<string | null>,
  actions: SidebarListActions
) {
  const selected = reactive(new Set<string>())
  const focusedId = ref<string | null>(null)
  const anchorId = ref<string | null>(null)
  const keyboardNav = ref(false)

  const selectedIds = computed(() => [...selected])
  const selectionCount = computed(() => selected.size)

  function isOpen(id: string): boolean {
    return openId.value === id
  }

  function isSelected(id: string): boolean {
    return selected.has(id)
  }

  function isFocused(id: string): boolean {
    return keyboardNav.value && focusedId.value === id
  }

  // Each row watches its own Set entry. Keep the entries already in order
  // so a single click doesn't invalidate the selection of every other row.
  function replaceSelection(ids: readonly string[]): void {
    let kept = 0
    for (const id of selected) {
      if (id === ids[kept])
        kept += 1
      else
        selected.delete(id)
    }
    for (let i = kept; i < ids.length; i += 1)
      selected.add(ids[i]!)
  }

  function selectOnly(id: string | null): void {
    replaceSelection(id === null ? [] : [id])
    anchorId.value = id
    focusedId.value = id
  }

  function toggle(id: string): void {
    if (!selected.delete(id))
      selected.add(id)
    anchorId.value = id
    focusedId.value = id
  }

  function rangeTo(id: string): void {
    const from = anchorId.value ?? id
    replaceSelection(conversationIdsBetween(entries.value, from, id))
    focusedId.value = id
  }

  /** Selection collapses to the open conversation, which is what a plain list shows. */
  function clearSelection(): void {
    replaceSelection(openId.value ? [openId.value] : [])
    anchorId.value = openId.value
  }

  function selectAll(): void {
    replaceSelection(conversationIds(entries.value))
  }

  /** The rows a menu opened on `id` acts on: the selection when the row is in it, else the row alone. */
  function targetIds(id: string): string[] {
    if (!selected.has(id))
      selectOnly(id)
    return [...selected]
  }

  function isPoolEntry(id: string): boolean {
    const entry = entries.value.find((candidate) => candidate.id === id)
    return entry?.kind === 'conversation' && entry.pool === true
  }

  function onRowClick(id: string, event: MouseEvent): void {
    keyboardNav.value = false
    if (isPoolEntry(id)) {
      selectOnly(id)
      actions.open(id)
      return
    }
    if (event.shiftKey) {
      rangeTo(id)
      return
    }
    if (withCommandKey(event)) {
      toggle(id)
      return
    }
    selectOnly(id)
    actions.open(id)
  }

  function onRowContextMenu(id: string): void {
    keyboardNav.value = false
    if (isPoolEntry(id) || !selected.has(id))
      selectOnly(id)
    focusedId.value = id
  }

  function onProjectClick(projectId: string): void {
    keyboardNav.value = false
    focusedId.value = projectId
    actions.toggleFold(projectId)
  }

  function onPoolClick(projectId: string): void {
    keyboardNav.value = false
    focusedId.value = poolLineId(projectId)
    actions.togglePool?.(projectId)
  }

  function focusEntry(entry: ListEntry | undefined, extend: boolean): void {
    if (!entry)
      return
    focusedId.value = entry.id
    if (entry.kind !== 'conversation')
      return
    if (extend && !entry.pool)
      rangeTo(entry.id)
    else selectOnly(entry.id)
  }

  function focusedEntry(): ListEntry | undefined {
    const index = entryIndex(entries.value, focusedId.value)
    return index >= 0 ? entries.value[index] : undefined
  }

  function onKeydown(event: KeyboardEvent): void {
    const command = withCommandKey(event)
    const focused = focusedEntry()
    const handled = (() => {
      switch (event.key) {
        case 'ArrowDown':
          focusEntry(
            command
              ? entries.value[entries.value.length - 1]
              : stepEntry(entries.value, focusedId.value, 1),
            event.shiftKey
          )
          return true
        case 'ArrowUp':
          focusEntry(
            command
              ? entries.value[0]
              : stepEntry(entries.value, focusedId.value, -1),
            event.shiftKey
          )
          return true
        case 'Home':
          focusEntry(entries.value[0], event.shiftKey)
          return true
        case 'End':
          focusEntry(entries.value[entries.value.length - 1], event.shiftKey)
          return true
        case 'ArrowRight':
          if (focused?.kind === 'project') {
            actions.fold(focused.id, false)
            return true
          }
          if (focused?.kind === 'pool') {
            actions.expandPool?.(focused.projectId, true)
            return true
          }
          return false
        case 'ArrowLeft':
          if (focused?.kind === 'project') {
            actions.fold(focused.id, true)
            return true
          }
          if (focused?.kind === 'pool') {
            if (actions.isPoolExpanded?.(focused.projectId)) {
              actions.expandPool?.(focused.projectId, false)
              return true
            }
            actions.fold(focused.projectId, true)
            focusedId.value = focused.projectId
            return true
          }
          if (focused?.kind === 'conversation' && focused.pool && focused.projectId) {
            const poolId = poolLineId(focused.projectId)
            if (entryIndex(entries.value, poolId) >= 0) {
              actions.expandPool?.(focused.projectId, false)
              focusedId.value = poolId
              return true
            }
          }
          if (focused?.projectId) {
            actions.fold(focused.projectId, true)
            focusedId.value = focused.projectId
            return true
          }
          return false
        case 'Enter':
          if (focused?.kind === 'project')
            actions.toggleFold(focused.id)
          else if (focused?.kind === 'pool')
            actions.togglePool?.(focused.projectId)
          else if (focused?.kind === 'conversation')
            actions.open(focused.id)
          else if (focused?.kind === 'more')
            actions.showMore(focused.projectId)
          return focused !== undefined
        case ' ':
          if (focused?.kind === 'conversation' && !focused.pool) {
            toggle(focused.id)
            return true
          }
          return false
        case 'Escape':
          clearSelection()
          return true
        case 'F2':
          if (focused?.kind === 'conversation' && !focused.pool) {
            actions.rename(focused.id)
            return true
          }
          return false
        default:
          if (matchesShortcut(event, shortcutFor({ mac: '⌘A', pc: 'Ctrl+A' }))) {
            selectAll()
            return true
          }
          if (matchesShortcut(event, pinKeys()) && selected.size > 0) {
            const pinnable = [...selected].filter((id) => !isPoolEntry(id))
            if (pinnable.length > 0) {
              actions.togglePin(pinnable)
              return true
            }
          }
          return false
      }
    })()
    if (!handled)
      return
    keyboardNav.value = true
    event.preventDefault()
  }

  /**
   * The list took focus from the keyboard: with no row active, the active row is the selected
   * conversation's, else the first, and it shows the ring. Only the focus moves; Tab never
   * selects or opens.
   */
  function onFocus(): void {
    focusedId.value = activeRow(
      entries.value.map((entry) => entry.id),
      focusedId.value,
      selectedIds.value[0],
      openId.value
    )
    keyboardNav.value = focusedId.value !== null
  }

  /**
   * Rows that left the list leave the selection too.
   *
   * A selection left empty collapses to the open conversation once it is listed. A
   * page that loads opens its conversation before the list arrives, and a list that
   * is loading again lists nothing for a while.
   */
  function prune(): void {
    const present = new Set(entries.value.map((entry) => entry.id))
    if (focusedId.value && !present.has(focusedId.value))
      focusedId.value = null
    if (anchorId.value && !present.has(anchorId.value))
      anchorId.value = null
    const next = [...selected].filter((id) => present.has(id))
    if (next.length === 0 && openId.value && present.has(openId.value))
      clearSelection()
    else if (next.length !== selected.size)
      replaceSelection(next)
  }

  return {
    replaceSelection,
    selectedIds,
    selectionCount,
    focusedId,
    keyboardNav,
    isOpen,
    isSelected,
    isFocused,
    selectOnly,
    clearSelection,
    targetIds,
    onRowClick,
    onRowContextMenu,
    onProjectClick,
    onPoolClick,
    onKeydown,
    onFocus,
    prune,
  }
}
