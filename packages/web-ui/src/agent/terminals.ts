import type { Block, ShellViewStatus } from '@jush-ai/protocol'
import type { ClientSessionEvent } from '../transport/protocol'
import type { ConversationStatus } from './conversation-status'
import type { ToolCallBlock } from './block-types'
import type { CommandEnd } from './command-end'
import { storedShellView } from './block-helpers'
import { latestBlocks } from './history'
import { computed, toRaw, type ComputedRef } from 'vue'
import type { HeldTranscript } from '@jush-ai/conversation-client'
import { t } from './locales/text'

/**
 * Where a command is, as its frames and stored views say: running, exited,
 * stopped (`aborted`), or lost.
 */
export type TerminalPhase = ShellViewStatus

/**
 * A command as the page shows it: from the live frames of the conversation's
 * tree (`crates/agent-server/src/server/tree/live.rs`), or, for one the page
 * has seen no frame of, from the transcript's stored view. /
 */
export interface TerminalRecord {
  id: string
  /**
   * Its tab's title: the `shell` call's title, as its frames or its call's row
   * give it.
   */
  title: string
  /**
   * The `shell` call's script, which the terminal opens with; absent when
   * neither its frames nor a call gave it.
   */
  script?: string
  phase: TerminalPhase
  startedAt: string
  endedAt?: string
  /**
   * Its output as the page shows it, at most `LIVE_OUTPUT_CHARS` characters.
   */
  output: string
  /**
   * The live view's count of characters at the end of `output`; absent for
   * output from the transcript.
   */
  chars?: number
  /**
   * Its exit code, once it exited and a live frame or a stored view said so.
   */
  exitCode?: number
  /** Why its runner lost it, once a live frame said so. */
  lostReason?: string
  /**
   * While it runs: a stop waits for its runner to say that it ended
   * (`crates/runner-shell/src/job.rs`), as a live frame said.
   */
  stopping?: boolean
  /**
   * While it runs: its start waits for its device, the paired device this
   * names, to come back (`crates/backend-device-access/src/access.rs`), as
   * a live frame said.
   */
  waitingFor?: string
  /** The `shell` call that started it, known from its live frames. */
  toolUseId?: string
  /** The executing call, unique even if a provider reused a tool-use ID. */
  blockId?: string
  /**
   * The name of the device its call named, which its prompt names, as its
   * live frames say; absent for one on its agent's own device, and for one
   * the page knows only from the conversation's list of ended commands.
   */
  device?: string
  /** The subagent that runs it; absent for the root's commands. */
  subagentId?: string
  /**
   * Whether it is a service, a command that runs until
   * stopped: its end wakes its agent, but its conversation does not wait for
   * it.
   */
  service?: boolean
  /**
   * For an ended command the page knows from the conversation's list
   * (`endedTerminal`): where the reading of its output is, which its window
   * starts when it first shows it. Absent once its output is read, and for a
   * command known from its live frames.
   */
  outputRead?: EndedOutputRead
  /** Why the conversation did not store its output; absent when it did. */
  notStored?: string
}

/** Where the reading of an ended command's output is. */
export type EndedOutputRead =
  | { state: 'unread' | 'reading' }
  | { state: 'failed'; message: string }

/**
 * A command a `shell` call left running that ended, as the conversation's
 * metadata lists it.
 */
export interface EndedCommandEntry {
  commandId: string
  /** The agent whose call started it. */
  node: string
  title: string
  service: boolean
  startedAt: string | null
  endedAt: string
  end:
    | { kind: 'exited'; exitCode: number }
    | { kind: 'stopped' }
    | { kind: 'lost'; reason: string }
    | { kind: 'unrecorded' }
}

/** An ended command's output, as the conversation keeps it. */
export interface EndedOutputText {
  script: string
  output: string
  chars: number
  notStored: string | null
}

/**
 * The command `entry` names as its window shows it, in the conversation
 * `root`: with its output once `read` holds it, else where reading it is.
 * A command whose title was not kept is named by its number, as its report
 * is.
 */
