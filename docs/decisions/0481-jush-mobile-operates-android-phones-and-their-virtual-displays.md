---
status: proposed
---

# `jush mobile` operates Android phones over adb, and virtual displays on them

## Problem

Alex keeps a rack of Android phones for testing, each reached with
`adb connect`. The agent tests an app on an emulator, and Skydive carries out
whole tasks there, but neither reaches the rack: `jush mobile list` shows only
AVDs, since the Android driver works through the emulator's gRPC interface,
which a phone does not have.

A phone also has one screen. Two conversations that test two apps on it would
take the screen from each other, and from the person who holds it.

## Decision

`jush mobile` lists every phone adb reaches, over the network or USB, and
operates it as it does an emulator. `--virtual` opens a new virtual display of
the phone instead, which leaves the phone's own screen as it is.

```text
$ jush mobile connect 192.0.2.10:5555
Connected Pixel 9 · Android 16 · adb serial 192.0.2.10:5555.
$ jush mobile open 192.0.2.10:5555 --virtual --name Checkout --app com.example.shop
m1  Checkout · Android 16 · 706×1568 · adb serial 192.0.2.10:5555 · display 12

$ jush skydive run --surface "$(jush mobile surface m1)" "Order the blue mug."
```

Every other command, the user's Simulators window and Skydive take `m1` as
they take an emulator, because all of them see only a `Device`.

| What | On a phone |
| --- | --- |
| A virtual display's size | Always the phone's own size and density |
| A virtual display's name | The one the agent gives with `--name`, which the user's window shows; without one, the phone's name and the display's number, in the user's language. It only labels: commands take the handle, and a display never hides a phone of the same name |
| Several conversations | Each opens a virtual display of its own on one phone |
| `--app` | Launches the app on what was opened; a new virtual display closes again when the app does not start |
| `close` | The phone stays as it is; a virtual display goes, with what runs on it |
| A connection that ends | The phone's own screen comes back under its handle once adb reaches it; a virtual display is lost |
| `rotate` on the phone's own screen | Locks the rotation until the screen is closed, then sets it back |
| `key lock` on a virtual display | Refused: it would lock the phone's own screen |
| `erase` | Refused: a factory reset takes the network and the adb authorization with it |

There is no setting for each phone and no confirmation: adb's own
authorization on the phone is the permission.

### Connecting a phone

A phone is connected to one of the user's devices, whose network it is on, and
every command on it runs there. Its adb traffic never leaves that network. The
user connects it in Settings, or gives the agent the address and the code their
phone shows:

```text
You    Connect my phone to rack-01: 192.0.2.10:37123, code 482915.
Agent  $ jush mobile pair 192.0.2.10:37123 482915
       Paired and connected Pixel 9 · Android 16 · adb serial adb-….
```

| Command | What it does |
| --- | --- |
| `pair <address> <code>` | Pairs, and waits up to 10 seconds for adb to discover the phone and connect it. On a network that carries no discovery it says to run `connect` |
| `connect <address>` | Connects a phone that is paired, or one whose adb listens on port 5555. An address that nothing answers at fails after 15 seconds |
| `disconnect <serial>` | Ends the connection. The phone stays paired |

Settings › Simulators lists the phones that each online device's adb knows, with
what is wrong with one it cannot use:

```text
Phones on rack-01                               [Connect a Phone…]
  +----------------------------------------------------------------+
  | Pixel 9                                            [Disconnect] |
  | Android 16 · 192.0.2.10:5555                                    |
  | 192.0.2.11:5555                                    [Disconnect] |
  | Android · Allow debugging on the phone                          |
  +----------------------------------------------------------------+
```

**Connect a Phone…** opens a dialog with three ways:

```text
Connect a Phone to rack-01
[ QR Code | Pairing Code | Address ]

  ▄▄▄▄▄▄▄   On the phone, open Wireless debugging and tap
  █ QR  █   Pair device with QR code.
  ▀▀▀▀▀▀▀   Waiting for the phone…                  [Cancel]
```

- **QR Code** is made by the page, and `scan` waits until the phone that read it
  announces itself.
- **Pairing Code** takes the address and the six digits, as `pair` does.
- **Address** is for a phone that is paired already, or listens on port 5555. The
  dialog turns to it by itself after a pairing that adb does not discover.

adb owns the pairings and the list; Jush stores neither. A phone on a cable has
no Disconnect, since unplugging it does that. What is open on a phone closes
with its connection.

The user opens one from the taskbar's Open as well, which has one Simulators
entry for each device the conversation reaches, named after the device once
there are several. A phone's row there opens a submenu:

```text
Android 16
  Pixel 8 API 36
  Rack 4            > +----------------------+
  Checkout     Open   | Phone Screen         |
                      | New Virtual Display  |
                      +----------------------+
```

