# Waiting for topics

An executor that works on a topic doesn't need to look at it at some rate. It can
subscribe, and sleep until the next value is there:

```rust,no_run
use aurorus::{Captain, Next};
use std::time::Duration;

fn run(captain: &Captain, id: u16) {
    let mut position = captain.subscribe::<f64>("position", id);
    loop {
        match position.next(Duration::from_millis(100)) {
            Next::New(position) => println!("now at {}", position.value),
            Next::Timeout => println!("the writer is late, or gone"),
            Next::Stopped => break,
        }
    }
}
```

Polling at a fixed rate adds a delay of up to a whole period between a value
being written and being read, and computes twice from the same value if it is
faster than the writer. Waiting only adds the time it takes to wake a thread.

```mermaid
sequenceDiagram
    participant W as Writer
    participant T as Topic
    participant R as Reader
    R->>T: next(100 ms)
    Note over R: sleeps
    W->>T: write
    T-->>R: New
    Note over R: computes
    W->>T: write
    W->>T: write
    R->>T: next(100 ms)
    T-->>R: New: the latest, at once
```

## Wait or poll?

| The executor | Should |
|---|---|
| computes something from a topic | wait for it |
| combines several topics | wait for the one that matters most, and read the others |
| reacts to each of several topics | wait with [`wait_any`](#several-topics) |
| moves something on by itself: a simulation, a driver asking its hardware | keep a rate, with a `Ticker` |
| always has something to compute: an optimization | neither. Take `latest()` whenever it starts over |
| shows something to people | keep a low rate |

## What there is

A `Subscription` belongs to one executor, and remembers what it has handed out.

| | Waits | Returns |
|---|---|---|
| `next(timeout)` | yes | `New(value)`, `Timeout` or `Stopped` |
| `take()` | no | the new value, or `None` |
| `latest()` | no | the latest value, new or not, which counts as seen from now on |

`next(Duration::MAX)` waits forever. It still ends when the executor is told to
stop. If a timeout calls for nothing special, this is all it takes:

```rust,no_run
use aurorus::{Captain, Next};
use std::time::Duration;

fn run(captain: &Captain, id: u16) {
    let mut position = captain.subscribe::<f64>("position", id);
    while let Next::New(position) = position.next(Duration::MAX) {
        println!("now at {}", position.value);
    }
}
```

With a finite timeout, that loop would also end on the first silence.

For a [stream](topics.md#every-value), `subscribe_stream` returns a
`StreamSubscription`. Its `next` and `take` return every value not read yet, and
how many were missed; `skip` jumps to now.

## What counts as new

A value is new if it was written since the subscription last returned one.

- **Written while the executor was busy**, it is returned at once. Nothing is
  overlooked between two calls.
- **Of several written meanwhile**, only the latest is returned. If every one
  matters, use a stream.
- **Written before subscribing**, it is new to the first call. It may be old by
  then: look at its `age()` if that matters.
- **The seed** is never new.
- **The same value written again** is new. It is the write that counts.

`Stopped` comes before anything new, so a loop always ends.

## Several topics

`wait_any` returns when any of them has something new:

```rust,no_run
use aurorus::{Captain, wait_any};
use std::time::Duration;

fn run(captain: &Captain, id: u16) {
    let mut position = captain.subscribe::<f64>("position", id);
    let mut target = captain.subscribe::<f64>("target", id);
    let mut goal = 0.0;
    while !wait_any(&[&position, &target], Duration::from_millis(100)).is_stopped() {
        if let Some(target) = target.take() {
            goal = target.value;
        }
        if let Some(position) = position.take() {
            println!("{} to go", goal - position.value);
        }
    }
}
```

- **`take` from every one of them before waiting again.** One left with something
  new makes the next `wait_any` return at once, and the loop spins.
- Subscriptions of latest values and of streams can be mixed.
- They must all belong to the same executor, and there must be at least one.
  Otherwise it panics.

If one topic sets the pace and the others are only looked up, wait for that one:

```rust,no_run
use aurorus::{Captain, Next};
use std::time::Duration;

fn run(captain: &Captain, id: u16) {
    let mut position = captain.subscribe::<f64>("position", id);
    let target = captain.topic::<f64>("target");
    while let Next::New(position) = position.next(Duration::MAX) {
        println!("{} to go", target.read().value - position.value);
    }
}
```

## Things to keep in mind

- **Decide what a timeout means.** With a finite one, the executor learns that
  its input stopped, and can do something about it. Waiting forever, it doesn't.
- **The rate is the writer's.** If a computation depends on the time between two
  values, take it from their stamps. Don't assume it.
- **Two executors must not only wait for each other.** Of any circle, one has to
  go on by itself, with a `Ticker` or a timeout.
- **Pass the executor's own id.** It is what a stop wakes. With another's, the
  loop doesn't end when it should.
- **Being slower than the writer is fine.** Whoever takes 30 ms per value gets
  the latest every time, and never falls behind.
- **Nothing else wakes it.** An executor that also waits for a socket or a channel
  needs a timeout, or a thread that turns that into a topic.

How it works, and why no wake-up can get lost, is in
[Design](design.md#how-waiting-works).
