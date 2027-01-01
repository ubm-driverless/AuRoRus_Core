# Recording and inspecting

Everything the executors tell each other goes through topics. So whoever sees the
topics sees what the program did. Any topic can be recorded to a file or looked at
while everything runs, without code of its own.

- [Recording](#recording)
- [What is recorded](#what-is-recorded)
- [Who writes and reads what](#who-writes-and-reads-what)
- [What can be recorded](#what-can-be-recorded)
- [Reading it back](#reading-it-back)
- [Looking at topics live](#looking-at-topics-live)
- [The file format](#the-file-format)

`cargo run --example recording` records a second, and reads it back. To watch a
recording in the browser, see [viewing](viewing.md).

## Recording

**From the very start**, as a group added to the runner:

```rust,no_run
use aurorus::{DEBUG_GROUP, DebugRecorder, Runner};

fn record_all(runner: &mut Runner, recorder: &DebugRecorder) -> Result<(), String> {
    let executor = recorder.begin("session.debug".into(), 100.0)?;
    runner.add_group(DEBUG_GROUP, vec![executor]);
    Ok(())
}
```

**While everything runs**, from any executor:

```rust,no_run
use aurorus::{Captain, DebugRecorder};

fn toggle(captain: &Captain, recorder: &DebugRecorder, on: bool) -> Result<(), String> {
    if on {
        recorder.start(captain, "session.debug".into(), 100.0)
    } else {
        recorder.stop(captain)
    }
}
```

The number is how often, in Hz, it looks for something new. Folders in the path
are created, and a file that is there already is **overwritten**.
`DebugFileReader::generated_filename()` makes up a name from the date and time.
For a name that a user typed, and not to overwrite anything:

```rust
use aurorus::debug_format::{file_name, unused_path};
use std::path::{Path, PathBuf};

/// `lap` becomes `recordings/lap.debug`, or `lap_2.debug` if that is taken.
fn path_for(typed: &str) -> Result<PathBuf, String> {
    // Made up if blank. An error if it isn't a plain name, e.g. `../lap`.
    let name = file_name(typed, "debug")?;
    Ok(unused_path(&Path::new("recordings").join(name)))
}
```

The extension is up to you. `generated_stem()` is the date and time without one.

- **It needs `Runner::run_until_stopped`**: a recording is a
  [group](executors.md#starting-and-stopping-parts-of-the-program) of executors.
- **`stop` returns before the file is complete.** It is once `status()` says
  `Saved`. If the program ends in order, the file is complete as well. Have it do
  so on Ctrl-C, with [`on_signals`](executors.md#stopping).
- **A restart ends it.** Start another.
- The recorder can be cloned. Every clone is the same recorder, so it can be
  kept outside the executors, across restarts.

**Only some topics**, or several recordings at a time: give each recorder a group
of its own.

```rust
use aurorus::DebugRecorder;

let recorder = DebugRecorder::for_topics(
    "positions",
    vec!["position".to_string(), "target".to_string()],
);
```

**With the seeds of some topics**, while nobody has written them. For what is set
once, when it is claimed, such as a configuration:

```rust
use aurorus::DebugRecorder;

let recorder = DebugRecorder::new().with_seeds_of(vec!["configuration".to_string()]);
```

In the file a seed looks like any other value. So don't ask for a sensor's: it
would read as a measurement.

**With a note at the beginning**, e.g. the configuration that was used:
`start_with` takes `DebugPreamble`s. Each becomes a topic with a single sample at
time 0. Fill its payload with `debug_format::encode`.

### How it is going

`status()` returns a `DebugStatus`:

| Field | |
|---|---|
| `state` | `Idle`, `Recording`, `Saving`, `Saved` or `Failed` |
| `path`, `frequency_hz`, `duration_s` | What was asked for, and for how long it has run |
| `samples` | How many values are in the file |
| `missed_writes` | How many writes were replaced by the next before it looked |
| `achieved_hz` | How often it really looked, over the last 5 s |
| `falling_behind` | Whether that is under 80% of what was asked for. It prints a warning as well |
| `interrupted` | Whether it ended without `stop`: by a restart, or the end of the program. The file is complete all the same |
| `error` | Why it failed |

## What is recorded

At every look, it writes down the topics that **somebody claimed** and that were
written since the last one.

- Of a **latest-value topic**, only the latest value. Written faster than the
  recorder looks, some are missed, and counted. To have them all, look more often,
  or make it a stream.
- Of a **stream**, every value, as long as its capacity lasts from one look to
  the next.
- **The time is when it was written**, not when the recorder looked. So it is
  precise however rarely it looks.
- A latest value written before the recording started is recorded with time 0. It
  is what held at the start.
- A topic's **seed** isn't recorded, as nobody wrote it. A topic never written
  has no samples in the file. If asked for by `with_seeds_of` it is, with time 0, or for a topic
  that appears later, when the recorder first saw it. A seed that was replaced
  before the recorder looked isn't.
- A topic that starts and stops with its group is recorded each time.

Topics that don't change cost nothing. Encoding happens on the recorder's thread,
so writers don't wait for the file. All they may wait for is a copy, or for a
stream the copy of all new values: put large values in an `Arc`.

## Who writes and reads what

A recording also holds, without being asked:

- **the executors** that ran, and when they started and stopped, but for the
  recorder itself;
- **which topics each writes**, because it claimed them;
- **which topics each reads**, because it subscribed to them or got them with
  `captain.topic` or `try_topic`;
- **how each topic's values are made up**: the names and types of their fields, also
  of a topic never written, from its seed.

That an executor reads a topic means that it asked for it, not that it looked at any
value. Not noticed are:

- a `captain.topic` on a thread that an executor started itself. `subscribe` is, as
  it is told the executor's id;
- who looks at everything with `debug_topics_snapshot`.

What a value doesn't show isn't known: the content of a list that was always empty, or
an enum's variant that never came up. A preamble has no such description.

Finding it out takes a moment for every value: about 1 ms for 1 MB of bytes, 4 ms for
a list of 100,000 small structs. A thread of its own does it, so neither the writers
nor the recorder wait for it, unless over 64 MB of values are left to look at.

## What can be recorded

Values are written with [bincode](https://docs.rs/bincode), which is small and
fast, but doesn't write down how a type is made up. Some of what serde can do
doesn't go with that:

| In a topic's type | |
|---|---|
| `#[serde(flatten)]` | **Can't be encoded: the recorder panics** |
| `#[serde(untagged)]`, `#[serde(tag = "...")]` | Recorded, but can't be decoded |
| `#[serde(skip_serializing_if = "...")]` | Recorded, but can't be decoded once it skipped something |
| `serde_json::Value` | Recorded, but can't be decoded |

Plain structs, tuples, enums, collections, `Option` and `Arc` are fine. A type
that JSON needs in another form is best turned into it where the JSON is made.

**Decoding takes the type as it was.** A field added, removed or moved since, and
old files can't be read with the new type, or worse, are read wrongly. Keep the
version of the program with the file, or the old type in the code.

## Reading it back

```rust,no_run
use aurorus::debug_format::DebugFileReader;
use std::error::Error;
use std::path::Path;

/// Every value of `topic`, and how many seconds into the recording it was written.
fn read(path: &Path, topic: &str) -> Result<Vec<(f64, f64)>, Box<dyn Error>> {
    // The others' samples are skipped, and don't take up memory.
    let recording = DebugFileReader::open_topics(path, &|name| name == topic)?;
    let mut values = Vec::new();
    for sample in &recording.samples {
        values.push((sample.timestamp_us as f64 / 1e6, sample.decode::<f64>()?));
    }
    Ok(values)
}
```

| | |
|---|---|
| `DebugFileReader::open(path)` | Reads everything into memory |
| `DebugFileReader::open_topics(path, keep)` | Only the topics `keep` returns `true` for |
| `recording.topics` | The name of each topic that has samples, and its writer's. `topics[sample.topic_id]` is whose a sample is |
| `recording.samples` | In the order they were recorded |
| `sample.timestamp_us` | When it was written, in microseconds since the start |
| `recording.session_start_unix_micros` | When that was, on the same [clock](topics.md#time) as the topics' stamps |
| `sample.write_count` | Which write of its topic it was. Where it jumps, some were missed |
| `sample.decode::<T>()` | The value |
| `recording.executors` | Who ran, from when to when |
| `recording.links` | [Who writes and reads what](#who-writes-and-reads-what) |
| `recording.details` | By topic: whether it is a stream, and how its values are made up |
| `sample.decode_with(&structure)` | The value, without its type |

**Without the types**, e.g. in a tool for any recording:

```rust,no_run
use aurorus::debug_format::DebugFileReader;
use std::error::Error;
use std::path::Path;

fn print_all(path: &Path) -> Result<(), Box<dyn Error>> {
    let recording = DebugFileReader::open(path)?;
    for sample in &recording.samples {
        let name = &recording.topics[usize::from(sample.topic_id)].name;
        if let Some(details) = recording.details.get(name) {
            // The names of the fields are in `details.structure`.
            println!("{name}: {:?}", sample.decode_with(&details.structure));
        }
    }
    Ok(())
}
```

It is an error for the types that [can't be decoded](#what-can-be-recorded), as soon
as two values are made up differently.

The samples of one topic are in the order of their times. Those of different
topics may be slightly out of order: sort them by `timestamp_us` to replay
everything as it happened.

**A file cut short is still good**, up to where it was cut. If the
process is killed, about the last second is missing. If the power goes, it may be
more, as the system writes to the disk when it likes. For the same reason, `open`
doesn't complain about a damaged record: it stops there.

## Looking at topics live

`Captain::debug_topics_snapshot` returns every topic there is, whatever its type,
for a user interface that shows them all:

```rust,no_run
use aurorus::Captain;

fn print_all(captain: &Captain) {
    for (name, topic) in captain.debug_topics_snapshot() {
        let writer = topic.writer().map(|id| captain.name_of(id));
        let (value, meta) = topic.read_json(10_000);
        match value {
            Some(json) => println!("{name} by {writer:?}, {}: {json}", meta.write_count),
            None => println!("{name}: nothing yet, or too large to show"),
        }
    }
}
```

`read_json` gives up as soon as the JSON takes more than the given bytes, so a
huge value costs little. It is also `None` for what JSON can't express, such as a
map whose keys aren't strings. JSON has no infinity nor NaN: they become `null`.

`Captain::links` says who writes and who reads each of them, as far as
[recordings](#who-writes-and-reads-what) know it, e.g. to draw a graph:

```rust,no_run
use aurorus::{Captain, Role};

fn print_links(captain: &Captain) {
    for link in captain.links() {
        let executor = captain.name_of(link.executor_id);
        match link.role {
            Role::Writer => println!("{executor} -> {}", link.topic),
            Role::Reader => println!("{} -> {executor}", link.topic),
        }
    }
}
```

To tell whether something changed since the last look, compare
`(captain.epoch(), meta.write_count)`. The count alone starts over on a restart.

`Runner::activate_verbose` prints a line about every topic registered, and every
executor and group started or stopped.

## The file format

For reading a recording without this crate. All numbers are little-endian.

**Header**, 29 bytes:

| Bytes | Type | |
|---|---|---|
| 4 | | `ADBG` |
| 1 | `u8` | Version of the format: 2 |
| 8 | `f64` | How often the recorder looked, in Hz |
| 16 | `u128` | When the recording started, in microseconds since 1970 |

**Records** follow until the end of the file. There is no index. Each is

| Type | |
|---|---|
| `u8` | What it is |
| `u32`, then as many bytes | Its body. Skip it if you don't know what it is |

In a body, a text is a `u16` and then as many bytes of UTF-8. A time is a `u64`, in
microseconds since the recording started.

`0x01`, a topic, before its first sample:

| Type | |
|---|---|
| `u16` | Its id, counting up from 0 |
| text | Its name |
| text | Its writer's name |

`0x02`, a sample:

| Type | |
|---|---|
| `u16` | The topic's id |
| time | When it was written |
| `u64` | Which write of its topic it was, counting from 1. 0 for a seed or a preamble |
| the rest | The value, encoded with bincode 2 in its standard configuration |

`0x03`, an executor that started:

| Type | |
|---|---|
| `u16` | Its id |
| time | When. 0 if before the recording |
| text | Its name |

`0x04`, an executor that stopped:

| Type | |
|---|---|
| `u16` | Its id |
| time | When |

`0x05`, an executor that writes or reads a topic:

| Type | |
|---|---|
| `u16` | The executor's id |
| `u8` | 0 if it writes, 1 if it reads |
| time | Since when. 0 if before the recording |
| text | The topic's name |

`0x06`, what is known of a topic. Written again when more is known; the last one
counts:

| Type | |
|---|---|
| `u8` | 1 for a stream, 0 for a latest-value topic |
| text | The topic's name |
| the rest | How its values are made up: a `Structure`, as JSON |

**Version 1**, up to 0.3.2, had only the first two. They came without the length of
their body, and a sample had the length of its value, a `u32`, where the number of
the write is now. `DebugFileReader` still reads it. The other way round, 0.3.2 and
before refuse version 2.

`DebugFileWriter` writes such a file by hand, e.g. to convert other data to it.
