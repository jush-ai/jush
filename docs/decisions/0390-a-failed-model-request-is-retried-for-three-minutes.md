---
status: proposed
---

# A failed model request is retried for three minutes

## Problem

Alex's program reaches its models through a gateway on the same host. A
schedule wakes a conversation at night to look at the day's alerts, and
the gateway restarts for 40 seconds meanwhile. Jush sends the request four
times, waiting less than a second, then up to 2 and up to 4 seconds: after
about 5 seconds the turn fails as `overloaded`, and the alerts go
unexamined. Nobody watches the conversation to press Resume, and when the
gateway is back, nothing goes on. A gateway's restart, a model service's
deployment or an upstream queue takes a service away for tens of seconds
to a couple of minutes, far longer than four attempts last.

## Decision

A request that fails in a way waiting can fix (`rate_limit`, `overloaded`,
which a refused connection, an HTTP 5xx or a timeout is, and
`device_offline`) is sent again until it has spent 3 minutes failing, as
before only while what its attempts wrote can be unwound. The time it
spends failing counts from its first failure: its waits, and its attempts
that wrote nothing. An attempt that streamed reasoning for minutes before
its stream broke was being answered, so its time does not count. The waits
are random below a cap that starts at 1 second and doubles up to 30, as
before, and never shorter than a wait the vendor names: a vendor that
answers `Retry-After: 0` is asked again after the backoff's wait, not at
once. A wait that would take the request past 3 minutes fails the turn at
once, with its error, as today; so does a vendor's wait beyond 30 seconds.

```text
first failure                                    3 minutes
     |--1--|---2---|----4----|---8---|--16--|--30--|..|   a wait past it:
     ^ each wait random below its cap                     the error
```

The same holds wherever a session sends a request: a root's turn, a
subagent's, a side question's and a compaction's summary request. A
vendor that names a wait longer than 30 seconds, such as a usage limit's
reset, still fails at once, and Resume after a usage limit resets goes on
as before.

`RetryPolicy` gives `max_attempts: u32` up for `max_failing: Duration`.
`retry(attempt, failing, failure)` answers the wait before the next attempt
of a request that has spent `failing` failing, or none when it is not
retried; `delay` takes the larger of the backoff's wait and the vendor's.
The turn's request loop keeps the time the request has spent failing. The
app shows the request as it does now, *Requesting for 1m 20s*, until it is
answered or fails, and an entry whose address is wrong shows its error
after 3 minutes instead of 5 seconds.

A program resumes a turn that failed past the 3 minutes itself. The
conversation's `status` in `core.state` becomes `error`, also for a turn a
schedule or another conversation woke, which `core.on('notify')` does not
hear; the turn's `error` block names its `code`, and
`conversation.resume()` finishes the turn once the program knows its
service is back. Jush does not watch the service: what tells it is back is
the program's to know.

## Spike

* **Today.** On 0.2.6371, with a model endpoint that refused connections:
  the turn failed as `overloaded` 4 to 7 seconds after it started. A
  message sent afterwards ran as a new turn once the endpoint was back,
  and `resume()` finished the failed turn.
* **After the change.** The same endpoint refusing connections for 40
  seconds: the turn was answered once it was back. Refusing for good: the
  turn failed as `overloaded` within 3 minutes of the first failure.
* **A vendor that names no wait.** An endpoint that answered every request
  with HTTP 429 and `Retry-After: 0` was asked 2,219 times in 15 seconds
  when the vendor's wait replaced the backoff; 4 attempts had bounded it
  before. Taking the larger of the two asks it as the backoff does.

## Prior art

* Google's client libraries retry a call with jittered waits from 1 second,
  doubling up to 60, until a 120-second deadline from the call's start, and
  give up at once when the next wait would pass the deadline
  ([`google.api_core.retry`](https://googleapis.dev/python/google-api-core/latest/_modules/google/api_core/retry/retry_base.html)).
  Jush gives up the same way, but counts only the time a request spends
  failing, since a turn's attempt may stream for minutes before it fails.
* Codex retries a request 4 times and a broken stream 5 times by default,
  with waits from 200 ms
  ([`model-provider-info`](https://raw.githubusercontent.com/openai/codex/main/codex-rs/model-provider-info/src/lib.rs)):
  seconds, made for a person who watches the turn and sends it again.

## Alternatives

* **More attempts.** An outage lasts a time, not a number of attempts, and
  random waits make a count's span vary by minutes.
* **Retrying without end.** A service that is gone, or an entry whose
  address is wrong, would keep a turn running forever, with nothing to say
  why.
* **Jush resumes the turn once the service is back.** Jush would have to
  ask the service again and again to know, while the program that runs
  the gateway knows when it is back, and resumes the turn with the
  existing `resume()`.
* **A window the program sets.** A program that wants longer resumes the
  turn itself, as above.

## Open questions

None.
