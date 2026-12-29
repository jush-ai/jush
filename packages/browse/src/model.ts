// The slot's scripted model (browse.md § The scripted model): an
// Anthropic-compatible Messages endpoint on the slot's model port, which
// the slot's backend calls as it calls a vendor. It answers each request of a
// turn with the next answer a check queued, at the pace the answer names, so
// a check decides what a conversation's transcript holds and when each part
// of it arrives, with the backend, the agent and the page's connection all
// the product's own.
//
// ```text
//   check: jush.model.answers([...])
//                |
//                v
//   page --> backend --> POST /v1/messages --> next answer, as the
//    ^          |                              vendor's event stream
//    +----------+  the transcript's changes
// ```
//
// - An answer is the model's whole reply to one request: its steps in order,
//   thinking, text and at most one command, which ends the answer as a tool
//   call. The backend runs the command and asks again, which takes the next
//   answer.
// - A request with no tools is no step of a turn, such as one for a
//   conversation's title: it takes no answer and gets a fixed line.
// - A turn's request that finds no answer queued gets one line of text, so a
//   turn always ends.
// - An answer whose command the request offers no tool for is refused before
//   its stream begins, with a 400 the backend does not try again, and stays
//   queued: a stream that broke midway would be tried again, and the try
//   would take the next answer.
// - Its usage is Jush's own estimate, a token for each 4 bytes: the request's
//   JSON as its input, the answer's text as its output, so the context
//   indicator and compaction see a conversation the size it is. A turn's
//   request reads from the cache the whole blocks it starts with, in a
//   vendor's order (tools, system prompt, messages), that an earlier turn
//   request of the server's life started with too, as a vendor's prompt cache
//   does: each conversation and agent keeps its own prefix, and a request
//   whose start changed reads less.
// - An answer that fails is a refusal in the vendor's form, such as a 529, in
//   place of a stream. The backend tries some again, and each try takes the
//   next answer, so a check queues one for each try.
// - The queue lives as long as the tool's server. A server that starts again
//   for changed code has none.
import type { Server } from 'bun'

/** One step of an answer. */
export type Step =
  /** Thinking, streamed over `ms` milliseconds, at once without. */
  | { think: string, ms?: number }
  /** Text, as Markdown, streamed over `ms` milliseconds, at once without. */
  | { say: string, ms?: number }
  /**
   * A shell command, which ends the answer, with the runs right after it as
   * the same response's calls, which run together: the backend runs them
   * and asks again. With `background` the call returns at once and the command runs
   * on; with `service` it returns once the command's output is quiet; with
   * `device` it runs on that device of `jush device list`.
   */
  | { run: string, background?: boolean, service?: boolean, device?: string }
  /** Nothing for this many milliseconds. */
  | { wait: number }
  /**
   * The whole answer, a refusal: this HTTP status, with the vendor's error
   * type and message, and headers such as `retry-after`.
   */
  | { fail: number, type?: string, message?: string, headers?: Record<string, string> }
  /** Why the reply ends, as its last step, such as `refusal` or `max_tokens`. */
  | { stop: string }
  /**
   * Who takes the answer: a request whose JSON holds this text, such as a word
   * of its conversation's first message. An answer without one goes to any.
   */
  | { to: string }

/** The model's reply to one request. */
export type Answer = Step[]

/** A request the backend made, as a check reads it. */
export interface Asked {
  /** Milliseconds since the Unix epoch. */
  at: number
  /** The names of the tools the request offers; none for a request that is no step of a turn. */
  tools: string[]
  /** The text of the request's last user message, or what its last tool result says. */
  last: string
  /** The request's JSON, all the model reads. */
  body: string
  /** The text of the request's system prompt, its blocks joined. */
  system: string
  /** The answer it took; null for the fixed lines. */
  answer: Answer | null
}

/** What a turn's request gets when no answer is queued. */
const NOTHING_QUEUED = 'The scripted model has no answer queued.'
/** What a request that offers no tool gets, such as one for a title. */
const NO_TURN = 'Scripted'
/** The model's name in the stream. */
export const SCRIPTED_MODEL = 'scripted'

/** A tool a request offers the model. */
interface OfferedTool {
  name: string
  input_schema?: { properties?: Record<string, unknown>, required?: string[] }
}

/**
 * A request's prompt as a vendor caches it: each tool, each block of the
 * system prompt and each block of each message, in that order, as JSON
 * without the marks of where the cache ends, which move from request to
 * request.
 */
function promptBlocks(request: MessagesRequest, tools: OfferedTool[]): string[] {
  const json = (value: unknown) => JSON.stringify(value, (key, inner) => key === 'cache_control' ? undefined : inner)
  const system = request.system === undefined ? [] : Array.isArray(request.system) ? request.system : [request.system]
  const messages = (request.messages ?? []).flatMap((message) => (Array.isArray(message.content) ? message.content : [message.content]).map((block) => json([message.role, block])))
  return [...tools.map(json), ...system.map(json), ...messages]
}

/** The parts of a Messages request the endpoint reads. */
interface MessagesRequest {
  system?: string | { type: string, text?: string }[]
  tools?: OfferedTool[]
  messages?: { role: string, content: string | { type: string, text?: string, content?: unknown }[] }[]
}

