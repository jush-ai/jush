/**
 * `@jush-agent/sdk/plugins`: the plugins Jush builds in, each of which a
 * program's cores have once the program adds it, in the list that holds the
 * program's own.
 *
 * ```ts
 * import { browser, file, web } from '@jush-agent/sdk/plugins'
 *
 * const jush = await Jush.start({ plugins: [browser, file, web, chat] })
 * ```
 *
 * Each registers by id: the process runs its code
 * (`crates/built-in-plugins/src/lib.rs`), and the SDK's package holds its
 * programs for devices.
 */
import { routesOfCore, type Core } from './core'
import { subagentSettings, type Subagents } from './settings'
import { team, type Team } from './subagents'
import { routesOf, type Conversation } from './conversation'
import { conversationChanges, type ConversationChanges } from './files'
import { conversationWidgets, type ConversationWidgets } from './widgets'
import type { BuiltInPlugin } from './plugin'

/** `jush agent`: an agent can delegate work and receive reports. */
export const subagents: BuiltInPlugin & {
  settings(core: Core): Subagents
  of(conversation: Conversation): Team
} = {
  builtIn: 'subagents',
  settings: (core) => subagentSettings(routesOfCore(core)),
  of: team,
}

/** `jush file edit` and `jush file view`: agents change files and look at media. */
export const file: BuiltInPlugin = { builtIn: 'file' }

/** `jush web`: agents search the web and fetch pages. */
export const web: BuiltInPlugin = { builtIn: 'web' }

/** `jush browser`: agents drive a browser on their device. */
export const browser: BuiltInPlugin = { builtIn: 'browser' }

/** `jush mobile`: agents drive iOS simulators and Android emulators. */
export const mobile: BuiltInPlugin = { builtIn: 'mobile' }

/** `jush skydive`: agents hand a screen task to a real-time operator. */
export const skydive: BuiltInPlugin = { builtIn: 'skydive' }

/** `jush image`: agents make images with the core's providers. */
export const image: BuiltInPlugin = { builtIn: 'image' }

/** `jush video`: agents make videos with the core's providers. */
export const video: BuiltInPlugin = { builtIn: 'video' }

/** `jush audio`: agents make speech, music and sound effects with the core's providers. */
export const audio: BuiltInPlugin = { builtIn: 'audio' }

/** `jush skills`, and the skills agents read of. */
export const skills: BuiltInPlugin = { builtIn: 'skills' }

/** `jush attachment`: agents copy files between their device and the conversation. */
export const attachments: BuiltInPlugin = { builtIn: 'attachments' }

/** `jush widget`: agents put charts and small pages in their replies, which a program shows on its own pages. */
export const widget: BuiltInPlugin & {
  /** The widgets of `conversation`. */
  of(conversation: Conversation): ConversationWidgets
} = {
  builtIn: 'widget',
  of: (conversation) => conversationWidgets(routesOf(conversation), conversation.id),
}

/** The changes of a conversation's working tree, for the program. */
export const changes: BuiltInPlugin & {
  /** The changes of the working tree `conversation` works in, and its repository's history. */
  of(conversation: Conversation): ConversationChanges
} = {
  builtIn: 'changes',
  of: (conversation) => conversationChanges(routesOf(conversation), conversation.id),
}
