/**
 * A conversation's operations over either path (`crates/runner-protocol/src/direct.rs`, `packages/web/src/direct/index.ts`): each starts on the
 * path the device's choice names at that moment. Only a read or a write
 * not yet committed to the channel can be retried after a lost answer.
 * An upload can move a window on the same stage, not repeat the write.
 * A refusal is the operation's answer unless it sends
 * the operation to the relay (`busy`, `too_large`).
 */
import { watch } from 'vue'
import { isAbortError } from '@jush-ai/utils'
import type { Answered, Read } from '@jush-ai/web-ui/files/file-cache'
import type { FileReads } from '@jush-ai/web-ui/files/kept-source'
import type { FileBrowserEntry, FileSearchEvent, FileText, FileUploadOptions } from '@jush-ai/web-ui/files/types'
import type { OpenUserStream, StreamBytes, UserStream, UserStreamHandlers } from '@jush-ai/web-ui/plugins/streams'
import { LiveFrameSplitter, frameKind } from '@jush-ai/web-ui/live/frames'
import { REFUSED_FRAME } from '@jush-ai/web-ui/live/link'
import { DIRECT_ANSWER_BYTES, DIRECT_TEXT_BYTES, GIT_FILE_BYTES, GIT_SIDES_BYTES, LIVE_ACK_FRAME, type StreamWatched } from '@jush-ai/protocol'
import type { OpenWatchLink, WatchLink } from '@jush-ai/web-ui/files/watch-channel'
import { reconnectNow } from '@jush-ai/web-ui/transport/liveness'
import { watchReceiver, watchText } from '../conversation/file-watch'
import { ApiError } from '../api/client'
import { fileBrowserEntry, fileBrowserError, type DeviceFileReads } from '../api/files'
import type { UploadRoute } from '../api/file-upload'
import { searchEvents, type FileSearch } from '../api/file-search'
import { errorCodeSchema } from '@jush-ai/protocol'
import {
  drivesListedSchema,
  bodyOpenedSchema,
  directoryEntrySchema,
  openedSchema,
  readOpenedSchema,
  textOpenedSchema,
  videoOpenedSchema,
  windowReceiptSchema,
  type ChannelHeader,
  type Opened,
  type WriteEnd,
} from '../api/generated/web-api'
import type { DirectRoute, FolderRoute } from '.'
import { Transfer, type Operation, type Path, type Traffic } from './traffic'
import { recordTraffic } from './totals'
import { directHtml } from './html'
import { ChannelFailed, ChannelRefused, failureReason, openOn, relayAnswers, type DirectPeer, type OperationChannel } from './peer'

/**
 * The relay's answer to a refusal of the runner's: the same code, status
 * and words, and the ETag and `X-Jush-Read-At` the relay's answer carries
 * for a file that is not text or too large to read as text.
 */
export function relayError(refused: ChannelRefused): ApiError {
  const code = errorCodeSchema.safeParse(refused.code)
  const headers = new Headers()
  const { version, readAt } = refused.facts
  if (version)
    headers.set('etag', version)
  if (readAt)
    headers.set('x-jush-read-at', `${readAt.epoch}.${readAt.number}`)
  return new ApiError(refused.status, code.success ? code.data : null, refused.message, null, null, headers)
}

/** The direct route of an operation as it starts; none while the conversation has none. */
export type RouteOf<R extends FolderRoute = DirectRoute> = () => R | null

/** Call `sent` after the message that can change the device was queued.
 * Losing an answer after that point does not undo the operation. */
type Attempt<T, R extends FolderRoute = DirectRoute> = (peer: DirectPeer, route: R, sent: () => void) => Promise<T>

/** An operation can outlive the request that opens it, as a search does. */
class OperationRequest {
  readonly transfer: Transfer
  path: Path = 'relay'

  constructor(operation: Operation) {
    this.transfer = new Transfer(operation, recordTraffic)
  }

  finish(outcome: Traffic['outcome']): void {
    this.transfer.finish(outcome, this.path)
  }
}

