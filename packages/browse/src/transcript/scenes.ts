// The scenes `jush.transcript.run` plays (browse.md § The transcript's ruler): each
// is a conversation the scripted model writes and what its reader does
// meanwhile, in the running product. A scene says nothing of what the list
// should do: the rules judge every frame of it.
//
// A scene waits for what the list shows, such as its growth by so many
// pixels, never for time to pass, so the reader acts at the same point of
// the transcript however fast the machine is.
import type { Locator } from 'playwright'
import { PAGE_BLOCKS } from '@jush-agent/protocol'
import type { Lab, Scene, Watch } from '../jush/transcript'
import type { Answer } from '../model'

/** A conversation whose first turn has ended: a message and an answer of `parts` parts, drawn at once. */
export async function answered(lab: Lab, parts: number): Promise<void> {
  await lab.jush.model.answers([[{ say: lab.text.answer(parts) }]])
  await lab.jush.message(lab.text.sentence())
}

/** Queues `answers` and sends a message that starts their turn, without waiting for it. */
async function ask(lab: Lab, answers: Answer[]): Promise<void> {
  await lab.jush.model.answers(answers)
  await lab.jush.message(lab.text.sentence(), { wait: false })
}

/** A turn of `steps` commands with thinking before each, then an answer of `parts` parts streamed over `ms`. */
function work(lab: Lab, steps: number, parts: number, ms: number): Answer[] {
  return [
    ...Array.from({ length: steps }, (_, step): Answer => [
      { think: lab.text.paragraph(2), ms: 400 },
      { run: `sleep 0.2; seq 1 ${8 + step * 4}` },
    ]),
    [{ say: lab.text.answer(parts), ms }],
  ]
}

/** Turns the wheel over the transcript by `dy` pixels, down the list for a positive one. */
export async function wheel(lab: Lab, dy: number): Promise<void> {
  await lab.point()
  await lab.page.mouse.wheel(0, dy)
}

/** Playwright can scroll even a visible control to the center on a retry. Only the reader scrolls the transcript. */
function clickInPlace(control: Locator): Promise<void> {
  return control.click({ scroll: 'none' })
}

const COMMAND_BUTTON = '[data-transcript] [data-row-key] button[aria-expanded]'

/** In a scene with one command, its button is the last one that opens or folds a row. */
export function toggleCommand(lab: Lab): Promise<void> {
  return clickInPlace(lab.page.locator(COMMAND_BUTTON).last())
}

/** Separate rows to page through: a single long answer never crosses a page boundary. */
async function history(lab: Lab, pairs: number): Promise<void> {
  await lab.jush.model.answers([Array.from({ length: pairs }, () => [
    { think: lab.text.sentence() },
    { say: lab.text.sentence() },
  ]).flat()])
  await lab.jush.message(lab.text.sentence())
}

/** Reads back to a window separate from the latest page. */
async function firstPage(lab: Lab): Promise<Watch> {
  for (let part = 0; part < 3; part += 1)
    await history(lab, Math.ceil(PAGE_BLOCKS / 2))
  const seen = await lab.watch()
  const view = lab.page.locator('[data-transcript] .scroll-area-viewport').first()
  // Three pages of steps and the messages that began the turns.
  for (let page = 0; page < 4; page += 1) {
    const top = await view.evaluate((el) => el.scrollTop)
    if (top === 0)
      break
    await wheel(lab, -top)
    await seen.still()
  }
  await lab.page.waitForFunction(() => document.querySelector('[data-transcript] .scroll-area-viewport')?.scrollTop === 0)
  return seen
}

