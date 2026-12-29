// What passes through the page is `@jush-agent/sdk`'s, as JSON the page need
// not read, so a page's code needs no package of the SDK for its types.

/** Reads a transcript as `conversation.history` of `@jush-agent/sdk` does. */
export interface TranscriptHistory {
  /** What `conversation.history.transcript(node, page)` answers. */
  transcript(node: string, page: object): Promise<object>
  /** What `conversation.history.block(node, block)` answers. */
  block(node: string, block: string): Promise<object>
}

/**
 * `<jush-transcript>`: the transcript of one agent of a conversation, as the
 * events shown to it say it, read-only.
 */
export interface JushTranscript extends HTMLElement {
  /**
   * Shows one of the events of `conversation.events()`, in their order. A
   * new loop's events may follow an earlier one's, as after the page
   * connects again; a loop of another agent shows that agent instead.
   */
  show(event: object): void
  /**
   * Reads what the events left out: absent, the view offers no older part,
   * and a long block shows what the events brought of it.
   */
  history?: TranscriptHistory
  /**
   * Where the browser loads a file of a message from, by its SHA-256, and
   * the media type it is shown as; absent, a file shows as its name.
   */
  fileUrl?: (sha256: string, mediaType: string) => string
  /**
   * Where the browser loads the document of a widget from, by its id, such
   * as `w1`; absent, a widget shows as its line's text.
   */
  widgetUrl?: (id: string) => string
}

/** A click on a subagent: `node` is its id, as `subagents.of(conversation).events(node)` takes it. */
export type JushAgentEvent = CustomEvent<{ node: string }>

declare global {
  interface HTMLElementTagNameMap {
    'jush-transcript': JushTranscript
  }
  interface HTMLElementEventMap {
    agent: JushAgentEvent
  }
}