async function select<T, R extends FolderRoute>(request: OperationRequest, routeOf: RouteOf<R>, direct: Attempt<T, R>, relay: () => Promise<T>): Promise<T> {
  const route = routeOf()
  const peer = route?.device.current()
  request.path = peer ? 'direct' : 'relay'
  let sent = false
  if (route && peer) {
    try {
      const answer = await direct(peer, route, () => { sent = true })
      if (!route.current())
        throw new DOMException('The device changed.', 'AbortError')
      return answer
    } catch (error) {
      if (!route.current())
        throw new DOMException('The device changed.', 'AbortError')
      request.transfer.reason = failureReason(error)
      if (error instanceof ChannelFailed)
        route.device.failed(peer)
      // `busy` refuses the channel before the runner takes its header.
      // `too_large` can mean an already computed answer didn't fit.
      if (!relayAnswers(error) || (sent && !(error instanceof ChannelRefused && error.code === 'busy')))
        throw error instanceof ChannelRefused ? relayError(error) : error
    }
  } else {
    request.transfer.reason = route?.device.relayReason() ?? 'unavailable'
  }
  request.path = 'relay'
  return relay()
}

function failureOf(error: unknown) {
  return error instanceof DOMException && error.name === 'AbortError' ? 'cancelled' : 'failed'
}

/** Count a payload once the consumer has it, not when we know its
 * length. In particular, a queued upload isn't yet a written file. */
export async function eitherPath<T, R extends FolderRoute = DirectRoute>(
  routeOf: RouteOf<R>,
  direct: Attempt<T, R>,
  relay: () => Promise<T>,
  operation: Operation,
  size?: (answer: T) => number,
): Promise<T> {
  const request = new OperationRequest(operation)
  try {
    const result = await select(request, routeOf, direct, relay)
    const bytes = size?.(result)
    if (bytes)
      request.transfer.took(request.path, bytes)
    request.finish('complete')
    return result
  } catch (error) {
    request.finish(failureOf(error))
    throw error
  }
}

/** A fresh description, not a cache lookup: the file must still open on this device. */
export async function describeDirect(peer: DirectPeer, route: DirectRoute, path: string, signal?: AbortSignal) {
  signal?.throwIfAborted()
  const channel = await openOn(peer, route, { ...route.scope, op: 'read', path, length: 0 }, readOpenedSchema, true, signal)
  const close = () => channel.close()
  signal?.addEventListener('abort', close, { once: true })
  try {
    signal?.throwIfAborted()
    return await channel.answer()
  } catch (error) {
    signal?.throwIfAborted()
    throw error
  } finally {
    signal?.removeEventListener('abort', close)
    close()
  }
}

/** Every byte until the runner closes the channel. Check the length while
 * receiving, before retaining excess bytes or trusting a short answer. */
export async function bytesToEnd(
  next: () => Promise<{ kind: 'text' | 'bytes'; bytes?: Uint8Array } | null>, expected?: number, progress?: () => void,
): Promise<Uint8Array<ArrayBuffer>> {
  const parts: Uint8Array[] = []
  let length = 0
  for (;;) {
    const message = await next()
    if (message === null)
      break
    if (message.kind !== 'bytes' || !message.bytes)
      throw new ChannelFailed('The runner sent text among bytes')
    length += message.bytes.length
    if (expected !== undefined && length > expected)
      throw new ChannelFailed('The channel exceeded its answer length')
    if (message.bytes.length)
      progress?.()
    if (message.bytes.length)
      parts.push(message.bytes)
  }
  if (expected !== undefined && length !== expected)
    throw new ChannelFailed('The channel closed before its answer was complete')
  const bytes = new Uint8Array(length)
  let offset = 0
  for (const part of parts) {
    bytes.set(part, offset)
    offset += part.length
  }
  return bytes
}

/** A complete, length-checked response, including answers too large for
 * one data channel message. Never parse a truncated prefix. */
