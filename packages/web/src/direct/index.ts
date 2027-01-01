/**
 * The page's direct channels (`crates/runner-direct/src/lib.rs`), one per
 * paired device it uses: the device's signaling lane and the choice of path
 * to it, while its runner is connected. A conversation reaches the same
 * devices in the same directories as its windows and attachment picker.
 *
 * The page keeps one choice per device, `relay` or `direct`, from the device's
 * route:
 *
 * - Automatic makes a peer and chooses `direct` while it is connected and its
 *   last measurement found it no worse than the relay. A connected peer is not
 *   always the better path: across networks the pair may run over a congested
 *   or lossy link.
 * - Prefer P2P is for a user who knows the direct path suits them.
 * - Relay Only is for one whose network or policy makes the attempts unwelcome;
 *   it makes no peer.
 *
 * A private picture on the selected direct path can also use the browser's
 * TCP transport (`local.ts`). The peer issues a grant for one checked window;
 * only the page holds it. The worker owns the offset on every transport.
 * A raw read and a Files upload can change paths at a checked offset.
 * A stream or watch reopens when the choice changes. Other operations
 * choose as they start.
 *
 * - A channel that closed before it opened while its peer stays connected says
 *   nothing about the path and is tried once more.
 * - A channel failure sets the choice to `relay`. A lost answer is not a
 *   refusal: never repeat a write that might already have taken effect.
 *
 * While the choice is `relay`, the page makes a new peer:
 *
 * - when the browser's local network permission changes;
 * - when it comes back online;
 * - when the device's runner connects again;
 * - when its signaling lane reconnects;
 * - otherwise after 1, 2, 5 and then every 10 minutes, one attempt at a time.
 *
 * The runners keep the same schedule in Rust
 * (`crates/runner-protocol/src/forward.rs`): the two cannot share code, so both
 * follow its numbers. The relay never closes because the direct channel opened.
 *
 * A page measures the two paths only when the user asks or the path it uses to
 * the device changes, or on reuse of a rejected path after a wait, so an idle page
 * sends nothing; the device's page shows the last measurement this browser
 * made, with when. Latency and loss decide the route; throughput is not
 * measured, since a speed test would move megabytes through the user's server
 * to show a figure nothing acts on.
 */
import { effectScope, reactive, ref, watch } from 'vue'
import { z } from 'zod'
import { defaultWindow } from '@vueuse/core'
import { logStorageFailed, pageLog } from '@jush-ai/web-ui/infra/log'
import { browserOnline } from '@jush-ai/web-ui/transport/liveness'
import { useConversations } from '../conversation/store'
import { useProduct } from '../state/product'
import { executionFor, sessionDevices } from '../targets/execution'
import { DEVICE_PATHS, statusPath, type DevicePath, type PathStatus, type DeviceRoute, type DirectStatus } from '@jush-ai/web-ui/devices/direct'
import { DeviceDirect, directState, type DirectState, type Permission } from './device'
import { DeviceLive } from './live'
import { watchLocalPermission } from './local'
import { DeviceMeter, meterState, pageClock, type MeterState } from './meter'
import { connectPeer } from './peer'
import { DeviceSignaling, isBusy } from './signaling'
import { holds, holdsAny } from '../state/account-owner'
import { useSession } from '../auth/session'

/** A device in use, with its signaling lane, its peer for live views and the measuring of its paths. */
interface UsedDevice {
  direct: DeviceDirect
  live: DeviceLive
  signaling: DeviceSignaling
  meter: DeviceMeter
}

/** The devices in use, by id. */
const used = new Map<string, UsedDevice>()
/** What the views show of each device's path, by id, kept while the page lives. */
const states = reactive(new Map<string, DirectState>())
/** What the views show of each device's measured paths, by id. */
const meters = reactive(new Map<string, MeterState>())
/** The browser's local network permission, where it reports one. */
const permission = ref<Permission | null>(null)

/** A folder picker does not borrow a conversation, even if it shares a peer. */
export interface FolderRoute {
  deviceId: string
  device: DeviceDirect
  primary: boolean
  scope: { conversation: string; cwd: string } | { conversation?: never; cwd?: never }
  current(): boolean
}

/** A conversation also has a working directory and a live peer. */
export interface DirectRoute extends FolderRoute {
  /** The device's peer for live views, used while the device's choice is `direct`. */
  live: DeviceLive
  scope: { conversation: string; cwd: string }
  /** Reactive, without opening a peer on the new device when a conversation moves. */
  current(): boolean
}