export class ScriptedModel {
  private queue: Answer[] = []
  private readonly asked: Asked[] = []
  /**
   * The prompts turn requests sent, each as its blocks' JSON in a vendor's
   * order, one for each prefix no later request extended; a request reads
   * from the cache what it shares with the one it shares most with.
   */
  private cached: string[][] = []
  private blocks = 0

  private constructor(private readonly server: Server<undefined>) {}

  /** Listens on `port` of the loopback interface. */
  static listen(port: number): ScriptedModel {
    // Assigned before the first request, which the handler reads it at.
    let model: ScriptedModel | undefined
    const server = Bun.serve({
      hostname: '127.0.0.1',
      port,
      // A stream stays open while its answer waits, as long as the answer says.
      idleTimeout: 0,
      fetch: async (request) => {
        const url = new URL(request.url)
        if (request.method !== 'POST' || url.pathname !== '/v1/messages') {
          return new Response('The scripted model answers POST /v1/messages only', { status: 404 })
        }
        const body = await request.text()
        return model!.answer(body, request.signal)
      },
    })
    model = new ScriptedModel(server)
    return model
  }

  /** The base URL a provider entry names: the backend appends `/messages`. */
  get url(): string {
    return `http://127.0.0.1:${this.server.port}/v1`
  }

  /** Replaces what is queued with `answers`, each for one request of a turn, in order. */
  answers(answers: Answer[]): void {
    this.queue = [...answers]
  }

  /** How many answers no request has taken yet. */
  get left(): number {
    return this.queue.length
  }

  /** The requests since the endpoint listened, or since `forget`. */
  requests(): Asked[] {
    return [...this.asked]
  }

  /** Drops the queue, the requests and the cache. */
  forget(): void {
    this.queue = []
    this.asked.length = 0
    this.cached = []
  }

  async shutdown(): Promise<void> {
    await this.server.stop(true)
  }