export async function directBody(peer: DirectPeer, route: FolderRoute, header: ChannelHeader, signal?: AbortSignal, progress?: () => void) {
  const channel = await openOn(peer, route, header, bodyOpenedSchema, true, signal)
  try {
    const { length, readAt, size } = await channel.answer()
    if (header.op === 'git_file') {
      const revision = header.file.kind === 'contents'
      if (revision ? size == null || size > GIT_FILE_BYTES || length > size : length > GIT_SIDES_BYTES)
        throw new ChannelFailed('The Git answer exceeds the size of the file')
    } else if (length > DIRECT_ANSWER_BYTES) {
      throw new ChannelRefused('too_large', 413, 'The answer exceeds the device message limit')
    }
    const bytes = await bytesToEnd(() => channel.next(), length, progress)
    signal?.throwIfAborted()
    return { bytes, readAt, size }
  } catch (error) {
    signal?.throwIfAborted()
    throw error
  } finally {
    channel.close()
  }
}

function fileOperation<R extends FolderRoute>(routeOf: RouteOf<R>) {
  return async <T>(operation: Operation, direct: Attempt<T, R>, onRelay: () => Promise<T>, size?: (value: T) => number) => {
    try {
      return await eitherPath(routeOf, direct, onRelay, operation, size)
    } catch (error) {
      throw fileBrowserError(error)
    }
  }
}

/** Only these reads and the one write can stand alone on a paired device. */
export function directFolderReads(routeOf: RouteOf<FolderRoute>, relay: FileReads): FileReads {
  const either = fileOperation(routeOf)
  return {
    ...relay,
    list: (path) =>
      either<Answered<FileBrowserEntry[]> & { bytes?: number }>('list', async (peer, route) => {
        const { bytes, readAt } = await directBody(peer, route, { ...route.scope, op: 'list', path, body: true })
        const entries = directoryEntrySchema.array().parse(JSON.parse(new TextDecoder().decode(bytes)))
        return { value: entries.map(fileBrowserEntry), readAt, bytes: bytes.length }
      }, () => relay.list(path), (answer) => answer.bytes ?? 0),
    ...(relay.listDrives
      ? {
          listDrives: () =>
            either('drives', async (peer, route) => {
              const channel = await openOn(peer, route, { ...route.scope, op: 'drives' }, drivesListedSchema)
              const listed = await channel.answer()
              return { value: listed.drives, readAt: listed.readAt }
            }, () => relay.listDrives!()),
        }
      : {}),
    ...(relay.createDirectory
      ? {
          createDirectory: (path: string, signal?: AbortSignal) =>
            either('mkdir', async (peer, route, sent) => {
              const channel = await openOn(peer, route, { ...route.scope, op: 'mkdir', path }, openedSchema, true, signal)
              sent()
              await channel.answer()
            }, () => relay.createDirectory!(path, signal)),
        }
      : {}),
  }
}

/**
 * A conversation's file reads over either path: `relay` are the relay's
 * reads, which the direct channel's stand in for while the choice is
 * `direct`. A preview's bytes keep the relay's URL, which the service
 * worker answers directly.
 */