export function endedTerminal(
  entry: EndedCommandEntry,
  root: string,
  read: EndedOutputRead | EndedOutputText | undefined,
): TerminalRecord {
  const end = entry.end
  const text = read !== undefined && 'output' in read ? read : null
  return {
    id: entry.commandId,
    title: entry.title.trim() || t('transcript.report.untitled', { id: entry.commandId }),
    ...(text?.script ? { script: text.script } : {}),
    phase: end.kind === 'stopped' ? 'aborted' : end.kind === 'lost' ? 'lost' : 'exited',
    startedAt: entry.startedAt ?? entry.endedAt,
    endedAt: entry.endedAt,
    output: text?.output ?? '',
    ...(text ? {} : { outputRead: read !== undefined && !('output' in read) ? read : { state: 'unread' } }),
    ...(text?.notStored ? { notStored: text.notStored } : {}),
    ...(end.kind === 'exited' ? { exitCode: end.exitCode } : {}),
    ...(end.kind === 'lost' ? { lostReason: end.reason } : {}),
    ...(entry.node === root ? {} : { subagentId: entry.node }),
    ...(entry.service ? { service: true } : {}),
  }
}

/**
 * The most of a command's output a page keeps, because the output has no end and
 * the page's memory would grow with it: as many characters as a call's stored view
 * holds.
 */
export const LIVE_OUTPUT_CHARS = 32_768

/**
 * What a page adds to a command's output that it shows up to the `shown`-th
 * character of the live view, given the view's `tail`, which ends at its
 * `chars`-th: only the characters beyond those shown, or, after a gap or
 * with nothing shown yet, the tail anew. Characters are Unicode code points,
 * as the backend counts them.
 */
export function liveOutputDelta(
  shown: number | undefined,
  tail: string,
  chars: number,
): { anew: boolean; text: string } {
  const characters = Array.from(tail)
  const added = shown === undefined ? -1 : chars - shown
  if (added < 0 || added > characters.length) {
    return { anew: true, text: tail }
  }
  return { anew: false, text: characters.slice(characters.length - added).join('') }
}

/**
 * What a terminal shows so far: the output written, and the live view's count
 * at its end.
 */
export interface TerminalShown {
  output: string
  chars: number | undefined
}

/**
 * What a terminal writes to show `output` after what it showed (`shown`,
 * null before anything): for a live view, the characters beyond those shown,
 * by the view's count; for whole output, what continues it. Otherwise it
 * starts anew, clearing what it showed when it showed anything. The `prompt`
 * line opens the terminal each time it starts and is never part of the output
 * or its count.
 */
export function terminalWrite(
  shown: TerminalShown | null,
  output: string,
  chars: number | undefined,
  prompt: string,
): { reset: boolean; text: string } {
  const delta = shown === null
    ? { anew: true, text: output }
    : chars === undefined
      ? output.startsWith(shown.output)
        ? { anew: false, text: output.slice(shown.output.length) }
        : { anew: true, text: output }
      : liveOutputDelta(shown.chars, output, chars)
  return delta.anew
    ? { reset: shown !== null, text: prompt + delta.text }
    : { reset: false, text: delta.text }
}

/**
 * The colors of a prompt line, as the escape sequences that set them
 * (`terminalPromptColors`): the prompt's (`$`, `>`), and the script's where
 * no highlighted run colors it.
 */
export interface PromptColors {
  prompt: string
  script: string
}

/**
 * A highlighted run of a script, by where it starts and ends in it, as the
 * escape sequences that draw it (`terminalCodeRuns`).
 */
export interface PromptRun {
  from: number
  to: number
  ansi: string
}

const RESET = '\x1b[0m'

/**
 * The line a command's terminal opens with, as a terminal shows what was
 * typed: `$ ` and the script's first line, `> ` before each further line,
 * the prompt muted and the script highlighted as Bash by `runs`, in its
 * own color where no run colors it; the terminal wraps what is longer than
 * its width. A command on a device its call named has the device's name
 * before its first `$`, as a shell's prompt names its host. No script, no
 * line.
 */
export function promptLine(
  script: string | undefined,
  colors: PromptColors,
  runs: readonly PromptRun[] = [],
  device?: string,
): string {
  const text = script?.replace(/(\r?\n)+$/, '')
  if (!text) {
    return ''
  }
  let lines = ''
  let start = 0
  for (const [index, line] of text.split(/\r?\n/).entries()) {
    // Where the line starts in the script, past the break before it.
    start = index === 0 ? 0 : text.indexOf('\n', start) + 1
    let drawn = ''
    let at = start
    const end = start + line.length
    for (const run of runs) {
      if (run.to <= at || run.from >= end)
        continue
      if (run.from > at)
        drawn += `${colors.script}${text.slice(at, run.from)}`
      const to = Math.min(run.to, end)
      drawn += `${RESET}${run.ansi}${text.slice(Math.max(run.from, at), to)}${RESET}`
      at = to
    }
    if (at < end)
      drawn += `${colors.script}${text.slice(at, end)}`
    const sign = index === 0 ? (device === undefined ? '$' : `${device} $`) : '>'
    lines += `${colors.prompt}${sign}${RESET} ${drawn}${RESET}\n`
  }
  return lines
}

