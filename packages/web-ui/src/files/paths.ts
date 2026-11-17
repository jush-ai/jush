/** Device path arithmetic for the file browser (POSIX and Windows): pure, no filesystem. */
import { baseName } from '@jush-agent/utils'
import type { FileBrowserPlatform } from './types'

const UNC_ROOT_RE = /^\\\\([^\\/]+)[\\/]([^\\/]+)(?:[\\/](.*)|$)/

/** Whether `path` starts with a Windows drive (`C:`, `C:\`, `C:/`, `C:\a`). */
export function isDrivePath(path: string): boolean {
  return /^[A-Za-z]:([\\/]|$)/.test(path)
}

/** Whether `path` is a Windows drive root (`C:\`, `c:/`, `C:`). */
export function isDriveRoot(path: string): boolean {
  return /^[A-Za-z]:[\\/]?$/.test(path)
}

/** Whether `path` is a Windows UNC share path (`\\server\share`, `\\server\share\docs`). */
export function isUncPath(path: string): boolean {
  return UNC_ROOT_RE.test(path)
}

/** Whether `path` is written as a Windows path: a drive (`C:\…`) or a UNC share (`\\server\share\…`). */
export function isWindowsPath(path: string): boolean {
  return isDrivePath(path) || isUncPath(path)
}

/**
 * Whether `path` is absolute as a device writes it: from `/`, or on Windows
 * from a drive (`C:\`, `C:/`, `C:`) or a share (`\\server\share`).
 */
export function isAbsoluteDevicePath(path: string): boolean {
  return path.startsWith('/') || isWindowsPath(path)
}

/**
 * Whether `path` is absolute for `platform`: on Windows only a drive or UNC
 * path, on POSIX only a `/`-rooted path, and either when the platform is not
 * known.
 */
export function isAbsolutePathFor(path: string, platform?: FileBrowserPlatform): boolean {
  if (platform === 'windows')
    return isWindowsPath(path)
  if (platform === 'linux' || platform === 'macos')
    return path.startsWith('/')
  return isAbsoluteDevicePath(path)
}

/**
 * The root `path` starts at, with its separator: `/`, `C:\` (upper-case letter)
 * or `\\server\share\`; empty for a relative path.
 */
export function pathRoot(path: string): string {
  if (isDrivePath(path))
    return `${path[0]!.toUpperCase()}:\\`
  const unc = UNC_ROOT_RE.exec(path)
  if (unc)
    return `\\\\${unc[1]}\\${unc[2]}\\`
  return path.startsWith('/') ? '/' : ''
}

/** Whether `path` names a filesystem root: `/`, `C:\` or `\\server\share\`. */
export function isRootPath(path: string): boolean {
  const normalized = normalizePath(path)
  return normalized === '/' || isDriveRoot(normalized) || (isUncPath(normalized) && normalized === pathRoot(normalized))
}

function collapseSegments(raw: string, splitter: string | RegExp): string[] {
  const segments: string[] = []
  for (const segment of raw.split(splitter)) {
    if (segment === '' || segment === '.')
      continue
    if (segment === '..') {
      segments.pop()
      continue
    }
    segments.push(segment)
  }
  return segments
}

/**
 * Collapses repeated and trailing separators and resolves `.` and `..`.
 *
 * - Windows drive paths normalize to uppercase drive letters and `\` separators,
 *   keeping the trailing `\` on drive roots (`C:\`).
 * - Windows UNC paths keep `\\server\share\` as their root.
 * - POSIX paths collapse `/` separators; a bare relative input is taken from `/`.
 */
export function normalizePath(path: string): string {
  if (isDrivePath(path)) {
    const root = `${path[0]!.toUpperCase()}:\\`
    const segments = collapseSegments(path.slice(2), /[\\/]+/)
    return segments.length ? `${root}${segments.join('\\')}` : root
  }
  const unc = UNC_ROOT_RE.exec(path)
  if (unc) {
    const root = `\\\\${unc[1]}\\${unc[2]}\\`
    const segments = collapseSegments(unc[3] ?? '', /[\\/]+/)
    return segments.length ? `${root}${segments.join('\\')}` : root
  }
  const segments = collapseSegments(path, '/')
  return `/${segments.join('/')}`
}

