import { onBeforeUnmount, ref, type Ref } from 'vue'
import type { SidebarSorts } from './group-conversations'
import type { SidebarConversation, SidebarProject, SidebarReorder } from './types'
import { reorderPeers, sidebarDrop } from './reorder'

type Entry = Pick<SidebarReorder, 'kind' | 'id'>

/** Pointer sorting keeps the real list in place until drop and supports Escape cancellation. */
export function useSidebarDrag(
  container: Readonly<Ref<HTMLElement | undefined>>,
  projects: () => readonly SidebarProject[],
  conversations: () => readonly SidebarConversation[],
  sorts: () => SidebarSorts,
  commit: (request: SidebarReorder) => void,
) {
  const source = ref<Entry | null>(null)
  const target = ref<{
    id: string;
    after: boolean;
    request: SidebarReorder
  } | null>(null)
  const pointer = ref({ x: 0, y: 0 })
  let candidate: {
    entry: Entry;
    x: number;
    y: number;
    pointerId: number
  } | null = null
  let frame = 0
  let suppressClick = false

  // One listener on the list: WebKit tracks a separate touch region for
  // each row with its own pointer listener, even in a hidden drawer.
  function rowAt(node: Element | null): { element: HTMLElement; entry: Entry } | null {
    const element = node?.closest<HTMLElement>('[data-sidebar-id]')
    if (!element || !container.value?.contains(element))
      return null
    const { sidebarKind: kind, sidebarId: id } = element.dataset
    if ((kind !== 'project' && kind !== 'conversation') || id === undefined)
      return null
    return { element, entry: { kind, id } }
  }

  function locate() {
    const row = rowAt(document.elementFromPoint(pointer.value.x, pointer.value.y))
    if (!source.value || !row) {
      target.value = null
      return
    }
    const rect = row.element.getBoundingClientRect()
    const after = pointer.value.y > rect.top + rect.height / 2
    const request = sidebarDrop(source.value, row.entry, after, projects(), conversations(), sorts())
    target.value = request ? { id: row.entry.id, after, request } : null
  }

  function scroll() {
    const element = container.value
    if (!source.value || !element)
      return
    const rect = element.getBoundingClientRect()
    if (pointer.value.x >= rect.left && pointer.value.x <= rect.right) {
      const edge = 36
      let distance = 0
      if (pointer.value.y < rect.top + edge) {
        distance = pointer.value.y - (rect.top + edge)
      } else if (pointer.value.y > rect.bottom - edge) {
        distance = pointer.value.y - (rect.bottom - edge)
      }
      if (distance) {
        element.scrollTop += Math.max(-10, Math.min(10, distance / 3))
      }
    }
    locate()
    frame = requestAnimationFrame(scroll)
  }

  function cancel() {
    cancelAnimationFrame(frame)
    candidate = null
    source.value = null
    target.value = null
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', finish)
    window.removeEventListener('pointercancel', cancel)
    window.removeEventListener('keydown', keydown, true)
    window.removeEventListener('blur', cancel)
  }

  function move(event: PointerEvent) {
    if (!candidate || event.pointerId !== candidate.pointerId)
      return
    pointer.value = { x: event.clientX, y: event.clientY }
    if (!source.value) {
      if (Math.hypot(event.clientX - candidate.x, event.clientY - candidate.y) < 5)
        return
      source.value = candidate.entry
      suppressClick = true
      frame = requestAnimationFrame(scroll)
    }
    event.preventDefault()
    locate()
  }

  function finish(event: PointerEvent) {
    if (!candidate || event.pointerId !== candidate.pointerId)
      return
    if (source.value) {
      pointer.value = { x: event.clientX, y: event.clientY }
      locate()
    }
    const request = target.value?.request
    cancel()
    if (request) {
      commit(request)
    }
  }

  function keydown(event: KeyboardEvent) {
    if (event.key !== 'Escape')
      return
    event.preventDefault()
    event.stopPropagation()
    cancel()
  }

  /**
   * A mouse or a pen presses a row; a finger never reorders, its long press opens the row's menu.
   * A row its group's sort places, with no peer to move among, does not lift.
   */
  function pointerDown(event: PointerEvent, renamingId: string | null) {
    suppressClick = false
    if (
      event.pointerType === 'touch' ||
      event.button !== 0 ||
      !(event.target instanceof Element) ||
      event.target.closest('input, [aria-label], [data-no-drag]')
    ) {
      return
    }
    const entry = rowAt(event.target)?.entry
    if (!entry || entry.id === renamingId || reorderPeers(entry, projects(), conversations(), sorts()).length < 2)
      return
    cancel()
    candidate = {
      entry,
      x: event.clientX,
      y: event.clientY,
      pointerId: event.pointerId
    }
    window.addEventListener('pointermove', move, { passive: false })
    window.addEventListener('pointerup', finish)
    window.addEventListener('pointercancel', cancel)
    window.addEventListener('keydown', keydown, true)
    window.addEventListener('blur', cancel)
  }

  function click(event: MouseEvent) {
    if (!suppressClick)
      return
    event.preventDefault()
    event.stopPropagation()
    suppressClick = false
  }

  onBeforeUnmount(cancel)
  return { source, target, pointer, cancel, click, pointerDown }
}