/**
 * A command's output after a live view of it: the `output` shown so far,
 * which ends at the view's `shown`-th character, with what the view adds,
 * or the view's tail anew after a gap; the last `LIVE_OUTPUT_CHARS`
 * characters of it.
 */
export function followLiveOutput(
  output: string,
  shown: number | undefined,
  tail: string,
  chars: number,
): string {
  const delta = liveOutputDelta(shown, tail, chars)
  const next = delta.anew ? delta.text : output + delta.text
  const characters = Array.from(next)
  return characters.length > LIVE_OUTPUT_CHARS
    ? characters.slice(-LIVE_OUTPUT_CHARS).join('')
    : next
}

/**
 * A command's live view, as a `shell_output` frame carries it
 * (`crates/agent-server/src/server/tree/live.rs`).
 */
export type CommandFrame = Extract<ClientSessionEvent, { type: 'shell_output' }>['status']

/**
 * The command a page shows after its frame `status` at `now`, given the record
 * it showed before, if any. It is titled by the title and script of the `shell`
 * call that started it, which the frame carries from the command's record.
 *
 * Its start is the server's, how long it has run as the frame says, so a page
 * that attached late, after a reload or in a new tab, times it from when it
 * truly started. Its end is that start and how long its last frame says it ran.
 */
/**
 * Qualifies an independent subagent conversation's command ID so it never
 * collides with the parent conversation's or another subagent's numeric command
 * sequence on the parent's page.
 */
export function scopedCommandId(commandId: string, subagentId?: string): string {
  return subagentId ? `${subagentId}:${commandId}` : commandId
}

/**
 * Splits a possibly qualified command ID back into its owning subagent
 * conversation ID (when present) and raw numeric command ID.
 */
export function parseScopedCommandId(id: string): { subagentId?: string; commandId: string } {
  const sep = id.indexOf(':')
  if (sep < 0) {
    return { commandId: id }
  }
  return { subagentId: id.slice(0, sep), commandId: id.slice(sep + 1) }
}

export function followFrame(
  current: TerminalRecord | undefined,
  status: CommandFrame,
  subagentId: string | undefined,
  now: number,
  recordId: string = status.commandId,
): TerminalRecord {
  const startedAt = current?.startedAt ?? new Date(now - status.runningMs).toISOString()
  return {
    id: recordId,
    title: status.title,
    script: status.script,
    phase: status.status,
    startedAt,
    ...(status.status !== 'running'
      ? { endedAt: current?.endedAt ?? new Date(Date.parse(startedAt) + status.runningMs).toISOString() }
      : {}),
    output: followLiveOutput(current?.output ?? '', current?.chars, status.tail, status.chars),
    chars: status.chars,
    // How it ended, which its row marks also when its call returned before.
    exitCode: status.status === 'exited' ? status.exitCode : undefined,
    lostReason: status.status === 'lost' ? status.reason : undefined,
    stopping: status.status === 'running' && status.stopping ? true : undefined,
    waitingFor: status.status === 'running' ? status.waitingFor ?? undefined : undefined,
    toolUseId: status.toolUseId,
    blockId: status.blockId ?? undefined,
    ...(status.device ? { device: status.device } : {}),
    ...(subagentId === undefined ? {} : { subagentId }),
    // Live updates patch the same record, so a return to Running must
    // overwrite an earlier true rather than leave it there.
    service: status.service,
  }
}

/**
 * The command each `shell` call started, by the subagent that runs it,
 * or the root for none, and the call's id, as `terminals` holds them when
 * the page has seen their live frames. A model may reuse a call's id; the
 * latest command is the one that runs. The lookup reads an index the list
 * keeps (one pass whenever a command or its call changes), so a row that
 * looks up its command reads neither the list nor any other command, and a
 * frame that changes one command's output re-reads nothing.
 */