/** A named device never stands for another after a move. Looking up a binding starts no connection. */
export function bindingOn(conversation: string, deviceId: string | null) {
  const summary = useConversations().items.find((item) => item.id === conversation)
  if (!summary || summary.archived)
    return null
  // A role change can reach the sidebar before the new list of children.
  if ((summary.metadata.shown.value?.role.revision ?? -1) < summary.roleRevision)
    return null
  const bound = sessionDevices(summary).find((item) => deviceId === null ? item.primary : item.id === deviceId)
  if (!bound)
    return null
  const device = useProduct().snapshot?.devices?.find((candidate) => candidate.id === bound.id)
  if (!device)
    return null
  const key = JSON.stringify([summary.lifetime, bound.id, bound.primary, bound.cwd, bound.loan])
  return { device, cwd: bound.cwd, primary: bound.primary, key }
}

/** Sign-out in another tab can precede the close of this page's channels. */
export function directOwner(): string | null {
  const session = useSession()
  const id = session.user?.id
  return id && !session.leaving && holds(id) ? id : null
}

function onlinePair(deviceId: string) {
  const device = useProduct().snapshot?.devices?.find((candidate) => candidate.id === deviceId)
  return device?.kind === 'user' && device.state === 'online'
}

export function folderRoute(deviceId: string): FolderRoute | null {
  const owner = directOwner()
  if (!owner || !onlinePair(deviceId))
    return null
  const { direct } = use(deviceId)
  return {
    deviceId, device: direct, primary: false, scope: {},
    current: () => directOwner() === owner && onlinePair(deviceId),
  }
}

/** A route keeps track of the choice even on Relay Only, so an open stream can follow a later change. */
export function directRouteOn(conversation: string, deviceId: string | null): DirectRoute | null {
  const store = useConversations()
  const owner = directOwner()
  if (!owner || !store.currentBindings(conversation))
    return null
  const binding = bindingOn(conversation, deviceId)
  if (!binding?.cwd || binding.device.kind !== 'user' || binding.device.state !== 'online')
    return null
  const { device, cwd } = binding
  const { direct, live } = use(device.id)
  return {
    deviceId: device.id, device: direct, live, primary: binding.primary, scope: { conversation, cwd },
    current() {
      if (directOwner() !== owner || !store.currentBindings(conversation))
        return false
      const now = bindingOn(conversation, deviceId)
      return now?.key === binding.key && now.device.state === 'online'
    },
  }
}

/**
 * Starts the use of paired device `deviceId` while its runner is
 * connected, so that Settings → Devices says how this page reaches it even
 * before a conversation used it.
 */
export function watchDirect(deviceId: string): void {
  if (onlinePair(deviceId))
    use(deviceId)
}

/** What Settings → Devices shows of the path to paired device `deviceId` (`packages/web-ui/src/devices/direct.ts`). */
export function directStatus(deviceId: string): DirectStatus {
  const product = useProduct()
  const device = product.snapshot?.devices?.find((candidate) => candidate.id === deviceId)
  const state = states.get(deviceId) ?? directState()
  const measured = meters.get(deviceId) ?? keptMeasurement(deviceId)
  return {
    route: device?.route ?? 'automatic',
    crossing: (product.snapshot?.stunUrls?.length ?? 0) > 0,
    permission: permission.value,
    ...pathStatus(state),
    trying: state.trying,
    nextAt: state.nextAt === null ? null : new Date(state.nextAt).toISOString(),
    figures: measured.figures,
    measuredAt: measured.measuredAt,
    measuring: measured.measuring,
  }
}

/** Where this browser keeps the last measurement of paired device `deviceId`'s paths. */
const measuredKey = (deviceId: string) => `jush.deviceMeasured.${deviceId}`
const pathFiguresSchema = z.object({ latencyMs: z.number(), loss: z.number().nullable() })
const keptMeasurementSchema = z.object({
  figures: z.object({ direct: pathFiguresSchema.nullable(), relay: pathFiguresSchema.nullable() }),
  measuredAt: z.iso.datetime(),
})

/**
 * The last measurement of paired device `deviceId`'s paths this browser
 * made, in this page or an earlier one; none before the first.
 */
function keptMeasurement(deviceId: string): MeterState {
  try {
    const kept = localStorage.getItem(measuredKey(deviceId))
    return kept === null ? meterState() : { ...keptMeasurementSchema.parse(JSON.parse(kept)), measuring: false }
  } catch (error) {
    // The browser's storage is optional, and an entry that is not a
    // measurement is shown as none rather than repaired.
    logStorageFailed('measurement', 'read', error, { device_id: deviceId })
    return meterState()
  }
}

/** Keeps device `deviceId`'s last measurement for this browser's next pages. */
function keepMeasurement(deviceId: string, measured: MeterState): void {
  // The browser that holds no account's data keeps none of its devices'.
  if (!holdsAny()) {
    return
  }
  try {
    localStorage.setItem(measuredKey(deviceId), JSON.stringify({ figures: measured.figures, measuredAt: measured.measuredAt }))
  } catch (error) {
    // Private browsing and storage quotas only cost the figures next time.
    logStorageFailed('measurement', 'write', error, { device_id: deviceId })
  }
}

