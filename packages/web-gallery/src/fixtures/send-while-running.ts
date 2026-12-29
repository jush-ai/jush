import { reactive } from 'vue'
import { IDLE_COMPACTION_CONTEXT } from '@jush-agent/protocol'
import { DEFAULT_SEND_WHILE_RUNNING, type SendWhileRunning } from '@jush-agent/web-ui/agent/send-way'
import { DEFAULT_ENTER_ON_PHONE, type EnterOnPhone } from '@jush-agent/web-ui/agent/message-editor/enter-on-phone'
import type { IdleLifetime } from '@jush-agent/web-ui/settings/types'

/**
 * The gallery's stand-in for the user's message preferences:
 *
 * - What Enter does while the agent works, and on a phone.
 * - Whether a turn its offline device stopped resumes by itself once the
 *   device is back.
 * - Whether a turn a restart of Jush stopped resumes by itself once Jush is
 *   back.
 * - Whether a turn a usage limit stopped resumes by itself once the limit
 *   resets.
 * - Whether the agent and its browser learn the user's local time.
 * - Whether an idle conversation compacts before its prompt cache expires,
 *   and for which least lifetime.
 *
 * There is one value each for every specimen, so the choice made in the
 * settings specimen is what each composer's Enter does and what each failure
 * record's Resume at checkbox shows, as the product's preference reaches
 * every conversation.
 */
export const galleryMessages = reactive<{
  sendWhileRunning: SendWhileRunning
  enterOnPhone: EnterOnPhone
  resumeAfterRestart: boolean
  resumeAtRetry: boolean
  shareLocalTime: boolean
  compactIdle: boolean
  idleLifetime: IdleLifetime
  /** The least context, in tokens, of a conversation that compacts while idle. */
  idleContext: number
}>({
  sendWhileRunning: DEFAULT_SEND_WHILE_RUNNING,
  enterOnPhone: DEFAULT_ENTER_ON_PHONE,
  resumeAfterRestart: true,
  resumeAtRetry: false,
  shareLocalTime: true,
  compactIdle: false,
  idleLifetime: '1h',
  idleContext: IDLE_COMPACTION_CONTEXT,
})
