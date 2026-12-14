import { computed, isProxy, type ComputedRef } from 'vue'

/**
 * `next`, a value a computed derives anew each time what it reads changes,
 * with every part that says what the same part of `previous` said replaced by
 * that one, and `previous` itself when all of it does: a component given the
 * value, or a part of it, is drawn again only when what it shows changed, not
 * each time the value is derived. TanStack Query keeps the data it fetches
 * again so (`replaceEqualDeep`).
 *
 * Arrays, maps, sets and plain objects are compared part by part, in
 * order; an array of objects that each have an `id` pairs them by it, so an
 * item that moved is still the one it was. Anything else, a function, a
 * component or the state's reactive objects among them, is the same only as
 * itself.
 */
export function keepSame<T>(previous: T | undefined, next: T): T {
  return kept(previous, next) as T
}

/** A computed of `derive`, kept as `keepSame` keeps it. */
export function keptComputed<T>(derive: () => T): ComputedRef<T> {
  return computed<T>((previous) => keepSame(previous, derive()))
}

function kept(previous: unknown, next: unknown): unknown {
  if (previous === next) {
    return previous
  }
  if (isList(previous) && isList(next)) {
    const sameLength = previous.length === next.length
    if (sameLength) {
      let identical = true
      for (let i = 0; i < next.length; i += 1) {
        if (previous[i] !== next[i]) {
          identical = false
          break
        }
      }
      if (identical)
        return previous
    }
    const isIdentified = identified(previous) && identified(next)
    let byId: Map<string, unknown> | null = null
    let items: unknown[] | null = null
    for (let i = 0; i < next.length; i += 1) {
      const nextItem = next[i]
      let prevItem: unknown
      if (isIdentified) {
        const at = i < previous.length ? (previous[i] as { id: string }) : undefined
        const nextId = (nextItem as { id: string }).id
        if (at !== undefined && at.id === nextId) {
          prevItem = at
        } else {
          if (!byId) {
            byId = new Map()
            for (let j = 0; j < previous.length; j += 1)
              byId.set((previous[j] as { id: string }).id, previous[j])
          }
          prevItem = byId.get(nextId)
        }
      } else {
        prevItem = i < previous.length ? previous[i] : undefined
      }
      const item = kept(prevItem, nextItem)
      if (items !== null) {
        items[i] = item
      } else if (!sameLength || item !== previous[i]) {
        items = new Array(next.length)
        for (let j = 0; j < i; j += 1)
          items[j] = previous[j]
        items[i] = item
      }
    }
    return items ?? (sameLength ? previous : [])
  }
  if (isMap(previous) && isMap(next)) {
    const sameSize = previous.size === next.size
    const prevIter = sameSize ? previous.entries() : null
    let copy: Map<unknown, unknown> | null = null
    let index = 0
    for (const [key, value] of next) {
      const nextValue = kept(previous.get(key), value)
      if (copy !== null) {
        copy.set(key, nextValue)
      } else {
        const prevStep = prevIter?.next()
        const sameEntry = sameSize
          && prevStep !== undefined
          && !prevStep.done
          && prevStep.value[0] === key
          && prevStep.value[1] === nextValue
        if (!sameEntry) {
          copy = new Map()
          let filled = 0
          for (const [k, v] of previous) {
            if (filled >= index)
              break
            copy.set(k, v)
            filled += 1
          }
          copy.set(key, nextValue)
        }
      }
      index += 1
    }
    return copy ?? (sameSize ? previous : new Map())
  }
  if (isSet(previous) && isSet(next)) {
    if (previous.size !== next.size)
      return next
    const prevIter = previous.values()
    for (const item of next) {
      if (prevIter.next().value !== item)
        return next
    }
    return previous
  }
  if (isRecord(previous) && isRecord(next)) {
    let copy: Record<string, unknown> | null = null
    let nextCount = 0
    for (const field in next) {
      if (!Object.hasOwn(next, field))
        continue
      nextCount += 1
      const inPrev = Object.hasOwn(previous, field)
      const prevVal = inPrev ? previous[field] : undefined
      const nextVal = kept(prevVal, next[field])
      if (copy !== null) {
        setOwn(copy, field, nextVal)
      } else if (!inPrev || nextVal !== prevVal) {
        copy = {}
        for (const earlier in next) {
          if (earlier === field)
            break
          if (Object.hasOwn(next, earlier))
            setOwn(copy, earlier, previous[earlier])
        }
        setOwn(copy, field, nextVal)
      }
    }
    if (copy !== null)
      return copy
    let prevCount = 0
    for (const field in previous) {
      if (Object.hasOwn(previous, field))
        prevCount += 1
    }
    if (prevCount === nextCount)
      return previous
    const trimmed: Record<string, unknown> = {}
    for (const field in next) {
      if (Object.hasOwn(next, field))
        setOwn(trimmed, field, previous[field])
    }
    return trimmed
  }
  return next
}

/** Defines an own data property without triggering `Object.prototype.__proto__`. */
function setOwn(target: Record<string, unknown>, field: string, value: unknown): void {
  if (field === '__proto__')
    Object.defineProperty(target, field, { value, writable: true, enumerable: true, configurable: true })
  else
    target[field] = value
}

function isList(value: unknown): value is unknown[] {
  return Array.isArray(value) && !isProxy(value)
}

function isMap(value: unknown): value is Map<unknown, unknown> {
  return value instanceof Map && !isProxy(value)
}

function isSet(value: unknown): value is Set<unknown> {
  return value instanceof Set && !isProxy(value)
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !isProxy(value) && Object.getPrototypeOf(value) === Object.prototype
}

function identified(items: readonly unknown[]): items is { id: string }[] {
  return items.every((item) => isRecord(item) && typeof item.id === 'string')
}

/**
 * `record` with the entries of `added`: `record` itself while it holds each
 * of them already, as when an update of the transcript adds no failure, so
 * the state does not change.
 */
export function withAdded<V>(record: Readonly<Record<string, V>>, added: Readonly<Record<string, V>>): Record<string, V> {
  return Object.entries(added).every(([key, value]) => key in record && record[key] === value) ? record as Record<string, V> : { ...record, ...added }
}