- **Phone Screen** is disabled while another conversation has it open; **New
  Virtual Display** is not, since each makes a display of its own.
- The virtual displays listed are the conversation's own.
- A virtual display's toolbar has no Lock, which would lock the whole phone.

### Design

```text
Android (driver) ── AVDs    emulator gRPC + u2.jar
                 └─ Phones  scrcpy server + u2.jar, both over adb
                      phone 192.0.2.10:5555 ── one helper, one clipboard
                        ├ 192.0.2.10:5555             scrcpy session
                        └ 192.0.2.10:5555/virtual-1   scrcpy session
```

- The build fetches scrcpy's server 5.2 by its digest, as it does u2.jar, and
  `jush-mobile` copies it to `/data/local/tmp`. No app is installed.
- One scrcpy session shows one display. It sends H.264, which Cisco's OpenH264
  decodes, and takes touches, keys and pasted text. Ending the session ends the
  virtual display.
- `Driver::new_virtual` answers a shut-down `Simulator`, which goes through the
  same boot, attach and shut down as any other. `Driver::erasable` says why a
  device cannot be erased, before anything is closed.
- The UI tree comes from u2.jar, whose elements name their display. A phone
  allows one such helper, so the screens of one phone share it.
- The protocol gains the optional `virtual`, `name` and `app` in
  `OpenInput`, `display` in `OpenResult`, and in each listed device its
  `kind`, a simulator, a phone or a virtual display, with the `defaultName` of
  a display opened without a name.
- `mobile.pair`, `mobile.connect`, `mobile.disconnect` and `mobile.scan`, which
  only the dialog calls, speak the adb server's own protocol. One `scan` waits
  45 seconds at most, and the dialog asks again while it is open. A listed
  phone's `link` says whether it is on the network and what keeps adb from
  using it.
- Settings are of no conversation, so a page method of the user's may call an
  operation on one of the user's paired devices: `PortMessage::PackageCall`
  without a conversation takes the device it names, and the command context's
  scope is `device-<id>`.
- A virtual display does not outlast the program that made it. Its number may
  still be in the record of the open devices when the program starts again, so
  a new display passes over such a number.

## Spike

Run against an Android 16 emulator reached with `adb connect`, which the
driver treats as a phone, and then against one phone with Android 17 over its
wireless debugging: a virtual display opened in 2.6 seconds, took taps, long
presses, swipes and drags, and closed, while its person used the phone's own
screen.

- `new_display=` makes a display of the phone's size with a launcher of its
  own. Two apps ran on two displays and a third on the phone's own screen.
- An app that already runs moves to the display it is launched on: most apps
  have one instance on a phone.
- u2.jar cuts elements at the edges of the phone's own display. A virtual
  display turned another way than that loses its elements beyond, so it is read
  with `uiautomator dump --windows`, which takes about 3 seconds.
- A phone that codes slower than it draws sends its pictures late; the
  emulator's software encoder fell 2 seconds behind while an app started, and a
  screenshot showed the launcher. Each picture says when it was drawn, so a
  screenshot of a late video starts the video anew and waits for it.
- Repeated pictures of a still screen differ by a few shades, which counted as
  drawing. Pictures within 8 of 255 count as the same.
- After the phone's adb daemon restarted, its own screen was back in 4 seconds.

## Prior art

- [scrcpy](https://github.com/Genymobile/scrcpy) shows and operates phones and
  makes the virtual displays; its server is used as it is. Jush departs in that
  it opens no window, and one program runs many sessions.
- [uiautomator2](https://github.com/openatx/uiautomator2), which wraps u2.jar,
  and [Appium](https://github.com/appium/appium-uiautomator2-driver) operate a
  phone's one screen and assume one client for each phone.
- [DeviceFarmer](https://github.com/DeviceFarmer/stf) lends a whole phone to
  one person. Jush lends a display, so a phone serves several conversations.

## Alternatives

- `screencap` and `input` over adb need no server, but a picture takes hundreds
  of milliseconds and Skydive watches video.
- An app of Jush's own on the phone would need to be installed, signed and
  updated, for what a shell process does.
- A size for each virtual display: an app is tested as it looks on the phone,
  so its display takes the phone's size.
- Leaving `adb pair` and `adb connect` to the shell: `adb` may not be on the
  shell's path, waits minutes at a wrong address, and exits with 0 when it did
  not connect. Jush keeps no list of phones of its own, so adb stays its one
  owner.
- A card in the conversation, by which the agent asks for a phone: the dialog
  does the same without a new kind of request, its notifications and its state.
- A port forward from the Cloud to a phone behind another device: wireless
  debugging changes its port, each phone needs a forward of its own, and the
  video would cross the forward uncompressed by anything that knows it.

## Open questions

None.
