---
status: accepted
---

# Attachments offer Download apart from preview

Supersedes: nothing. Extends 0032 (The viewer shows the attachment) and
0187 (An audio attachment shows its waveform). Keeps the iPhone gestures
and Home Screen behavior of 0159.

## Problem

Alex plays `intro.mp3` on a phone but can't save it. A shared video has the
same problem. The arrow beside `guide.pdf` opens Safari's PDF viewer instead
of saving the file. And the copy Alex sent from a laptop is just a name on
this phone: pressing it does nothing.

## Decision

Press the file to preview it. Press Download to save the stored copy under
its file name, without leaving the conversation.

```text
[ Play  intro.mp3     0:12  Download ]
[       ||||||||||||||||||           ]

[ PDF   guide.pdf           Download ]

                       [ Download  Close ]
            image or video
```

Audio keeps its seek bar. Images and videos offer Download in the viewer,
not on each thumbnail. A long press on an image is still the system's.
A share offers the same action for the files it already shows.

The web page supplies the browser download address for its own blob route.
The preview requests a media type. Download omits it so the same route
answers with `Content-Disposition: attachment`. The browser streams the
file. On the iPhone and iPad Home Screen the share sheet still gets the
typed file. Device files keep their own download addresses.

A sent file keeps its conversation attachment number (`attachmentId?:
string`) apart from the capsule's position in a message. The owner's page
can resolve its original by digest. The viewer uses that original, not
an image resized for the model. Other files open through the existing
`attachment` intent with `{ id, name, size, url }`, or download directly
if no plugin handles the intent. A share has no such access to the owner's
uploads. Nothing new is stored or sent. Older pages and records still work.

## Spike

In Safari on a simulated iPhone, the same arrow saved a ZIP file but
opened a PDF inline. The blob route already sends untyped requests as
attachments. No new server or runner operation is needed.

## Prior art

[Zulip's viewer](https://github.com/zulip/zulip/blob/main/web/src/lightbox.ts#L348-L362)
uses a [download route](https://github.com/zulip/zulip/blob/main/zerver/views/upload.py)
for uploads. [Mattermost's file attachment](https://github.com/mattermost/mattermost/blob/master/webapp/channels/src/components/file_attachment/file_attachment.tsx)
separates opening the preview from downloading. Jush uses the same split
with two forms of one address, within the current page's permissions.

## Alternatives

- Rely on long press. A waveform and a video player have no system action
  to save their source file.
- Fetch the entire file into JavaScript before saving it. That makes a
  large download depend on the phone's available memory.

## Open questions

None.
