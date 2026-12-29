// The `skydive` plugin's page (`packages/plugin-sdk/src/index.ts`): its
// `skydive` tab kind, one tab for each window of a task the agent handed to
// Skydive, and its store of the tasks' streams.
//
// The window shows the picture Skydive gets, where Skydive last acted, and
// what was written, and sends Skydive messages. It takes no input on the
// picture: the screen has a window of its own, the browser's or the
// simulator's.
import { definePage } from '@jush-agent/plugin-sdk'
import { PLUGIN } from './generated/plugin'
import { taskKind } from './live/kind'
import type { TaskSessionSupport } from './live/session'
import { taskStore } from './live/store'

export * from './generated/plugin'
export { SkydiveError } from './tasks'
export { taskTabDataSchema, type TaskTabData } from './live/kind'

/** The page, whose streams take `support`: the pictures' support, the document's own unless the gallery gives it. */
export function skydivePage(support: TaskSessionSupport = {}) {
  return definePage({
    plugin: PLUGIN,
    kinds: [taskKind(taskStore(support))],
  })
}

/** The page the registry imports (`crates/xtask/src/contracts/registry.rs`). */
export default skydivePage()
