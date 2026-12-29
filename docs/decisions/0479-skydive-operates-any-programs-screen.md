---
status: accepted
---

# Skydive operates any program's screen

Extends: 0472 (An agent hands a screen task to Skydive).

## Problem

Alex asks the agent to change a setting on a computer that is reached over VNC.
`jush skydive` could do it: any program that listens on a local socket and
speaks the surface's protocol is a screen, not only a browser tab or a
simulator. But no command says so. The help names `jush browser surface` and
`jush mobile surface` alone, and the protocol stands in Jush's source. The
agent concludes that Skydive can't, and goes on with a screenshot for every
click.

An agent that knew would still have to write a socket server, start it in the
background, wait until it listens and end it afterwards, and on Windows serve a
named pipe, which most languages' standard libraries can't.

And a program that must not press Pay for Alex can only end the task.

## Decision

`run` takes a program in place of an address, and `surface` says how to write
one:

```text
$ jush skydive surface
A surface is a screen that a program offers: it sends pictures and takes
input. ...

$ jush skydive run --via "python3 vnc.py build-01:5900" "Turn dark mode on."
sd1 started on build-01.
Skydive: Dark mode is on.
sd1 stopped after 6 s.
```

| Command | What it does |
| --- | --- |
| `run --via "<command>" "<task>"` | Starts the program and speaks the surface's protocol with it over its stdin and stdout |
| `run --surface <address> "<task>"` | As before, now said to take a program's own socket too |
| `surface` | Prints the protocol and a whole program of 54 lines that speaks it |

* The help, the group's entry in the agent's index of commands and `run`'s
  options name the agent's own programs beside tabs and simulators.
* **The program's words.** The command is split as a shell splits it and runs
  without one, so it means the same on every system. It gets the directory and
  the environment of the agent's command. An agent that wants a shell names it.
* **It outlasts a stop.** Skydive stops to ask, and the answer must go on with
  the screen as it was left. The program runs until nobody used it for 30
  minutes, as the browser keeps its agents' tabs, or until the conversation
  lets the device go. A `send` after that starts it again.
* **It may refuse one action.** The program answers `refused` with a reason in
  place of `taken`. Skydive reads the reason, loses what it planned behind
  that action, and goes on: it finds another way, or asks the agent.
* **Its failure is the agent's to read.** A program that ends, or writes
  something that is no frame, fails the task with its exit status and the last
  lines of its stderr.

### Design

```text
session --> Surface <== a connection ==> serve <-- stdout -- the program
                                  |                           ^
                                  +---------- stdin ----------+
```

A program's stdin and stdout are one way for all its connections. Each
connection starts with the operator's hello, which the program answers with its
screen. What it wrote before that answer is dropped, so that no picture and no
mark of an earlier connection reaches the next one.

The frames are those of 0472. Its messages gain one:

```text
{"type":"refused","mark":7,"reason":"Only Alex may press Pay"}
```

A refused action is a failed command to the service (`execution_failed`), and
what was planned behind it is skipped, as after a message of the agent. The
screen is told to release what is held, which it can't refuse, since the
refused action may have been a release.

A task's file names the command and its directory, never its environment, which
may hold secrets. A program that the user's message in the window starts again
after Jush restarted on the device gets the environment of Jush's runner.

## Prior art

* **Language servers and MCP servers** are programs a client starts and speaks
  with over stdin and stdout, with their log on stderr. MCP offers a second way
  for a server that runs already, as `--surface` is here.
* **freefall** and **skydive**, the clients 0472 names, have their screens
  built in.

## Alternatives

* **Say in the help that a socket works, and no more.** Every adapter then
  carries a server, its start and its end, and Windows is left out.
* **Start the program anew with each connection.** Nothing would be kept
  between them. A question about an order would find the order gone.
* **Print the protocol in `run`'s help.** Every agent that reads the help would
  read all of it, and few write a program.
* **A text of the program's own that Skydive is told**, on what the screen is.
  Words would reach Skydive that the agent never saw. The agent says them.
* **Actions of a program's own**, such as Back on a phone. Skydive knows the
  service's commands alone, and a program can take a key or a gesture for each
  thing its screen does.

## Open questions

None.
