---
status: accepted
---

# Model requests start with a turn opening

Supersedes: none. This closes the other end of the input path in 0495.

## Problem

A writer gets a quote while the model provider is unavailable. The session
records the quote in the failed turn. By the time the provider takes
requests again, the writer may already have reported the failure and
finished the assignment.

The action worker can start the request loop directly. Taking input before
that request checks the queue, not a quote already in history. The model
can answer while the assignment still says it failed. Starting unrelated
work instead can cancel the writer's other outstanding quotes.

## Decision

Keep the current wake rules. The worker chooses a complete operation in
`turn::opening`. It can't start the request loop or call the helper for a
turn that's already open.

```text
send, continue queued work     -> admit and take opening input
retry, resume                  -> commit the rewrite, then admit
edit                           -> commit and adopt the replacement, then admit
                               |
                               v
                    preflight the first request
                               |
                               v
                    request and run tools
```

Only `turn` can pair the session with the cancellation signal for this
turn. Preparing an edit, writing the opening, and taking input during the
turn require that pair. The worker gets the result of the operation, not
the pair. Otherwise it could save an edit and report success without ever
asking the model.

```rust
pub(crate) struct Turn<'a> {
    session: &'a Rc<SessionShared>,
    cancel: &'a TurnCancel,
}
```

This borrow doesn't prove admission. Each opening still needs the right
source. It holds no lock and adds no allocation or saved state.

`core::intake` still checks addresses and saves input. Editing still owns
the replacement and its receipt. Opening a turn owns the order of those
operations, admission, and the first model switch. Resume applies the
switch before it writes the resume block. A replacement uses the model it
was prepared with and leaves a waiting switch for the next boundary.

The request loop is private to `turn`. It checks whether the history
needs compaction before the first request, including after an edit. The
worker still owns cancellation, the action's end, and the closing save.
There is no new lock, stored data, protocol, or public API.

This doesn't introduce automatic continuation after a failure. Adding it
requires deciding what work the continuation belongs to. The queue alone
can't answer that question.

## Spike

In a temporary build with timed continuation, a member answered after
its assignment had reported failure. No second report followed. Repeating
the experiment with ordinary wake admission delivered the answer but
retired the second of two requested replies. Neither variant ships here.

The worker's direct calls to start a request, start a replacement, or run
an already opened turn compiled before this change. Making the loop and
its helpers private rejected those calls and kept all five operations.

That alone left the opposite mistake possible. In three separate trials,
the worker accepted an edit, sent a message, or took queued input, then
returned success instead of running the turn. Each wrote the input and
made zero requests. That's why preparing input also needs the turn.
Changing the opening implementation itself or choosing the wrong complete
operation still compiles.

## Prior art

[Tower's `Oneshot`][tower] waits for a service to be ready before it calls
it. [Tokio's bounded sender][tokio] reserves capacity before sending and
also lets a caller hold a permit. Here the caller has no work between
opening and running a turn. Keep those steps together instead of handing
the caller a permit to keep across another wait.

[tower]: https://github.com/tower-rs/tower/blob/tower-0.4.11/tower/src/util/oneshot.rs#L69-L97
[tokio]: https://github.com/tokio-rs/tokio/blob/tokio-1.15.0/tokio/src/sync/mpsc/bounded.rs

## Alternatives

Checking admission in the request loop would check again after every tool
step and would be too late to choose which input opens the turn. A single
wake policy would confuse a requested reply with a new assignment.

## Open questions

None for this change.