export function directFileReads(routeOf: RouteOf, relay: DeviceFileReads): FileReads {
  const either = fileOperation(routeOf)
  return {
    ...directFolderReads(routeOf, relay),
    ...(relay.contents
      ? {
          contents: {
            ...relay.contents,
            ...(relay.contents.htmlPage ? { htmlPage: directHtml(routeOf, relay.contents.htmlPage) } : {}),
            // What a preview shows of the file: its size, time and version,
            // from a read of none of its bytes.
            describe: (path: string) =>
              either('describe', async (peer, route) => {
                const { size, modifiedAt, version, readAt } = await describeDirect(peer, route, path)
                return { value: { size, modifiedAt, version }, readAt }
              }, () => relay.contents!.describe(path)),
          },
        }
      : {}),
    ...(relay.readText
      ? {
          readText: (path: string, held: string | null) =>
            either<Read<FileText>>('text', async (peer, route) => {
              const text: ChannelHeader = held === null
                ? { ...route.scope, op: 'text', path }
                : { ...route.scope, op: 'text', path, version: held }
              const channel = await openOn(peer, route, text, textOpenedSchema)
              try {
                const opened = await channel.answer()
                if (opened.unchanged && held === opened.version && opened.length === 0)
                  return { unchanged: true, readAt: opened.readAt }
                if (opened.unchanged || opened.length > DIRECT_TEXT_BYTES)
                  throw new ChannelFailed('The file did not match the text request')
                const bytes = await bytesToEnd(() => channel.next(), opened.length)
                // Keep a leading BOM as text, just as the relay's JSON does.
                const text = new TextDecoder('utf-8', { ignoreBOM: true }).decode(bytes)
                return { value: { text, version: opened.version }, readAt: opened.readAt }
              } finally {
                channel.close()
              }
            }, () => relay.readText!(path, held),
            (answer) => 'value' in answer ? new TextEncoder().encode(answer.value.text).length : 0),
        }
      : {}),
    ...(relay.remove
      ? {
          remove: (path: string, signal?: AbortSignal) =>
            either('delete', async (peer, route, sent) => {
              const channel = await openOn(peer, route, { ...route.scope, op: 'delete', path }, openedSchema, true, signal)
              sent()
              await channel.answer()
            }, () => relay.remove!(path, signal)),
        }
      : {}),
    ...(relay.search
      ? {
          search: (root: string, text: string, signal: AbortSignal) =>
            searchEitherPath(routeOf, root, text, signal, relay.search!),
        }
      : {}),
    ...(relay.upload
      ? {
          upload: (path: string, file: File, options: FileUploadOptions) =>
            uploadThrough(routeOf, relay.upload!, path, file, options),
        }
      : {}),
  }
}

/** Choose only once. Retrying a search that already returned matches
 * would repeat them. Stop the device even if the caller leaves the loop. */
async function* searchEitherPath(
  routeOf: RouteOf,
  root: string,
  text: string,
  signal: AbortSignal,
  relay: FileSearch,
): AsyncGenerator<FileSearchEvent> {
  const request = new OperationRequest('search')
  const took = (length: number) => request.transfer.took(request.path, length)
  let outcome: Traffic['outcome'] = 'cancelled'
  let channel: OperationChannel<unknown> | undefined
  try {
    channel = await select<OperationChannel<unknown> | undefined, DirectRoute>(request, routeOf, async (peer, route) => {
      const opened = await openOn(peer, route, { ...route.scope, op: 'search', root, query: { text } }, openedSchema, true, signal)
      try {
        await opened.answer()
        return opened
      } catch (error) {
        opened.close()
        signal.throwIfAborted()
        throw error
      }
    }, async () => undefined)
    if (!channel) {
      yield* relay(root, text, signal, took)
    } else {
      const opened = channel
      yield* searchEvents(new ReadableStream<Uint8Array>({
        async pull(controller) {
          const message = await opened.next()
          if (message === null)
            controller.close()
          else if (message.kind === 'bytes')
            controller.enqueue(message.bytes)
          else
            controller.error(new ChannelFailed('The runner sent text among bytes'))
        },
      }), took)
    }
    outcome = signal.aborted ? 'cancelled' : 'complete'
  } catch (error) {
    outcome = signal.aborted ? 'cancelled' : failureOf(error)
    throw fileBrowserError(error)
  } finally {
    channel?.close()
    request.finish(outcome)
  }
}

/** The page starts only one write. A channel carries a checked suffix,
 * never the path or an instruction to publish. On loss the same ticket
 * and file stay with the caller while it queries the surviving stage. */
