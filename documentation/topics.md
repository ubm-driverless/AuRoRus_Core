# Topics

A topic is a named, typed place in memory that one executor writes and any number
of others read. There are two kinds.

| | [`RwLockTopic<T>`](../src/topic.rs) | [`StreamTopic<T>`](../src/stream.rs) |
|---|---|---|
| Holds | the latest value | the last `capacity` values |
| A slow reader | skips values | gets them all, or is told how many it missed |
| A fast reader | gets the same value again | gets nothing new |
| Before the first write | holds its seed | is empty |
| Claimed with | `claim_writer` | `claim_stream` |
| Read with | `topic`, `subscribe` | `subscribe_stream` |

**Which one?** Ask what a skipped value does to the reader. If only the current
state matters, as to a controller or a display, take the first. If skipping one
makes the result wrong, as when integrating a sensor or counting events, take the
second. When in doubt, take the first.

## What it can hold

Any type that is `Clone + Send + Sync + 'static` and that
[serde](https://serde.rs) can serialize. A latest-value topic's also has to be
deserialized.

```rust
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Pose {
    x_m: f64,
    y_m: f64,
    heading_rad: f64,
}

/// Large: shared between readers, not copied for each.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Image {
    width: u32,
    height: u32,
    pixels: Arc<Vec<u8>>,
}
```

- **Reading clones.** That is right for anything up to a few KB. Put what is
  larger in an `Arc`: then all that is copied is a pointer.
- **Put what belongs together in one topic.** Two topics are written one after
  the other, and a reader may see the new one of the first and the old one of the
  second.
- **Say the unit in the field's name.** A type is shared by people who never talk
  to each other.
- Some serde attributes don't go with recordings: see [what can be
  recorded](recording.md#what-can-be-recorded).

## Claiming and finding

```rust,no_run
use aurorus::Captain;

/// In `claim_writing_topics`.
fn claim(captain: &Captain, id: u16) {
    captain.claim_writer("speed", id, || 0.0);
    captain.claim_stream::<f64>("acceleration", id, 200);
}

/// In `run`, before the loop.
fn find(captain: &Captain, id: u16) {
    let speed = captain.topic::<f64>("speed");
    let brake = captain.try_topic::<f64>("brake"); // may be missing
    let accelerations = captain.subscribe_stream::<f64>("acceleration", id);
    // Whoever claimed a stream gets it back by claiming it again.
    let mine = captain.claim_stream::<f64>("acceleration", id, 200);
}
```

| Method | Returns | If it isn't there, or of another type |
|---|---|---|
| `claim_writer`, `claim_stream` | the topic, now yours | makes it / ends the process |
| `topic` | the topic | ends the process |
| `try_topic` | an `Option` | `None` |
| `subscribe` | a [subscription](waiting.md) | ends the process |
| `try_subscribe`, `subscribe_stream` | an `Option` | `None` |

**One writer.** A write under any other id returns
`TopicError::UnauthorizedWriter`. After claiming a topic, that can't happen, which
is what `.expect("it claimed the topic")` says.

**The seed** is that of whoever registers a topic first. Normally that is its
writer. It isn't if the topic was registered without one, as by
`Runner::register_topic`.

**Look topics up once**, before the loop. It takes a lock and a search by name.
The handle stays good, except for topics of a
[group](executors.md#starting-and-stopping-parts-of-the-program) that may be
stopped.

**Names** are free. When there are several of a kind, start with whose it is:
`left/speed`, `right/speed`. [Orchestrators](algorithms.md#its-topics) name
theirs so.

## Reading and writing

```rust
use aurorus::Captain;

let captain = Captain::new();
let me = 0;
let speed = captain.claim_writer("speed", me, || 0.0);

assert!(speed.read().is_seed());

speed.write(me, 3.5).unwrap();
let now = speed.read();
assert_eq!(now.value, 3.5);
assert_eq!(now.meta.write_count, 1);

assert!(speed.write(7, 9.9).is_err(), "7 isn't its writer");
```

What reading returns is a **`Stamped<T>`**: the value, and what the topic noted
about the write. It can be used as if it were a `T`, and `into_value()` takes the
value out.

| `meta` | |
|---|---|
| `write_count` | How many times the topic was written. `0`: never, it is the seed |
| `written_at` | When, as an `Instant`. `None` for the seed |
| `written_at_unix_us` | The same, in microseconds since 1970. For whatever leaves the process |

The topic stamps every write itself, so no writer can forget to. `topic.meta()`
returns only this, without cloning the value.

### How old is it?

**A topic never becomes empty.** When its writer hangs or crashes, readers go on
getting the last value. Whoever acts on one should look at its age:

```rust
use aurorus::Stamped;
use std::time::Duration;

fn is_fresh<T>(value: &Stamped<T>) -> bool {
    value.age().is_some_and(|age| age < Duration::from_millis(100))
}
```

`age()` is `None` for the seed: nobody has ever said so.

The age is counted from the write. If a value was old already when it was
written, as an image that took 50 ms to transfer, put when it was taken in the
value itself.

### Every value

```rust
use aurorus::Captain;

let captain = Captain::new();
let (sensor, estimator) = (0, 1);
let accelerations = captain.claim_stream("acceleration", sensor, 3);
let mut readings = captain
    .subscribe_stream::<f64>("acceleration", estimator)
    .unwrap();

for i in 0..5 {
    accelerations.write(sensor, f64::from(i)).unwrap();
}
let batch = readings.take();
let values: Vec<f64> = batch.values.iter().map(|v| v.value).collect();
assert_eq!(values, [2.0, 3.0, 4.0]);
assert_eq!(batch.missed, 2);
```

- Every reader has its own place. One reading doesn't take anything from the
  others.
- A new subscription starts from the oldest value still held. `skip()` jumps to
  now.
- **The writer never waits.** A reader that falls behind by more than the
  capacity loses the oldest values, and `missed` says how many. What to do about
  it is the reader's decision, e.g. to start its estimate over.
- **Choose the capacity** as the rate times the longest a reader may be away. At
  200 Hz and for half a second, that is 100. It costs memory, but no time.

## Time

All stamps are read off one clock, [`clock`](../src/clock.rs). It gives
microseconds since 1970, but it is anchored once, when it is first asked, and runs
on the monotonic clock from there. So the differences between two stamps are
right, even if the system's clock is set in between.

```rust
use aurorus::clock;
use std::time::{Duration, Instant};

let now = Instant::now();
let later = now + Duration::from_millis(5);
let apart = clock::unix_us(later) - clock::unix_us(now);
assert!(apart.abs_diff(5_000) <= 1, "to the microsecond");
```

Use `clock::now_unix_us()` for time stamps of your own, so that they can be
compared with those of topics and recordings. Between two machines, or two runs,
they are as good as the machines' clocks.