export function useCallTerminals(
  terminals: () => readonly TerminalRecord[],
): (subagentId: string | undefined, toolUseId: string) => TerminalRecord | undefined {
  const byCall = computed(() => {
    const index = new Map<string | undefined, Map<string, TerminalRecord>>()
    for (const terminal of terminals()) {
      if (terminal.toolUseId === undefined) {
        continue
      }
      let calls = index.get(terminal.subagentId)
      if (calls === undefined) {
        calls = new Map()
        index.set(terminal.subagentId, calls)
      }
      calls.set(terminal.toolUseId, terminal)
    }
    return index
  })
  return (subagentId, toolUseId) => byCall.value.get(subagentId)?.get(toolUseId)
}

/**
 * What the dock reads: the commands, and the transcripts of the root and its
 * subagents that run them.
 */
export interface DockSource {
  terminals: readonly TerminalRecord[]
  history: HeldTranscript
  subagents: readonly { id: string; history: HeldTranscript }[]
}

/**
 * The calls of a transcript by what became of their commands: those that
 * still run, and those that returned while their command still ran, whose
 * view says so.
 */
interface CallStates {
  executing: ReadonlyMap<string, string>
  leftRunning: ReadonlySet<string>
}

/**
 * The states of the calls in `blocks`, in one pass: a model may reuse a
 * call's id, and the latest call of an id says what it is.
 */
function callStates(blocks: readonly Block[]): CallStates {
  const executing = new Map<string, string>()
  const leftRunning = new Set<string>()
  for (const block of blocks) {
    if (block.type !== 'tool_call') {
      continue
    }
    executing.delete(block.toolUseId)
    leftRunning.delete(block.toolUseId)
    if (block.status === 'executing') {
      executing.set(block.toolUseId, block.id)
    } else if (storedShellView(block)?.status === 'running') {
      leftRunning.add(block.toolUseId)
    }
  }
  return { executing, leftRunning }
}

const NO_CALLS: CallStates = { executing: new Map(), leftRunning: new Set() }

/**
 * The commands the dock holds, each once: those a `shell` call left
 * running. The conversation's list of them that ended (`ended`) says which
 * ended and when, whatever the page holds of their calls; a command the page
 * follows by its live frames shows the output they brought. Of the others
 * the page follows, one that runs is the dock's once its call returned, and
 * one that ended is while the list has not caught up with it, when its
 * call's view says it was left running; one that ended within its call
 * never was the dock's. Each agent's calls are a computed of their own, over
 * the latest blocks of that agent's transcript: a patch to one transcript,
 * as each streamed piece is, scans that transcript once and no other, and
 * the commands are then read once, each by the calls of its agent.
 */
export function useDockTerminals(
  source: () => DockSource,
  ended: () => readonly TerminalRecord[] = () => [],
): ComputedRef<TerminalRecord[]> {
  const rootCalls = computed(() => callStates(latestBlocks(source().history)))
  // By the subagent's record, which the store keeps while the child is
  // listed; a record that goes takes its computed with it.
  const childCalls = new WeakMap<object, ComputedRef<CallStates>>()
  const callsOf = (agent: DockSource['subagents'][number]): CallStates => {
    const key = toRaw(agent)
    let calls = childCalls.get(key)
    if (calls === undefined) {
      calls = computed(() => callStates(latestBlocks(agent.history)))
      childCalls.set(key, calls)
    }
    return calls.value
  }
  const agents = computed(() => new Map(source().subagents.map((agent) => [agent.id, agent])))
  return computed(() => {
    const listed = new Map(ended().map((terminal) => [terminal.id, terminal]))
    const shown = new Set<string>()
    const live = source().terminals.flatMap((terminal): TerminalRecord[] => {
      const entry = listed.get(terminal.id)
      if (entry !== undefined) {
        shown.add(terminal.id)
        const { outputRead: _unread, ...known } = entry
        return [{
          ...known,
          output: terminal.output,
          chars: terminal.chars,
          script: terminal.script ?? entry.script,
          ...(terminal.device === undefined ? {} : { device: terminal.device }),
        }]
      }
      if (terminal.toolUseId === undefined) {
        return [terminal]
      }
      const agent = terminal.subagentId === undefined ? undefined : agents.value.get(terminal.subagentId)
      const calls = terminal.subagentId === undefined
        ? rootCalls.value
        : agent === undefined ? NO_CALLS : callsOf(agent)
      const executing = calls.executing.get(terminal.toolUseId)
      if (executing !== undefined && (!terminal.blockId || terminal.blockId === executing)) {
        return []
      }
      return isTerminalRunning(terminal.phase) || calls.leftRunning.has(terminal.toolUseId) ? [terminal] : []
    })
    return [...live, ...ended().filter((terminal) => !shown.has(terminal.id))]
  })
}