async function uploadThrough(
  routeOf: RouteOf, upload: NonNullable<DeviceFileReads['upload']>,
  path: string, file: File, options: FileUploadOptions,
): Promise<void> {
  const route = routeOf()
  const peer = route?.device.current()
  const request = new OperationRequest('upload')
  const via: UploadRoute = {
    took(path, count) {
      request.path = path
      request.transfer.took(path, count)
    },
  }
  if (route && peer) {
    request.path = 'direct'
    via.direct = async (ticket, window, bytes, signal) => {
      try {
        const channel = await openOn(peer, route, { op: 'upload', ticket, window }, windowReceiptSchema, true, signal)
        try {
          await channel.sendBytes(bytes)
          const end: WriteEnd = { end: true }
          await channel.sendText(JSON.stringify(end))
          return await channel.answer()
        } finally {
          channel.close()
        }
      } catch (error) {
        signal.throwIfAborted()
        // A lost sync connection also retires this route. It doesn't
        // cancel the ticket. The shard knows if the binding really ended.
        if (!(error instanceof ChannelFailed || error instanceof ChannelRefused || isAbortError(error)))
          throw error
        if (error instanceof ChannelFailed && route.current())
          route.device.failed(peer)
        request.transfer.reason = isAbortError(error) ? 'unavailable' : failureReason(error)
        request.path = 'relay'
        return null
      }
    }
  } else {
    request.transfer.reason = route?.device.relayReason() ?? 'unavailable'
  }
  try {
    await upload(path, file, options, via)
    request.finish('complete')
  } catch (error) {
    request.finish(failureOf(error))
    throw error
  }
}

/**
 * A plugin's user stream over either path: it opens on the path the
 * device's choice names, and when the choice changes it ends, as after a
 * lost connection, and the views waiting to reconnect connect at once, on
 * the other path (`packages/web/src/direct/index.ts`). A live view's
 * stream goes on the device's live peer (`live.ts`).
 */
export function directStream(routeOf: RouteOf, name: string, relay: OpenUserStream): OpenUserStream {
  return (handlers, options) => {
    const route = routeOf()
    const peer = route?.device.current()
    let ended = false
    /** The page's last word on whether it watches, which a stream that takes over is told. */
    let watched = true
    let stream: UserStream
    const end = (reason: string) => {
      if (ended)
        return
      ended = true
      stopMoving()
      stream.close()
      handlers.closed(reason)
    }
    const onRelay = () =>
      relay({
        data: (bytes) => {
          if (!ended)
            handlers.data(bytes)
        },
        closed: (reason) => end(reason),
      })
    // The runner refused the stream, such as for a service it could not
    // start or a peer at its limit of channels: the relay serves it.
    // Bytes the view sent before go there too, its first messages among them.
    const refused = (unsent: StreamBytes[]) => {
      if (ended)
        return
      stream = onRelay()
      stream.watched(watched)
      for (const bytes of unsent)
        stream.send(bytes)
    }
    if (!route || !peer)
      stream = onRelay()
    else if (options?.live)
      stream = openLive(route, name, handlers, end, refused)
    else
      stream = openDirect(peer, route, name, handlers, end, refused)
    // The choice changed: this view ends, and reopens at once on the other path.
    const move = () => {
      end('moved')
      reconnectNow()
    }
    const choice = route?.device.onChange(move)
    const binding = watch(route ? route.current : () => routeOf() !== null, move)
    function stopMoving() {
      choice?.()
      binding?.()
    }
    return {
      send: (bytes) => stream.send(bytes),
      watched(now) {
        watched = now
        stream.watched(now)
      },
      close() {
        ended = true
        stopMoving()
        stream.close()
      },
    }
  }
}

/**
 * A live view's stream on the device's live peer: its `video` channel opens
 * first, then its `stream` channel naming it.
 *
 * - The pictures' chunks come on `video`, each message one chunk, and the
 *   page's acknowledgements go there.
 * - Everything else goes on `stream`, whose messages the page joins into whole
 *   frames before the view reads them, so that a chunk never falls inside
 *   another frame.
 *
 * A live peer that cannot be made, or a refusal, leaves the view to the relay;
 * bytes sent before the channels open wait for them. A channel that fails
 * ends only the live peer, not the file peer. Closing the view
 * closes its channels, opening ones included.
 */
