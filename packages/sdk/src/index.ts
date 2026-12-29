// `@jush-agent/sdk`: Jush's agents in a program. It starts `jush-core`, the
// process a program's cores run in, and speaks HTTP/2 to it on its standard
// input and output, or connects to one that runs on its own; it gives the
// program its cores, their conversations, providers, devices and product
// state, and the plugins the program adds, Jush's (`plugins.ts`) and its own,
// with the clients the web app uses.
//
// ```text
// public API    Jush, Core, Conversation, definePlugin        this package
// clients       PageConnection, ConversationClient,           shared with
//               the product state's withPart, the schemas     the web app
// wire          HTTP/2 on the process's stdio, or over TCP    process.ts
// ```
//
// ```ts
// const jush = await Jush.start({ plugins: [browser, file, chat] })
// const core = await jush.open('/srv/bot/team-a')
// const provider = await core.providers.create({ source: 'vendor', vendorId: 'anthropic', apiKey })
// await core.devices.of('here').spawn()
// const conversation = await core.conversations.create({
//   model: { providerId: provider.id, modelId: 'claude-sonnet-4-5' },
//   target: { device: 'here', path: '/srv/bot/work' },
// })
// const turn = await conversation.run('Draft the notes for this week')
// ```
//
// The SDK writes no client of its own: what a page and a program both need
// is in `@jush-agent/protocol` and `@jush-agent/conversation-client`.
//
// The routes and lanes are how the SDK reaches its core, and a program calls
// none of them itself. Every capability of a core a program can use is a
// method here, on the object it acts on, its input and answer typed and
// exported below.

export {
  Jush,
  type JushConnection,
  type JushOptions,
  type JushPlugins,
  type SignInReturn,
} from './jush'
export {
  Core,
  Conversations,
  Providers,
  type ConversationOptions,
  type FileBytes,
  type ProviderAccounts,
  type SignIn,
} from './core'
export { Device, Devices, type DeviceHandlers, type ExecOptions, type ExecResult } from './devices'
export {
  Conversation,
  type ConversationPlugins,
  type ForkOptions,
  type Turn,
} from './conversation'
export type { StopResult } from '@jush-agent/conversation-client'
export type { ConversationEvent } from './events'
export type { ConversationChanges, ConversationFiles, DeviceFiles } from './files'
export type { ConversationHistory, TranscriptPageOptions } from './history'
export type { Input, MessageOptions } from './input'
export type { Models, Usage, UsageReportOptions } from './models'
export type { CommandHistoryOptions, CoreCommands, CoreHistory, HistorySearchOptions } from './commands'
export type { CorePortForwards } from './port-forwards'
export type { CorePlugins, Subagents } from './settings'
export type { Team } from './subagents'
export type { SideQuestionAsk, SideQuestions } from './side-questions'
export type { ConversationWidgets } from './widgets'
// The types the methods take and answer, which `@jush-agent/protocol`
// defines from the core's own; a name the SDK gives a class of its own,
// such as `Conversations`, is the SDK's.
export type * from '@jush-agent/protocol'
// The schema of a transcript block, with which a program checks the
// history it converted before it creates a conversation with it.
export { blockSchema } from '@jush-agent/protocol'
export {
  definePlugin,
  leaf,
  PortFailure,
  type BuiltInPlugin,
  type CommandCall,
  type CommandRefusal,
  type ContextText,
  type GroupDefinition,
  type LeafDefinition,
  type Plugin,
  type PluginDefinition,
  type PluginPort,
  type RunRefusal,
  type SearchReply,
} from './plugin'
export { JushError } from './routes'
