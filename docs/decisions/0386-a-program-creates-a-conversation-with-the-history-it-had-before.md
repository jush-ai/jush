---
status: proposed
---

# A program creates a conversation with the history it had before

## Problem

Alex's team chat program moves its agents from an older system to Jush.
Each chat group has a conversation there: the group `release-planning`
asked for a checklist yesterday, the agent ran commands, answered, and
compacted twice. The older system stops tonight, and a one-time import
creates a Jush conversation for each of its thousands of groups. Today
each starts empty: tomorrow the agent knows nothing of the checklist, the
decisions, or the commands it ran, and the group explains it all again;
nothing the groups said before can be read or searched in Jush. Nothing
lets a program give a new conversation the history its agent had, and a
history can be hundreds of megabytes.

## Decision

A program creates a conversation with a history: the blocks it had, in
Jush's own transcript form, the form `history.block` answers. The agent
reads them as its own earlier history from its first turn on, and the
conversation is an ordinary one after: it compacts, forks, searches and
reads as any other. Converting another system's records into that form is
the program's part; Jush takes its own form alone.

```ts
const conversation = await core.conversations.create({
  id, title: 'release-planning', target, model, systemPrompt, commands,
  history: blocks, // an array or an async iterable of transcript blocks
})
```

* The blocks are the main agent's, oldest first, the whole history: those
  before a compaction boundary are read, searched and forked as a
  conversation's own are. The model reads them from
  the last compaction boundary or clear on, as it reads its own: the
  summary, the messages and answers after it, and each call of a tool
  the conversation does not give it, such as `shell_exec`, as the text
  `[called shell_exec {"command":"ls"}: …output…]`, as it reads the calls
  of a tool removed since. Its first turn tells it the context it works in
  now, its directory, time and instructions, since what the history last
  told it differs.
* A block keeps its id and its time, and the history its order: the
  transcript, `core.history.search` and a fork's `before` find them as
  they were. Jush derives what it derives of each block as it stores it,
  the request and the run it belongs to, from the blocks before it; the
  values given are not read.
* What the history names keeps its number: the files its messages carry
  are the conversation's attachments under their numbers, `a7` still
  names the same file, and the commands and attachments made after go on
  past the largest number the history names, as a fork's go on from its
  source's.
* The history ran elsewhere, so it adds nothing to `core.usage.report`,
  `core.commands.history` or the conversation's running commands.
* The blocks are sent as they are read and stored in batches, so a history
  of any length takes little memory in the program or the core.
* The conversation appears once its whole history is stored, as a fork's
  destination does: a refused or failed request leaves nothing, a crash
  leaves nothing the next start keeps, and a repeated request with the
  same id answers the conversation it made, its history as it is. An
  import that stopped runs again from its start.
* While its history is stored, the id is the creation's: another creation
  of it, a plain one included, answers 409 `id_unavailable`, as during a
  fork.
* `firstMessage` runs after the history, as the next message would.

The SDK exports `blockSchema`, which checks a block's form before it is
sent. A block Jush refuses names its place in the history and why, and
creates nothing:

* a field Jush's form does not have, or a value it does not take, such as
  text with an unpaired UTF-16 surrogate, which no UTF-8 text holds;
* an id another block of the history has;
* a tool call, a vendor's step or a picture's copy still under way, whose
  end would never come: the program ends it, such as a call with
  `status: 'error'` and a text that says the old system stopped; a copy
  still being made the core would make again from the device;
* a blob a block names that the core does not hold, a medium's or a
  shell call's file copies: the program puts the bytes first with
  `core.upload`, whose blob is named by the bytes' SHA-256, as a block
  names it, within the day before the creation, which an upload keeps its
  blob for;
* a number past the integers a page reads exactly, such as a command
  `9223372036854775807`;
* a thinking block in a page's light form, whose text was withheld: the
  program reads it whole with `history.block`;
* a block with `entries`, Jush's own record of a vendor's session, which
  no client receives;
* two files under one attachment number.

### The design to build from

* The web API: `POST /conversations` with `content-type:
  application/x-ndjson` takes the `CreateConversation` on its first line
  and one block on each line after, and answers as the JSON form does
  (201 created, 200 for the id it made before, 409 for an id taken). A
  refused block answers 400 `invalid_body` naming its place. The body has
  no limit and is read a line at a time; a line is held whole until it is
  parsed, so one is at most 25 MiB, the largest file Jush takes, which no
  block comes near, since a block names its media and holds none of their
  bytes.
* The route parses the lines and hands the core batches of about 8 MiB
  over a channel of one, then the history's end; a body that breaks off
  sends no end, and the core creates nothing.
* The SDK: `ConversationOptions` gains `history?: Iterable<Block> |
  AsyncIterable<Block>`, the protocol's `Block`; with one, `create` sends
  the lines as it reads them, a body `fetch` takes as half duplex. The SDK
  exports `blockSchema`.