function openLive(
  route: DirectRoute,
  name: string,
  handlers: UserStreamHandlers,
  end: (reason: string) => void,
  refused: (unsent: StreamBytes[]) => void,
): UserStream {
  const lease = route.live.use()
  let closed = false
  const queued: StreamBytes[] = []
  let send: ((bytes: StreamBytes) => void) | null = null
  let watched = true
  let sayWatched: (() => void) | null = null
  const channels: OperationChannel<unknown>[] = []
  // Closes the channels still opening, which `channels` holds only once open.
  const opening = new AbortController()
  const close = () => {
    opening.abort()
    for (const channel of channels)
      channel.close()
    lease.release()
  }
  const finish = (reason: string) => {
    close()
    end(reason)
  }
  void (async () => {
    let peer: DirectPeer
    let video: OperationChannel<unknown>
    let control: OperationChannel<unknown>
    try {
      peer = await lease.peer
    } catch {
      // No live peer now: the relay serves this view, and the next one tries again.
      lease.release()
      if (!closed)
        refused(queued.splice(0))
      return
    }
    // The view's own close isn't a failure, nor is a live failure a file failure.
    const failed = () => {
      if (closed)
        return
      route.live.failed(peer)
      finish('direct_failed')
    }
    if (closed)
      return
    try {
      const opened = await openOn(peer, route, { op: 'video' }, videoOpenedSchema, false, opening.signal)
      channels.push(opened)
      if (closed)
        return close()
      const { id } = await opened.answer()
      video = opened
      const stream = await openOn(peer, route, { ...route.scope, op: 'stream', stream: name, video: id }, openedSchema, true, opening.signal)
      channels.push(stream)
      if (closed)
        return close()
      await stream.answer()
      control = stream
    } catch (error) {
      if (!closed && route.current()) {
        if (error instanceof ChannelFailed)
          route.live.failed(peer)
        close()
        refused(queued.splice(0))
      }
      return
    }
    send = (bytes) => {
      const channel = frameKind(bytes) === LIVE_ACK_FRAME ? video : control
      void channel.sendBytes(bytes).catch(() => {})
    }
    // The runner takes the stream as watched until the page says otherwise;
    // a channel that fails ends the view, which the catch below sees.
    sayWatched = () => void control.sendText(JSON.stringify({ watched } satisfies StreamWatched)).catch(() => {})
    if (!watched)
      sayWatched()
    for (const bytes of queued.splice(0))
      send(bytes)
    // The stream's end ends the view; its video channel ends with it.
    void (async () => {
      for (;;) {
        const message = await video.next()
        if (message === null || closed)
          return
        if (message.kind === 'bytes')
          handlers.data(message.bytes)
      }
    })().catch(failed)
    try {
      const frames = new LiveFrameSplitter()
      for (;;) {
        const message = await control.next()
        if (closed)
          return
        if (message === null) {
          finish('completed')
          return
        }
        if (message.kind === 'bytes') {
          let whole: Uint8Array[]
          try {
            whole = frames.split(message.bytes)
          } catch {
            // The runner's module ships with this page, so a frame of an impossible size is its defect, as the view would take it.
            finish(REFUSED_FRAME)
            return
          }
          for (const frame of whole)
            handlers.data(frame)
        }
      }
    } catch {
      failed()
    }
  })()
  return {
    send(bytes) {
      if (send)
        send(bytes)
      else
        queued.push(bytes)
    },
    watched(now) {
      if (now === watched)
        return
      watched = now
      sayWatched?.()
    },
    close() {
      if (closed)
        return
      closed = true
      close()
    },
  }
}

