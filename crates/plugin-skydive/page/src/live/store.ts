/**
 * The `skydive` page's store (`packages/web-ui/src/plugins/stores.ts`): each
 * task's window on the page (`./session.ts`), kept while the plugin is on. One
 * no tab shows is kept with its stream and its last picture, and past the
 * limit the least recently shown is released.
 */
import { effectScope, onScopeDispose } from 'vue'
import { KeptSessions, definePluginStore, type KeptSession, type PluginStore } from '@jush-agent/plugin-sdk'
import { skydiveApi } from '../tasks'
import { TaskSession, type TaskSessionSupport } from './session'

export interface KeptTask extends KeptSession {
  readonly task: TaskSession
}

export type TaskStore = PluginStore<KeptSessions<KeptTask>>

/** The store's key of `conversation`'s `task` on `device`, its primary device's for null. */
export function taskKey(conversation: string, device: string | null, task: string): string {
  return `${conversation}\n${device ?? ''}\n${task}`
}

export function taskStore(support: TaskSessionSupport): TaskStore {
  return definePluginStore('tasks', (page) => {
    const tasks = new KeptSessions<KeptTask>((key) => {
      const [conversation = '', device = '', id = ''] = key.split('\n')
      // Its own scope, which ends when the store releases it rather than with whatever made it.
      const scope = effectScope(true)
      const api = skydiveApi(page.plugin.conversation(conversation, device === '' ? null : device))
      const task = scope.run(() => new TaskSession(id, api, page.errors, support))!
      return {
        task,
        // Whether the stream is looked at follows its views.
        watched: () => {},
        dispose: () => {
          task.close()
          scope.stop()
        },
      }
    })
    // The store ends as its plugin is turned off.
    onScopeDispose(() => tasks.dispose())
    return tasks
  })
}
