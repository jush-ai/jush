---
status: accepted, superseded in part by 0410
---

# A document opens in its preview

## Problem

A reply links `notes.md` at line 40. Clicking it opens the file in Files as
its Markdown source, though every other Markdown file opens rendered. The
user picks Preview, and the next link to a line opens source again. The same
happens after the user chooses Source once for any file: every Markdown, SVG
and HTML file opened later, in Files, in another device's file or in an
attachment, opens in Source until Preview is chosen again. The view seems to
switch by itself, and a reader who opened a document to read it has to switch
it back.

The rendered document is also held to 860px in the middle of a window that
can be twice as wide, with empty bands on both sides.

## Decision

- Every Markdown, SVG and HTML file opens in Preview: a file opened from a
  link, from the tree, from Search in Files or as an attachment, with a line
  or without.
- Source is chosen for the file shown. It holds while that file shows, and
  the address records it, so Back to it shows it in Source again. The next
  file opens in Preview.
- A line the file was opened at is scrolled to and marked in the text when
  Source shows. Preview shows the document from its start.
- The rendered document fills the view's width, as its code and text do.

The File view's data names `view` only for Source: `?tab=file&path=…&view=source`.
The page's memory of the last choice (`fileView`, and the attachment tab's
own) is removed. An address written by an older page with `view=preview`
reads as Preview.

## Spike

None.

## Prior art

- GitHub shows a Markdown file rendered, and a link to a line of it as
  plain text. Jush departs: a link to a line opens the rendering too.
- Obsidian and Typora open every document in its reading or rendered view,
  whatever the last document showed.
- VS Code keeps the source and the preview as two editors, never switching
  one into the other.

## Alternatives

- Keep the last choice for the page's lifetime: a choice made for one file
  changes the next one, which is the switch the reader did not ask for.
- Scroll the preview to the line: the rendering keeps no map to source lines.
  It could, by marking each block with its first line as it renders, but
  nothing asks for it yet.

## Open questions

None.
