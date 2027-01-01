# Design

Why the framework is as it is, how its less obvious parts work, and what it
doesn't do.

- [What it promises](#what-it-promises)
- [What it doesn't](#what-it-doesnt)
- [Decisions](#decisions)
- [How waiting works](#how-waiting-works)
- [How a turn works](#how-a-turn-works)
- [Where things are](#where-things-are)

## What it promises

- **A topic has one writer**, and it is found out before anything runs if two
  claim it. This holds for groups when they are started as well.
- **At the top of `run`, everybody's topics are there**, of whoever was started
  at the same time or before.
- **A reader never sees half a value**, nor a value with another one's stamp.
- **A stream loses nothing silently.** Either a reader gets a value, or it is
  told that it missed it.
- **No wake-up is lost.** What is written just before going to sleep ends the
  sleep.
- **Stopping wakes everybody who waits.**
- **Whose turn it isn't doesn't command.** From the moment a turn ends, nothing
  published in it reaches the output any more.
- **An orchestrator's output is never older than allowed**, as long as its thread
  gets to run.

## What it doesn't

- **It isn't hard real-time**, though it reacts fast: an executor is typically at
  work within 0.2 ms of a write. What it can't give is an upper limit. The
  operating system decides who runs, and may suspend any thread at any time, also
  while it holds a lock. On a busy machine that can take milliseconds. A real-time
  priority for the threads that matter, or a kernel made for it, makes that rarer.
  What must never be late belongs on a microcontroller, or needs its own watchdog.
- **It is one process.** There is no network. To reach another program, write an
  executor that translates between topics and a socket.
- **Topics aren't transactions.** Two of them can't be written at once.
- **It doesn't save you from a deadlock** of executors waiting for each other's
  topics.
- **It can't end a thread that doesn't listen.**

## Decisions

**A lock, not a lock-free structure.** Reading and writing take a few
microseconds for a value of a few KB (see the [benchmarks](benchmarks.md)). In
exchange, there is little code and it is easy to reason about. What is given up is
a bounded worst case.

**Reading clones.** Handing out a reference would keep the lock for as long as
the reader's code runs, and delay the writer. The lock is held for the copy only.
The value replaced by a write is freed after the lock is released, as that may
take a while too.

**One writer per topic.** Then there is never a question of where a value came
from, nor of two parts of the program overruling each other. Where several
should be able to, an [`Orchestrator`](algorithms.md) decides.

**Topics are found by name, at run time.** The executors needn't know each other,
and can be put together differently from one program to the next. The price is that
a wrong name or type isn't a compile error. It is one at the start instead, as
long as topics are looked up at the top of `run`.

**Mistakes end the process.** A panic would only end the thread it happens on.
A robot whose controller has died while its motors run on is worse than one that
doesn't start.

**A thread per executor, not tasks.** Each can compute, block and sleep as it
likes, without holding up another, and the operating system shares out the cores.
Tens of threads cost nothing worth mentioning. For thousands of participants that
mostly wait, an asynchronous runtime is the better tool.

**A ticker, not a sleep.** A loop ending with `sleep(period)` takes the period
plus its work plus whatever the system oversleeps, so it is always too slow.

**Algorithms have no step.** A framework that calls `step()` has to know when.
That suits a controller with a fixed rate, but not a solver that should use all the
time there is, nor one that waits for its input. Here an algorithm only owes one
thing: to leave when its turn is over.

**A switch waits for the old algorithm to leave.** Starting the new one at once
would be faster by a fraction of a millisecond, but have two compute at the same
time on every switch, competing for the processor just when it matters. Only if
the old one doesn't leave in time does the new one start regardless.

## How waiting works

Every executor that waits has one *attention*: a counter and a condition variable.
Every topic it subscribed to rings it on a write, and so does a stop.

To wait, it

1. notes the counter;
2. looks whether there is something new, or it has to stop. If so, it is done;
3. sleeps until the counter differs from what it noted.

A write always comes before its ring. So a value written after step 2 has also
changed the counter after step 1, and step 3 doesn't sleep. That is why no
wake-up gets lost, and why one attention is enough for any number of topics.

A write rings everybody who subscribed, one after the other. Waking one
that sleeps costs the writer a few microseconds, against about half of one for a
write nobody waits for. That is what waiting costs; it is seldom worth a thought.

## How a turn works

The orchestrator and each algorithm share two numbers: which turn was *granted*,
which only the orchestrator writes, and which one is being *served*, which only
the algorithm writes.

- To start a turn, the algorithm first writes that it serves it, and then checks
  that it is still granted.
- To end one, the orchestrator first takes the grant back, and then checks whether
  it is still being served.

Whichever way the two interleave, at least one of them sees what the other did. So
the orchestrator never takes an algorithm that is about to start for one that has
left.

A command carries the number of the turn it was computed in. The orchestrator
passes on only those of the current turn. The check in `publish` is there to save
work, not what this relies on.

## Where things are

| File | |
|---|---|
| [`executor.rs`](../src/executor.rs) | The `Executor` trait |
| [`runner.rs`](../src/runner.rs) | `Runner`, `StopHandle`: threads, groups, restarts |
| [`captain.rs`](../src/captain.rs) | `Captain`: topics by name, stopping, requests to the runner |
| [`topic.rs`](../src/topic.rs) | `RwLockTopic`, `Stamped`, `WriteMeta`, and who may write |
| [`stream.rs`](../src/stream.rs) | `StreamTopic` |
| [`subscription.rs`](../src/subscription.rs) | `Subscription`, `StreamSubscription`, `wait_any` |
| [`attention.rs`](../src/attention.rs) | What wakes an executor. Internal |
| [`rate.rs`](../src/rate.rs) | `Ticker` |
| [`algorithm.rs`](../src/algorithm.rs) | `Algorithm`, `Turn`, and the executor that runs one |
| [`orchestrator.rs`](../src/orchestrator.rs) | `Orchestrator`: selecting, switching, the safe command |
| [`graph.rs`](../src/graph.rs) | Who is there, and who asked for which topic. Internal, but for `Role` and `Link` |
| [`structure.rs`](../src/structure.rs) | `Structure`: how values are made up, and reading them with it |
| [`debug_topic.rs`](../src/debug_topic.rs) | `DebugTopic`: a topic whatever its type |
| [`debug_executor.rs`](../src/debug_executor.rs) | `DebugRecorder` |
| [`debug_format.rs`](../src/debug_format.rs) | The recording's file format |
| [`bin/aurorus-view/`](../src/bin/aurorus-view) | The program that [shows a recording](viewing.md): `data.rs` picks what the page is told, `layout.rs` places the boxes, `page.js` draws |
| [`clock.rs`](../src/clock.rs), [`signals.rs`](../src/signals.rs), [`log.rs`](../src/log.rs) | Time stamps, Ctrl-C, colored lines |

Every snippet in these guides is compiled by `cargo test`, and run where it can
be, but for those that refer to one before them.
