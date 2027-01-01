import type { Block } from '@jush-ai/protocol'
import { demoModel, inRequests } from './blocks'

const minutesAgo = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString()

/** The reply whose questions the specimens answer. */
export const ASKING_REPLY_ID = 'choices-reply'

/** Long work that left three things to the user: two single choices, and one that takes several. */
export function askingConversation(): Block[] {
  return inRequests([
    {
      type: 'user', id: 'choices-question', turnId: 'choices-turn', createdAt: minutesAgo(190), model: demoModel,
      content: [{ type: 'text', text: 'Rework the ledger app: the data layer, the export and the sign-in page.' }],
      preamble: null,
    },
    {
      type: 'text', id: ASKING_REPLY_ID, createdAt: minutesAgo(5), endedAt: minutesAgo(5), model: demoModel,
      text: `The data layer, the export and the sign-in page are done, and all 212 tests pass. Three things are yours to decide.

**1. The old CSV export.** Nothing calls it now that the new one covers every column. Should I delete it?

<choices>
<option>Yes, delete it</option>
<option>Keep it for one more release</option>
</choices>

**2. Amounts.** The ledger stores four decimal places. How many should the lists show?

<choices>
<option>Two, as on a receipt</option>
<option>Four, as stored</option>
</choices>

**3. Builds.** Which platforms should the release build for?

<choices multiple>
<option>Linux</option>
<option>macOS</option>
<option>Windows</option>
</choices>`,
    },
  ])
}
