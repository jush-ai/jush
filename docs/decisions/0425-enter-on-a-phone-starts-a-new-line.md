---
status: accepted
---

# Enter on a phone starts a new line unless the user chooses Send

## Problem

Alex writes a request to the agent on a phone: a sentence, then a list of
three steps. At the end of the sentence Alex taps the keyboard's return key
for the list, and the half-written request goes to the agent at once.

In the composer and every other message field, Enter outside a code block
sends, and Shift+Enter starts a line. An on-screen keyboard has no
Shift+Enter, so on a phone a message can hold no second line outside code.
The keyboard's key even says Send (`enterkeyhint`), so the user cannot type
a line break at all.

## Decision

On a phone, Enter in a message field starts a new line by default, as
Shift+Enter does on a computer, a list item's or a quote's marks continued.
The send button sends. A new preference, **Enter on a phone**, in Settings ›
Agent › Messages, under *Enter while the agent works*, gives back Enter that
sends:

```text
Messages
  Enter while the agent works          [ Steer | Queue ]
  Steer sends to the running turn. ...

  Enter on a phone                     [ New line | Send ]
  Only on a phone. On a computer, Enter always sends and Shift+Enter
  starts a new line.
```

* The row names the phone, since it shows and can be searched on a
  computer too, where it changes nothing.
* A segmented control names both outcomes, as the row above it does, so
  neither state reads as a double negative ("Enter sends" turned off).
* With New line, the keyboard's key says return (`enterkeyhint="enter"`);
  with Send it says Send, as today.
* Code between fences is unchanged: Enter starts a line there either way,
  and ⌘/Ctrl+Enter sends.
* A phone is the phone layout, a page narrower than 768 px
  (`ui/phone.ts`), the one switch for touch behavior. An iPad keeps the
  computer's keys.
* Every field the message editor makes follows it: the composer, a
  message's edit and a comment's field.

### Design

The preference is the account's, beside `send_while_running`, so it reaches
every phone the user signs in on:

```rust
// crates/web-api-protocol/src/settings.rs
/// What Enter does in a message field on a phone. Absent means new line.
#[serde(rename_all = "snake_case")]
pub enum EnterOnPhone {
    NewLine,
    Send,
}

// Preferences and PreferencesPatch
pub enter_on_phone: Option<EnterOnPhone>,
```

The page reads it as `preferences.enterOnPhone` and provides it to the
message editors (`message-editor/enter-on-phone.ts`), as the failure
records' Resume at preference is provided. The editor's Enter asks it at
each press with the layout of that moment, so a preference changed on
another device, or a window narrowed past the phone's width, takes effect
on the next key. A page or a backend from before this change meets an
absent field and reads New line; an older page ignores the field.

## Spike

None: the keymap already has Shift+Enter's behavior to reuse, and the
preference follows `send_while_running`'s path end to end.

## Prior art

* [Open WebUI](https://github.com/open-webui/open-webui/blob/f8e9e6cef585b4bb83029d717ac4bef47ddb2a28/src/lib/components/chat/MessageInput.svelte)
  sends on Enter only when the page is not on a mobile touch device; on a
  phone Enter always starts a line, with no setting.
* [LibreChat](https://github.com/danny-avila/LibreChat/blob/b3701195f68d16235f869d5ad83e0fd2b5adffb7/client/src/hooks/Input/useTextarea.ts)
  has *Press Enter to send messages*, one switch for every device, with
  ⌘/Ctrl+Enter sending when it is off.
* Telegram's *Send by Enter* and WhatsApp's *Enter is send* are per-device
  switches, off by default on a phone.

Jush follows Open WebUI's default and the messengers' choice, and departs
from LibreChat's single switch: a computer's Enter keeps sending, since
⌘/Ctrl+Enter there already sends the other way while the agent works.

## Alternatives

* **No setting, as Open WebUI.** A user who sends short messages from a
  phone loses the one-tap send of today.
* **A switch, *Enter sends on a phone*.** Off means a new line only by
  implication; the segmented control says it.
* **Kept in the browser, as a device's notification settings are.** Each
  phone and each reinstall of the web app would ask again, and the row
  would show on a computer with a value that is not the phone's.
* **Send by default.** Keeps today's behavior, which leaves a phone user
  without line breaks until they find the setting.

## Open questions

None.
