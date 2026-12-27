---
status: proposed
---

# A device takes the agent's input as a person gives it, by a switch

## Problem

Alex tests an app's gestures on a rack of phones. The agent's input is a
machine's: a tap lifts the moment it lands, always in the exact middle, and
every swipe is a straight line at one speed, however far it goes. A list that
glides too far, a button that a slightly long press turns into a menu, or a
double tap that Android ignores because its taps are too close never shows in
such a test. A text arrives at once, so a search that runs at each letter is
never seen between letters.

## Decision

Settings › Simulators has one switch, **Human input**, off until the user turns
it on:

```text
Simulators
+------------------------------------------------------------+
| Human input                                          [off] |
| The agent and Skydive tap, swipe, and type with a person's |
| timing and movement. Applies to devices opened from now on.|
+------------------------------------------------------------+
```

It holds for each simulator and phone from the moment it is opened until it
closes, or is opened again. The agent has no command for it, and learns that it
is on from what `open` prints:

```text
$ jush mobile open 192.0.2.10:5555
m1  Rack 4 · Android 16 · 706×1568 · adb serial 192.0.2.10:5555 · human input, seed 2891975303
```

While it is on, the agent's taps, swipes and typing go in with a person's timing
and ways, both from commands and from a program that operates the device's
surface, such as Skydive. The user's own input in the Simulators window is never
changed.

| Input | While it is on |
| --- | --- |
| Tap | Held for 40 to 130 ms, mostly about 75. On an element, it lands around the middle, a little below it, with a deviation of at most 8 points, inside the element and on no control in it. A tap given as x and y lands there exactly |
| Double tap | 60 to 140 ms between the two |
| Long press | 80 to 300 ms longer than the phone's own setting for one |
| `swipe` | A flick: it speeds up, and lifts at 60 to 90% of its highest speed |
| A program's drag or scroll | Fast first, then slower, then 50 to 150 ms of rest before it lifts. The farther, the longer |
| Any way of a finger | Bows 2 to 10% of its length to one side, and ends exactly where it was asked to; a position every 8 ms |
| Keys | Each held for 40 to 110 ms, mostly about 190 ms after the one before, and longer after a space: about 55 words a minute |
| Text no US keyboard types | Two to four characters at a time, mostly half a second apart, as an input method gives them |

The seed repeats a run: the same actions in the same order after
`open 192.0.2.10:5555 --seed 2891975303` get the same values. With the switch
off, `--seed` is refused, since there is nothing to repeat. `type --replace`
still sets the text at once.

The switch is about how Jush's own commands behave, not a guard: an agent with a
shell can still run `adb shell input tap`, which goes in at once.

### Design

- `human.rs` draws every value and gives the input through the `touch`, `key`
  and `insert` that each `Device` already has, so it holds for every platform.
  A driver adds only how long its long press is.
- The switch travels with every command as the locale and the color scheme do:
  `CommandContext.settings` holds what each plugin keeps under the value
  `command_settings`, here `{"mobile":{"humanInput":true}}`. `open` therefore
  runs on the device itself, also on a restricted one, whose commands cannot
  reach the backend. A command keeps the setting its job started with.
- The runner refuses a context field it does not know, so the wire's version
  rises to 72.
- `OpenDevice` holds the setting it was opened with, and the record of the open
  devices keeps its seed, so a resident that starts again finds it on. Its draws
  then begin anew.
- A gesture runs to its end when its command is cancelled, so no finger or key
  stays down.
- The protocol gains `seed` in `OpenInput` and `OpenResult`.

The ranges are those of many people where a study gives them: how long a key is
held, where taps on a key land, and how fast people type on a phone. The shapes
of the ways come from recordings of one person and are widened, so that input
is not a copy of that person. That person's habit of tapping wide rows near the
right thumb is left out.

## Spike

An app recorded what it received while the switch was on: 40 taps, 12 double
taps, 12 long presses, 24 swipes, 16 drags and 8 searches in a list, on an
Android 16 emulator and on a virtual display of a phone with Android 17. Typing
ran on the emulator alone.

- Every task was completed, with no missed target, and drags ended within 1.2
  pixels of their goal. Times were in the ranges above, to within 20 ms.
- The phone reports no pressure, no contact size and no movement within a tap
  for a person's finger either, so none is made up.
- The runtime's timer is 16 ms coarse on Windows. The standard library's sleep
  is not, so the steps wait with it.
- Over Wi-Fi, some events arrive 50 ms late and then all at once. The phone
  times them as they arrive, so one swipe in sixteen glided not at all and one
  far too far. It is the same with the switch off.
- The list glided as far with the switch on as with it off.

## Prior art

- [scrcpy](https://github.com/Genymobile/scrcpy) passes on the hand of the
  person who holds the mouse, and makes no movement of its own.
- [Appium's W3C actions](https://www.w3.org/TR/webdriver2/#actions) have the
  test's author spell out each pause and move. Jush departs in that the agent
  says what it does, and the user's switch says how.

## Alternatives

- On for every phone by default: tests would take longer, and type 100
  characters in 20 seconds, for people who did not ask.
- A flag on each command: Skydive gives no flags, and an agent forgets one.
- A command that turns it on or off for a device, `jush mobile human m1 on`: how
  tests give their input is the user's to choose, and an agent in a hurry would
  turn it off.
- A switch for each phone: the rack's phones are alike to the user, who would
  set each of them the same.
- `open` through the plugin on the backend, which adds the setting: a
  restricted device refuses such a command, and a rack of phones is just what
  a restricted device is for.
- Typing at the average of 36 words a minute: 100 characters would take 33
  seconds, and a quick typist's rhythm shows the same faults.
- Missed taps and typing errors that are taken back: they make a test fail by
  chance.
- Another sensor reading, input device number or hidden debugging state: they
  help no test, only get around another app's protections.

## Open questions

None.