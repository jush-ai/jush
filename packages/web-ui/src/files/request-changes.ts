import type { Block, ChangedFile, EditCopies, EditedFile, EditKind, FileEdit, LineCounts } from '@jush-agent/protocol'
import type { HeldTranscript } from '@jush-agent/conversation-client'
import { z } from 'zod'
import { storedShellView, toolCallTitle } from '../agent/block-helpers'
import type { ToolCallBlock } from '../agent/block-types'
import type { ChangeFile, ReadCallChange } from './changes'

/**
 * A request's changes (`crates/agent-store/src/changes.rs`): what one message of
 * the user asked for, the blocks that name its `user` block as their request,
 * and the files its calls changed, as the backend stored them with the
 * request's latest call (`requestFiles`).
 *
 * The page reads the lists it is given and counts nothing: a subagent's changes
 * are in its own transcript, not its parent's.
 */

/** One edit of a request's file: one segment of one of its calls. */
export interface RequestEdit extends FileEdit {
  /** The call's title, as its row in the transcript names it. */
  title: string
  /** The lines the call changed in the file, when the edit is its only one there. */
  lines?: LineCounts
}

/**
 * A file a request changed, as it stands after the request's latest call:
 * its kind, All Changes' lines, and its edits in the order they were made.
 */
export interface RequestFile extends Omit<ChangedFile, 'edits'> {
  edits: RequestEdit[]
}

export interface TranscriptRequest {
  /** The `user` block that starts it. */
  id: string
  /** In the order they were first changed. */
  files: RequestFile[]
}

export interface TranscriptRequests {
  requests: TranscriptRequest[]
  /** The request each block belongs to, by block id; a block before the first `user` block has none. */
  requestOf: ReadonlyMap<string, TranscriptRequest>
}

interface StoredRequestState {
  request: TranscriptRequest
  calls: Map<string, ToolCallBlock>
  latest: readonly ChangedFile[]
}

const EMPTY_CHANGED_FILES: readonly ChangedFile[] = []
/** Per-result snapshot used to reuse unchanged `TranscriptRequest` instances across streaming updates. */
const storedStates = new WeakMap<TranscriptRequests, ReadonlyMap<string, StoredRequestState>>()

function sameCallMap(a: ReadonlyMap<string, ToolCallBlock>, b: ReadonlyMap<string, ToolCallBlock>): boolean {
  if (a.size !== b.size)
    return false
  for (const [id, block] of a) {
    if (b.get(id) !== block)
      return false
  }
  return true
}

/**
 * The requests of a window of one agent's transcript, each with the files
 * its latest call stored. Every block names the request it belongs to, its
 * own for a `user` block, so a window that starts inside a request, as a
 * compacted agent's does, finds that request's edits without its `user`
 * block; a block before the first `user` block names none.
 *
 * When `previous` is passed, unchanged `TranscriptRequest` instances keep
 * their references (and `previous` itself is returned when no request or
 * block-to-request mapping changed), so unrelated rows stay idle on
 * streaming text updates.
 */
