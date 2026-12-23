---
status: proposed
---

# The attachment commands are a plugin

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): `jush attachment`
  becomes a built-in plugin that a program's core has too, not a part of Jush's
  server.

This is the first half of 0443's seventh package. 0456 is the second.

## Problem

An agent has two reasons to use `jush attachment`:

- **It gives the user a file.** `jush attachment upload report.pdf` copies the
  file into the conversation, and the reply shows it with
  `<attachment id="a3" />`. Only Jush's own pages draw that tag. In a program's
  chat, the user reads the tag as text.
- **It fetches a file the user sent.** A user sends `orders.csv`. The model sees
  `<attachment id="a1" name="orders.csv" … />`, and no command can read the file
  before `jush attachment download a1` writes it on the device.

The core has both as commands of its own, so each program gets the first
whether its chat can show the tag or not. If the core dropped the group, no
program's agent could open the file its user sent.

## Decision

`jush attachment` becomes a built-in plugin, `attachments`, as `jush file` is
one. It is always on, so a user of the web app sees no change. The agents of a
program keep both commands, too, until 0443's ninth package makes the built-in
plugins packages that a program chooses.

The core keeps the attachments themselves: their numbers, their bytes, and the
files that messages and tool results carry.

### What the core gains

Two port messages, which any plugin can send from a command:

```ts
// Copies a file of the command's device into the conversation.
const { attachment } = await call.ask({ type: 'attach_file', path: 'report.pdf' })
// { id: 'a3', name: 'report.pdf', mediaType: 'application/pdf', size, blob, … }

// Writes an attachment on the command's device, under the first free name.
const { path } = await call.ask({ type: 'save_attachment', id: 'a1', directory: '.' })
```

- Both stream between the device and the core's store, without a size cap, as
  the commands do today.
- A relative path starts at the command's working directory. Any other request
  gives an absolute path. Without a device in the message, the file is on the
  device the request is of: a command's own, and otherwise the conversation's
  primary one.
- A file with the same bytes as an attachment answers that attachment.

A program's plugin can then send a file to its own chat, with no tag for the
user to read:

```ts
async run({ file }, call) {
  const { attachment } = await call.ask({ type: 'attach_file', path: file })
  await chat.sendFile(attachment.name, await core.blob(attachment.blob))
}
```

### What the model reads

The guide in Jush's system prompt has a sentence on how to deliver a file. It
moves into the plugin's line of the capability index, so an agent without the
command no longer reads it. The words of both commands stay.

A conversation can narrow the group, for example with
`commands: ['attachment upload']`. Its line then names the command alone, as the
line of every narrowed group does, and the agent reads how to deliver a file in
the command's `--help`.

### What stays for later

When a reply ends, the core copies the pictures it shows from the device into
the conversation, so that a page can draw them. That is part of the page, and
leaves with 0443's eleventh package.

### Data

Nothing stored changes. A conversation whose `commands` list names `attachment`
keeps the group.

## Spike

None run. Read in the code before writing:

- Uploads, a tool's pictures and `jush attachment upload` number attachments
  through one function
  (`crates/core-device-access/src/attachments.rs`), which stays.
- A plugin's leaf already runs with the device and the working directory of its
  command.

## Prior art

- The Claude API's
  [code execution tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/code-execution-tool)
  keeps the two directions apart from what a client shows: a `container_upload`
  block gives the container a file, and a file that the code writes comes back
  as an ID, which the application downloads and shows as it likes.
- Demi, on Jush's `legacy` branch, has no attachment command. Each application
  registered its own.

`attach_file` follows the first: it answers an ID and the bytes' address, and
says nothing of how the user sees the file.

## Alternatives

- **Move the group to Jush's server**, as 0443 planned. Every program whose
  users send files would have to write `download` again.
- **Keep `download` in the core and move `upload`.** A plugin cannot add a
  command to a group of the core, so one of the two would need a new name.
- **Write a sent file on the device at once.** The device may be away, and most
  images and PDFs are read by the model from the message, not from the disk.

## Open questions

None.