* The core (`crates/core/src/conversation/earlier_history.rs`): one
  creation at a time per id in the process, a fork's included, under the
  gate forks took, now named for both. It checks the request as a creation
  does and resolves its target, then reserves the id in the control store:
  a row of `conversation_history_creations`, in the transaction that finds
  no record, no other reservation and the workspace. A plain creation, a
  fork and another process see the row as they see a fork's, and a
  collection of the owner's blobs reads the database it names as a
  conversation's. Then it removes a database an earlier attempt left,
  checks each block, places it in its request and its run as storing them
  one by one would (`Placing`, which `set_runs` now uses too), finds the
  blobs each batch names, and saves the batch: the first as the root's
  first checkpoint, idle, as a fork's seed is (`initialize_root`, which
  forks use), each after appended to it (`extend_root`). Then it writes
  the attachments and the sequences, and the record publishes the
  conversation in the transaction that deletes the row. A refusal or a
  failure removes the database and the row; a start removes those a crash
  left.
* The root starts with the request's model, or, with none, the last
  block's, as a fork's destination keeps its seed's.
* The control store gains the table `conversation_history_creations`, an
  id a row, which a history step adds to a core of 0.2.6371.

## Spike

The points the design was not sure of, each run from the SDK on Bun and
Node with a scripted model:

* **What the model reads.** A history of a summary, then a message with an
  image and a file, a `shell_exec` call, a call of another tool that
  returned an image, and a conversation Jush made: the first turn's
  request held the summary, the message's image, the `shell_exec` call as
  `[called shell_exec …]`, and a context block naming the new directory.
  The other tool's image reaches the model as `[image/png]`, as any call of
  a tool the agent lacks does; the page shows it.
* **What stays a conversation's own.** The file `a3` the history named was
  the conversation's: the agent's `jush attachment download a3` fetched it,
  and its command took number 2, past the 1 the history named. The search
  found the history's texts at their own times in June; a fork before the
  first new turn held the 21 blocks, one through an old answer 5. On a
  model with a small window the next turn compacted first. The usage
  report held nothing of the conversation before its first turn.
* **Size.** A history of 9,220 blocks and 616 MB of JSON was stored in 3.9
  seconds; the core's memory rose from 55 to 120 MB, and the database took
  68 MB. Its first turn compacted, as any history over the threshold does,
  and read the last summary.
* **Many conversations.** 17,000 conversations of six blocks each, eight
  at a time, took 389 seconds, about 44 a second, with the core at most
  at 245 MB. Each conversation's database takes about 200 KB however small
  its history, 4.7 GB for all. A core of 17,000 conversations opens in
  about 5 seconds with a product state of 8.5 MB, lists them in 5
  seconds, and answers `core.history.search` in 16 to 50 ms once its
  indexer caught up; in the minutes the indexer reads the new
  conversations, a search waits behind it, 22 seconds once.
* **A creation cut short.** A program that went away mid-history left
  nothing: the core closed, and the creation, given no end, removed its
  database. A core killed mid-history left a database of 22 MB and its
  reservation; the next start removed both, and the same creation run
  again stored the history whole.
* **Another creation meanwhile.** A plain creation of the id while its
  history streamed answered 409 `id_unavailable`, and the history's
  creation went on, or, refused, left nothing. Without the reservation, the
  plain creation's conversation lost its database either way.
* **A slow source.** A history whose blocks came every 100 ms was created
  in 81 seconds; with the lines held until a chunk filled, the core had
  answered 408 after its minute without bytes.
* **Refusals.** An unknown field, a duplicate id, an executing call, a
  picture still being copied, a number past the safe integers, a blob the
  core does not hold, a thinking block in light form, two files under one
  number, an unpaired surrogate and entries were each refused with their
  block's place, and none left a conversation or a file. A reply's
  `<attachment id="a9" />` made the next upload `a10`.

## Prior art

* OpenAI's Conversations API creates a conversation with `items`, the
  messages and tool calls it starts with, at most 20, and adds more with
  `conversations.items.create`, 20 at a time
  ([Create a conversation](https://developers.openai.com/api/reference/resources/conversations/methods/create/)).
  Jush takes the whole history in one request, which publishes the
  conversation only once all of it is stored.
* LangGraph's `threads.create` takes `supersteps`, a thread's state
  updates, "for copying a thread between deployments"
  ([ThreadsClient.create](https://reference.langchain.com/python/langgraph-sdk/_async/threads/ThreadsClient/create)).
* OpenCode's `session import` takes the JSON its `session export` writes,
  its own form ([CLI](https://opencode.ai/v2/docs/cli/commands/)), as Jush
  takes the form its history answers.

## Alternatives

* **A neutral form of messages and calls that Jush converts**: a second
  form of one history, which loses what Jush's blocks say, such as a
  compaction's summary, a steer or a resume, and which a program reading
  Jush's history back could not give again.
* **Jush reading the older system's records**: Jush would know another
  system's storage, which only the program knows.
* **Adding history to a conversation that exists**: it would change what a
  working agent holds, under its running turn; a move happens once, as the
  conversation is created.
* **The old calls as calls of Jush's `shell`**: they would name commands
  Jush never ran, with no output to read; the model reads them as text, as
  it reads any call of a tool it does not have.
* **A summary alone**: a history of one compaction boundary is one, which
  this takes; the turns after the summary are what the agent was doing.
* **A gate in the process alone, without a row**: a plain creation would
  have to wait on it, another process would not see it, a collection of
  blobs would not read the unpublished database, and a crash would leave a
  database no start could tell from a conversation's.

## Open questions

None.
