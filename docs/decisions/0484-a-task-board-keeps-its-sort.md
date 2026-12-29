---
status: accepted
---

# A task board keeps the sort the user gave it

Supersedes: 0424 (A workflow can define a task board), that a sort lasts only
as long as the table that shows it.

## Problem

Alex sorts the task board by **Status** to see what is blocked. Alex looks into
another conversation, comes back and opens the board: it is in the order the
rows were added again. A reload does the same, and the board embedded in a
reply never had the sort of the window beside it. Each table on the page holds
its own sort in memory, and it is gone with the table.

In a project with a worker pool it is worse. Every conversation of the project
shows the same board, and each shows it in another order.

## Decision

A sort belongs to the board, as its rows do. The board looks the same wherever
it is opened: in its window, in a reply, after a reload, in another
conversation of the pool, and on another device.

* A click on a column's header sorts at once, as before: ascending, descending,
  and back to the order the rows were added. A sort that cannot be stored goes
  back to what it was, with a message.
* The sort stays when the rows change or are cleared, and when the workflow
  pauses the board.
* A sort by a column that the workflow no longer has shows the rows in the
  order they were added. It applies again if the column comes back.
* The headers of a board without rows do not respond, because there is nothing
  to sort.
* The agent never sees the sort. `jush board list` lists the rows in the order
  they were added.

### Design

```rust
// crates/shared-types/src/board.rs
pub enum BoardSortDirection { Asc, Desc }
pub struct BoardSort { pub column_id: String, pub direction: BoardSortDirection }

pub struct ConversationBoard {
    // …
    /// Absent: the order the rows were added.
    pub sort: Option<BoardSort>,
}
```

* `conversation_boards` and `project_boards` get a column `sort_json`, null
  until the user sorts the board. The board's record exists since its first
  row, so a sort only updates it.
* `PUT /conversations/:id/board/sort { sort }` stores the sort of the board the
  conversation shows: its own, its pool's, or, in a subagent's conversation,
  that of the conversation it came from. The backend then sends the metadata to
  the pages that show the board, as it does after `jush board set`.
* The page shows the sort over the metadata it holds until the backend's
  arrives, as it does for a paused schedule.
* When a project turns its worker pool on, or two projects merge, a board that
  moves takes its sort along.

A board stored before this has no sort. An older page ignores the new field.

## Spike

None.

## Prior art

* GitHub Projects, Linear, Notion and Airtable store the sort with the view on
  the server, so it is the same in every browser.
* Finder keeps a folder's sort with the folder.

## Alternatives

* **Keep it in the browser, as the sidebar's sorts are (0427).** Another device
  would show another order, and so would another tab: each tab writes the
  browser's preferences whole, and the last one to write wins.
* **Keep it with the conversation's windows (0311).** The conversations of a
  worker pool would still show their one board in different orders, and a phone
  writes no windows.
* **A sort for each user.** Every board has one user today.

## Open questions

None.
