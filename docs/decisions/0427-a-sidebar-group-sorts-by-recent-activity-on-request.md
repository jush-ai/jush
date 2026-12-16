---
status: accepted
---

# A sidebar group sorts by recent activity on request

## Problem

Alex started *Rate limit retry policy* three days ago and has gone back to it
every day since. Since then Alex has started five short conversations, and each
new one went to the top. *Rate limit retry policy* is now sixth. The sidebar
keeps the order the user set, and new conversations go first. Activity never
moves a row, so a conversation that is still in use sinks under the one-off
questions. Projects work the same way: the project Alex works in today stays
where it was added, under projects Alex has not opened in weeks.

The search window's recent list and Send to Conversation already show the most
recently active conversation first. Only the sidebar does not.

## Decision

Each group's label, **Conversations** and **Projects**, gets a menu. Right-click
the label, or long-press it on a phone, to open it:

```text
 CONVERSATIONS            ┌──────────────┐
                          │ Fold         │
                          │ Sort By    ▸ │ ┌───────────────────┐
                          └──────────────┘ │ ✓ Manual          │
                                           │   Recent Activity │
                                           └───────────────────┘
```

* **Manual** is the order the sidebar has today, and it stays the default.
  New rows go first, and a drag or Alt+↑↓ moves a row.
* **Recent Activity** lists the conversation the user last sent to first. In
  Projects, it also lists first the project with that conversation. Activity is
  the conversation's `updatedAt`, which the backend sets when the user sends a
  message or switches where the conversation runs. An agent's answer, a
  schedule's wake or a subagent never changes it, so rows do not jump while
  agents work.
* Pinned conversations stay above the others in the user's order under either
  sort, and can still be dragged. Pinning is how a user fixes a row's place,
  as in Reminders and Notes. Unpinned rows, and projects, in a group sorted by
  Recent Activity cannot be dragged and do not move with Alt+↑↓.
* Each group has its own sort. Fold is in the menu because the label's click
  already folds the group; a menu that held Sort By alone would be a submenu
  with nothing beside it.

### Design

The sort is a view preference of this browser, kept next to the folded groups
in the local preferences (`jush.preferences.<user>`):

```ts
// packages/web-ui/src/sidebar/group-conversations.ts
export const SIDEBAR_SORTS = ['manual', 'recent'] as const
export type SidebarSort = (typeof SIDEBAR_SORTS)[number]
export type SidebarSorts = Partial<Record<SidebarGroup, SidebarSort>>

// packages/web/src/state/local.ts
sidebarSorts: z.partialRecord(z.enum(SIDEBAR_GROUPS), z.enum(SIDEBAR_SORTS)).optional()
```

`AppSidebar` takes `v-model:sorts`. `plainConversations` and `projectGroups`
sort by it. `reorderPeers` returns no peers for a row that its group's sort
places, so a drag does not pick it up and Alt+↑↓ does nothing. The backend's
order and its `/sidebar/reorder` stay unchanged: Manual still reads them,
and a switch back to Manual shows the user's order as it was.

A browser with no stored sort, or one that stored a value this page does not
know, gets Manual, which is the order it showed before.

## Spike

None.

## Prior art

* Apple Reminders, Sort By: Manual next to the computed orders. Dragging is
  manual sorting.
* Apple Notes: pinned notes stay above the list under every sort.
* Slack's sidebar: each section can sort by most recent activity.
* ChatGPT, Claude and Codex list conversations by recent activity and offer
  no manual order. Jush keeps its manual order as the default and adds recent
  activity as a choice.

## Alternatives

* **Recent Activity for everyone, no choice.** The users who arranged their
  sidebar would lose their order.
* **Let activity reorder the manual list.** Then a drag places a row only until
  the next message, and Manual would no longer be manual.
* **A setting in Settings.** It is harder to find than the label it changes,
  and it cannot give each group its own sort.
* **Keep the sort in the account.** Folds are kept per browser; a view setting
  that follows a different rule would surprise the user.

## Open questions

None.