/**
 * The path this page uses for paired device `deviceId`, as the device menu
 * names it (`DEVICE_PATH_LABEL`): "LAN". The last path found stays while
 * the page lives; none for a device this page never used, whose menu row
 * shows the one this browser found last time (`lastDirectPath`).
 */
export function directPath(deviceId: string): DevicePath | null {
  const state = states.get(deviceId)
  return state ? statusPath(pathStatus(state)) : null
}

/** What of a device's state decides the path the page uses. */
function pathStatus(state: DirectState): PathStatus {
  return { peer: state.peer, chosen: state.choice === 'direct', attempt: state.attempt }
}

/** Why a device's path is what it is, for the log: what of its state decided it. */
function pathCause(state: DirectState): string {
  if (state.blocked)
    return 'blocked'
  if (!state.peer)
    return state.trying ? 'peer_lost_trying' : 'peer_lost'
  return state.choice === 'direct' ? 'peer_chosen' : 'relay_chosen'
}

/** Where this browser keeps the path it found to paired device `deviceId`. */
const lastPathKey = (deviceId: string) => `jush.devicePath.${deviceId}`
const lastPathSchema = z.enum(DEVICE_PATHS)

/**
 * The path this browser found to paired device `deviceId` last time, in
 * this page or an earlier one, which the device menu shows fainter until the
 * page finds a current one; none for a device it never reached.
 */
export function lastDirectPath(deviceId: string): DevicePath | null {
  try {
    const kept = localStorage.getItem(lastPathKey(deviceId))
    return kept === null ? null : lastPathSchema.parse(kept)
  } catch (error) {
    // The browser's storage is optional, and an entry that is not a path
    // is shown as none rather than repaired.
    logStorageFailed('path', 'read', error, { device_id: deviceId })
    return null
  }
}

/** Keeps `path` as the one this browser found to device `deviceId` last. */
function keepLastPath(deviceId: string, path: DevicePath): void {
  if (!holdsAny()) {
    return
  }
  try {
    localStorage.setItem(lastPathKey(deviceId), path)
  } catch (error) {
    // Private browsing and storage quotas only cost the faint path next time.
    logStorageFailed('path', 'write', error, { device_id: deviceId })
  }
}

/**
 * Measures paired device `deviceId`'s paths once, starting its use while
 * its runner is connected, as Measure asks
 * (`packages/web/src/direct/measure.ts`). A measurement that runs is
 * joined.
 */
export function measureDirect(deviceId: string): void {
  watchDirect(deviceId)
  void used.get(deviceId)?.meter.measure()
}

/** Makes a new attempt to device `deviceId` at once, as Try Again asks. */
export function tryDirect(deviceId: string): void {
  used.get(deviceId)?.direct.tryNow()
}

/** The device's choice and signaling, started on its first use while its runner is connected. */
function use(deviceId: string): UsedDevice {
  const known = used.get(deviceId)
  if (known)
    return known
  const product = useProduct()
  const state = states.get(deviceId) ?? reactive(directState())
  states.set(deviceId, state)
  // The first open of the lane starts the first attempt, and each open
  // after one closed is a reason to try again; a peer the backend closed is
  // made again at once; a lane that dropped took the peers with it, so the
  // page uses the relay until a new channel is made. A live peer the
  // backend closed is made again by the next live view.
  const signaling = new DeviceSignaling(
    deviceId,
    () => direct.tryNow(),
    (peer) => (peer === 'files' ? direct.reintroduce() : live.lost()),
    () => {
      live.lost()
      direct.failed()
    },
  )
  const after = (ms: number, run: () => void) => {
    const timer = setTimeout(run, ms)
    return () => clearTimeout(timer)
  }
  const direct = new DeviceDirect(
    {
      ready: () => signaling.open,
      connect: (signal) =>
        connectPeer({
          signaling: signaling.peer('files'),
          stunUrls: product.snapshot?.stunUrls ?? [],
          permission: () => permission.value,
          busy: isBusy,
          signal,
        }),
      after,
      // Automatic decides from a measurement of the new peer's path.
      measure: () => void meter.measure(),
    },
    state,
  )
  const live = new DeviceLive({
    connect: (signal) =>
      connectPeer({
        signaling: signaling.peer('live'),
        stunUrls: product.snapshot?.stunUrls ?? [],
        permission: () => permission.value,
        busy: isBusy,
        live: true,
        signal,
      }),
    closed: () => signaling.close('live'),
    after,
  })
  // The live peer serves only while the choice is `direct`.
  direct.onChange((choice) => {
    if (choice !== 'direct')
      live.close()
  })
  const route = (): DeviceRoute => product.snapshot?.devices?.find((device) => device.id === deviceId)?.route ?? 'automatic'
  const measured = meters.get(deviceId) ?? reactive(keptMeasurement(deviceId))
  meters.set(deviceId, measured)
  const meter = new DeviceMeter(direct, signaling, measured, pageClock, (state) => keepMeasurement(deviceId, state))
  direct.setPermission(permission.value)
  direct.setRoute(route())
  const device = { direct, live, signaling, meter }
  used.set(deviceId, device)
  return device
}