/** Whether `a` and `b` name the same path, ignoring case and slash spelling on Windows. */
export function samePath(a: string, b: string): boolean {
  const na = normalizePath(a)
  const nb = normalizePath(b)
  return isWindowsPath(na) || isWindowsPath(nb) ? na.toLowerCase() === nb.toLowerCase() : na === nb
}

/** Whether two directory entry names match, ignoring case on Windows. */
export function sameEntryName(a: string, b: string, windows: boolean): boolean {
  return windows ? a.toLowerCase() === b.toLowerCase() : a === b
}

export function joinPath(base: string, name: string): string {
  const normalized = normalizePath(base)
  if (isWindowsPath(normalized)) {
    const separator = normalized.endsWith('\\') ? '' : '\\'
    return normalizePath(`${normalized}${separator}${name}`)
  }
  return normalizePath(`${normalized}/${name}`)
}

/** A typed path with a leading `~`, `~/` or `~\` read from `home`, as a shell reads it; any other path as it is. */
export function expandHome(path: string, home: string): string {
  if (path === '~')
    return home
  if (path.startsWith('~/') || path.startsWith('~\\'))
    return joinPath(home, path.slice(2))
  return path
}

/**
 * The absolute path a person typed into a path field: `~`, `~/…` and `~\…` name
 * the home, an absolute path for the device's platform is itself, and a
 * relative one starts from `root` (or `current` on Windows). Returns `null`
 * when a Windows input has no drive or share to anchor on (such as bare text
 * typed while at This PC).
 */
export function typedPath(
  text: string,
  places: { home: string; root?: string; current?: string | null; platform?: FileBrowserPlatform },
): string | null {
  const trimmed = text.trim()
  const windows =
    places.platform === 'windows' ||
    (places.platform === undefined &&
      (isWindowsPath(places.home) || (places.root !== undefined && isWindowsPath(places.root))))
  if (trimmed === '')
    return windows ? null : normalizePath(places.root ?? '/')
  const expanded = expandHome(trimmed, places.home)
  if (windows) {
    if (isWindowsPath(expanded))
      return normalizePath(expanded)
    // A single leading slash (`\Users` or `/Users`) anchors on the current
    // drive root (falling back to home's drive); an incomplete UNC (`\\host`)
    // is refused rather than turned into a POSIX path.
    if (
      (expanded.startsWith('\\') || expanded.startsWith('/')) &&
      !expanded.startsWith('\\\\') &&
      !expanded.startsWith('//')
    ) {
      const drive =
        (places.current && isWindowsPath(places.current) ? pathRoot(places.current) : '') ||
        (places.root && isWindowsPath(places.root) ? pathRoot(places.root) : '') ||
        pathRoot(places.home)
      return drive ? joinPath(drive, expanded.slice(1)) : null
    }
    if (places.root !== undefined)
      return resolveDevicePath(places.root, expanded)
    if (places.current && isWindowsPath(places.current))
      return joinPath(places.current, expanded)
    return null
  }
  if (expanded.startsWith('/'))
    return normalizePath(expanded)
  return places.root === undefined ? normalizePath(expanded) : resolveDevicePath(places.root, expanded)
}

/**
 * A path as a device names it: absolute on either path syntax (`/…`, `C:\…`,
 * `C:/…`, `\\server\share\…`) normalized in its own syntax, relative resolved
 * against `base` (backslashes count as slashes in relative paths).
 */
export function resolveDevicePath(base: string, path: string): string {
  if (isAbsoluteDevicePath(path))
    return normalizePath(path)
  return joinPath(base, isWindowsPath(base) ? path : path.replaceAll('\\', '/'))
}

/**
 * Whether `path` is `folder` or lies within it, compared as the device names
 * them, on either path syntax.
 */
