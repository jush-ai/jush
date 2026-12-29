import {
  type FileBrowserDevice,
  type FileBrowserPlaceGroup,
  type FileBrowserSource,
} from '@jush-ai/web-ui/files/types'
import { folderRoute } from '../direct'
import { directFolderReads, directWatchLink } from '../direct/operations'
import { fileSource } from '../api/files'
import { deviceWatch } from '../conversation/file-watch'
import { followDevice } from '../conversation/files'
import type { Device, Project } from '../state/types'
import { t } from './locales/text'

/**
 * A device's folders for its folder dialog, through device access: the
 * dialog shows sizes and times, so each listing it keeps follows them on
 * the device's watch (`packages/web-ui/src/files/file-cache.ts`).
 */
export function fileSourceFor(device: Device | null): FileBrowserSource {
  const base = device ? `/devices/${encodeURIComponent(device.id)}/fs` : null
  const route = () => device && folderRoute(device.id)
  return fileSource({
    directory: base,
    ...(base ? { drives: `${base}/drives` } : {}),
  }, device, {
    details: true,
    through: (reads) => directFolderReads(route, reads),
    watch: (files) => device ? deviceWatch(device.id, files, followDevice, (relay, move) => directWatchLink(route, relay, move)) : null,
  })
}

export function placesFor(
  device: Device | null,
  projects: Project[],
): FileBrowserPlaceGroup[] {
  const places = projects
    .filter((project) => project.deviceId === device?.id)
    .map((project) => ({
      path: project.path,
      label: project.name,
    }))
  const groups: FileBrowserPlaceGroup[] = []
  const quickAccess = [
    ...(device?.home ? [{ path: device.home, label: t('places.home') }] : []),
    ...(device?.platform === 'windows' ? [{ path: null }] : []),
  ]
  if (quickAccess.length) {
    groups.push({ label: t('places.quickAccess'), places: quickAccess })
  }
  if (places.length) {
    groups.push({ label: t('places.projects'), places })
  }
  return groups
}

export function browserDevices(devices: Device[]): FileBrowserDevice[] {
  return devices.map((device) => ({
    id: device.id,
    label: device.name,
    state: device.state,
    mark: device.mark,
  }))
}
