---
status: accepted
---

# Recent Activity keeps projects in place and shows each list's latest day first

Supersedes: 0427 (A sidebar group sorts by recent activity on request), the
part that orders the projects in Projects by recent activity.

## Problem

Alex sorts Projects by Recent Activity. Alex keeps three projects in a fixed
order, *api*, *web* and *infra*, and finds them by where they are. A message
sent in *infra* moves *infra* to the top, and the next message in *api* moves
it again. The projects no longer stay where Alex put them.

Inside a project, Recent Activity lists the latest conversation first, but the
project still lists all of them. A project with forty conversations, of which
Alex used two today, takes the whole sidebar, and the projects below it are
out of sight.

## Decision

Projects stay in the user's order under every sort. Recent Activity sorts the
conversations inside each project, and the plain conversations, and shows the
latest day of each list first:

```text
 PROJECTS
 ▾ api                          ← the user's order, which a drag changes
   📌 Release checklist          ← pinned: always shown, in the user's order
   Cookie helper refactor       ┐ within a day of the latest conversation
   Compare laptop models        ┘ of the list
   ⌄ Show 3 More ●              ← the next day's count; the dot of hidden news
 ▾ web
   ...
```

* **A list** is the plain conversations, or one project's conversations.
  Each list has its own day, measured from its own latest unpinned
  conversation, so a project untouched for a week still shows the last day
  it was used.
* **The first day** shows the unpinned conversations whose activity is
  within 24 hours of the list's latest. Each **Show *N* More** shows another
  day: from the latest conversation still hidden, back 24 hours. *N* counts
  that day's conversations, so the row says what its click adds. The row
  leaves when nothing is hidden; there is no Show Less.
* **What stays in sight**: pinned conversations, and the open conversation,
  as a fold keeps it. While a hidden conversation has news, the row carries
  its dot after its words, as a folded project's row does (`groupDot`).
* **What resets**: folding the project, or the group, or changing the group's
  sort shows the first day again, and so does reloading the page. What Show
  More revealed is the page's, not the browser's.
* Show More is a row of the list: the arrows reach it, and Enter shows more,
  as a click does. Select Conversations on a project shows the whole project
  first, so the selection holds every conversation it names.
* Manual shows every row. A day's window would hide rows in the middle of
  the user's order.

### Design

```ts
// packages/web-ui/src/sidebar/group-conversations.ts
/** How many of `items`, in Recent Activity's order, `days` days show. */
export function recentShown(items: readonly SidebarConversation[], days: number): number

// packages/web-ui/src/sidebar/list-model.ts
export type ListEntry =
  | { kind: 'conversation'; id: string; projectId: string | null }
  | { kind: 'project'; id: string }
  | { kind: 'more'; id: string; projectId: string | null }
```

`AppSidebar` keeps how many days each list shows, by project ID, `null` for
the plain conversations, in memory. `listLines` takes how many rows each list
shows and lists the rest only as the Show More line.

## Spike

None.

## Prior art

* [T3 Code](https://github.com/pingdotgg/t3code) sorts projects and threads
  by separate settings (`SidebarProjectSortOrder`, which offers `manual`, and
  `SidebarThreadSortOrder` in `packages/contracts/src/settings.ts`). Its
  sidebar lists the first 10 settled threads and a *Show N more* row that
  adds 25 at a time, with a chevron pointing down, and keeps the thread the
  page shows in the list when it is past the cut
  (`apps/web/src/components/Sidebar.tsx`). The count resets when the
  project's scope changes.
* Slack's sidebar keeps the sections in the user's order and sorts the
  channels inside a section.

Jush departs from T3 Code in one way: it measures a day of activity rather
than a count of rows, so a busy day shows all of its conversations and a
quiet project shows its last day.

## Alternatives

* **A fixed count, such as five rows.** A busy day would be cut in the middle,
  and the cut would fall at a different place every time a row is added.
* **Show More shows the whole list.** One click would bring back the long list
  this hides.
* **Keep what Show More revealed per browser.** Then every reload would show
  the long list, and the compact list would be gone for good after one click.

## Open questions

None.
