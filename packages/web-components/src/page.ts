import { createApp, type Plugin } from 'vue'
import ToastHost from '@jush-agent/web-ui/ui/ToastHost.vue'
import { applyProductAppearance, applyTranscriptTextSize, DEFAULT_ACCENT, DEFAULT_TRANSCRIPT_TEXT_SIZE, productAppearance } from '@jush-agent/web-ui/theme/productAppearance'
import { appThemeStore, followSystemTheme, themeModeSchema } from '@jush-agent/web-ui/theme/appTheme'

let ready = false

/**
 * Gives the page what its elements share, once: the toasts, in the page's
 * language of `text`, and the look the views take from the root element.
 */
export function preparePage(text: Plugin): void {
  if (ready) {
    return
  }
  ready = true
  createApp(ToastHost, { below: 0 }).use(text).mount(document.body.appendChild(document.createElement('div')))
  followLook()
}

/**
 * Jush's own look, light or dark as the root's `data-theme` says, or as the
 * reader's system is while the page gives it none.
 */
function followLook(): void {
  const root = document.documentElement
  for (const [axis, value] of Object.entries(productAppearance)) {
    root.setAttribute(`data-${axis}`, value)
  }
  applyProductAppearance({ tone: productAppearance.tone, accent: DEFAULT_ACCENT })
  applyTranscriptTextSize(DEFAULT_TRANSCRIPT_TEXT_SIZE)
  /** Ends the follow of the reader's system, which writes its mode on the root too; null while the page chose. */
  let stopSystem: (() => void) | null = null
  const take = () => {
    const theme = themeModeSchema.safeParse(root.dataset.theme).data
    if (theme === undefined) {
      stopSystem?.()
      stopSystem = followSystemTheme()
    } else if (theme !== appThemeStore.state.mode) {
      stopSystem?.()
      stopSystem = null
      appThemeStore.setMode(theme)
    }
  }
  take()
  new MutationObserver(take).observe(root, { attributes: true, attributeFilter: ['data-theme'] })
}
