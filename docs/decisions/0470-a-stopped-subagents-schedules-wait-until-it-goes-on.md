---
status: accepted
---

# A stopped subagent's schedules wait until it goes on

Supersedes: 0419 (A wake returns to the agent that asked for it), the part that
sends the message of a stopped agent's schedule to its parent.

## Problem

Alex's conversation has a worker, agent 3, *Watch the nightly build*, which made
a schedule that wakes it every ten minutes. Alex stops the worker. Ten minutes
later the schedule wakes it, and it works again. Alex stops it once more, and it
comes back once more.

Alex cannot end this from the conversation: `jush schedule list` shows a
conversation's own schedules, and a worker's schedules belong to the worker's
conversation (0465).

Decision 0419 kept a stopped agent from coming back, and handed its message to
its parent instead. That wakes the parent every ten minutes for work that Alex
stopped on purpose.

## Decision

While a subagent is stopped, by its parent, by the user, or by a server that
ended without it, its schedules wake nobody. This holds for every trigger: a
time, a change watch, a URL, and another conversation's finish.

| The subagent | Its schedules |
| --- | --- |
| Runs | Wake it |
| Ended by itself, completed or failed | Wake it, a new round, as before |
| Was stopped | Wait |
| Was stopped and goes on again | Wake it, counting from that moment |

Nothing that came due during the wait fires afterwards: no time that passed, and
no change of a watch's output, whose next check records the output anew. A
conversation that comes back from the archive treats its schedules the same way.

The wait is read from the subagent's outcome with each schedule and is stored
nowhere. The schedule's own pause stays the user's, and stays as it was when the
subagent goes on. `jush schedule run` still runs a waiting schedule, because
someone asks for that run.

## Spike

None. The archive already holds a conversation's schedules back this way.

## Prior art

- A [Kubernetes CronJob](https://kubernetes.io/docs/concepts/workloads/controllers/cron-jobs/)
  has a `suspend` field that stops later runs. A run missed meanwhile can start
  at once when the job resumes; here it does not, because an agent that is
  called back has a new message to answer first.
- An [Airflow DAG](https://airflow.apache.org/docs/apache-airflow/stable/core-concepts/dag-run.html)
  that is unpaused with `catchup` off skips the intervals it missed, as here.

## Alternatives

- **The parent takes the message**, as 0419 has it. The parent wakes for work
  that was stopped on purpose, at every time of the schedule.
- **The schedules run on, and the parent lists and pauses them.** Stopping a
  worker takes two steps, and a forgotten second step brings it back.
- **Stopping deletes the schedules.** A worker that is called back has lost what
  it set up.

## Open questions

None.