export function storedRequests(blocks: readonly Block[], previous?: TranscriptRequests): TranscriptRequests {
  const held = new Map<string, { id: string; calls: Map<string, ToolCallBlock>; latest: readonly ChangedFile[] }>()
  for (const block of blocks) {
    const id = block.request
    if (id === undefined)
      continue
    let current = held.get(id)
    if (!current) {
      current = { id, calls: new Map(), latest: EMPTY_CHANGED_FILES }
      held.set(id, current)
    }
    if (block.type === 'tool_call') {
      const view = storedShellView(block)
      if (view) {
        current.calls.set(view.commandId, block)
        if (view.requestFiles)
          current.latest = view.requestFiles
      }
    }
  }

  const prevStates = previous ? storedStates.get(previous) : undefined
  const requests: TranscriptRequest[] = []
  const nextStates = new Map<string, StoredRequestState>()
  const ownByCall = new Map<ToolCallBlock, ReadonlyMap<string, EditedFile>>()
  let sameRequests = previous !== undefined && held.size === previous.requests.length
  let index = 0
  for (const { id, calls, latest } of held.values()) {
    const prev = prevStates?.get(id)
    const unchanged = prev !== undefined && (
      (latest.length === 0 && prev.latest.length === 0)
      || (prev.latest === latest && sameCallMap(prev.calls, calls))
    )
    const request = unchanged
      ? prev.request
      : { id, files: latest.map((file) => requestFile(file, calls, ownByCall)) }
    requests.push(request)
    nextStates.set(id, { request, calls, latest })
    if (sameRequests && previous!.requests[index] !== request)
      sameRequests = false
    index += 1
  }

  if (previous && sameRequests) {
    let count = 0
    let sameMap = true
    for (const block of blocks) {
      const id = block.request
      if (id === undefined)
        continue
      count += 1
      if (previous.requestOf.get(block.id)?.id !== id) {
        sameMap = false
        break
      }
    }
    if (sameMap && count === previous.requestOf.size)
      return previous
  }

  const requestOf = new Map<string, TranscriptRequest>()
  for (const block of blocks) {
    const id = block.request
    if (id !== undefined)
      requestOf.set(block.id, nextStates.get(id)!.request)
  }
  const result: TranscriptRequests = { requests, requestOf }
  storedStates.set(result, nextStates)
  return result
}

/** A call's own changed files indexed by path for O(1) edit attribution. */
function callFilesByPath(
  call: ToolCallBlock,
  cache: Map<ToolCallBlock, ReadonlyMap<string, EditedFile>>,
): ReadonlyMap<string, EditedFile> {
  let byPath = cache.get(call)
  if (!byPath) {
    const map = new Map<string, EditedFile>()
    for (const entry of storedShellView(call)?.files ?? []) {
      if (!map.has(entry.path))
        map.set(entry.path, entry)
    }
    cache.set(call, map)
    byPath = map
  }
  return byPath
}

/** A stored file of a request, its edits named by their calls' titles. */
function requestFile(
  file: ChangedFile,
  calls: ReadonlyMap<string, ToolCallBlock>,
  ownByCall: Map<ToolCallBlock, ReadonlyMap<string, EditedFile>>,
): RequestFile {
  return {
    ...file,
    edits: file.edits.map((edit) => {
      const call = calls.get(edit.call)
      const own = call ? callFilesByPath(call, ownByCall).get(edit.path) : undefined
      return {
        ...edit,
        title: call ? toolCallTitle(call) : '',
        ...(own?.edits.length === 1 ? { lines: { added: own.added, removed: own.removed } } : {}),
      }
    }),
  }
}

/** A stored file as a pill or a list row shows it; a file whose ends were not kept is named alone. */
export function changeFile(file: ChangedFile | EditedFile): ChangeFile {
  const lines = 'lines' in file ? file.lines : 'added' in file ? { added: file.added, removed: file.removed } : undefined
  return {
    path: file.path,
    kind: file.kind,
    ...(file.from ? { from: file.from } : {}),
    added: lines?.added ?? 0,
    removed: lines?.removed ?? 0,
  }
}

/**
 * The files a shell call's pills show, newest first: those it changed, but
 * outside its agent's working directory. Its list holds them in the order
 * its job first wrote each, then its removals and renames.
 */
export function callPills(block: ToolCallBlock): ChangeFile[] {
  return ownFiles(block).map(changeFile)
}

function ownFiles(block: ToolCallBlock): EditedFile[] {
  return (storedShellView(block)?.files ?? []).filter((file) => !file.outside).reverse()
}

/**
 * The files a run's folded pills show (`runFiles`), newest first: by the
 * latest of `calls` that changed each, and within a call as its own pills
 * stand.
 *
 * Each call stores the run's list as it stands after it, so the call that
 * last changed a file is the latest whose list holds its entry otherwise than
 * the list before: written, renamed with a folder or deleted, as the store
 * tracks them (`crates/agent-store/src/changes.rs`), never worked out again
 * here.
 */
