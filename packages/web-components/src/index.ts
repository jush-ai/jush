// `@jush-agent/web-components`: a Jush agent's transcript as a standard custom
// element, for a program's page in any framework, or none:
//
// ```html
// <link rel="stylesheet" href="/assets/jush-web-components.css" />
// <script type="module" src="/assets/jush-web-components.js"></script>
// <jush-transcript></jush-transcript>
// ```
//
// It draws what the program gives it and asks no server for anything: the
// program's server forwards `@jush-agent/sdk`'s `conversation.events()`, and
// the program's page hands each to `show`.
//
// ```text
// show(event) --> ShownTranscript, which folds the events --> the views of
// history     --> older pages, whole blocks                   `web-ui`
// ```
//
// It renders in the page's own tree, without a shadow root, so its viewer and
// tips, which go to the body, keep the styles the stylesheet gives.

import { defineCustomElement, type App } from 'vue'
import { createPageI18n } from '@jush-agent/web-ui/i18n/text'
import { resolveLanguage } from '@jush-agent/web-ui/i18n/languages'
import type { ConversationEvent } from '@jush-agent/sdk'
import type { JushTranscript as Contract } from './jush-web-components'
import TranscriptElement from './TranscriptElement.vue'
import { ShownTranscript } from './shown-transcript'
import { preparePage } from './page'
import './style.css'

/**
 * The language the elements speak: the page's own `lang` when Jush speaks it,
 * else the first of the reader's that it does.
 */
const language = resolveLanguage('system', [document.documentElement.lang, ...navigator.languages].filter(Boolean))
const i18n = createPageI18n(language)

const TranscriptBase = defineCustomElement(TranscriptElement, {
  shadowRoot: false,
  configureApp: (app: App) => void app.use(i18n),
})

/** `<jush-transcript>` (`jush-web-components.d.ts`): it holds what it was shown, so it stays as it was when the page moves it. */
export class JushTranscript extends TranscriptBase implements Pick<Contract, 'show'> {
  readonly shown = new ShownTranscript()

  show(event: ConversationEvent): void {
    this.shown.take(event)
  }

  override connectedCallback(): void {
    preparePage(i18n)
    this.lang ||= language
    super.connectedCallback()
  }
}

if (!customElements.get('jush-transcript')) {
  customElements.define('jush-transcript', JushTranscript)
}
