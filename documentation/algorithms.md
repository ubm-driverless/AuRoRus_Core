# Interchangeable algorithms

Often there are several ways to compute the same command, and one is to be
picked while the program runs: a simple one and a clever one, one for each
situation, or a new one to be tried out. An
[`Orchestrator`](../src/orchestrator.rs) owns them all. Each has its own thread and
is prepared at the start, but **only the selected one computes**. If there is no
command to rely on, a **safe command** takes its place.

```mermaid
flowchart LR
    S["whoever decides"] -- "control/selection" --> O["Orchestrator<br>control"]
    A["simple"] -- "commands" --> O
    B["optimizing"] -. "standing by" .- O
    O -- "motor_command" --> M["Motor"]
    O -- "control/status" --> S
```

- [Setting it up](#setting-it-up)
- [Writing an algorithm](#writing-an-algorithm)
- [Selecting](#selecting)
- [What happens on a switch](#what-happens-on-a-switch)
- [When the safe command is used](#when-the-safe-command-is-used)
- [Watching it](#watching-it)
- [Its topics](#its-topics)

`cargo run --example switching` runs a complete one.

## Setting it up

```rust,no_run
use aurorus::{Algorithm, Orchestrator, Runner};
use std::time::Duration;

const STOP: f64 = 0.0;

fn add(
    runner: &mut Runner,
    simple: Box<dyn Algorithm<f64>>,
    optimizing: Box<dyn Algorithm<f64>>,
) {
    Orchestrator::new("control", "motor_command", STOP, Duration::from_millis(100))
        .with(simple)
        .with(optimizing)
        .selected("simple")
        .leave_within(Duration::from_millis(30))
        .add_to(runner);
}
```

| | |
|---|---|
| `"control"` | Its name, which [its topics](#its-topics) start with |
| `"motor_command"` | The topic it writes. Readers needn't know that there is an orchestrator |
| `STOP` | The safe command |
| 100 ms | How long a command may be relied on: see [below](#how-long-to-rely-on-a-command) |
| `selected` | Who runs until somebody [selects](#selecting). Nobody, if left out |
| `leave_within` | How long to wait for the old one on a switch. 50 ms, if left out |

All algorithms compute the same type of command, which can be anything a [topic
can hold](topics.md#what-it-can-hold). `.boxed()` turns an algorithm into the
`Box` that `with` takes. Their names must differ.

`into_executors` returns the executors instead of adding them to a runner, to
start them as a [group](executors.md#starting-and-stopping-parts-of-the-program).
There can be any number of orchestrators, with different names and outputs.

## Writing an algorithm

One that depends on its input is short:

```rust,no_run
use aurorus::{Algorithm, Captain, Next, Subscription, Turn};
use std::time::Duration;

#[derive(Default)]
struct Simple {
    position: Option<Subscription<f64>>,
}

impl Algorithm<f64> for Simple {
    fn name(&self) -> String {
        "simple".to_string()
    }

    fn prepare(&mut self, id: u16, captain: &Captain) {
        self.position = Some(captain.subscribe("position", id));
    }

    fn run(&mut self, turn: &Turn<f64>, _: &Captain) {
        let position = self.position.as_mut().expect("prepared");
        while let Next::New(position) = position.next(Duration::MAX) {
            turn.publish(-2.0 * position.value);
        }
    }

    fn fresh(&self) -> Box<dyn Algorithm<f64>> {
        Box::new(Self::default())
    }
}
```

| Method | Called | |
|---|---|---|
| `name` | any time | What it is selected by |
| `claim_writing_topics` | before anything runs | Optional: topics besides its commands |
| `prepare` | once, at the start, selected or not | Optional: subscribe, load, allocate |
| `standby` | every time it isn't its turn | Optional: [keep things ready](#keeping-things-ready) |
| `run` | every time it is selected | Compute, until the turn ends |
| `fresh` | on a restart | A new instance, as first constructed |

`prepare`, `standby` and `run` are all called on the algorithm's own thread. What
is in `self` lasts from one to the next, so **start `run` by resetting what has
gone stale**: an integrator, or a first guess from a minute ago.

**There is no step.** `run` is the algorithm's own loop. It can wait for topics,
compute without ever pausing, or keep a rate, and publish as often as it has
something better.

### Compute without pausing

An optimization always has something to do. It takes the latest input whenever it
starts over:

```rust,no_run
use aurorus::{Subscription, Turn};

fn run(position: &mut Subscription<f64>, turn: &Turn<f64>) {
    let mut best = 0.0;
    while turn.is_active() {
        let goal = position.latest().into_value();
        for _ in 0..1000 {
            if !turn.is_active() {
                return;
            }
            best += 0.01 * (goal - best); // one iteration of a solver
        }
        turn.publish(best);
    }
}
```

### Keep a rate

One that is tuned for a set rate keeps it with a `Ticker`, but waits with
`turn.wait`, which ends early if the turn does:

```rust,no_run
use aurorus::{Subscription, Ticker, Turn};

fn run(position: &mut Subscription<f64>, turn: &Turn<f64>) {
    let mut ticker = Ticker::new(50.0); // Hz
    while turn.is_active() {
        turn.publish(-2.0 * position.latest().value);
        turn.wait(&mut ticker);
    }
}
```

### Use more threads

A `Turn` can be shared with threads the algorithm starts itself. It has to end
them before it returns, as `std::thread::scope` does:

```rust,no_run
use aurorus::Turn;

fn run(turn: &Turn<f64>) {
    std::thread::scope(|scope| {
        for first_guess in [-1.0, 0.0, 1.0] {
            scope.spawn(move || {
                let mut guess: f64 = first_guess;
                while turn.is_active() {
                    guess = guess.cos();
                    turn.publish(guess);
                }
            });
        }
    });
}
```

### Leave when the turn is over

A thread can't be interrupted from outside, so **the algorithm has to notice**.
Until it returns, the next one waits.

| It is | It notices by |
|---|---|
| waiting on a subscription made with its own id | `Next::Stopped`, at once |
| in `turn.wait(&mut ticker)` | returning `false`, at once |
| computing | `turn.is_active()`. It costs two atomic reads, so ask in every iteration |
| in `ticker.wait()` or a sleep | not at all. Don't |

The time between two looks is how long a switch may take.

What is published after the turn has ended doesn't count, and `publish` returns
`false`. There is no need to check before.

### Keeping things ready

With `standby`, an algorithm can keep up to date what would take long to make
when it is selected:

```rust,no_run
use aurorus::{Next, Subscription};
use std::time::Duration;

struct Planner {
    map: Subscription<Vec<f64>>,
    distances: Vec<f64>,
}

impl Planner {
    /// Its `standby`.
    fn keep_ready(&mut self) {
        while let Next::New(map) = self.map.next(Duration::MAX) {
            self.distances = map.iter().map(|x| x.sqrt()).collect();
        }
    }
}
```

Being selected ends the wait. As with `run`, a long computation in it delays the
start. If `standby` returns, nothing happens until the algorithm is selected.

### Share nothing that changes

Two algorithms may run at once, while switching away from one that is stuck. So
they must not share anything they change, such as a device or a file. What is
only read can be shared.

## Selecting

Whoever decides claims the topic `control/selection` and writes the name to it:

```rust,no_run
use aurorus::{Captain, Selection, selection_topic};

/// In `claim_writing_topics`.
fn claim(captain: &Captain, id: u16) {
    captain.claim_writer::<Selection>(&selection_topic("control"), id, || None);
}

/// In `run`.
fn decide(captain: &Captain, id: u16, is_difficult: bool) {
    let name = if is_difficult { "optimizing" } else { "simple" };
    captain
        .topic::<Selection>(&selection_topic("control"))
        .write(id, Some(name.to_string()))
        .expect("it claimed the topic");
}
```

It may be a user interface, or an executor that judges the situation.

- Writing `None`, or a name nobody has, selects nothing: the safe command
  counts.
- Writing the same name again changes nothing.
- Until somebody writes, what was given to `selected` counts. Use that for the
  first choice, not the seed of the topic: whether that counts depends on who
  registers the topic first.
- **The executor that claims the topic should last as long as the
  orchestrator.** If its group is stopped, the topic goes with it, and a new one
  of the same name isn't noticed.

## What happens on a switch

```mermaid
sequenceDiagram
    participant S as whoever decides
    participant O as Orchestrator
    participant A as old one
    participant B as new one
    S->>O: selection
    O->>A: the turn is over
    Note over A: what it still publishes<br>doesn't count
    A-->>O: has left run
    O->>B: a new turn
    B->>O: first command
    Note over O: until here, the old one's last command<br>holds, for as long as it may be relied on
```

1. The old algorithm loses its turn at once.
2. The orchestrator waits for it to leave `run`.
3. The new one gets its turn, and starts.

For algorithms that look at their turn often, all of it is done in a fraction of
a millisecond. The status says [how long it took](#watching-it).

**If the old one doesn't leave** within `leave_within`, it is reported as `Stuck`
and the new one starts regardless. Its thread can't be killed, so it goes on using
the processor. If it returns after all, it can be selected again.

**Every turn has its own number.** When the same algorithm is selected again, a
command left from its previous turn doesn't pass for one of the new.

If the selection changes again before a switch is complete, the latest counts.

## When the safe command is used

- Nothing is selected.
- The selected algorithm returned from `run`, or panicked.
- Its last command is older than allowed. This includes one that is still
  preparing, and one stuck in an earlier turn.
- At the start, before anything else, and at the end: it is the last thing
  written.

It is repeated as often as commands would go stale, so the output is never older
than that while the orchestrator runs. Whoever acts on the output should still
[check its age](topics.md#how-old-is-it), in case the whole program hangs. That
holds twice for a real machine.

**Choose a command that is safe at any moment**: it may come in the middle of
anything. If standing still at once isn't safe, let the executor that acts on the
output slow down in a controlled way.

### How long to rely on a command

The last argument of `new` has to be

- longer than any algorithm ever takes between two commands. Otherwise safe
  commands interrupt it for no reason;
- as short as the machine can bear going on blindly.

If the two don't meet, an algorithm is too slow. It can publish what it has so
far, more often.

A forwarded command counts as written when the orchestrator forwards it, which is
right away. Its age as an algorithm's command counts from when that published it.

## Watching it

`status_topic("control")` holds an `OrchestratorStatus`, written whenever it
changes:

```rust,no_run
use aurorus::{AlgorithmState, Captain, Next, OrchestratorStatus, status_topic};
use std::time::Duration;

fn watch(captain: &Captain, id: u16) {
    let mut status = captain.subscribe::<OrchestratorStatus>(&status_topic("control"), id);
    while let Next::New(status) = status.next(Duration::MAX) {
        println!("{:?} is active, safe command: {}", status.active, status.safe);
        for algorithm in &status.algorithms {
            if algorithm.state == AlgorithmState::Crashed {
                println!("{} has crashed", algorithm.name);
            }
        }
    }
}
```

| Field | |
|---|---|
| `selected` | What was asked for, whether there is such an algorithm or not |
| `active` | Whose turn it is. `None` while the previous one is still leaving |
| `safe` | Whether the output is the safe command |
| `algorithms` | Each one's name and state, in the order they were added |
| `last_switch` | From whom to whom, how long until the old one left (`left_after_us`), and until the new one's first command (`first_command_after_us`) |

```mermaid
stateDiagram-v2
    [*] --> Preparing
    Preparing --> Standby
    Standby --> Running: selected
    Running --> Standby: turn over, left in time
    Running --> Stuck: turn over, didn't leave
    Stuck --> Standby: left after all
    Running --> Finished: returned by itself
    Finished --> Standby: deselected
    Preparing --> Crashed: panic
    Standby --> Crashed: panic
    Running --> Crashed: panic
```

| State | |
|---|---|
| `Preparing` | In `prepare`. If it is selected already, it starts right after |
| `Standby` | Ready |
| `Running` | In `run` |
| `Finished` | Returned from `run` before its turn ended. Select something else, or nothing, before selecting it again |
| `Crashed` | Panicked. It stays so until a [restart](executors.md#starting-everything-over) |
| `Stuck` | Hasn't left `run` in time |

## Its topics

For an orchestrator called `control`:

| Topic | Function | Type | Written by |
|---|---|---|---|
| `control/selection` | `selection_topic` | `Selection` | whoever decides |
| `control/status` | `status_topic` | `OrchestratorStatus` | the orchestrator |
| `control/command/<algorithm>` | `command_topic` | `Proposal<C>` | the algorithm |
| `control/report/<algorithm>` | `report_topic` | `AlgorithmReport` | the algorithm |

and the output, under the name it was given. The last two are for the
orchestrator, but a recording holds them like any other: it shows who wanted what.
As only one computes, it doesn't show what the others would have done.

The executors are called `control`, and `control/<algorithm>`.

## If something isn't right

| | Likely because |
|---|---|
| The output is always the safe command | Nothing is selected, or the name is misspelled: compare `selected` and `algorithms` in the status |
| It changes between commands and the safe one | An algorithm takes longer between two commands than they may be relied on |
| Switches take long, or end in `Stuck` | The old one doesn't look at its turn: a long computation, a sleep, or `ticker.wait` |
| An algorithm is `Finished` right after it was selected | Its loop ended by itself, e.g. `while let Next::New(..)` on a timeout |
| It starts off with a jump | `run` doesn't reset what is left from the last turn, or acts on an old value: see [what counts as new](waiting.md#what-counts-as-new) |
