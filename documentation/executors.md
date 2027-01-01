# Executors and the runner

An [`Executor`](../src/executor.rs) is one participant in the program, with a
thread of its own. The [`Runner`](../src/runner.rs) owns them all, and starts and
stops them. The [`Captain`](../src/captain.rs) is what they share: it holds every
topic, and says who has to stop.

- [Life of an executor](#life-of-an-executor)
- [Running](#running)
- [Stopping](#stopping)
- [Starting and stopping parts of the program](#starting-and-stopping-parts-of-the-program)
- [Starting everything over](#starting-everything-over)
- [When something goes wrong](#when-something-goes-wrong)
- [Pacing a loop](#pacing-a-loop)

## Life of an executor

```mermaid
sequenceDiagram
    participant R as Runner
    participant A as Executor A
    participant B as Executor B
    Note over R: run_all / run_until_stopped
    R->>A: init(id)
    R->>A: claim_writing_topics
    R->>B: init(id)
    R->>B: claim_writing_topics
    Note over R,B: every topic is there
    par on A's thread
        R->>A: run
    and on B's thread
        R->>B: run
    end
    Note over R: stop
    A-->>R: returns
    B-->>R: returns
```

| Method | Called | For |
|---|---|---|
| `init(id)` | once, first | Remembering its id |
| `claim_writing_topics(captain)` | once, before any thread starts | [Claiming](topics.md#claiming-and-finding) every topic it writes |
| `run(captain)` | once, on its own thread | Its loop, until told to stop |
| `name()` | any time | The thread's name, messages and recordings |
| `fresh()` | on a [restart](#starting-everything-over) | A new instance, as first constructed |

**Everybody claims before anybody runs.** Two executors claiming the same topic
are therefore found out at the start, not after an hour. And at the top of `run`,
the topics of all the others are there, whatever order they were added in.

**The id** is what the executor writes, subscribes and is stopped with. It is
only known from `init` on, so construct it with any placeholder. Always pass your
own. An id is never given to a second executor of the same runner.

**Do the slow things in `run`**, before its loop: opening devices, loading files.
`claim_writing_topics` is called for one after the other, and holds everybody up.

**`run` may return early**, e.g. once it has published something that never
changes. Its topics stay, with what was written last. The program doesn't end by
itself when everybody has returned: somebody has to stop it.

## Running

There are two ways, and which one depends on who decides when it ends.

**Until something inside or outside says stop**, as most programs do:

```rust,no_run
use aurorus::{Executor, Runner};

fn run(executors: Vec<Box<dyn Executor>>) -> std::io::Result<()> {
    let mut runner = Runner::new();
    for executor in executors {
        runner.add_executor(executor);
    }
    runner.stop_handle().on_signals()?;
    let finished = runner.run_until_stopped();
    println!("{} executors ended", finished.len());
    Ok(())
}
```

**For as long as the caller likes**, as tests and benchmarks do:

```rust,no_run
use aurorus::{Executor, Runner};
use std::time::Duration;

fn run_for(executor: Box<dyn Executor>, time: Duration) -> Vec<Box<dyn Executor>> {
    let mut runner = Runner::new();
    runner.add_executor(executor);
    runner.run_all();
    std::thread::sleep(time);
    runner.stop();
    runner.join_all()
}
```

| | `run_until_stopped` | `run_all`, `stop`, `join_all` |
|---|---|---|
| Blocks the caller | yes | no |
| Groups started while running | yes | no |
| Restarts | yes | no |
| [Recording](recording.md) | yes | no |

After a stop a runner is done for. Make a new one to run again.

### What is left at the end

Both ways return the executors, in no particular order. As an executor is
[`Any`](https://doc.rust-lang.org/std/any/trait.Any.html), its type can be had
back, to read out what it found:

```rust
use aurorus::{Captain, Executor, Runner};
use std::any::Any;

struct Counter {
    id: u16,
    count: u32,
}

impl Executor for Counter {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn run(&mut self, _: &Captain) {
        self.count = 42;
    }
    fn name(&self) -> String {
        "Counter".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0, count: 0 })
    }
}

let mut runner = Runner::new();
runner.add_executor(Counter { id: 0, count: 0 }.boxed());
runner.run_all();
let finished = runner.join_all();

let counter = finished
    .iter()
    .find_map(|executor| (&**executor as &dyn Any).downcast_ref::<Counter>())
    .unwrap();
assert_eq!(counter.count, 42);
```

The topics can still be read as well, with `runner.topic::<T>(name)`.

### Topics nobody writes

`runner.register_topic(name, || seed)` registers a topic without a writer, and
does so again after every restart. It is for constants and settings that somebody
expects to find, and for topics whose writer is optional. A topic with a writer
doesn't need it.

## Stopping

A thread can't be interrupted from outside. Stopping is a request, which every
executor has to notice:

| It is | It notices by |
|---|---|
| looping | `captain.is_running(self.id)` being `false` |
| waiting for a topic | `Next::Stopped`, at once |
| in `ticker.wait()` | looking after it. It isn't woken up |
| in a call that blocks: a socket, a serial port | looking after it. **Give every such call a timeout** |

An executor that never looks keeps the program from ending.

Who may ask:

| | |
|---|---|
| `captain.stop()` | any executor: everybody stops |
| `runner.stop()` | the runner's owner, after `run_all` |
| `StopHandle::stop()` | any thread. Get one with `runner.stop_handle()`; it can be cloned. It is final: a restart asked for before or meanwhile doesn't happen |
| `StopHandle::on_signals()` | the user, or the system |

**`on_signals`** listens to `SIGINT` (Ctrl-C), `SIGTERM` (`kill`) and `SIGHUP`
(the terminal or the remote connection is gone). The first one stops the runner
in order. The same one again ends the process at once, in case an executor hangs.
`signals::asked_to_end()` says whether there was one. It is for the whole
process, so call it for one runner. On anything but Unix it does nothing.

**Leave things in order after the loop**: motors stopped, files closed. Code
there runs on every kind of stop, but not if the process is killed or the
executor panics.

## Starting and stopping parts of the program

Executors can come and go while the others run, as a **group** with a name:

```rust,no_run
use aurorus::{Captain, Executor};

fn plug_in(captain: &Captain, camera: Box<dyn Executor>, detector: Box<dyn Executor>) {
    captain.spawn_group("camera", vec![camera, detector]);
}

fn unplug(captain: &Captain) {
    captain.stop_group("camera");
}
```

- Any executor can call them. They return at once: the runner does it, as soon as
  it can. Only `run_until_stopped` does.
- Within a group too, everybody claims before anybody runs.
- A second group of the same name is refused as long as the first one runs.
- **`stop_group` removes the topics the group wrote.** Whoever holds one still
  can read its last value, but won't get another: if the group is started again,
  it makes new topics of the same names. Look such a topic up again, with
  `try_topic`, rather than once before the loop.
- The runner waits for a group to end before it does anything else. One that
  doesn't end holds up the next requests.
- `runner.add_group` starts a group along with everything else.

To swap between known ways of computing the same thing, don't use groups but
[interchangeable algorithms](algorithms.md): they are ready before they are
needed, and there is a safe command in between.

## Starting everything over

`captain.request_restart()` stops everybody, and starts again as if the program
had just been started, but without its loading time:

- every executor is replaced by its `fresh()`, under the same id;
- every topic is new, holds its seed, and counts from zero;
- **groups don't come back**, and neither does a recording.

`fresh` should hand on what the executor was constructed with, and nothing of
what has piled up since. What is to survive goes into an `Arc` that `fresh`
clones.

Whoever looks from outside, such as a web page, can tell the runs apart by
`captain.epoch()`: a number that is different after every restart. An executor that
serves them can tell them what comes next once it was told to stop:
`captain.is_restart_requested()` is true if everything starts over, unless a
`StopHandle` was used as well, and false if it ends.

## When something goes wrong

**A mistake in the program ends the process**, with a message that says who did
what. No executor could sensibly go on, and a thread that panics alone would
leave the others running without it.

| Message | Mistake |
|---|---|
| `… tried to become the writer of topic … but … already is` | Two executors claim it. Are two of the same kind added? |
| `… tried to read topic … but nobody registered it` | Misspelled, not claimed in `claim_writing_topics`, or its writer isn't part of this program |
| `… but it is registered with another type` | Reader and writer disagree on the type |

If a topic may rightly be missing, use `try_topic`, `try_subscribe` or
`subscribe_stream`, which return `None`.

**An executor that panics** ends alone. The others go on, and its topics keep
their last value. The panic is passed on when the runner is stopped and joins it.
So whoever depends on a topic should notice that it isn't written any more, by a
[timeout](waiting.md) or by its [age](topics.md#how-old-is-it).

**An [algorithm](algorithms.md) that panics** is reported as crashed, and the safe
command takes over.

## Pacing a loop

A [`Ticker`](../src/rate.rs) keeps a loop at a rate:

```rust,no_run
use aurorus::{Captain, Ticker};

fn poll_a_device(captain: &Captain, id: u16) {
    let mut ticker = Ticker::new(100.0); // Hz
    while captain.is_running(id) {
        // ... ask the device, and publish ...
        ticker.wait();
    }
}
```

It sleeps until the next deadline, not for a fixed time. An iteration that takes
longer makes the next wait shorter, so the average rate is right. After falling
behind by more than a whole period, it doesn't make up for what it missed but
starts counting anew.

`Ticker::from_interval` takes a period instead of a rate. `interval()` returns it,
e.g. as the time step of a simulation.

**Only whoever sets the pace needs one**: a simulation, or a driver that has to
ask its hardware. A loop that works on what others publish should
[wait](waiting.md) for it.