export function runPills(calls: readonly ToolCallBlock[]): ChangeFile[] {
  const snapshots: { at: number; byPath: Map<string, ChangedFile> }[] = []
  for (let at = 0; at < calls.length; at += 1) {
    const list = storedShellView(calls[at]!)?.runFiles
    if (!list)
      continue
    const byPath = new Map<string, ChangedFile>()
    for (const entry of list) {
      if (!byPath.has(entry.path))
        byPath.set(entry.path, entry)
    }
    snapshots.push({ at, byPath })
  }
  const latest = [...runFiles(calls)].reverse()
  const same = (a: ChangedFile | undefined, b: ChangedFile) =>
    !!a && a.kind === b.kind && a.from === b.from && a.edits.length === b.edits.length
  const changedAt = (file: ChangedFile): number => {
    for (let i = snapshots.length - 1; i >= 0; i -= 1) {
      const current = snapshots[i]!.byPath.get(file.path) ?? file
      const previous = i > 0 ? snapshots[i - 1]!.byPath.get(file.path) : undefined
      if (!same(previous, current))
        return snapshots[i]!.at
    }
    return -1
  }
  const ownIndexByAt = new Map<number, { length: number; byPath: Map<string, number> }>()
  const placeIn = (at: number, file: ChangedFile): number => {
    if (at < 0)
      return 0
    let indexed = ownIndexByAt.get(at)
    if (!indexed) {
      const own = ownFiles(calls[at]!)
      const byPath = new Map<string, number>()
      for (let i = 0; i < own.length; i += 1) {
        const path = own[i]!.path
        if (!byPath.has(path))
          byPath.set(path, i)
      }
      indexed = { length: own.length, byPath }
      ownIndexByAt.set(at, indexed)
    }
    let best = indexed.length
    const exact = indexed.byPath.get(file.path)
    if (exact !== undefined && exact < best)
      best = exact
    // A renamed directory entry appears as a prefix of each path under it.
    for (let slash = file.path.indexOf('/'); slash >= 0; slash = file.path.indexOf('/', slash + 1)) {
      const prefix = indexed.byPath.get(file.path.slice(0, slash))
      if (prefix !== undefined && prefix < best)
        best = prefix
    }
    return best
  }
  return latest
    .map((file, order) => {
      const at = changedAt(file)
      return { file, order, at, place: placeIn(at, file) }
    })
    .sort((a, b) => b.at - a.at || a.place - b.place || a.order - b.order)
    .map(({ file }) => changeFile(file))
}

/**
 * The files a run's folded pills show: those its latest call stored,
 * counted from before the run to after that call.
 */
export function runFiles(calls: readonly ToolCallBlock[]): ChangedFile[] {
  for (const call of [...calls].reverse()) {
    const files = storedShellView(call)?.runFiles
    if (files)
      return files
  }
  return []
}

/** The transcripts of one conversation: its own agent's, and each subagent's by its id. */
export interface ConversationTranscripts {
  history: HeldTranscript
  subagents: readonly { id: string; history: HeldTranscript }[]
}

/** The request `request` of the agent `node` (null for the conversation's own), as its transcript holds it now. */
export function findRequest(
  transcripts: ConversationTranscripts,
  node: string | null,
  request: string,
): TranscriptRequest | null {
  const history = node === null
    ? transcripts.history
    : transcripts.subagents.find((agent) => agent.id === node)?.history
  // The window that holds its latest call holds what it stored of the
  // request's files; its `user` block may stand in a page before it.
  const window = history?.windows.findLast((each) => each.blocks.some((block) => block.request === request))
  if (!window) {
    return null
  }
  return storedRequests(window.blocks).requests.find((entry) => entry.id === request) ?? null
}

/**
 * One edit of a request's file, by its call, the file's path in that call
 * and the segment, which stay as later calls add edits or rename the file.
 */
export const requestEditRefSchema = z.object({
  call: z.string(),
  path: z.string(),
  segment: z.int().min(0),
})
export type RequestEditRef = z.infer<typeof requestEditRefSchema>

/**
 * What the `edit` intent opens: a request of
 * one agent, the file of it to show, and the edit of that file, or null for
 * All Changes.
 */