export function isTerminalRunning(phase: TerminalPhase): boolean {
  return phase === 'running'
}

/**
 * Whether a `shell` row shimmers: while its call runs, and after the call
 * returned for as long as the command it started runs, as the command's
 * live frames say, until its end arrives.
 */
export function shellRowRunning(
  callStatus: ToolCallBlock['status'],
  command: TerminalRecord | undefined,
): boolean {
  return callStatus === 'executing' || (command !== undefined && isTerminalRunning(command.phase))
}

/**
 * How a `shell` row's command ended:
 *
 * - that a stop waits for its end, while its runner has not said so, or that
 *   its start waits for its device
 * - none while its call runs otherwise
 * - after the call, the end the command's record has, from its live frames or a
 *   stored view, and otherwise the view the call stored, unless that view saw
 *   the command still running, which says nothing of its end
 */
export function shellRowEnd(call: ToolCallBlock, command: TerminalRecord | undefined): CommandEnd | null {
  if (command?.stopping && isTerminalRunning(command.phase)) {
    return { status: command.phase, stopping: true }
  }
  if (command?.waitingFor !== undefined && isTerminalRunning(command.phase)) {
    return { status: command.phase, waitingFor: command.waitingFor }
  }
  if (call.status === 'executing') {
    return null
  }
  if (command !== undefined && !isTerminalRunning(command.phase)) {
    return {
      status: command.phase,
      ...(command.exitCode === undefined ? {} : { exitCode: command.exitCode }),
      ...(command.lostReason === undefined ? {} : { lostReason: command.lostReason }),
    }
  }
  const stored = storedShellView(call)
  return stored?.status === 'running' ? null : stored
}

/**
 * How long a `shell` row's command has run or ran: while it runs, from the
 * start the server reported for it; once it ended, how long it ran, by its
 * live frames or by the view its call stored. None while that is unknown, as
 * for a command whose call returned while it ran and whose end the page never
 * saw.
 */
export type CommandTime =
  | { kind: 'running'; since: number }
  | { kind: 'ran'; ms: number }

export function shellRowTime(call: ToolCallBlock, command: TerminalRecord | undefined): CommandTime | null {
  if (command !== undefined) {
    const since = Date.parse(command.startedAt)
    if (isTerminalRunning(command.phase))
      return { kind: 'running', since }
    if (command.endedAt !== undefined)
      return { kind: 'ran', ms: Math.max(0, Date.parse(command.endedAt) - since) }
  }
  if (call.status === 'executing') {
    return null
  }
  const stored = storedShellView(call)
  return stored && stored.status !== 'running' ? { kind: 'ran', ms: stored.runningMs } : null
}

/** Running commands, oldest first, with single-pass timestamp parsing. */
export function runningTerminals(
  terminals: readonly TerminalRecord[],
): TerminalRecord[] {
  const running: { terminal: TerminalRecord; at: number }[] = []
  for (const terminal of terminals) {
    if (isTerminalRunning(terminal.phase))
      running.push({ terminal, at: Date.parse(terminal.startedAt) })
  }
  running.sort((a, b) => a.at - b.at)
  return running.map((entry) => entry.terminal)
}

/**
 * Which window shows a command: Running shows the commands that went to the
 * background and are not services, Services shows the services.
 */
export type CommandKind = 'command' | 'service'

export function commandKindOf(terminal: Pick<TerminalRecord, 'service'>): CommandKind {
  return terminal.service ? 'service' : 'command'
}

/**
 * A command's mark: running, done, or stopped; a stopped command is never
 * shown as done, and neither is a lost one, which its row tags grey as a
 * stopped one. A running command is what its agent awaits, never a model at
 * work: its dot is steady.
 */
export function terminalStatus(phase: TerminalPhase): ConversationStatus {
  if (phase === 'running') {
    return 'awaiting_commands'
  }
  if (phase === 'aborted' || phase === 'lost') {
    return 'aborted'
  }
  return 'done'
}
