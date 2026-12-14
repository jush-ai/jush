---
status: proposed
---

# A swipe right anywhere on a phone pushes the conversation aside to the sidebar

Supersedes: the phone part of `SidebarLayout`'s design, that only a swipe from
the screen's left edge opens the sidebar's drawer, and that the drawer slides
in over the conversation under a scrim covering the whole screen.

## Problem

Alex holds a phone in one hand and reads a conversation. To reach another
one, Alex swipes right with the thumb from the middle of the screen, as in
ChatGPT, Telegram or Slack. Nothing happens: the sidebar opens only from a
swipe that starts within 16 px of the left edge, which a thumb in a case
rarely hits. On Android with gesture navigation it never opens that way,
because a swipe from the left edge is the system's Back, which no page can
hold off. So Alex reaches up to the button at the top left each time.

Starting the drawer from anywhere is not enough on its own. The drawer
slides in over the conversation, which stays still: a finger that starts
200 px from the edge pulls a drawer whose edge stays 200 px behind it, and
nothing under the finger moves with it.

## Decision

On a phone, a finger that moves right anywhere on the main pane pushes the
pane aside, and the sidebar comes in beside it, as one strip:

```text
 reading                    swiping right              open
┌──────────────────┐     ┌─────────┬────────┐     ┌─────────────┬────┐
│ ≡  Conversation  │     │ Sidebar │ ≡  Con │     │ Sidebar     │ ▒▒ │
│                  │     │         │        │     │             │ ▒▒ │
│ reply …          │ ──▶ │         │ reply  │ ──▶ │             │ ▒▒ │
│                  │     │         │        │     │             │ ▒▒ │
│ [ composer     ] │     │         │ [ comp │     │             │ ▒▒ │
└──────────────────┘     └─────────┴────────┘     └─────────────┴────┘
                          both follow the finger   the pane's edge stays,
                                                   dimmed; a tap brings
                                                   it back
```

- **The pane moves with the finger.** The sidebar, 85% of the screen and at
  most 320 px, and the main pane slide together by the finger's travel: what
  the finger touched stays under it.
- **The open sidebar leaves the pane's edge in view**, dimmed. A tap on it,
  a swipe left on it or on the sidebar, Escape and Back bring the pane back,
  sliding the same way.
- **The swipe settles by the drawers' rule** (`finger-drag.ts`): past 30% of
  the sidebar's width or with a flick it opens, otherwise it springs back,
  and the lift clicks nothing.
- **What is under the finger comes first.** The pane takes a move right only
  when nothing under the finger, or around it inside the pane, takes it:
  - A box whose `touch-action` keeps sideways moves for itself, such as a
    picture in the media viewer or a device's screen (`touch-none`).
  - A box that scrolls sideways and is not at its start, such as a code
    block, a table or the tab strip scrolled along. At its start a move right
    scrolls nothing, so the pane takes it.
  - A text field being edited, where the finger moves the caret.
  - Text selected on the page, whose handles the finger may hold, and a menu
    or dialog over the page, which a long press may open while the finger is
    down.

  A touch the browser has started to scroll stays the scroll's.
- **The screen's left edge** still opens the sidebar whatever is there: its
  touch scrolls nothing (`phone-page.ts`).
- **Reading:** a touch that pushes the pane aside is no action in the
  conversation, so a conversation the unread entry shows stays unread (0344).
  Any other touch in the conversation is one, counted at its lift.
- **The button** at the top left stays: a gesture shows nowhere on screen.
- **A computer** is unchanged.

### Design

`SidebarLayout` keeps one number for where the strip stands, `--reveal`, the
px of the sidebar in view: its width while open, 0 while closed, and the
finger's travel during a swipe. The sidebar stands at `--reveal` minus its
width and the main pane at `--reveal`. The scrim stays over the whole frame,
under the sidebar, and moves with the pane by `--reveal`, so it covers only
the pane's edge whatever the page's own layers stack; its shade is
`--reveal` over the sidebar's width. A closed sidebar is inert and hidden
once it has slid out, and the pane at rest has no transform, so what it
lays out as fixed stays the screen's.

`finger-drag.ts` gains what a drag from anywhere needs:

```ts
export interface FingerDragOptions {
  // … as today
  /** Whether the drag may take the pane now, asked at the finger's first clear move. */
  allows?(): boolean
}

/**
 * Whether `target`, or a box around it inside `within`, takes a move of the
 * finger along `way` itself.
 */
export function takesMove(target: Element, way: 1 | -1, within: Element): boolean

/** Whether a drag holds its pane now. */
export function fingerDragHolding(): boolean
```

A touch whose first clear move the browser can no longer cancel is
scrolling, and stays the scroll's.

`packages/web`'s reading counts a touch in the conversation at its lift,
unless a drag held a pane then (`fingerDragHolding`), in place of the
screen-edge test.

## Spike

None: the drag, its settling and its scrim are today's, and only where a
touch may start and what moves change.

## Prior art

- **Bluesky** ([`src/view/shell/index.tsx`](https://github.com/bluesky-social/social-app/blob/main/src/view/shell/index.tsx))
  opens its drawer from a swipe anywhere (`swipeEdgeWidth` is the window's
  width), slides the screen with it on iOS (`drawerType: 'slide'`), and lets
  a child that scrolls sideways hold the drawer off. It waits for more travel
  on Android before it takes a move, because a slow carousel swipe opened the
  drawer there before the native scroll claimed it. Jush decides at the first
  clear move as today, from what is under the finger, which a page knows at
  once.
- **iOS 26** adds `interactiveContentPopGestureRecognizer` to
  `UINavigationController`: a swipe right anywhere on the content goes back
  a level, where only the edge did before. The sidebar is the level above
  the conversation.
- **Android's** `DrawerLayout` opens from the edge only, and since gesture
  navigation it has to peek before it can be dragged, because the edge is
  Back's ([Handling gesture conflicts](https://medium.com/androiddevelopers/gesture-navigation-handling-gesture-conflicts-8ee9c2665c69)).
  A page cannot exclude the edge from Back as an app can.

## Alternatives

- **The drawer over the conversation, from anywhere.** What the finger
  touched stays still while a drawer comes from far away: a remote control,
  not a drag. Bluesky keeps it on Android; the push is the same drag on
  both, and every phone is a phone to Jush.
- **A wider edge, such as 40 px.** Still missed by a thumb in a case, and
  still Back on Android.
- **A list of components that opt out.** `touch-action` already says which
  boxes keep a move for themselves (`base.css`), and a scroller's position
  says whether it can take one: a new component needs no new mark.

## Open questions

- 0179 proposes that a swipe from the left edge drags a phone's overlay aside
  to the conversation. Built, it takes its moves before the pane by the rule
  above; until then, a swipe on an overlay pushes the pane aside with it.
