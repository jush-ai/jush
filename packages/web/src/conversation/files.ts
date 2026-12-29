import { computed, effectScope, onScopeDispose, shallowRef, watch } from 'vue'
import { baseName } from '@jush-ai/utils'
import { errorFields } from '@jush-ai/web-ui/infra/errors'
import { pageLog } from '@jush-ai/web-ui/infra/log'
import { changedPlaces, namedRepositories, type ChangedPlaces, type FoundRepositories } from '@jush-ai/web-ui/files/repositories'
import { useOnScreen } from '@jush-ai/web-ui/files/on-screen'
import { emptyChangeSet, type ChangeSetSource } from '@jush-ai/web-ui/files/changes'
import { findRequest } from '@jush-ai/web-ui/files/request-changes'
import { keptChangeSet, keptHistory } from '@jush-ai/web-ui/files/kept-source'
import type { CommitHistorySource } from '@jush-ai/web-ui/files/history'
import type { ConversationFileService } from '@jush-ai/web-ui/plugins/page'
import type { FileBrowserSource } from '@jush-ai/web-ui/files/types'
import { t as shared } from '@jush-ai/web-ui/locales/text'
import { conversationFileRoutes, deviceFileBase, fileSource, deviceFiles } from '../api/files'
import { useResources } from '../state/resources'
import { executionFor } from '../targets/execution'
import { WatchChannel } from '@jush-ai/web-ui/files/watch-channel'
import { historyReads, readEditCopies, readRepositories, workingTreeReads } from './changes'
import { relayWatchLink, type FollowDevice } from './file-watch'
import { bindingOn, directRouteOn } from '../direct'
import { directFileReads, directWatchLink } from '../direct/operations'
import { agentDirectories } from '@jush-ai/web-ui/agent/working-directory'
import { useConversations } from './store'

/** Nothing to choose from, when the device cannot list the repositories: the view reads the directory as before. */
const NO_REPOSITORIES: FoundRepositories = { inRepository: false, repositories: [] }

/** Each conversation's service, made once for the page's lifetime. */
const services = new Map<string, ConversationFileService>()

/** One watch per device, shared by the tree, the picker, and device tabs even when a device changes roles. */
const watches = new Map<string, WatchChannel>()

function conversationWatch(conversation: string, device: string): WatchChannel {
  const key = `${conversation}\0${device}`
  const known = watches.get(key)
  if (known)
    return known
  const binding = () => bindingOn(conversation, device)
  const route = () => directRouteOn(conversation, device)
  const open = directWatchLink(route, (handlers) => relayWatchLink(conversation, device, handlers))
  const channel: WatchChannel = new WatchChannel(
    deviceFiles(device),
    (handlers) => {
      const stop = route()?.device.onChange(() => channel.move())
      const link = open(handlers)
      return {
        send: link.send,
        close() {
          stop?.()
          link.close()
        },
      }
    },
    undefined,
    () => binding()?.device.state === 'online',
  )
  effectScope(true).run(() => {
    watch(() => {
      const bound = binding()
      return bound ? `${bound.key}\0${bound.device.state}\0${!!route()}` : null
    }, (current) => {
      if (current === null) {
        channel.retire()
      } else {
        deviceFiles(device).resume(channel)
        channel.move()
      }
    })
  })
  watches.set(key, channel)
  return channel
}

/** Follows a device's state from the synchronization channel, the Cloud's included, for the page's lifetime. */
export const followDevice: FollowDevice = (deviceId, cameOnline) => {
  const resources = useResources()
  const online = () => resources.deviceById(deviceId)?.state === 'online'
  effectScope(true).run(() => {
    watch(online, (now) => {
      if (now)
        cameOnline()
    })
  })
  return online
}

/**
 * The files of a device the conversation reaches, listed with sizes and
 * times as its attachment picker shows them, and read as a `device-file` tab
 * shows them: its primary device's on the conversation's own watch, an
 * attached device's on the conversation's watch with each subscription naming
 * the device.
 */
export function conversationDeviceSource(
  conversationId: string,
  deviceId: string,
): FileBrowserSource {
  const resources = useResources()
  const base = deviceFileBase(conversationId, deviceId)
  return fileSource({
    directory: base,
    drives: `${base}/drives`,
    text: `${base}/file`,
    raw: `${base}/raw`,
  }, resources.deviceById(deviceId), {
    details: true,
    watch: () => conversationWatch(conversationId, deviceId),
    through: (reads) => directFileReads(() => directRouteOn(conversationId, deviceId), reads),
  })
}

