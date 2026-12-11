import { shallowRef } from 'vue'
import type { SelectionFieldActions } from '../../ui/context-menu'

/**
 * What opens the comment field besides a selection, as a right-click menu's
 * rows do (`SelectionFieldHost` stands the one field by whatever is open).
 */

/** The action Return performs: the one the user chose. */
export type FieldWay = 'comment' | 'ask'

/** The picture a menu's Comment or Ask opened the field on, with what the field does for it. */
export interface PictureField {
  image: HTMLImageElement
  actions: SelectionFieldActions
  way: FieldWay
}

/**
 * A text selection reported from a plugin reply block (such as a sandboxed
 * widget frame) whose browser selection the host page cannot read directly.
 */
export interface BlockSelectionField {
  /** Unique token for the mounted reply block instance. */
  source: symbol
  /** Character offsets in the block's rendered text (`end > start`). */
  start: number
  end: number
  /** Bounding box of the selection in host viewport coordinates. */
  rect: () => DOMRect
  /** The host element anchoring Floating UI updates (the block's iframe). */
  element: Element
  /** Whether a pointer button is currently dragging the selection. */
  pressing: boolean
  /** Clears the selection inside the block. */
  clear: () => void
  /** What the field does with the words typed in it. */
  actions: SelectionFieldActions
}

export const pictureField = shallowRef<PictureField | null>(null)
export const blockSelection = shallowRef<BlockSelectionField | null>(null)
/** Bumped when a primary pointer press starts or ends inside a commenting reply block. */
export const blockPress = shallowRef<{ source: symbol; down: boolean } | null>(null)

/**
 * The way a menu's Comment or Ask chose for the field the selection has. An
 * object each time, so the same choice twice is seen twice.
 */
export const chosenWay = shallowRef<{ way: FieldWay } | null>(null)

export function chooseWay(way: FieldWay): void {
  chosenWay.value = { way }
}

export function openPictureField(field: PictureField): void {
  pictureField.value = field
}

export function closePictureField(): void {
  pictureField.value = null
}

/**
 * Reports the active selection of `source`, or null to clear it if `source` is
 * the current owner (leaving another reply block's active selection alone).
 */
export function reportBlockSelection(source: symbol, field: BlockSelectionField | null): void {
  if (field === null) {
    if (blockSelection.value?.source === source)
      blockSelection.value = null
    return
  }
  const previous = blockSelection.value
  if (previous && previous.source !== source)
    previous.clear()
  blockSelection.value = field
}

/** Tells `SelectionFieldHost` whether a primary pointer press inside `source` is down. */
export function reportBlockPress(source: symbol, down: boolean): void {
  blockPress.value = { source, down }
}
