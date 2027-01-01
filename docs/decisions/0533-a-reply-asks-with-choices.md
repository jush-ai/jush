---
status: accepted
---

# A reply asks with choices the user clicks

Supersedes: 0182 (A reply offers the user's likely next messages), its switch:
suggested replies become one of the three values of Quick Replies.

## Problem

The agent ends a long reply with three things it needs from Alex: whether to
delete the old endpoint, which of two names to use, and which platforms to
build for. They stand in three places of the text. Alex scrolls to find each,
then types "1. delete it, 2. the second name, 3. only Linux" and hopes the
numbers match. A question Alex overlooks stays unanswered, and nothing on
screen says so.

## Decision

**With Quick Replies set to To-Dos, the agent puts the options of a question
right after it, the user answers by a click, and a chip over the input counts
the questions still open.**

### The setting

Settings › Agent › Messages has one row in place of the Suggested Replies
switch. Both ways answer the agent by a click, so the user has one of them or
neither:

```text
Quick replies                  [ Off | Suggested Replies | To-Dos ]
Suggested Replies offers likely replies after an answer. To-Dos counts
the questions the agent asks, which you answer by picking an option.
```

In Chinese the row is 快捷回复 and its values are 关闭, 简易回复 and 通知待办.

- **Off**: neither.
- **Suggested Replies**: as today. It is the default, and what a user who never
  changed the switch or left it on has.
- **To-Dos**: the questions this record describes, and no suggested replies, so
  the small model is not asked for any.

A user who turned Suggested Replies off has Off. A change applies from the
agent's next request. Questions already asked stay and can be answered whatever
the setting is.

### What the agent writes

```text
Should I also delete the old endpoint?
<choices>
<option>Yes, delete it</option>
<option>Keep it for now</option>
</choices>
```

- Each option is a few words the user would say back.
- It serves any question the user answers by choosing, not only a
  confirmation. One option is enough.
- `<choices multiple>` lets the user pick several.
- The tag holds only options. The question is the Markdown block right before
  it: a paragraph, a heading or a list item's text.
- The agent adds no "Something else": the page always does.

### What the user sees

The user replies; they do not fill in a form. There are no radio buttons,
checkboxes, frame or Done button:

```text
  Should I also delete the old endpoint?
  ( Yes, delete it )  ( Keep it for now )   Something Else…   ×

  Which platforms should I build for?
  (#Linux#)  (#macOS#)  ( Windows )   Something Else…   ↶

  What should the new page be called?
  ( Overview )  ( Today )   Something Else…   ×

  [ ? 2 To-Dos ]              <- click: the next open question
  +----------------------------------------------------------+
  | [ v 1 Answer × ]  Ask anything…                     ( ^ ) |
  +----|-----------------------------------------------------+
       `- click: the next answer; ×: removes them all
```

- **When a question opens.** Once the turn that wrote it has ended, however it
  ended. Until then its options show dimmer, in their final place and size, and
  cannot be clicked, and the chip does not count them: a later part of the reply
  may still ask more.
- **The to-dos chip** stands over the input, where Resume does, and counts the
  conversation's open questions. The input itself holds only what its message
  sends: the answers. A click on the chip goes to the first, the next click to
  the next, and after the last to the first again, marking each as the comments
  pill does (0189). It leaves out an answered question, and goes when none is
  open. A question far back in a long conversation counts too, and is read in
  when its turn comes.
- **Answering.** The options are replies ready to say. A click says one, which
  lights; the others stay, and a click on one says it instead. *Something Else…*
  becomes a field for text and files, which sends as a side question's
  follow-up does. Its words are the answer as they are written, in place of the
  lit reply, so a message sent by hand never leaves them behind.
- **Answering with several.** With `multiple`, each click adds a reply to the
  answer or takes it out, and the user's own words stand beside them. The
  question has no button to confirm or send: the first click answers it, and
  the count goes down.
- **Undo.** Once a question is answered, the × at its row's end becomes Undo,
  which takes the answer back: the question is open and counted again. A click
  on the lit reply of a single choice does the same. The user's own words go
  back into their field, so none are lost.
- **An answer waits in the draft** as a comment does, on every page of the
  conversation. The answers pill counts and steps through them, and its × takes
  them all back.
- **Sending by itself.** An answer that leaves no open question in the whole
  conversation sends the message at once, with every waiting answer. So a lone
  question takes one click, and after hours of work the user steps through all
  that piled up and sends it as one message. Nothing is sent by itself while:
  - the composer holds text, a file or a comment, which would go half written;
  - another question's own words are still being written;
  - an edit of a sent message is open.

  The user then sends by hand, as always. What is written stays while
  the question is scrolled away.

  Two answers never send by themselves, and the composer's send button sends
  them: one to a question with `multiple`, since no click says that it is the
  last, and a change of an answer already given.
- **Sending some.** The user may send by hand at any time. A question without an
  answer stays open and counted, and can be answered later.
- **The ×** at a question's right end ignores it: it leaves the count and no
  longer holds back the others. Its options stay clickable, and answering it
  still works. The × never sends, even on the last open question; the user then
  sends the waiting answers by hand.
- **After sending**, the question keeps its replies, the said one lit, and takes
  no click;
  the user corrects it by a message or by editing the sent one. The message's
  bubble shows each question with its answer, as it shows a comment.
- **While the agent works** on a later turn, an answer steers or waits in the
  queue, as the user's setting for a message says.
- **Regenerate, an edit or a version switch** that replaces a reply takes its
  questions and their waiting answers along (0189).
- **A shared page and a subagent's transcript** show the options without
  letting anyone answer.

### What the model reads

With To-Dos set, the main agent's context gets one entry. A subagent gets
none, because its replies go to an agent:

```text
Ask the user about each thing you leave for them to decide; do not only mention
it. When they can answer by choosing, put the options right after the question,
each a few words they would say back to you:
<choices>
<option>Yes, go ahead</option>
<option>Not yet</option>
</choices>
`<choices multiple>` takes several picks. The page adds a field for any other
answer. The user can answer once your turn ends.
```

An answer reaches it as a comment does, the question quoted and the picks after
it, several as a list:

```text
> Should I also delete the old endpoint?

Yes, delete it
```

### Design

An answer is a comment that stands on a question. It therefore needs no second
path through the draft, the queue, the transcript, the bubble or an edit:

```rust
// crates/shared-types/src/comment.rs
pub enum CommentOn {
    // …
    /// The choices `number`, from 1, of a text block of the agent's reply.
    Choices { block_id: BlockId, number: u32 },
}

pub struct Comment<Stage: CommentStage> {
    // …
    /// The options picked, in their order; empty for a comment that is no
    /// answer and for an answer in the user's own words alone.
    pub picked: Vec<String>,
}

// crates/web-api-protocol/src/conversations.rs
pub struct ConversationMetadata {
    // …
    /// The questions of ended turns on the root's path that no sent message
    /// answers, in reading order.
    pub unanswered_choices: Vec<UnansweredChoices>,
}

pub struct UnansweredChoices {
    pub block_id: BlockId,
    pub number: u32,
    /// The composer does not count it, and it can still be answered.
    pub ignored: bool,
}

// crates/web-api-protocol/src/settings.rs
pub struct Preferences {
    // …
    /// In place of `suggested_replies`. Absent means `Suggested`.
    pub quick_replies: Option<QuickReplies>,
}

pub enum QuickReplies {
    Off,
    Suggested,
    Todos,
}
```

- **The answer's anchor.** `quote`, `start` and `end` are the question's; with
  nothing before the tag, they are the options'. `content` holds the
  user's own words. An answer holds a pick, content or, with `multiple`, both.
- **Who knows what is open.** The backend does, because a page holds only a part
  of a long conversation. As a block is saved, `name_block` lists the choices a
  text holds and the choices a message answers, beside the attachments it lists
  now. The page takes away those answered in its draft, on their way or in the
  queue.
- **What is stored.** The conversation's database gets a table for each of the
  two lists and one for the ignored questions, all empty after the migration:
  no older reply has the tag. A fork copies them. A migration turns the stored
  preference `suggestedReplies` into `quickReplies`: `false` becomes `off`,
  `true` becomes `suggested`.
- **Reading the tag.** The page's Markdown reader gets a block for it, and the
  backend's the same rule, as for an attachment's line. A tag in code is code.
  An unfinished tag stays hidden while the reply streams; one that never closes,
  or holds no option, shows as the text it is.
- **Telling the agent.** The entry joins the root's `node_capabilities` block,
  whose differences already announce a capability that comes or goes in the
  middle of a conversation without changing the system prompt.
- **On screen.** `web-ui` gets `ChoicesBlock.vue`, which `StreamedMarkdown`
  places as it places a credential's card, and `CountPill.vue`, which the
  comments, the answers and the to-dos share. Each reply keeps its room in every
  state.

## Spike

Whether models write the tag where it belongs. Claude Sonnet 5.6, GPT-6.3 Astra
and Gemini 4 Neon each wrote the final reply to invented tasks with the entry
among their instructions.

- Over ten tasks, all three put each tag right after its question, used
  `multiple` only where several picks made sense, asked nothing where nothing was
  open, and kept an example of the tag in a code block.
- In one of the ten, two of the three only mentioned a leftover of the work and
  asked nothing. The entry's first sentence was added for that. Over eight new
  tasks, four of them with leftovers, all three then asked about every leftover
  and about nothing else.

- The options first read as labels of actions, such as "Upgrade all three and run
  the tests". Asking for the words the user would reply with did not change
  that. Asking for a few words, with two spoken examples in place of "First
  option", did: "Keep both", "Yes, remove one".

Each model wrote the replies of a run in one answer, not at the end of real
work, so the running product still has to confirm it.

## Prior art

- **Codex** asks through a tool,
  [`request_user_input`](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/handlers/request_user_input_spec.rs),
  with two or three options, and its client adds the free-form one. Its
  [terminal overlay](https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/request_user_input/mod.rs)
  steps through the questions, and the last one submits all the answers.
- **OpenCode**'s
  [`question` tool](https://github.com/sst/opencode/blob/dev/packages/core/src/tool/plugin/question.ts)
  has `multiple` and also adds "Type your own answer" itself.
- **Cline**'s
  [option buttons](https://github.com/cline/cline/blob/main/apps/vscode/webview-ui/src/components/chat/OptionsButtons.tsx)
  and **Roo Code**'s
  [suggestions](https://github.com/RooCodeInc/Roo-Code/blob/main/webview-ui/src/components/chat/FollowUpSuggest.tsx)
  stand under the question in the chat, and a click sends one at once.

Jush takes the added free-form answer, `multiple` and the one-click answer. It
departs in that the questions stand in the reply's own text rather than in a
tool's call: each keeps the explanation around it, the turn ends instead of
waiting, and a question can be left for later.

## Alternatives

- **A tool that asks**, as Codex and OpenCode have. The questions would stand
  apart from the text that explains them.
- **Two switches**, with suggested replies left out only under a reply that
  asks. What stands under a reply would change from one reply to the next, and
  the user would have two settings for one wish.
- **Radio buttons, checkboxes and Done**, in a frame under each question. It was
  built first and read as an exam to fill in, not as a talk.
- **The replies on the user's side**, at the right, as support chats place
  them. On a wide page they stand far from their question.
- **Only the said reply, the others faded.** To change an answer, the user had
  to find that a click on it brings the others back, and a question with several
  lines of replies left an empty space.
- **A send button beside the replies of `multiple`.** It confirmed what was lit,
  a step that says nothing while other questions are open, and a second place to
  send from beside the composer's when none is.
- **A field to add words to a picked option.** With one question, the click
  sends at once and leaves no moment to write. Something Else covers it.
- **Letting the user pick while the reply still streams.** The first of three
  questions would look like the only one.
- **Sending once the questions of one reply are answered.** During hours of work
  the questions spread over many replies, and each reply's last answer would
  send a message of its own while the user is still going through the rest. A
  question that no longer matters is ignored by its ×.
- **Dropping the unanswered questions after a send.** The count exists so that
  none is overlooked.

## Open questions

None.