export const requestEditSelectionSchema = z.object({
  /** The agent whose transcript holds the request: null for the conversation's own, a subagent's id otherwise. */
  node: z.string().nullable(),
  /** The `user` block that starts the request. */
  request: z.string(),
  /** The file's path, as the device names it. */
  file: z.string(),
  edit: requestEditRefSchema.nullable(),
  /**
   * The directory the agent worked in when it wrote the call, which the view
   * roots its tree at; absent for the conversation's own agent, which works in
   * the conversation's.
   */
  root: z.string().optional(),
})
export type RequestEditSelection = z.infer<typeof requestEditSelectionSchema>

interface RequestIndex {
  /** First non-deleted edit for each `(call, path)` pair (`${call}\0${path}`). */
  pillEdits: Map<string, { file: RequestFile; edit: RequestEdit }>
  /** First file entry for each current `path`. */
  filesByPath: Map<string, RequestFile>
}

const requestsById = new WeakMap<TranscriptRequests, Map<string, TranscriptRequest>>()
const requestIndexes = new WeakMap<TranscriptRequest, RequestIndex>()
const fileEditIndexes = new WeakMap<RequestFile, Map<string, number>>()

function requestById(requests: TranscriptRequests): ReadonlyMap<string, TranscriptRequest> {
  let map = requestsById.get(requests)
  if (!map) {
    map = new Map()
    for (const request of requests.requests) {
      if (!map.has(request.id))
        map.set(request.id, request)
    }
    requestsById.set(requests, map)
  }
  return map
}

function requestIndex(request: TranscriptRequest): RequestIndex {
  let index = requestIndexes.get(request)
  if (!index) {
    const pillEdits = new Map<string, { file: RequestFile; edit: RequestEdit }>()
    const filesByPath = new Map<string, RequestFile>()
    for (const file of request.files) {
      if (!filesByPath.has(file.path))
        filesByPath.set(file.path, file)
      if (file.kind === 'deleted')
        continue
      for (const edit of file.edits) {
        const key = `${edit.call}\0${edit.path}`
        if (!pillEdits.has(key))
          pillEdits.set(key, { file, edit })
      }
    }
    index = { pillEdits, filesByPath }
    requestIndexes.set(request, index)
  }
  return index
}

function editIndexByRef(file: RequestFile): ReadonlyMap<string, number> {
  let map = fileEditIndexes.get(file)
  if (!map) {
    map = new Map()
    for (let i = 0; i < file.edits.length; i += 1) {
      const edit = file.edits[i]!
      const key = `${edit.call}\0${edit.path}\0${edit.segment}`
      if (!map.has(key))
        map.set(key, i)
    }
    fileEditIndexes.set(file, map)
  }
  return map
}

/**
 * What a file pill opens inside `request`: the non-deleted file whose edits
 * hold the call `call`'s edit of `path`, at that edit, under the name the
 * file has in `request` now.
 *
 * It is null once a later call removed the file, or for a file the call only
 * removed or renamed. `root` is the directory the call's agent worked in,
 * null for the conversation's own.
 */
export function requestPillSelection(
  node: string | null,
  request: TranscriptRequest,
  call: string,
  path: string,
  root: string | null,
): RequestEditSelection | null {
  const match = requestIndex(request).pillEdits.get(`${call}\0${path}`)
  if (!match)
    return null
  return {
    node,
    request: request.id,
    file: match.file.path,
    edit: editRef(match.edit),
    ...(root === null ? {} : { root }),
  }
}

/**
 * What a file pill opens: the file of the request whose edits hold the call
 * `call`'s edit of `path`, at that edit, under the name the file has there now.
 *
 * It is null once a later call removed the file, or for a file the call only
 * removed or renamed. `root` is the directory the call's agent worked in, null for
 * the conversation's own.
 */
export function pillSelection(
  node: string | null,
  requests: TranscriptRequests,
  block: ToolCallBlock,
  call: string,
  path: string,
  root: string | null,
): RequestEditSelection | null {
  const request = requests.requestOf.get(block.id)
  return request ? requestPillSelection(node, request, call, path, root) : null
}

