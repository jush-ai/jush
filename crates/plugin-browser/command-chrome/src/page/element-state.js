// The checks before an action, as Playwright makes them
// (packages/injected/src/injectedScript.ts): visible, enabled, editable,
// stable and receiving the pointer. `scroll` is false, true to scroll the
// element into view only when it is not, or an alignment ('start', 'center',
// 'end') that a retry tries in turn, so that an element under a sticky header
// comes out from under it. `intercept` installs Playwright's hit-target
// interceptor under the key `probe`; calling the function with `cancel` and
// that key stops it and answers what it saw.
async function(conditions, scroll, probe, cancel, point, intercept) {
  if (cancel) {
    return this[probe]?.() ?? null;
  }
  // Form controls named ownerDocument or isConnected shadow DOM properties.
  const nodeProperty = (node, key) => Reflect.get(Node.prototype, key, node);
  // An accessibility reference can name the text itself. Its element
  // owns style and scrolling, but its line can be far from the element's
  // center. Keep cancellation on the referenced node even if it moves.
  const text = this.nodeType === Node.TEXT_NODE;
  const owner = () => text ? this.parentElement ?? this.parentNode?.host : this;
  const element = owner();
  const attached = () => nodeProperty(this, 'isConnected') && owner() === element;
  const result = {
    fillKind: 'none', attached: attached(), visible: false, enabled: false,
    checked: null, radio: false,
    failed: null, interceptor: null, permanent: false, x: 0, y: 0,
  };
  if (!element || !result.attached) return {...result, failed: 'attached'};
  const view = nodeProperty(element, 'ownerDocument').defaultView;
  // Walk the composed ancestry, including closed and user-agent shadow roots.
  const parent = node => node.parentElement || node.getRootNode().host || null;
  const describe = node => node
    ? `<${node.localName}${node.id ? ` id="${node.id}"` : ''}${node.className && typeof node.className === 'string' ? ` class="${node.className}"` : ''}>`
    : 'no element at the pointer point';
  // A state of a control's inner part is the control's: 'button-link' for
  // the pointer, 'follow-label' for enabled and editable, as Playwright
  // retargets.
  const retarget = behavior => {
    let node = element;
    if (!node.matches('input, textarea, select') && !node.isContentEditable) {
      node = node.closest(behavior === 'button-link'
        ? 'button, [role=button], a, [role=link]'
        : 'button, [role=button], [role=checkbox], [role=radio]') || node;
    }
    if (behavior === 'follow-label' &&
        !node.matches('a, input, textarea, button, select, [role=link], [role=button], [role=checkbox], [role=radio]') &&
        !node.isContentEditable) {
      const label = node.closest('label');
      if (label && label.control) node = label.control;
    }
    return node;
  };
  const textRange = node => {
    const range = node.ownerDocument.createRange();
    range.selectNodeContents(node);
    return range;
  };
  const visibleText = node => {
    const box = textRange(node).getBoundingClientRect();
    return box.width > 0 && box.height > 0;
  };
  const isVisible = node => {
    const style = view.getComputedStyle(node);
    if (style.display === 'contents') {
      for (let child = node.firstChild; child; child = child.nextSibling) {
        if ((child.nodeType === 1 && isVisible(child)) || (child.nodeType === 3 && visibleText(child))) return true;
      }
      return false;
    }
    if (node.checkVisibility && !node.checkVisibility()) return false;
    if (style.visibility !== 'visible') return false;
    const box = node.getBoundingClientRect();
    return box.width > 0 && box.height > 0;
  };
  // The roles aria-disabled applies to, and the implicit roles among them.
  const disabledRoles = ['application', 'button', 'composite', 'gridcell', 'group', 'input', 'link', 'menuitem', 'scrollbar', 'separator', 'tab', 'checkbox', 'columnheader', 'combobox', 'grid', 'listbox', 'menu', 'menubar', 'menuitemcheckbox', 'menuitemradio', 'option', 'radio', 'radiogroup', 'row', 'rowheader', 'searchbox', 'select', 'slider', 'spinbutton', 'switch', 'tablist', 'textbox', 'toolbar', 'tree', 'treegrid', 'treeitem'];
  const implicitRole = node => {
    switch (node.localName) {
      case 'button': return 'button';
      case 'a': case 'area': return node.hasAttribute('href') ? 'link' : '';
      case 'select': return node.multiple || node.size > 1 ? 'listbox' : 'combobox';
      case 'textarea': return 'textbox';
      case 'option': return 'option';
      case 'optgroup': case 'fieldset': case 'details': return 'group';
      case 'tr': return 'row';
      case 'input': {
        const type = (node.getAttribute('type') || 'text').toLowerCase();
        if (['button', 'submit', 'reset', 'image'].includes(type)) return 'button';
        if (['checkbox', 'radio'].includes(type)) return type;
        if (type === 'range') return 'slider';
        if (type === 'number') return 'spinbutton';
        if (node.hasAttribute('list')) return 'combobox';
        if (type === 'search') return 'searchbox';
        return ['text', 'email', 'tel', 'url'].includes(type) ? 'textbox' : '';
      }
      default: return '';
    }
  };
  const roleOf = node => (node.getAttribute('role') || '').trim().split(/\s+/)[0] || implicitRole(node);
  const isDisabled = node => {
    if (['button', 'input', 'select', 'textarea', 'option', 'optgroup'].includes(node.localName)) {
      if (node.hasAttribute('disabled')) return true;
      if (node.localName === 'option' && node.closest('optgroup[disabled]')) return true;
      const fieldset = node.closest('fieldset[disabled]');
      if (fieldset) {
        const legend = fieldset.querySelector(':scope > legend');
        if (!legend || !legend.contains(node)) return true;
      }
    }
    if (!disabledRoles.includes(roleOf(node))) return false;
    for (let ancestor = node; ancestor; ancestor = parent(ancestor)) {
      const disabled = (ancestor.getAttribute('aria-disabled') || '').toLowerCase();
      if (disabled === 'true') return true;
      if (disabled === 'false') return false;
    }
    return false;
  };
  // Null when the pointer at (x, y) lands on the element, or what it lands on
  // instead.
  const hitTarget = (x, y) => {
    const target = retarget('button-link');
    const roots = [];
    for (let node = target; node;) {
      const root = node.getRootNode();
      if (root.nodeType !== 9 && root.nodeType !== 11) break;
      roots.push(root);
      if (root.nodeType === 9) break;
      node = root.host;
    }
    let hit;
    for (let index = roots.length - 1; index >= 0; index--) {
      const root = roots[index];
      const elements = root.elementsFromPoint(x, y);
      const single = root.elementFromPoint(x, y);
      if (single && elements[0] && parent(single) === elements[0] && view.getComputedStyle(single).display === 'contents') {
        elements.unshift(single);
      }
      if (elements[0] && elements[0].shadowRoot === root && elements[1] === single) elements.shift();
      if (!elements[0]) break;
      hit = elements[0];
      if (index && hit !== roots[index - 1].host) break;
    }
    // Another child of a text node's parent can cover the text.
    if (text && hit !== element) return describe(hit);
    const passed = [];
    while (hit && hit !== target) {
      passed.push(hit);
      hit = hit.assignedSlot ?? parent(hit);
    }
    return hit === target ? null : describe(passed[0] || null);
  };

  const input = this.localName === 'input';
  const nativeCheck = input && ['checkbox', 'radio'].includes(element.type);
  const role = text ? null : element.getAttribute('role');
  const checkable = nativeCheck || ['checkbox', 'radio', 'switch'].includes(role);
  const editType = input || this.localName === 'textarea' || this.isContentEditable;
  const nativeTypes = ['date', 'time', 'datetime-local', 'month', 'week', 'color', 'range'];
  const fillable = this.isContentEditable || this.localName === 'textarea' ||
    (input && (['text', 'email', 'number', 'password', 'search', 'tel', 'url'].includes(element.type) || nativeTypes.includes(element.type)));
  result.fillKind = !fillable ? 'none' : input && nativeTypes.includes(element.type) ? 'native' : 'text';
  for (const condition of conditions) {
    if ((condition === 'fillable' && !fillable) ||
        (condition === 'editable' && !editType) ||
        (condition === 'checkable' && !checkable) ||
        (condition === 'selectable' && this.localName !== 'select')) {
      return {...result, failed: condition, permanent: true};
    }
  }
  if (scroll) {
    const reveal = node => scroll === true
      ? node.scrollIntoViewIfNeeded(true)
      : node.scrollIntoView({block: scroll, inline: scroll, behavior: 'instant'});
    if (!text || scroll !== true) reveal(element);
    for (let frame = view.frameElement; frame; frame = frame.ownerDocument.defaultView.frameElement) {
      reveal(frame);
    }
  }
  const bounds = node => {
    if (!text) return node.getBoundingClientRect();
    // A range can run beyond a truncated label, and the center of a
    // multiline range can lie in the space between lines.
    const clip = element.getBoundingClientRect();
    let first;
    for (const line of textRange(this).getClientRects()) {
      const left = Math.max(0, line.left, clip.width ? clip.left : 0);
      const top = Math.max(0, line.top, clip.height ? clip.top : 0);
      const right = Math.min(view.innerWidth, line.right, clip.width ? clip.right : Infinity);
      const bottom = Math.min(view.innerHeight, line.bottom, clip.height ? clip.bottom : Infinity);
      if (right <= left || bottom <= top) continue;
      const box = new DOMRect(left, top, right - left, bottom - top);
      if (hitTarget((left + right) / 2, (top + bottom) / 2) === null) return box;
      first ??= box;
    }
    return first ?? new DOMRect();
  };
  let box = bounds(element);
  let stable = !conditions.includes('stable');
  if (!stable) {
    // Chromium's rule: the box is the same in two consecutive animation
    // frames; a box that moved fails the check at once, and the action checks
    // again after a pause. Chromiumoxide cannot cancel an awaited page
    // function, so the caller owns this temporary cancellation callback and
    // invokes it on every failed wait.
    const target = retarget('no-follow-label');
    let previous = null;
    try {
      while (true) {
        const observed = await new Promise(resolve => {
          const frame = view.requestAnimationFrame(() => resolve(true));
          Object.defineProperty(this, probe, {configurable: true, value: () => {
            view.cancelAnimationFrame(frame);
            resolve(false);
          }});
        });
        if (!observed || !nodeProperty(target, 'isConnected')) break;
        const next = bounds(target);
        if (previous !== null) {
          stable = ['top', 'left', 'width', 'height'].every(key => previous[key] === next[key]);
          break;
        }
        previous = next;
      }
    } finally {
      delete this[probe];
    }
    box = bounds(element);
  }

  // Recompute all conditions after scrolling and the animation-frame observation.
  result.attached = attached();
  result.checked = checkable ? (nativeCheck ? element.checked : element.getAttribute('aria-checked') === 'true') : null;
  result.radio = nativeCheck ? element.type === 'radio' : role === 'radio';
  const style = view.getComputedStyle(element);
  result.visible = result.attached && isVisible(element) && (!text || visibleText(this));
  if (text && scroll && result.visible) result.scrollText = true;
  result.enabled = result.attached && !isDisabled(retarget('follow-label'));
  const editable = editType && result.enabled && !element.readOnly && element.getAttribute('aria-readonly') !== 'true';
  const left = Math.max(0, box.left);
  const right = Math.min(view.innerWidth, box.right);
  const top = Math.max(0, box.top);
  const bottom = Math.min(view.innerHeight, box.bottom);
  result.x = (left + right) / 2;
  result.y = (top + bottom) / 2;
  const geometry = box.width > 0 && box.height > 0 && right > left && bottom > top;
  const states = {...result, editable, geometry, stable, fillable, checkable, selectable: this.localName === 'select'};
  for (const condition of conditions) {
    if (condition !== 'hit' && !states[condition]) return {...result, failed: condition};
  }
  if (conditions.includes('hit')) {
    if (style.pointerEvents === 'none') return {...result, failed: 'pointer-events', interceptor: describe(element)};
    const [x, y] = point ?? [result.x, result.y];
    const interceptor = hitTarget(x, y);
    if (interceptor !== null) return {...result, failed: 'hit', interceptor};
    if (intercept) {
      // The input's first event decides, as in Playwright: when it lands
      // elsewhere, which a layout shift between this check and the input can
      // cause, every event of the input is stopped before the page sees it and
      // the action checks again. When it lands on the element, nothing more is
      // checked, so the listener leaves at once and stays behind in no case,
      // a dialog the click opened included.
      const types = ['mousedown', 'mouseup', 'pointerdown', 'pointerup', 'click', 'auxclick', 'dblclick', 'contextmenu'];
      let outcome;
      const remove = () => {
        for (const type of types) view.removeEventListener(type, listener, {capture: true});
      };
      const listener = event => {
        if (!event.isTrusted) return;
        if (outcome === undefined) {
          const {clientX: x, clientY: y} = event;
          outcome = hitTarget(x, y);
          // Two text nodes on different lines can share a hit element.
          if (text && (!attached() || !Array.from(textRange(this).getClientRects()).some(line =>
            line.left <= x && x < line.right && line.top <= y && y < line.bottom))) {
            outcome = 'the text moved';
          }
          if (outcome === null) {
            remove();
            delete this[probe];
          }
        }
        if (outcome !== null) {
          event.preventDefault();
          event.stopPropagation();
          event.stopImmediatePropagation();
        }
      };
      for (const type of types) view.addEventListener(type, listener, {capture: true, passive: false});
      Object.defineProperty(this, probe, {configurable: true, value: () => {
        remove();
        delete this[probe];
        return outcome ?? null;
      }});
    }
  }
  return result;
}
