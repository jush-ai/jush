// The `device-file` kind of the file-browser plugin's page: a file of another
// device the conversation reaches, as a `device:<id>/path` link in a reply
// names it, in a tab of the Files window beside the File view, which shows
// the conversation's own device.
import { defineComponent, h, type PropType } from 'vue'
import { z } from 'zod'
import { FileIcon, ICON_PX, baseName, type IntentPayloads, type TabKind } from '@jush-agent/plugin-sdk'
import DeviceFileTab from './DeviceFileTab.vue'
import { filesWindow } from './data'

/** The file a tab shows: the device's id, its absolute path there, and the line it was opened at. */
export const deviceFileDataSchema = z.object({
  device: z.string(),
  path: z.string(),
  line: z.number().int().positive().optional(),
  /**
   * A link to the line shown asked for it again: the view brings the line
   * into view and marks it, once, and drops it, as the File view does.
   */
  reveal: z.literal(true).optional(),
})
export type DeviceFileData = z.infer<typeof deviceFileDataSchema>

/** The tab's data for the `deviceFile` intent, from the data of the tab that shows the file, where one does. */
export function openDeviceFile(payload: IntentPayloads['deviceFile'], current: DeviceFileData | null): DeviceFileData {
  const data = { device: payload.device, path: payload.path, ...(payload.line === undefined ? {} : { line: payload.line }) }
  const again = payload.line !== undefined && current?.device === payload.device && current.path === payload.path && current.line === payload.line
  return again ? { ...data, reveal: true } : data
}

/** The tab's data once its view showed its line again. */
export function deviceLineRevealed(data: DeviceFileData): DeviceFileData {
  const { reveal: _shown, ...rest } = data
  return rest
}

/** The file's own icon. */
const DeviceFileMark = defineComponent({
  props: { data: { type: Object as PropType<DeviceFileData>, required: true } },
  setup: (props) => () => h(FileIcon, { name: props.data.path, isDirectory: false, size: ICON_PX.markIn28 }),
})

/**
 * The `device-file` kind: each file of another device gets a tab of its own,
 * named by the file and tagged with its device, as a browser opens a
 * document in a tab; a second link to it selects its tab again, at the line
 * the link names.
 */
export const deviceFileKind: TabKind<DeviceFileData> = {
  kind: 'device-file',
  schema: deviceFileDataSchema,
  window: filesWindow,
  title: (data) => baseName(data.path),
  key: (data) => `${data.device}\n${data.path}`,
  deviceOf: (data) => data.device,
  mark: DeviceFileMark,
  content: DeviceFileTab,
  intents: {
    deviceFile: (payload, current) => openDeviceFile(payload, current ?? null),
  },
}