/** Opens the view again from memory or from disk, with or without a visit to another conversation. */
async function switchBack(lab: Lab, from: 'memory' | 'disk' | 'earlier' | 'refresh') {
  let seen: Watch
  if (from === 'earlier' || from === 'refresh') {
    seen = await firstPage(lab)
    await wheel(lab, 1330)
  } else {
    // The first turn can arrive as a page. The next is written while the
    // list is live, so its user message stays whole in the copy on disk.
    if (from === 'disk')
      await answered(lab, 1)
    await answered(lab, 18)
    seen = await lab.watch()
    await wheel(lab, -800)
  }
  const own = /\/chat\/([^/?#]+)/.exec(lab.page.url())![1]!
  const row = lab.page.locator(`[data-sidebar-id="${own}"]`).first()
  const kind = await row.getAttribute('data-sidebar-kind')
  await seen.still(300)
  const left = from === 'memory' ? null : (await seen.stop()).frames.at(-1)!
  if (from === 'refresh') {
    seen = await lab.cold()
  } else {
    await lab.page.locator(`[data-sidebar-kind="${kind}"]:not([data-sidebar-id="${own}"])`).first().click()
    await lab.page.waitForURL((url) => !url.pathname.endsWith(own))
    if (left) {
      // Hiding the page writes its copy, including messages sent here in
      // their whole form. A read from the server brings those messages light.
      await lab.jush.hide()
      await lab.jush.show()
      seen = await lab.cold()
      await seen.shown()
    }
    await row.click()
  }
  await lab.page.locator(`[data-transcript="${own}"] [data-row-key]`).first().waitFor({ state: 'attached' })
  await seen.still(1000)
  const recording = await seen.stop()
  if (left) {
    // The last view before navigating is the starting place on the new
    // page's clock. Only row keys, not a watch's text IDs, span pages.
    recording.frames.unshift({ ...left, t: 0, list: own, blocks: [] })
    for (const input of recording.inputs) {
      if (input.frame !== undefined) {
        input.frame += 1
      }
    }
  }
  return recording
}

/** An answer that arrives `lots` times, a few paragraphs at once each time, `gap` milliseconds apart. */
function bursts(lab: Lab, lots: number, gap: number): Answer {
  return Array.from({ length: lots }, () => [{ say: `${lab.text.prose(2 + lab.text.pick(3))}\n\n` }, { wait: gap }]).flat()
}

export const SCENES: Scene[] = [
  {
    name: 'follow-stream',
    about: 'A long answer streams under an earlier one while the reader watches its end.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ think: lab.text.paragraph(3), ms: 600 }, { say: lab.text.answer(18), ms: 8000 }]])
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'follow-steps',
    about: 'A turn runs eight commands with thinking before each, then answers, while the reader watches its end.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, work(lab, 8, 8, 3000))
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'follow-stream-slow',
    about: 'A long answer streams while the reader watches its end, on a machine six times slower.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await lab.cdp.send('Emulation.setCPUThrottlingRate', { rate: 6 })
      await ask(lab, [[{ say: lab.text.answer(18), ms: 8000 }]])
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'read-earlier',
    about: 'The reader scrolls up into the earlier answer while a new one streams below.',
    play: async (lab) => {
      await answered(lab, 14)
      const seen = await lab.watch()
      await ask(lab, [[{ think: lab.text.paragraph(3), ms: 600 }, { say: lab.text.answer(16), ms: 7000 }]])
      await seen.grown(200)
      await wheel(lab, -700)
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'read-streaming-reply',
    about: 'The reader scrolls up a little within the answer that streams, and reads it while it grows.',
    play: async (lab) => {
      await answered(lab, 8)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(20), ms: 9000 }]])
      await seen.grown(900)
      await wheel(lab, -300)
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'read-while-steps-fold',
    about: 'The reader reads the earlier answer while a turn below runs six commands and answers.',
    play: async (lab) => {
      await answered(lab, 14)
      const seen = await lab.watch()
      await ask(lab, work(lab, 6, 6, 3000))
      await seen.grown(60)
      await wheel(lab, -600)
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'small-scroll-up',
    about: 'The reader turns the wheel up by a few pixels three times while the answer streams, which keeps the end in view.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.prose(24), ms: 8000 }]])
      for (let turn = 0; turn < 3; turn += 1) {
        await seen.grown(250)
        await wheel(lab, -5)
      }
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'wheel-down-at-end-while-following',
    about: 'The reader turns the wheel down at the list\'s end, where it scrolls nothing, while an answer arrives in lots of six paragraphs.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [Array.from({ length: 8 }, () => [{ say: `${lab.text.prose(6)}\n\n` }, { wait: 500 }]).flat()])
      await seen.grown(300)
      // Between two lots, once the list has reached its end.
      await seen.still(100)
      await wheel(lab, 120)
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'arrow-up-while-following',
    about: 'The reader clicks in the list and presses the Up arrow once while the answer streams, then reads.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.prose(24), ms: 8000 }]])
      await seen.grown(300)
      // A click on the text gives the list the keys.
      await lab.point()
      await lab.page.mouse.down()
      await lab.page.mouse.up()
      // The key comes once the list glides again after the click, not in the moment it rests for it.
      await seen.grown(120)
      await lab.page.keyboard.press('ArrowUp')
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'scroll-up-and-back',
    about: 'The reader scrolls up while the answer streams, reads, and scrolls back down to its end.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(22), ms: 9000 }]])
      await seen.grown(400)
      await wheel(lab, -500)
      await seen.grown(400)
      await wheel(lab, 5000)
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'send-while-reading',
    about: 'The reader reads the earlier answer and sends a message from there.',
    play: async (lab) => {
      await answered(lab, 14)
      const seen = await lab.watch()
      await wheel(lab, -700)
      await seen.still(300)
      await ask(lab, [[{ think: lab.text.paragraph(2), ms: 500 }, { say: lab.text.answer(12), ms: 5000 }]])
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'open-row-while-following',
    about: 'The reader opens the command\'s row while the answer after it streams, and folds it again.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [
        [{ run: 'seq 1 40' }],
        // Even the whole answer leaves the command in view on a slow machine.
        [{ say: lab.text.prose(5), ms: 8000 }],
      ])
      await seen.grown(300)
      await toggleCommand(lab)
      // The row may already have opened by the time the click returns. The
      // answer growing below it says nothing about how far it opened.
      await lab.page.waitForFunction((selector) => {
        const button = [...document.querySelectorAll(selector)].at(-1)
        const row = button?.closest('[data-row-key]')
        return button?.getAttribute('aria-expanded') === 'true' && row
          && row.getBoundingClientRect().height >= button.getBoundingClientRect().height + 200
      }, COMMAND_BUTTON)
      await toggleCommand(lab)
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'click-text-while-following',
    about: 'The reader clicks on the earlier answer\'s text three times while a new answer streams.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(22), ms: 9000 }]])
      for (let click = 0; click < 3; click += 1) {
        await seen.grown(300)
        await lab.point()
        await lab.page.mouse.down()
        await lab.page.mouse.up()
      }
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'select-text-while-following',
    about: 'The reader drags over the text to select it while a new answer streams.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(22), ms: 9000 }]])
      await seen.grown(300)
      const box = (await lab.page.locator('[data-transcript]').first().boundingBox())!
      await lab.page.mouse.move(box.x + box.width / 2 - 100, box.y + box.height / 3)
      await lab.page.mouse.down()
      await lab.page.mouse.move(box.x + box.width / 2 + 100, box.y + box.height / 3 + 60, { steps: 8 })
      await seen.grown(200)
      await lab.page.mouse.up()
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'bursts-while-following',
    about: 'An answer arrives a few paragraphs at a time, each lot at once, while the reader watches its end.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [bursts(lab, 12, 350)])
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'bursts-while-reading',
    about: 'An answer arrives a few paragraphs at a time, each lot at once, while the reader reads the earlier answer.',
    play: async (lab) => {
      await answered(lab, 14)
      const seen = await lab.watch()
      await ask(lab, [bursts(lab, 12, 350)])
      await seen.grown(150)
      await wheel(lab, -600)
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'open-long-message',
    about: 'The reader scrolls up to a long message of theirs that the list folded, opens it, and folds it again from its end.',
    play: async (lab) => {
      await answered(lab, 8)
      await lab.jush.model.answers([[{ say: lab.text.answer(5) }]])
      await lab.jush.message(Array.from({ length: 70 }, () => lab.text.sentence()).join('\n'))
      const seen = await lab.watch()
      // The control of the reader's folded message, which opens it and folds it.
      const fold = lab.page.locator('[data-transcript] [data-row-key^="message:"] [aria-expanded]').last()
      const view = (await lab.page.locator('[data-transcript]').first().boundingBox())!
      const middle = view.y + view.height / 2
      await wheel(lab, (await fold.boundingBox())!.y - middle)
      await seen.still(300)
      await clickInPlace(fold)
      await seen.still(300)
      await wheel(lab, (await fold.boundingBox())!.y - middle)
      await seen.still(300)
      await clickInPlace(fold)
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'cut-while-following',
    about: 'The page loses its connection while the answer streams, and catches up when it is back.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(20), ms: 8000 }]])
      await seen.grown(300)
      await lab.jush.net.cut('/api/connect')
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'cut-while-reading',
    about: 'The page loses its connection while the answer streams and the reader reads the earlier answer.',
    play: async (lab) => {
      await answered(lab, 14)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(20), ms: 8000 }]])
      await seen.grown(200)
      await wheel(lab, -600)
      await seen.grown(200)
      await lab.jush.net.cut('/api/connect')
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'second-message-while-following',
    about: 'The reader sends a second message while the answer to the first streams.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(14), ms: 6000 }]])
      await seen.grown(300)
      await ask(lab, [[{ say: lab.text.answer(8), ms: 3000 }]])
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'second-message-in-short-list',
    about: 'In a new conversation, shorter than the view, the reader sends a second message while the first answer streams.',
    play: async (lab) => {
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.prose(5), ms: 5000 }]])
      await seen.shown()
      await seen.grown(60)
      await ask(lab, [[{ say: lab.text.prose(2), ms: 1500 }]])
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'nudges-up-at-rest',
    about: 'While an answer pauses, the reader turns the wheel up by ten pixels four times, a third of a second apart; then the answer goes on.',
    play: async (lab) => {
      await answered(lab, 12)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.prose(4), ms: 1200 }, { wait: 4000 }, { say: lab.text.prose(10), ms: 3000 }]])
      await seen.grown(150)
      // The pause: the list stands at its end, at rest.
      await seen.still(600)
      for (let turn = 0; turn < 4; turn += 1) {
        await wheel(lab, -10)
        await seen.still(300)
      }
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'cold-open-at-end',
    about: 'A conversation of formulas, code and tables is opened by its address, and shows its end.',
    play: async (lab) => {
      await lab.jush.model.answers([[{ say: Array.from({ length: 8 }, () => `${lab.text.paragraph()}\n\n${lab.text.formula()}\n\n${lab.text.code()}\n\n${lab.text.table()}`).join('\n\n') }]])
      await lab.jush.message(lab.text.sentence())
      const seen = await lab.cold()
      await seen.shown()
      await seen.still(1000)
      return seen.stop()
    },
  },
  {
    name: 'scroll-long-conversation',
    about: 'A long conversation of short turns and turns of work is opened afresh, and the reader scrolls it to its start and back with a trackpad.',
    play: async (lab) => {
      for (let turn = 0; turn < 6; turn++) {
        await answered(lab, 1)
      }
      for (let turn = 0; turn < 4; turn++) {
        await lab.jush.model.answers(work(lab, 2 + lab.text.pick(4), 6 + lab.text.pick(8), 0))
        await lab.jush.message(lab.text.sentence())
      }
      // The page opens it as one it holds nothing of, and reads its latest
      // blocks first: few enough here that the earlier ones arrive as a page
      // of their own once the first show, as in a transcript of thousands.
      // The page's copies on disk go too, or it would open from them; the
      // next scene starts from a new conversation, which has none.
      const first = /\/transcript\?latest=true&blocks=/
      let cut = 0
      await lab.page.route(first, (route) => {
        cut += 1
        return route.continue({ url: route.request().url().replace(/blocks=\d+/, 'blocks=12') })
      })
      let seen
      try {
        await lab.cdp.send('Storage.clearDataForOrigin', { origin: new URL(lab.page.url()).origin, storageTypes: 'indexeddb' })
        seen = await lab.cold()
        await seen.shown()
      } finally {
        await lab.page.unroute(first)
      }
      if (cut === 0) {
        throw new Error('The page opened the conversation without reading its latest blocks, so its earlier blocks never came as a page of their own')
      }
      await seen.still(500)
      await lab.point()
      // A trackpad's turns: many small ones, a frame or two apart.
      for (const way of [-1, 1]) {
        for (let turn = 0; turn < 160; turn++) {
          await lab.page.mouse.wheel(0, way * 60)
          await lab.page.waitForTimeout(24)
        }
        await seen.still(400)
      }
      return seen.stop()
    },
  },
  {
    name: 'back-through-history',
    about: 'The reader loads an earlier page, scrolls back to just above the end, then reaches the end as the list lets go of older rows.',
    play: async (lab) => {
      await history(lab, Math.ceil(PAGE_BLOCKS * 0.6))
      const seen = await lab.watch()
      const list = lab.page.locator('[data-transcript]').first()
      const view = list.locator('.scroll-area-viewport')
      const held = () => list.evaluate((el) => Number(el.dataset['transcriptBlocks']))
      const latest = await held()
      await wheel(lab, await view.evaluate((el) => el.clientHeight - el.scrollTop))
      await lab.page.waitForFunction((count) => Number(document.querySelector('[data-transcript]')?.getAttribute('data-transcript-blocks')) > count, latest)
      await seen.still()
      const earlier = await held()
      await wheel(lab, await view.evaluate((el) => el.scrollHeight - el.scrollTop - 1.5 * el.clientHeight))
      await seen.still()
      await wheel(lab, await view.evaluate((el) => el.scrollHeight))
      await lab.page.waitForFunction((count) => Number(document.querySelector('[data-transcript]')?.getAttribute('data-transcript-blocks')) < count, earlier)
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'read-across-page-end',
    about: 'The reader scrolls to the end of an older page and waits there for the next page.',
    play: async (lab) => {
      const seen = await firstPage(lab)
      const view = lab.page.locator('[data-transcript] .scroll-area-viewport').first()
      // Deliver the next page after the wheel has settled. The loading row
      // is visible at the end of this window, not the end of the transcript.
      await lab.jush.net.latency(800)
      const edge = view.locator('[data-row-key="history-after"]')
      await wheel(lab, await view.evaluate((el) => el.scrollHeight))
      await edge.waitFor({ state: 'attached' })
      await edge.waitFor({ state: 'detached' })
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'send-from-earlier-page',
    about: 'The reader sends a message from a page that does not reach the latest turn.',
    play: async (lab) => {
      const seen = await firstPage(lab)
      await ask(lab, [[{ say: lab.text.answer(4), ms: 2000 }]])
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'back-to-reading-place',
    about: 'The reader reads the earlier answer, opens another conversation from the sidebar and comes back.',
    play: (lab) => switchBack(lab, 'memory'),
  },
  {
    name: 'back-after-reload',
    about: 'The reader switches conversations, reloads the page, then returns to the one they were reading.',
    play: (lab) => switchBack(lab, 'disk'),
  },
  {
    name: 'back-to-earlier-page',
    about: 'The reader leaves a place several pages before the end, reloads another conversation, then comes back.',
    play: (lab) => switchBack(lab, 'earlier'),
  },
  {
    name: 'reload-earlier-page',
    about: 'The reader reloads while reading an earlier page, without switching conversations first.',
    play: (lab) => switchBack(lab, 'refresh'),
  },
  {
    name: 'phone-swipe-while-streaming',
    about: 'On a phone, the reader swipes up into the earlier answer with a finger while a new one streams, and flicks back down.',
    play: async (lab) => {
      await lab.jush.emulate({ device: 'iPhone 15' })
      // The page reads its system as it starts: the phone's list is the one a phone gets.
      await lab.page.reload()
      await answered(lab, 12)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(20), ms: 9000 }]])
      await seen.grown(300)
      const box = (await lab.page.locator('[data-transcript]').first().boundingBox())!
      const at = { x: Math.round(box.x + box.width / 2), y: Math.round(box.y + box.height / 2) }
      // A finger's drag down the screen, which scrolls up the list, then a faster one the other way.
      await lab.cdp.send('Input.synthesizeScrollGesture', { ...at, yDistance: 400, speed: 900, gestureSourceType: 'touch' })
      await seen.grown(300)
      await lab.cdp.send('Input.synthesizeScrollGesture', { ...at, yDistance: -2400, speed: 4000, gestureSourceType: 'touch' })
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'phone-taller-than-view-while-following',
    about: 'On a phone, a reply that streams brings paragraphs taller than the view at once, and streams on.',
    play: async (lab) => {
      await lab.jush.emulate({ device: 'iPhone 15' })
      await lab.page.reload()
      await answered(lab, 6)
      const seen = await lab.watch()
      await ask(lab, [[
        { say: `${lab.text.paragraph()}\n\n`, ms: 600 },
        { say: `${lab.text.prose(14)}\n\n` },
        { say: lab.text.prose(8), ms: 4000 },
      ]])
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'phone-hidden-while-following',
    about: 'On a phone, the page goes to the background while the answer streams, and comes back after it ended.',
    play: async (lab) => {
      await lab.jush.emulate({ device: 'iPhone 15' })
      await lab.page.reload()
      await answered(lab, 6)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(16), ms: 5000 }]])
      await seen.grown(300)
      await lab.jush.hide()
      await lab.jush.turn()
      await lab.jush.show()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'phone-touch-streaming-text',
    about: 'On a phone, the reader puts a finger on the text that streams, holds it while more text comes, and lifts it.',
    play: async (lab) => {
      await lab.jush.emulate({ device: 'iPhone 15' })
      await lab.page.reload()
      await answered(lab, 6)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.prose(40), ms: 12000 }]])
      await seen.grown(500)
      // The reply's last paragraph, where its text comes in. It is read in
      // one step in the page: the list draws it anew with each piece of
      // text, and a locator's element would be gone before it is measured.
      const text = await lab.page.evaluate(() => {
        const paragraphs = document.querySelectorAll('[data-transcript] [data-row-key] p')
        const box = paragraphs[paragraphs.length - 1]!.getBoundingClientRect()
        return { x: Math.round(box.left + 40), y: Math.round(box.top + 8) }
      })
      await lab.cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [text] })
      await seen.grown(120)
      await lab.cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'narrower-while-reading',
    about: 'The window gets narrower and wider again while the reader reads the earlier answer.',
    play: async (lab) => {
      await answered(lab, 18)
      const seen = await lab.watch()
      await wheel(lab, -800)
      await seen.still(300)
      await lab.jush.emulate({ viewport: { width: 980, height: 860 } })
      await seen.still(300)
      await lab.jush.emulate({ viewport: { width: 1280, height: 860 } })
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'narrower-while-following',
    about: 'The window gets narrower and wider again while the answer streams and the reader watches its end.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(22), ms: 9000 }]])
      await seen.grown(400)
      await lab.jush.emulate({ viewport: { width: 980, height: 860 } })
      await seen.grown(400)
      await lab.jush.emulate({ viewport: { width: 1280, height: 860 } })
      await lab.jush.turn()
      await seen.still()
      return seen.stop()
    },
  },
  {
    name: 'composer-grows-while-following',
    about: 'The reader writes six lines in the composer while the answer streams, so the dock grows over the list\'s end.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(22), ms: 9000 }]])
      await seen.grown(300)
      const composer = lab.page.getByRole('textbox').and(lab.page.locator('[data-composer]'))
      for (let line = 0; line < 6; line += 1) {
        await composer.pressSequentially(lab.text.sentence().slice(0, 20))
        await composer.press('Shift+Enter')
      }
      await lab.jush.turn()
      await seen.still()
      // The draft is the scene's own: the next conversation starts without it.
      await composer.fill('')
      return seen.stop()
    },
  },
  {
    name: 'hidden-while-following',
    about: 'The page goes to the background while the answer streams, and comes back after it ended.',
    play: async (lab) => {
      await answered(lab, 10)
      const seen = await lab.watch()
      await ask(lab, [[{ say: lab.text.answer(16), ms: 5000 }]])
      await seen.grown(300)
      await lab.jush.hide()
      await lab.jush.turn()
      await lab.jush.show()
      await seen.still()
      return seen.stop()
    },
  },
]