/** How a selection names `edit`. */
export function editRef(edit: FileEdit): RequestEditRef {
  return { call: edit.call, path: edit.path, segment: edit.segment }
}

/** Whether two references name the same edit. */
export function sameEditRef(a: RequestEditRef | null, b: RequestEditRef | null): boolean {
  return a === b || (a !== null && b !== null && a.call === b.call && a.path === b.path && a.segment === b.segment)
}

/** Whether the file offers All Changes: its first edit's original and its last edit's result were both kept. */
export function offersAllChanges(file: RequestFile): boolean {
  return selectionCopies(file, null) !== null
}

/**
 * Where the edit the view shows stands among the file's edits; null for All
 * Changes. `edit` names one; null asks for All Changes, which a file that
 * does not offer it answers with its first edit with contents, or its first.
 */
export function editIndex(file: RequestFile, edit: RequestEditRef | null): number | null {
  const index = edit ? (editIndexByRef(file).get(`${edit.call}\0${edit.path}\0${edit.segment}`) ?? -1) : -1
  if (index >= 0) {
    return index
  }
  if (offersAllChanges(file)) {
    return null
  }
  return Math.max(0, file.edits.findIndex((entry) => entry.copies !== undefined))
}

/**
 * The edit All Changes starts from: the first. A file that was there
 * before the request, and that a rename replaced with one an earlier call
 * created, starts from the first edit made to it, not from that creation.
 */
export function allChangesStart(file: RequestFile): RequestEdit | undefined {
  return file.kind === 'added'
    ? file.edits[0]
    : file.edits.find((edit) => !edit.created) ?? file.edits[0]
}

/**
 * The two sides a selection shows: one edit's own, or for All Changes its
 * start's original and the last edit's result; null when a side was not
 * stored.
 */
export function selectionCopies(file: RequestFile, index: number | null): EditCopies | null {
  if (index !== null) {
    return file.edits[index]?.copies ?? null
  }
  const original = allChangesStart(file)?.copies?.original
  const modified = file.edits.at(-1)?.copies?.modified
  return original && modified ? { original, modified } : null
}

/**
 * Whether a selection shows no sides because the file is binary, which edit
 * tracking never keeps: the edit's own mark, or for All Changes any edit's, as
 * the backend recorded why.
 */
export function selectionIsBinary(file: RequestFile, index: number | null): boolean {
  return index !== null ? file.edits[index]?.binary === true : file.edits.some((edit) => edit.binary === true)
}

/**
 * Whether what `selection` opens in `request` shows no diff because the file
 * is binary (`selectionIsBinary`).
 */
export function requestSelectsBinary(request: TranscriptRequest, selection: RequestEditSelection): boolean {
  const file = requestIndex(request).filesByPath.get(selection.file)
  return file !== undefined && selectionIsBinary(file, editIndex(file, selection.edit))
}

/**
 * Whether what `selection` opens shows no diff because the file is binary,
 * as the request it names records (`selectionIsBinary`).
 */
export function selectsBinary(requests: TranscriptRequests, selection: RequestEditSelection): boolean {
  const request = requestById(requests).get(selection.request)
  return request !== undefined && requestSelectsBinary(request, selection)
}

/**
 * Whether two readings of a request's files hold the same files and edits.
 *
 * The request is read anew on each frame of a turn, so the same files come as new
 * objects. A view compares them by what they hold and keeps what it shows while a
 * frame changes none of it. They are plain data in the order the backend stored
 * them, so their JSON tells them apart, whatever fields they gain.
 */
export function sameRequestFiles(a: readonly RequestFile[], b: readonly RequestFile[]): boolean {
  return a === b || JSON.stringify(a) === JSON.stringify(b)
}

/** A request's files for the Change view, and how it reads an edit's two sides. */
export interface RequestChangeSource {
  /** Empty once the transcript no longer holds the request. */
  files: readonly RequestFile[]
  read: ReadCallChange
}