/** Ends the use of a device whose runner went or that was revoked: its peer closes with its lane. */
function release(deviceId: string): void {
  const device = used.get(deviceId)
  if (!device)
    return
  used.delete(deviceId)
  device.meter.close()
  device.live.close()
  device.direct.stop()
  device.signaling.stop()
}

let following = false

/**
 * Follows, for the page's lifetime, from its start, what makes the page use
 * a device, try again or let it go: the conversation it shows, whose
 * device's peer is made as it shows, before any operation needs it
 * (`crates/runner-direct/src/lib.rs`); a runner leaving or
 * connecting again; the page coming back online; and the browser's local
 * network permission.
 */
export function followDirect(): void {
  if (following)
    return
  following = true
  const product = useProduct()
  effectScope(true).run(() => {
    // A runner that left ends the device's use; its next use, once the
    // runner connected again, starts anew and tries at once.
    watch(
      () => (product.snapshot?.devices ?? []).filter((device) => device.state === 'online').map((device) => device.id),
      (online) => {
        for (const deviceId of [...used.keys()]) {
          if (!online.includes(deviceId))
            release(deviceId)
        }
      },
    )
    // The device's route, which every page of the user's follows.
    watch(
      () => (product.snapshot?.devices ?? []).map((device) => [device.id, device.route] as const),
      (devices) => {
        for (const [deviceId, route] of devices)
          used.get(deviceId)?.direct.setRoute(route)
      },
    )
    // The conversation the page shows makes its device's peer before its
    // first operation needs it.
    const conversations = useConversations()
    watch(
      () => {
        const summary = conversations.items.find((item) => item.id === product.activeConversationId)
        const execution = summary ? executionFor(summary) : null
        return !summary?.archived && execution?.kind === 'device' && execution.state === 'online' ? execution.deviceId : null
      },
      (deviceId) => {
        if (deviceId)
          watchDirect(deviceId)
      },
      { immediate: true },
    )
    // The path the page uses to a device changed, as its peer went or the
    // choice left it: the figures shown are measured again. A peer that
    // connects is measured as it connects, for Automatic to decide.
    watch(
      () => [...states].map(([deviceId, state]) => [deviceId, statusPath(pathStatus(state))] as const),
      (paths, before) => {
        for (const [deviceId, path] of paths) {
          const previous = before.find(([id]) => id === deviceId)?.[1]
          if (previous !== undefined && previous !== path) {
            const state = states.get(deviceId)
            pageLog.info('direct_path.changed', { device_id: deviceId, from: previous, to: path, cause: state ? pathCause(state) : 'released' })
            void used.get(deviceId)?.meter.measure()
          }
        }
      },
    )
    // Each path the page finds to a device is kept as the one found last;
    // one taken while an attempt is still being made is not found yet.
    watch(
      () => [...states].filter(([, state]) => !state.trying).map(([deviceId]) => [deviceId, directPath(deviceId)] as const),
      (found) => {
        for (const [deviceId, path] of found) {
          if (path && path !== lastDirectPath(deviceId))
            keepLastPath(deviceId, path)
        }
      },
      { immediate: true },
    )
    // Back online after an offline that held, as the page counts it.
    watch(browserOnline, (online) => {
      if (!online)
        return
      for (const device of used.values())
        device.direct.tryNow()
    })
  })
  void followPermission()
}

/** A browser with separate permissions can refuse a local fetch while
 * continuing to allow WebRTC. Only a legacy combined permission gates the
 * peer. A newly allowed network is still a reason to try again. */
async function followPermission(): Promise<void> {
  const permissions = defaultWindow?.navigator.permissions
  if (!permissions)
    return
  if (await watchLocalPermission(permissions, () => {
    for (const device of used.values())
      device.direct.tryNow()
  }))
    return
  try {
    const status = await permissions.query({ name: 'local-network-access' } as unknown as PermissionDescriptor)
    const take = () => {
      permission.value = status.state
      for (const device of used.values())
        device.direct.setPermission(status.state)
    }
    take()
    status.addEventListener('change', take)
  } catch {
    // This browser doesn't expose a local network permission.
  }
}