  private answer(body: string, gone: AbortSignal): Response {
    const request = JSON.parse(body) as MessagesRequest
    const inputTokens = Math.ceil(Buffer.byteLength(body) / 4)
    const tools = request.tools ?? []
    const turn = tools.length > 0
    const shell = tools.find((tool) => commandProperty(tool) !== null)
    const at = turn ? this.queue.findIndex((answer) => answer.every((step) => !('to' in step) || body.includes(step.to))) : -1
    const queued = this.queue[at] ?? null
    if (queued?.some((step) => 'run' in step) && !shell) {
      const message = `The scripted model's next answer runs a command, and the request offers no tool that takes one: ${tools.map((tool) => tool.name).join(', ')}`
      return Response.json({ type: 'error', error: { type: 'invalid_request_error', message } }, { status: 400 })
    }
    let cacheRead = 0
    if (turn) {
      const prompt = promptBlocks(request, tools)
      const sharing = (cached: string[]) => {
        let shared = 0
        while (shared < prompt.length && shared < cached.length && prompt[shared] === cached[shared]) {
          shared++
        }
        return shared
      }
      const best = this.cached.reduce((found, cached, index) => {
        const shared = sharing(cached)
        return shared > found.shared ? { index, shared } : found
      }, { index: -1, shared: 0 })
      const bytes = prompt.slice(0, best.shared).reduce((sum, block) => sum + Buffer.byteLength(block), 0)
      cacheRead = Math.min(inputTokens, Math.floor(bytes / 4))
      // The request extends the prefix it shares all of; one it parts from
      // is kept beside it, as another conversation's or agent's is.
      if (best.index >= 0 && best.shared === this.cached[best.index].length) {
        this.cached[best.index] = prompt
      } else {
        this.cached.push(prompt)
      }
    }
    const taken = at >= 0 ? this.queue.splice(at, 1)[0]! : null
    const system = typeof request.system === 'string'
      ? request.system
      : (request.system ?? []).map((block) => block.text ?? '').join('\n')
    this.asked.push({ at: Date.now(), tools: tools.map((tool) => tool.name), last: lastSaid(request), body, system, answer: taken })
    const refusal = taken?.find((step) => 'fail' in step)
    if (refusal) {
      const { fail: status, type = 'api_error', message = 'The scripted model refuses this request', headers } = refusal
      return Response.json({ type: 'error', error: { type, message } }, { status, headers })
    }
    const steps: Answer = taken ?? [{ say: turn ? NOTHING_QUEUED : NO_TURN }]
    const encoder = new TextEncoder()
    const events = this.events(steps, shell, inputTokens - cacheRead, cacheRead, gone)
    return new Response(
      new ReadableStream<Uint8Array>({
        async pull(controller) {
          const next = await events.next()
          if (next.done) {
            controller.close()
            return
          }
          controller.enqueue(encoder.encode(`event: ${next.value.type}\ndata: ${JSON.stringify(next.value)}\n\n`))
        },
        cancel: () => void events.return(undefined),
      }),
      { headers: { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' } },
    )
  }

  /** The vendor's events for `steps`, each when its step's pace has it; ends early once the backend is `gone`. */
  private async *events(steps: Answer, shell: OfferedTool | undefined, inputTokens: number, cacheRead: number, gone: AbortSignal): AsyncGenerator<{ type: string } & Record<string, unknown>> {
    const written = steps.reduce((sum, step) => sum + Buffer.byteLength('say' in step ? step.say : 'think' in step ? step.think : 'run' in step ? step.run : ''), 0)
    yield {
      type: 'message_start',
      message: {
        id: `msg_scripted_${Date.now()}`,
        type: 'message',
        role: 'assistant',
        model: SCRIPTED_MODEL,
        content: [],
        stop_reason: null,
        stop_sequence: null,
        usage: { input_tokens: inputTokens, cache_read_input_tokens: cacheRead, output_tokens: 1 },
      },
    }
    let index = 0
    let stop = 'end_turn'
    for (const [at, step] of steps.entries()) {
      if (gone.aborted) {
        return
      }
      if ('wait' in step) {
        await Bun.sleep(step.wait)
        continue
      }
      if ('stop' in step) {
        stop = step.stop
        break
      }
      if ('to' in step) {
        continue
      }
      if ('fail' in step) {
        // `answer` refused the request in place of this stream.
        return
      }
      if ('run' in step) {
        // `answer` refused the request before the stream when it offers no such tool.
        if (!shell) {
          return
        }
        yield { type: 'content_block_start', index, content_block: { type: 'tool_use', id: `toolu_scripted_${++this.blocks}`, name: shell.name, input: {} } }
        yield { type: 'content_block_delta', index, delta: { type: 'input_json_delta', partial_json: JSON.stringify(commandInput(shell, step)) } }
        yield { type: 'content_block_stop', index }
        stop = 'tool_use'
        // Runs in a row are one response's calls, which run together.
        const next = steps[at + 1]
        if (next !== undefined && 'run' in next) {
          index += 1
          continue
        }
        break
      }
      const thinking = 'think' in step
      const text = thinking ? step.think : step.say
      yield {
        type: 'content_block_start',
        index,
        content_block: thinking ? { type: 'thinking', thinking: '', signature: '' } : { type: 'text', text: '' },
      }
      const pieces = step.ms ? chunks(text) : [text]
      const gap = step.ms ? step.ms / pieces.length : 0
      for (const piece of pieces) {
        if (gone.aborted) {
          return
        }
        yield { type: 'content_block_delta', index, delta: thinking ? { type: 'thinking_delta', thinking: piece } : { type: 'text_delta', text: piece } }
        if (gap > 0) {
          await Bun.sleep(gap)
        }
      }
      if (thinking) {
        yield { type: 'content_block_delta', index, delta: { type: 'signature_delta', signature: 'scripted' } }
      }
      yield { type: 'content_block_stop', index }
      index += 1
    }
    yield { type: 'message_delta', delta: { stop_reason: stop, stop_sequence: null }, usage: { output_tokens: Math.max(1, Math.ceil(written / 4)) } }
    yield { type: 'message_stop' }
  }
}

/** The pieces a streamed text arrives in: its words, each with the space after it, a long one in parts. */
function chunks(text: string): string[] {
  /** A word longer than this, as a line of text without spaces is, arrives in parts of it, as a model's tokens would. */
  const part = 12
  return (text.match(/\S+\s*|\s+/g) ?? []).flatMap((word) => word.match(new RegExp(`[\\s\\S]{1,${part}}`, 'g')) ?? [])
}

/** The names of the string properties `tool` takes: those it requires, or all of them where it requires none. */
function stringProperties(tool: OfferedTool): string[] {
  const properties = tool.input_schema?.properties ?? {}
  return (tool.input_schema?.required ?? Object.keys(properties))
    .filter((name) => (properties[name] as { type?: string } | undefined)?.type === 'string')
}

/** The name of the property a tool takes its command in, by the names tools give it; null for a tool that takes none. */
function commandProperty(tool: OfferedTool): string | null {
  return stringProperties(tool).find((name) => /^(command|script|cmd)$/i.test(name)) ?? null
}

/**
 * A call's input that runs `command`. Every other string the tool requires,
 * such as a title of the step, says the command's first line, as a model
 * that describes its step briefly would.
 */
function commandInput(tool: OfferedTool, step: Extract<Step, { run: string }>): Record<string, string | boolean> {
  const title = step.run.split('\n')[0]!
  const input: Record<string, string | boolean> = Object.fromEntries(stringProperties(tool).map((name) => [name, title]))
  input[commandProperty(tool)!] = step.run
  if (step.background) {
    input.background = true
  }
  if (step.service) {
    input.service = true
  }
  if (step.device !== undefined) {
    input.device = step.device
  }
  return input
}

/** What the request's last message says: a user's text, or a tool result's. */
function lastSaid(request: MessagesRequest): string {
  const last = request.messages?.at(-1)
  if (!last) {
    return ''
  }
  if (typeof last.content === 'string') {
    return last.content
  }
  return last.content
    .map((block) => block.text ?? (typeof block.content === 'string' ? block.content : JSON.stringify(block.content ?? '')))
    .join('\n')
}
