import { PLUGIN, devicesStateSchema } from '@jush-agent/plugin-devices'
import { usePluginStates } from '../plugins/states'
import { deviceLabel, targetKindOf } from '../state/devices'
import { useProduct } from '../state/product'

/** A device a conversation has beside its own. */
export interface AttachedDevice {
  deviceId: string
  /** What pages call it now. */
  name: string
  /** The directory its commands start in; null for its home. */
  directory: string | null
}

/**
 * The devices attached to the conversation `conversation`, first attached
 * first: the devices plugin's state of it, which comes with its metadata. A
 * device the user removed since is none of them, and a program's page has
 * none.
 */
export function attachedDevices(conversation: string): AttachedDevice[] {
  const state = devicesStateSchema.safeParse(usePluginStates().held(PLUGIN, conversation)).data
  const devices = useProduct().snapshot?.devices ?? []
  return (state?.attached ?? []).flatMap(({ deviceId, directory }) => {
    const device = devices.find((candidate) => candidate.id === deviceId)
    return device ? [{ deviceId, name: deviceLabel(targetKindOf(device), device), directory: directory ?? null }] : []
  })
}
