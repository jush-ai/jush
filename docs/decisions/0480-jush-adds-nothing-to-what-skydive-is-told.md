---
status: accepted
---

# Jush adds nothing to what Skydive is told, and hides nothing it says

Supersedes: 0472 (An agent hands a screen task to Skydive), the parts on the
session's text, the reasoning effort, the 30 seconds of silence and the message
about a new size.

## Problem

Alex asks for twelve listings of a shop, of five kinds. Skydive looks at one,
finds a line missing on it, and stops. The agent sees no reason for it. Jush
does: it asks the service for the reasoning effort `low`, where the service's
own is `xhigh`, and no command says so or can change it.

Jush decides more in Skydive's and the agent's place:

- It tells Skydive a paragraph of its own: that it works for another agent,
  when to stop, how to ask.
- It ends a task after 30 seconds of silence and calls that stopped.
- It passes over what it does not know. Where the session names no drawing,
  Skydive writes with an action that Jush dropped, so a task that was done
  looked as if nothing had been written.

## Decision

Jush is the way between the agent and Skydive. What the agent says goes to
Skydive word for word, and Jush says nothing. What the agent leaves open is the
service's choice. Everything either side sends can be read.

```text
$ jush skydive run --via "python3 shop.py" --effort medium \
    --context "A phone's touch screen: a click is a tap." \
    "Open 12 listings and write each one's price."
sd1 started on Parts shop.
All it is sent and says, as JSON lines: /tmp/jush/4f2a/skydive/sd1.jsonl
```

| Option of `run` | What it does |
| --- | --- |
| `--context "<text>"` | The session's `context`, word for word; without it there is none |
| `--effort <level>` | The session's `computer.reasoning_effort`; without it the service's own |
| `--session '<json>'` | Any field of the session, laid over the rest as a JSON Merge Patch (RFC 7396), whose null leaves a field out |
| `--idle <seconds>` | Ends the task as failed after so long without an action or a word; without it nothing does |

- **What Jush fills in.** The service refuses a session without
  `computer.platform`, for which Jush says `macos`, and without
  `computer.timing`, which says that Jush reports when each action was done.
  `history` and `state_snapshot` are the task's memory, which Jush keeps from
  one connection to the next. `run`'s help names all of it, and `--session`
  overrides any of it but the memory.
- **A platform brings its keys.** With `"platform":"windows"` Skydive presses
  Alt and the Windows key, and the screen hears that its shortcuts are those of
  Windows.
- **No words of Jush's own in between.** A new size of the screen shows in the
  pictures. The reason a screen gives for a refused action goes to Skydive as
  the screen wrote it.
- **Both ways of writing count.** A text on the picture (`computer.label`) is
  printed as one in ink is.
- **The log.** One JSON object a line: when, from whom, and the message as it
  was sent. The first of each connection is the session. It holds no sign-in,
  which the backend adds, and no pictures. `--json` and `show` name the file.
- **The terms stay with the task.** `send` goes on with those `run` gave.

What stays Jush's is the way itself: the connection, the coding of the
pictures, when an action is given and answered, and the memory's storage.

A task whose safety check at OpenAI does not end with `allowed` still ends as
failed, with OpenAI's outcome and explanation as they came: what Skydive had
planned must not run, and the agent has to know.

## Spike

A drawn shop of a phone's size, with 40 listings of five kinds, whose
condition stands below the fold and is missing on the first listing and on
others. The task: open 12 listings of all five kinds, and write the name, price
and condition of each.

| Session | Runs | Listings opened | Time |
| --- | --- | --- | --- |
| Jush's text, `low` | 2 | 1, 1 | 21 s, 23 s |
| No text, `low` | 2 | 1, 1 | 21 s, 27 s |
| Jush's text, the service's effort | 2 | 15, 15 | 127 s, 163 s |
| No text, the service's effort | 2 | 16, 12 | 164 s, 147 s |
| No text, `medium` | 1 | 13 | 116 s |
| No text, `high` | 1 | 12 | 122 s |

| Question | What it showed |
| --- | --- |
| What does the service require? | `computer.platform` ("Missing required parameter") and `computer.timing` ("Update your client to use this API"). It took a session without a context, `command_extensions`, `drawing` and `reasoning_effort` |
| Does Skydive need to be told how large the picture is, or to stop when done? | No. Without a word it clicked the right things, wrote the result and stopped, in every run |
| And when the size changes in the middle? | No. Six buttons on six sizes of one screen, from 360 x 640 to 1440 x 900, were each clicked once, at most 2 pixels off their center |
| What effort does the service take by itself? | `xhigh`, as `session.created` says. It takes `none`, `xlow`, `low`, `medium`, `high`, `xhigh`, `2xhigh`, `3xhigh` and `max`, as it answers to any other |
| How long is it silent while it works? | At most 2.9 s with `low`, and 11.4 s with `xhigh`, on a screen that answers in 0.4 s. A limit that is right for every screen is not known |

## Prior art

[freefall](https://github.com/colonelpanic8/freefall) sends `low` too, unless
its user says otherwise, has `--context` and an idle timeout that is off unless
asked for, and writes a trace of every event on `--trace`. It adds texts of its
own for each kind of device, since a person speaks to it and nobody else would
say them. Here an agent does, which can read in the help of
`jush mobile surface` what a click and a key do on a phone, and say it.

## Alternatives

- **Keep a text that says when to stop, and improve it.** The text made no
  difference in the runs, and the agent could not see what its task was read
  against.
- **Show Jush's text in the help, and let the agent replace it.** Every agent
  would have to know a text that does nothing.
- **An option for each field of the session.** The service's fields change
  without notice, and each new one would wait for Jush.
- **Say whether a task is done, not done or has a question.** The service says
  stop alone. An agent that wants the difference asks for it in its task.
- **Have Jush send an unfinished task on.** It would have to judge what
  unfinished is, and speak for the agent. `send` does it in one command.

## Open questions

None.
