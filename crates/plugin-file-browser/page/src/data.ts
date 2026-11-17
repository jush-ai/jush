import { z } from 'zod'
import { FolderOpen } from '@lucide/vue'
import { definePlace, isAbsoluteDevicePath, joinPath, type IntentPayloads, type WindowKind } from '@jush-agent/plugin-sdk'
import { t } from './locales/text'

/** Files' window: the File view, with its tree, and the files of other devices beside it. */
export const filesWindow: WindowKind = { id: 'files', name: () => t('kind.title'), icon: FolderOpen }

/**
 * What the File view shows: one file of the conversation's device, by its
 * absolute path, and the directory it was opened for. The files it showed
 * before are the web browser's history, through the page's address
 * (`filePlace`).
 */
export const fileDataSchema = z.object({
  /** Empty while it shows no file. */
  path: z.string(),
  /**
   * The directory the view was opened for, whose tree it shows: the working
   * directory of the agent whose link, file change or folder opened it; absent,
   * the conversation's.
   */
  root: z.string().optional(),
  /** The line the file was opened at, which the view scrolls to and marks for a moment; absent for none. */
  line: z.number().int().positive().optional(),
  /**
   * Whether a Markdown, SVG or HTML file shows its preview or its source, as
   * the address records it for the file shown; absent, its preview. Each file
   * opens in its preview: Source is chosen for the file shown.
   */
  view: z.enum(['preview', 'source']).optional(),
  /**
   * A folder the crumb row went to, found and selected in the view's tree
   * while the file stays shown, until another file opens.
   */
  folder: z.string().optional(),
  /**
   * Show in Files asked to see the file in the view's tree: the view shows
   * the tree with the file selected and in view, once, and drops it.
   */
  tree: z.literal(true).optional(),
  /**
   * Search in Files was asked for: the view floats its field, focused,
   * once, and drops it, keeping the file it shows.
   */
  search: z.literal(true).optional(),
  /**
   * A link to the line shown asked for it again: the view brings the line
   * into view and marks it, once, and drops it, as a browser scrolls again
   * to the fragment of a link to the page it shows.
   */
  reveal: z.literal(true).optional(),
})
export type FileData = z.infer<typeof fileDataSchema>

/**
 * The file the view shows for `path`, read from `root`, the directory it was
 * opened for: a full path as its device writes it, a Windows one such as
 * `C:\Users\alex\chart.png` included, is that file.
 */
export function shownPath(root: string, path: string): string {
  return isAbsoluteDevicePath(path) ? path : joinPath(root, path)
}

/** The view as a conversation's work first shows it: no file. */
export function firstFileData(): FileData {
  return { path: '' }
}

/**
 * The view showing `path`, at `line` when one is named, opened for the
 * directory `root` (absent: the conversation's); another line or directory
 * of the file shown moves within it.
 */
export function showFile(data: FileData, path: string, line?: number, root?: string): FileData {
  if (data.path === path && data.line === line && data.root === root) {
    return data
  }
  return {
    path,
    ...(line === undefined ? {} : { line }),
    ...(root === undefined ? {} : { root }),
    // The same file keeps the view it shows in.
    ...(data.path === path && data.view !== undefined ? { view: data.view } : {}),
  }
}

/**
 * The view showing the tree of `directory`, one of the conversation's agents'
 * directories, with no file: a move, as to another file. `own` is the
 * conversation's directory, which the data leaves unnamed.
 */
export function showDirectory(data: FileData, directory: string, own: string | null): FileData {
  const root = directory === own ? undefined : directory
  return data.path === '' && data.root === root ? data : { path: '', ...(root === undefined ? {} : { root }) }
}

/** The view showing `folder` in its tree, the file shown staying: a move, as to another file. */
export function locateFolder(data: FileData, folder: string): FileData {
  return data.folder === folder ? data : { ...data, folder }
}

/** The view showing its file as `mode` says: a change of how the file is seen, not of the file. */
export function showMode(data: FileData, mode: 'preview' | 'source'): FileData {
  if (mode === 'preview') {
    const { view: _shown, ...rest } = data
    return data.view === undefined ? data : rest
  }
  return data.view === mode ? data : { ...data, view: mode }
}

/**
 * The view showing `path` as the `file` intent asks: in the tree too when
 * `tree`, as Show in Files asks, and at its line again when it shows that
 * line already, whichever directory its tree shows.
 */
export function openFile(data: FileData, payload: IntentPayloads['file']): FileData {
  if (payload.search)
    return { ...data, search: true }
  const opened = showFile(data, payload.path, payload.line, payload.root)
  const again = payload.line !== undefined && data.path === payload.path && data.line === payload.line
  const shown = again ? { ...opened, reveal: true as const } : opened
  return payload.tree ? { ...shown, tree: true } : shown
}

/** The view as it is once it showed its line again. */
export function lineRevealed(data: FileData): FileData {
  const { reveal: _shown, ...rest } = data
  return rest
}

/** The view as it is once its tree showed the file Show in Files asked for. */
export function treeShown(data: FileData): FileData {
  const { tree: _shown, ...rest } = data
  return rest
}

/** The view as it is once it floated the field Search in Files asked for. */
export function searchShown(data: FileData): FileData {
  const { search: _shown, ...rest } = data
  return rest
}

/**
 * The File view's place in the page's address: the file, its directory, its
 * line, the folder its tree went to, and whether it shows the preview or the
 * source, as `?tab=file&path=/work/README.md&view=source`; a file in its
 * preview names no view.
 */
export const filePlace = definePlace({
  schema: z.object({
    path: z.string().optional(),
    root: z.string().optional(),
    line: z.coerce.number<string>().int().positive().optional(),
    view: z.enum(['preview', 'source']).optional(),
    folder: z.string().optional(),
  }),
  write: (data: FileData) => ({
    path: data.path === '' ? undefined : data.path,
    root: data.root,
    line: data.line === undefined ? undefined : String(data.line),
    view: data.path === '' ? undefined : data.view,
    folder: data.folder,
  }),
  read: (place, current) => {
    const path = place.path ?? ''
    return {
      path,
      ...(place.root === undefined ? {} : { root: place.root }),
      ...(place.line === undefined ? {} : { line: place.line }),
      // An older page wrote Preview too.
      ...(place.view === 'source' ? { view: place.view } : {}),
      ...(place.folder === undefined ? {} : { folder: place.folder }),
      // Show in Files is asked of the file it was asked for, and its line again of that line.
      ...(current.tree && current.path === path ? { tree: true as const } : {}),
      ...(current.reveal && current.path === path && current.line === place.line ? { reveal: true as const } : {}),
      // Search in Files is asked of the view whatever file it shows.
      ...(current.search ? { search: true as const } : {}),
    }
  },
})