/** A user stream on a `stream` channel; bytes sent before it opens wait for it. */
function openDirect(
  peer: DirectPeer,
  route: DirectRoute,
  name: string,
  handlers: { data(bytes: Uint8Array): void },
  end: (reason: string) => void,
  refused: (unsent: StreamBytes[]) => void,
): UserStream {
  let closed = false
  const queued: StreamBytes[] = []
  let send: ((bytes: StreamBytes) => void) | null = null
  let watched = true
  let sayWatched: (() => void) | null = null
  const opening = new AbortController()
  let close = () => opening.abort()
  void (async () => {
    let channel: OperationChannel<Opened> | undefined
    try {
      channel = await openOn(peer, route, { ...route.scope, op: 'stream', stream: name }, openedSchema, true, opening.signal)
      close = () => channel?.close()
      if (closed) {
        channel.close()
        return
      }
      await channel.answer()
    } catch (error) {
      if (error instanceof ChannelRefused && !closed) {
        refused(queued.splice(0))
        return
      }
      if (!closed && error instanceof ChannelFailed)
        route.device.failed(peer)
      end('direct_failed')
      return
    }
    const open = channel
    send = (bytes) => void open.sendBytes(bytes).catch(() => {})
    // A channel that fails ends the stream, which its reads below see.
    sayWatched = () => void open.sendText(JSON.stringify({ watched } satisfies StreamWatched)).catch(() => {})
    if (!watched)
      sayWatched()
    for (const bytes of queued.splice(0))
      send(bytes)
    try {
      for (;;) {
        const message = await open.next()
        if (message === null) {
          end('completed')
          return
        }
        if (message.kind === 'bytes')
          handlers.data(message.bytes)
      }
    } catch {
      if (!closed)
        route.device.failed(peer)
      end('direct_failed')
    }
  })()
  return {
    send(bytes) {
      if (send)
        send(bytes)
      else
        queued.push(bytes)
    },
    watched(now) {
      if (now === watched)
        return
      watched = now
      sayWatched?.()
    },
    close() {
      closed = true
      close()
    },
  }
}

/**
 * A conversation's file watch over either path: a `watch` channel while the
 * choice is `direct` as it opens, which carries the relay's messages, and
 * the relay's lane otherwise or when the runner refuses it. The watch
 * moves when the choice changes, even if it started on the relay.
 */
export function directWatchLink(routeOf: RouteOf<FolderRoute>, relay: OpenWatchLink, move: () => void): OpenWatchLink {
  return (handlers) => {
    const stop = routeOf()?.device.onChange(move)
    const link = watchOnPath(routeOf, relay, handlers)
    return {
      send: link.send,
      close() {
        stop?.()
        link.close()
      },
    }
  }
}

function watchOnPath(routeOf: RouteOf<FolderRoute>, relay: OpenWatchLink, handlers: Parameters<OpenWatchLink>[0]): WatchLink {
  const route = routeOf()
  const peer = route?.device.current()
  if (!route || !peer)
    return relay(handlers)
  let closed = false
  let link: WatchLink | null = null
  const queued: Parameters<WatchLink['send']>[0][] = []
  const opening = new AbortController()
  void (async () => {
    try {
      const channel = await openOn(peer, route, { ...route.scope, op: 'watch', ...(!route.primary && { outside: true }) }, openedSchema, true, opening.signal)
      link = {
        // A message lost with a failing channel is sent again on the next connection.
        send: (request) => void channel.sendText(watchText(request)).catch(() => {}),
        close: () => channel.close(),
      }
      if (closed) {
        link.close()
        return
      }
      await channel.answer()
      handlers.opened(true)
      for (const request of queued.splice(0))
        link.send(request)
      const receive = watchReceiver(handlers, () => {
        closed = true
        channel.close()
      })
      for (;;) {
        const message = await channel.next()
        if (message === null || closed)
          break
        if (message.kind === 'text')
          receive(message.text)
      }
    } catch (error) {
      if (error instanceof ChannelRefused && !closed) {
        // The runner refused the watch: the relay serves it.
        link = relay(handlers)
        return
      }
      if (!closed && error instanceof ChannelFailed)
        route.device.failed(peer)
    }
    if (!closed)
      handlers.closed()
  })()
  return {
    send(request) {
      if (link)
        link.send(request)
      else
        queued.push(request)
    },
    close() {
      closed = true
      opening.abort()
      link?.close()
    },
  }
}
