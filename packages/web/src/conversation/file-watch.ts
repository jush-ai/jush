/**
 * The file watches of the page:
 *
 * - A conversation's, its `file_watch` lane or its direct channel's `watch`,
 *   which also carries an attached device's subscriptions under their `device`.
 * - A device's folder dialog's, its `device_watch` lane or direct watch.
 *
 * Each carries the subscriptions of what the page keeps of one device's files
 * (`WatchChannel`). This module opens their connections and reads what they
 * bring against its schema.
 */
import type { OpenWatchLink } from '@jush-ai/web-ui/files/watch-channel'
import { schemaRefusal } from '@jush-ai/protocol'
import type { DeviceFiles } from '@jush-ai/web-ui/files/file-cache'
import { WatchChannel, type WatchLink, type WatchLinkHandlers, type WatchRequest } from '@jush-ai/web-ui/files/watch-channel'
import { reportError } from '@jush-ai/web-ui/infra/errors'
import { t } from './locales/text'
import { openLane, type LaneTarget } from '@jush-ai/web-ui/transport/page-connection'
import {
  fileWatchMessageSchema,
  type ConversationWatchRequest,
  type FileWatchRequest,
} from '../api/generated/web-api'

/**
 * Follows the device `deviceId`'s state for the page's lifetime: calls
 * `cameOnline` each time the device comes online, and answers what tells
 * whether it is online now.
 */
export type FollowDevice = (deviceId: string, cameOnline: () => void) => () => boolean

/**
 * Reads each message of a watch against its schema and hands it on; one
 * that does not read is for a developer, and ends the connection, which
 * opens again after its wait.
 */
export function watchReceiver(handlers: WatchLinkHandlers, close: () => void): (data: unknown) => void {
  let ended = false
  return (data) => {
    if (ended)
      return
    let value: unknown
    try {
      value = typeof data === 'string' ? JSON.parse(data) : null
    } catch {
      value = null
    }
    const parsed = fileWatchMessageSchema.safeParse(value)
    if (!parsed.success) {
      reportError(t('failures.readFileWatch'), schemaRefusal(parsed.error), { site: 'failures.readFileWatch' })
      ended = true
      close()
      handlers.closed()
      return
    }
    handlers.message(parsed.data)
  }
}

/** A message of the page's as its watch carries it, checked against the protocol's type. */
export function watchText(request: FileWatchRequest | ConversationWatchRequest): string {
  return JSON.stringify(request)
}

/** A watch's message with each subscription on the attached device `device`. */
function onDevice(request: WatchRequest, device: string): ConversationWatchRequest {
  return request.type === 'subscribe'
    ? { type: 'subscribe', subscriptions: request.subscriptions.map((subscription) => ({ ...subscription, device })) }
    : request
}

/**
 * A watch on the relay, a lane of the page connection that carries what
 * `target` names; with `device`, each subscription is on that attached device.
 */
function laneWatchLink(target: LaneTarget, handlers: WatchLinkHandlers, device?: string): WatchLink {
  const lane = openLane(target, 'file watch')
  const receive = watchReceiver(handlers, () => lane.close(1000))
  lane.addEventListener('open', () => handlers.opened(false))
  lane.addEventListener('message', (event) => receive(event.data))
  lane.addEventListener('close', () => handlers.closed())
  return {
    send: (request) => lane.send(watchText(device === undefined ? request : onDevice(request, device))),
    close: () => lane.close(1000),
  }
}

/** Name even the primary device, so a delayed subscription cannot land on a different one after a move. */
export function relayWatchLink(conversation: string, device: string, handlers: WatchLinkHandlers): WatchLink {
  return laneWatchLink({ kind: 'file_watch', conversation }, handlers, device)
}

/** Each device's folder dialog watch, for the page's lifetime. */
const deviceWatches = new Map<string, WatchChannel>()

/**
 * A device's folder dialog's watch, its `device_watch` lane, through device
 * access, which carries the subscriptions of what the
 * dialog keeps of the device's files.
 *
 * It opens only while the device is online, as `followDevice` holds it, and at
 * once when the device comes online; the first call's `followDevice` follows
 * the device for the page's lifetime.
 */
export function deviceWatch(
  deviceId: string, files: DeviceFiles, followDevice: FollowDevice,
  through: (relay: OpenWatchLink, move: () => void) => OpenWatchLink,
): WatchChannel {
  let channel = deviceWatches.get(deviceId)
  if (!channel) {
    let online: (() => boolean) | null = null
    const opened: WatchChannel = new WatchChannel(
      files,
      through((handlers) => laneWatchLink({ kind: 'device_watch', device: deviceId }, handlers), () => opened.move()),
      undefined,
      () => (online ??= followDevice(deviceId, () => opened.online()))(),
    )
    channel = opened
    deviceWatches.set(deviceId, channel)
  }
  return channel
}