/**
 * A conversation's files (`packages/web-ui/src/files/file-cache.ts`):
 *
 * - The Device's tree and contents while its device and directory are known.
 * - The working tree's changes.
 * - A request's changes, from the transcripts the page holds.
 *
 * What it reads it keeps with the device's other files, each entry subscribed on
 * the conversation's file watch while it is kept, and a change of one on screen
 * reads it again.
 */
export function conversationFiles(conversationId: string): ConversationFileService {
  const known = services.get(conversationId)
  if (known) {
    return known
  }
  const conversations = useConversations()
  const resources = useResources()
  const conversation = computed(() => conversations.items.find((item) => item.id === conversationId) ?? null)
  const execution = computed(() => (conversation.value ? executionFor(conversation.value) : null))
  const device = computed(() => {
    const target = execution.value
    return target ? resources.deviceById(target.deviceId) : null
  })
  // The tree and the working tree's place, from plain values and the
  // source the device's files keep: a product state that leaves the device
  // and the directory as they are, as each frame of a turn does, keeps them
  // as they are, so the views that show them have nothing to render, and the
  // change set is not shown again, which would read a list that is not current anew.
  const deviceId = computed(() => device.value?.id ?? null)
  const root = computed(() => execution.value?.path ?? null)
  const source = computed(() => {
    const current = device.value
    return current
      ? fileSource(conversationFileRoutes(conversationId, current.id), current, {
          watch: () => conversationWatch(conversationId, current.id),
          through: (reads) => directFileReads(() => {
            if (deviceId.value !== current.id)
              throw new DOMException('The conversation moved.', 'AbortError')
            return directRouteOn(conversationId, null)
          }, reads),
        })
      : null
  })
  // The Cloud's own session directory has no name worth showing, so it shows as the conversation's folder.
  const name = computed(() => execution.value?.directory === null ? shared('common.conversationFolder') : undefined)
  const tree = computed(() => source.value && root.value
    ? { source: source.value, root: root.value, name: name.value }
    : null)
  // The main agent's directory, which carries the Cloud's folder name, and each running subagent's.
  const directories = computed(() => {
    const own = root.value
    if (!own)
      return []
    return agentDirectories(own, conversation.value?.subagents ?? []).map((path) => ({
      path,
      ...(path === own && name.value ? { name: name.value } : {}),
    }))
  })
  // One change set per working tree the views show: the conversation's, and each directory a child works in.
  const trees = new Map<string, ReturnType<typeof keptChangeSet>>()
  function treeChanges(directory: string | undefined) {
    const device = deviceId.value
    const conversationRoot = root.value
    if (!conversationRoot || device === null) {
      return null
    }
    const tree = directory ?? conversationRoot
    const key = `${device}\0${tree}`
    let set = trees.get(key)
    if (!set) {
      const files = deviceFiles(device)
      set = keptChangeSet(workingTreeReads(conversationId, tree === conversationRoot ? undefined : tree), tree, {
        files,
        watch: conversationWatch(conversationId, device),
      })
      trees.set(key, set)
    }
    return set
  }
  // One history per working tree the views show, as for its changes.
  const histories = new Map<string, CommitHistorySource>()
  function treeHistory(directory: string | undefined): CommitHistorySource | null {
    const device = deviceId.value
    const conversationRoot = root.value
    if (!conversationRoot || device === null) {
      return null
    }
    const tree = directory ?? conversationRoot
    const key = `${device}\0${tree}`
    let history = histories.get(key)
    if (!history) {
      const files = deviceFiles(device)
      history = keptHistory(historyReads(conversationId, tree === conversationRoot ? undefined : tree), tree, {
        files,
        watch: conversationWatch(conversationId, device),
      })
      histories.set(key, history)
    }
    return history
  }

  // Where the agents changed files: the same folders keep their list, so a
  // file changed in a folder known already asks the device nothing.
  const places = computed<ChangedPlaces | null>((previous) => {
    const own = root.value
    const next = own && conversation.value ? changedPlaces(conversation.value, own) : null
    if (!previous || !next)
      return next
    const sameDirectories = previous.directories.length === next.directories.length
      && previous.directories.every((directory, index) => directory === next.directories[index])
    if (!sameDirectories)
      return next
    return previous.latest === next.latest ? previous : { directories: previous.directories, latest: next.latest }
  })
  // The views on screen that show the repositories: the device is asked only
  // while one does, and the transcripts are read for it only then.
  const repositoryViewers = shallowRef(0)
  // What the device found, for the device and directory it was asked of, and the
  // folders it was asked about, which only grow: a folder the page no longer
  // holds the transcript of keeps the repository found there.
  const found = shallowRef<{ tree: string; asked: ReadonlySet<string>; answer: FoundRepositories; fromDevice: boolean } | null>(null)
  let followingRepositories = false
  function followRepositories(): void {
    if (followingRepositories)
      return
    followingRepositories = true
    effectScope(true).run(() => {
      const asking = computed((previous?: { tree: string; online: boolean; directories: readonly string[] } | null) => {
        const own = root.value
        const current = device.value
        if (repositoryViewers.value === 0 || !own || !current)
          return null
        const next = { tree: `${current.id}\0${own}`, online: current.state === 'online', directories: places.value?.directories ?? [] }
        const same = previous && previous.tree === next.tree && previous.online === next.online && previous.directories === next.directories
        return same ? previous : next
      })
      watch(asking, (asked, _previous, onCleanup) => {
        if (!asked)
          return
        const known = found.value?.tree === asked.tree ? found.value : null
        if (!known)
          found.value = null
        // An offline device lists nothing new: the view reads the directory as it did before there was a choice.
        if (!asked.online) {
          found.value = known ?? { tree: asked.tree, asked: new Set(), answer: NO_REPOSITORIES, fromDevice: false }
          return
        }
        if (known?.fromDevice && asked.directories.every((directory) => known.asked.has(directory)))
          return
        const folders = new Set([...(known?.asked ?? []), ...asked.directories])
        const stop = new AbortController()
        onCleanup(() => stop.abort())
        readRepositories(conversationId, [...folders], stop.signal).then(
          (answer) => (found.value = { tree: asked.tree, asked: folders, answer, fromDevice: true }),
          (error: unknown) => {
            if (stop.signal.aborted)
              return
            found.value ??= { tree: asked.tree, asked: new Set(), answer: NO_REPOSITORIES, fromDevice: false }
            pageLog.warn('repositories.read_failed', { conversation: conversationId, ...errorFields(error) })
          },
        )
      }, { immediate: true })
    })
  }
  const repositories = computed(() => {
    const own = root.value
    const known = found.value
    if (!own || !known)
      return null
    return namedRepositories(known.answer, own, name.value ?? baseName(own), places.value?.latest ?? null)
  })

  const service: ConversationFileService = {
    get primaryDevice() {
      return deviceId.value
    },
    get tree() {
      return tree.value
    },
    deviceSource: (other) => conversationDeviceSource(conversationId, other),
    get root() {
      return root.value
    },
    get directories() {
      return directories.value
    },
    changes(directory): ChangeSetSource {
      return treeChanges(directory) ?? emptyChangeSet
    },
    history: treeHistory,
    repositories() {
      return repositories.value
    },
    showRepositories() {
      followRepositories()
      // Counted while the calling component is on screen, until its scope ends.
      const onScreen = useOnScreen()
      let counted = false
      const count = (shown: boolean) => {
        if (shown !== counted) {
          counted = shown
          repositoryViewers.value += shown ? 1 : -1
        }
      }
      watch(onScreen, count, { immediate: true })
      onScopeDispose(() => count(false))
    },
    edit: readEditCopies,
    request(node, request) {
      // The conversation's transcripts as the page holds them: its own agent's and each subagent's.
      const conversation = conversations.items.find((item) => item.id === conversationId)
      return conversation ? findRequest(conversation, node, request) : null
    },
    showChanges(directory) {
      // The list shows for the calling component while it lives, for the device and working tree it has now.
      const scope = effectScope()
      const onScreen = useOnScreen()
      scope.run(() => {
        watch(() => {
          const shown = directory?.()
          return shown === null ? null : treeChanges(shown)
        }, (set, _previous, onCleanup) => {
          const showing = set?.show()
          // The list follows the device only while the component is on screen.
          const following = watch(onScreen, (shown) => (shown ? showing?.back() : showing?.away()), { immediate: true })
          onCleanup(() => {
            following()
            showing?.release()
          })
        }, { immediate: true })
      })
      onScopeDispose(() => scope.stop())
    },
  }
  services.set(conversationId, service)
  return service
}
