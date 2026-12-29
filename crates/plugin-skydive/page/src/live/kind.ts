import { defineComponent, h, onBeforeUnmount, type PropType } from 'vue'
import { z } from 'zod'
import { SquareMousePointer } from '@lucide/vue'
import { ICON_PX, usePage, type TabKind, type WindowKind } from '@jush-agent/plugin-sdk'
import TaskTabContent from './TaskTabContent.vue'
import { taskKey, type TaskStore } from './store'
import { t } from '../locales/text'

/** What a `skydive` tab keeps, which the plugin writes as the task's window opens: the task, and what its screen is called, such as Browser t1. */
export const taskTabDataSchema = z.looseObject({
  task: z.string(),
  surface: z.string(),
})
export type TaskTabData = z.infer<typeof taskTabDataSchema>

const TaskTabMark = defineComponent({
  props: { data: { type: Object as PropType<TaskTabData>, required: true } },
  setup: () => () => h(SquareMousePointer, { size: ICON_PX.markIn28, class: 'text-fg-subtle' }),
})

/** Skydive's window, a tab for each task the agent handed over; each device's tasks are a window of their own. */
const skydiveWindow: WindowKind = { id: 'skydive', name: () => t('window.name'), icon: SquareMousePointer, perDevice: true }

/**
 * The `skydive` tab kind over `store`. The plugin adds a tab as a task's
 * connection starts, so the kind has no New entry; closing it stops the task.
 */
export function taskKind(store: TaskStore): TabKind<TaskTabData> {
  const content = defineComponent({
    props: {
      conversation: { type: String, required: true },
      device: { type: String, default: null },
      tabId: { type: String, required: true },
      data: { type: Object as PropType<TaskTabData>, required: true },
      shown: { type: Boolean, required: true },
    },
    setup(props) {
      const watched = usePage().store(store).watch(taskKey(props.conversation, props.device, props.data.task))
      onBeforeUnmount(() => watched.end())
      return () => h(TaskTabContent, { id: props.data.task, session: watched.session.task, shown: props.shown })
    },
  })
  return {
    kind: 'skydive',
    schema: taskTabDataSchema,
    window: skydiveWindow,
    title: (data) => data.surface,
    mark: TaskTabMark,
    content,
  }
}
