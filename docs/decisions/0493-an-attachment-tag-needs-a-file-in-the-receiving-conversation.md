---
status: accepted
---

# An attachment tag needs a file in the receiving conversation

Supersedes: 0469 (A message between agents carries the attachments it names),
the rule that a tag for a missing file stays as written.

## Problem

Alex sends a map to a writer. It is `a1` there. A designer reports a revised
map as `<attachment id="a1" />` without uploading it. The writer can now
download the old map as the revision. The same thing happens when the
revision exists but a completion notice cannot copy its attachment record.

## Decision

Keep the words of the message. Keep a tag only for a file carried into the
receiving conversation. For example, if the designer has only `a2`, and the
writer receives it as `a5`, the model reads:

```text
Map: [Attachment unavailable]. Key: <attachment id="a5" />.
```

The marker is plain text, not a link, a number or a new kind of attachment.
A bare `a1` stays text. The rule applies to the same tags as before, including
repetitions, tags with other attributes, inline examples and code. It doesn't
change how a local reply, a user's file or a schedule's own prompt is read.

- Keep one parser in `conversation_attachments`. It gives the full tag and
  the ID's span. `tagged(text)` returns a `Tagged` message. Its `numbers()`
  selects the files and `renumbered(&numbers)` replaces just the ID on a
  match and the whole tag on a miss. A match requires the sender's row and
  the number returned by storing or finding its blob at the destination.
  Repeated IDs in a tag and overlapping or nested tags are ambiguous. Mark
  the whole span unavailable. Never resolve a miss against the destination's
  numbers.
- Use the same rewrite for briefs, sends, reports, requested replies and
  answers carried by schedules. A missing sender row is a miss even if no
  file in the message could be carried. Keep existing refusal and retry
  behavior on storage errors. Where a notice must go on without its files,
  use the rewrite with an empty map, never the original tags. A failed read
  is not proof that a file is absent. A title or error quoted in a message
  doesn't carry files. Use the same empty map for that quotation, including
  in a deletion notice.
- Keep the result at the existing handoff point. Retry a prepared message
  as prepared. Don't reinterpret a tag that already has the recipient's
  number. There is no change to the wire format, the database, old pages
  or runners. An old prepared payload or a transcript may lack evidence of
  which file the writer meant. Don't rewrite it retroactively.

This checks the identity of the attachment record. It doesn't read the bytes
again, guarantee a future download or interpret a number in prose.

## Spike

With two real conversations and different first files, a missing tag let the
reader download its own file. A real upload arrived under a different number
and downloaded the right file. A mixed message renumbered both references to
the same upload but kept an unknown tag. Refusing an insert at the reader
left the sender's tag in a requested reply even though the copy failed.
Giving out an occupied number also returned success without writing a row.
An ignored insert can stand for an earlier copy only if the number already
names the same blob.

## Prior art

[JupyterLab's attachment resolver](https://github.com/jupyterlab/jupyterlab/blob/88e8203f85997960fa3f6f0a20b7eb7e6921bf49/packages/attachments/src/model.ts#L355-L377)
looks in the cell's own model. A miss renders as a broken image rather than
falling back to the parent resolver.
[VS Code's notebook editor](https://github.com/microsoft/vscode/blob/97b635a8255ca02a193f0b871d14739430fa1589/extensions/ipynb/src/notebookAttachmentCleaner.ts#L253-L303)
marks missing references. Jush changes the outgoing copy instead: the same
spelling can be valid for a different file after the message crosses over.

## Alternatives

- **Reject the entire message on a missing file.** A report could wait
  indefinitely for a file that was never uploaded, hiding the useful text.
- **Keep the number with a warning.** A later upload could make it valid,
  and copying the tag alone would lose the warning.

## Open questions

None.
