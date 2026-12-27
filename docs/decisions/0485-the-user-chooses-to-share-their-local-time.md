---
status: accepted
---

# The user chooses whether to share their local time

Supersedes: 0362 (Each turn knows the user's time), that every turn carries the
block.

## Problem

Alex, in `Asia/Shanghai`, doesn't want model vendors or websites to learn where
Alex lives. Every turn still tells the model:

```text
Now: Tuesday, 2026-11-24 09:12 in the user's time zone, Asia/Shanghai (UTC+08:00).
```

The conversation's browser runs in the same zone, so any page the agent opens
reads it from `Intl.DateTimeFormat().resolvedOptions().timeZone`, even when the
browser runs on a server in another country. Nothing in Jush turns either off.

## Decision

Settings › Agent has a switch in its Context group, on until the user turns it
off:

```text
Context
┌──────────────────────────────────────────────────────────────┐
│ Share your local time                                  (●  ) │
│ Tells the agent the date, the time and your time zone, and   │
│ sets its browser to your time zone.                          │
├──────────────────────────────────────────────────────────────┤
│ Compact idle conversations                             (  ●) │
```

While it is off:

- **No turn gets the block**, not even one in UTC, and a persistent turn gets no
  reminder of the time. The model has no clock then. It runs `date` on a device
  when it needs one, which answers in that device's zone. A change applies from
  the next request. Blocks that a conversation already has stay in it, so its
  prompt cache holds.
- **The conversation's browser starts without `TZ`**, so its pages see the zone
  of the device it runs on. On the user's own computer, that can be the same
  zone. A browser that already runs keeps its zone until it starts anew, and so
  does one whose tabs the next release opens again, as with the color scheme.
  The browser's languages don't change.

Schedules still run in the user's zone, and history searches still read and show
times in it. The switch is about what Jush volunteers, not about what the
agent's own commands answer: a schedule's message still gives the clock time it
ran at, and `jush schedule` still names its zone.

### Design

```rust
// crates/web-api-protocol/src/settings.rs
pub struct Preferences {
    // …
    /// Absent means yes.
    pub share_local_time: Option<bool>,
}

// crates/command-protocol/src/invocation.rs
pub struct CommandLocale {
    pub time_zone: String,
    pub languages: Vec<String>,
    /// Absent, in a browser's record from before the setting, means yes.
    pub share_local_time: bool,
}
```

- The preference is the one owner of the choice. The page keeps reporting its
  zone, because schedules need it.
- The `user_time` source answers nothing while the preference is off.
- The browser starts on a device, which can't ask the backend, so the choice
  travels with the locale of every command. `time_zone` stays beside it for the
  commands that show the user times.
- The runner refuses a context field it doesn't know, so the wire's version
  rises to 74: an older runner is refused and updates itself.

## Spike

None.

## Prior art

- **Codex** has `include_environment_context_time`, on by default, which leaves
  the date and the time zone out of its environment context
  ([`config/mod.rs`](https://github.com/openai/codex/blob/main/codex-rs/core/src/config/mod.rs)).
  Jush has one switch for the model and the browser, because a user who keeps
  their zone from one would not expect the other to tell it.
- **Playwright** runs a browser in the machine's zone unless the script sets
  `timezoneId`
  ([Emulation](https://playwright.dev/docs/emulation#locale--timezone)), which
  is what the browser does here while the switch is off.

## Alternatives

- **Give UTC while the switch is off.** The model would still know the date, but
  the user asked for nothing to be told, and a model that reads only UTC takes it
  for the user's time.
- **Run the browser in UTC while the switch is off.** A zone that doesn't match
  the device's network address stands out to websites more than the device's own.
- **Stop the page from reporting its zone.** Schedules would run in UTC.
- **Two switches**, one for the model and one for the browser: two settings for
  one wish.

## Open questions

None.
