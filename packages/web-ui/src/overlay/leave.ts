/** A fading panel still catches the press, but neither its controls nor those behind it may act on it. */
export function leavePanel(panel: Element): void {
  for (const child of panel.children)
    child.setAttribute('inert', '')
}