export function isWithinPath(path: string, folder: string): boolean {
  const target = normalizePath(path)
  const base = normalizePath(folder)
  if (samePath(target, base))
    return true
  if (isWindowsPath(base)) {
    const prefix = base.endsWith('\\') ? base : `${base}\\`
    return target.toLowerCase().startsWith(prefix.toLowerCase())
  }
  const prefix = base === '/' ? '/' : `${base}/`
  return target.startsWith(prefix)
}

/** The directory `path` is in; a filesystem root (`/`, `C:\`, `\\server\share\`) is its own parent. */
export function parentPath(path: string): string {
  const normalized = normalizePath(path)
  if (isWindowsPath(normalized)) {
    const root = pathRoot(normalized)
    if (normalized.length <= root.length)
      return root
    const index = normalized.lastIndexOf('\\')
    return index < root.length ? root : normalized.slice(0, index)
  }
  const index = normalized.lastIndexOf('/')
  return index <= 0 ? '/' : normalized.slice(0, index)
}

/** The plugin kit takes its path helpers from here (`plugin-sdk` reaches only `web-ui`). */
export { baseName } from '@jush-agent/utils'

/** `path` as it reads from `root`: `a/b` under it, `''` for `root` itself, any other path whole. */
export function relativePath(root: string, path: string): string {
  const base = normalizePath(root)
  const target = normalizePath(path)
  if (samePath(target, base))
    return ''
  if (isWindowsPath(base)) {
    const prefix = base.endsWith('\\') ? base : `${base}\\`
    return target.toLowerCase().startsWith(prefix.toLowerCase())
      ? target.slice(prefix.length).replaceAll('\\', '/')
      : target
  }
  const prefix = base === '/' ? '/' : `${base}/`
  return target.startsWith(prefix) ? target.slice(prefix.length) : target
}

/** `path` as a person reads it on a device whose home is `home`: `~`, `~/a/b` or `~\a\b` under it, any other path whole. */
export function homePath(path: string, home: string | null | undefined): string {
  if (!home)
    return path
  const normalizedHome = normalizePath(home)
  if (isRootPath(normalizedHome))
    return path
  const target = normalizePath(path)
  if (samePath(target, normalizedHome))
    return '~'
  if (!isWithinPath(target, normalizedHome))
    return path
  return `~${target.slice(normalizedHome.length)}`
}

/**
 * A directory as a list row reads it: its own name first, where it is second.
 *
 * - The home is `~` and a root is `/` or `C:\`, each with no location.
 * - Any other directory is its last segment, located by its parent, which
 *   `homePath` writes from `~` under the home.
 */
export function directoryParts(path: string, home: string | null | undefined): { name: string; location: string } {
  const normalized = normalizePath(path)
  if (isRootPath(normalized))
    return { name: normalized, location: '' }
  const written = homePath(normalized, home)
  if (written === '~')
    return { name: '~', location: '' }
  return { name: baseName(normalized), location: homePath(parentPath(normalized), home) }
}

/** Every ancestor from the path's root down to the path itself, for a breadcrumb. */
export function pathSegments(path: string): {
  name: string;
  path: string
}[] {
  const normalized = normalizePath(path)
  const root = pathRoot(normalized) || '/'
  const crumbs = [{ name: root, path: root }]
  const separator = isWindowsPath(normalized) ? '\\' : '/'
  let current = root
  for (const segment of normalized.slice(root.length).split(separator).filter(Boolean)) {
    current = current.endsWith(separator) ? `${current}${segment}` : `${current}${separator}${segment}`
    crumbs.push({ name: segment, path: current })
  }
  return crumbs
}

export function isHiddenName(name: string): boolean {
  return name.startsWith('.')
}

/** A name a directory entry may take: no separator, not empty, not the two dot names. */
export function isValidEntryName(name: string, windows = false): boolean {
  const trimmed = name.trim()
  return trimmed.length > 0 &&
    trimmed !== '.' &&
    trimmed !== '..' &&
    !trimmed.includes('/') &&
    (!windows || !trimmed.includes('\\'))
}

