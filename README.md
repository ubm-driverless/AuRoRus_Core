# AuRoRus Core

A small Rust framework for programs made of independent threads that share data
through named, typed topics.

It suits programs where several things happen at once, each at its own pace:
sensors are read, states estimated, commands computed, results recorded. It
knows nothing about what the data means, and has no opinion on it.

```mermaid
flowchart LR
    S["Sensor"] -- "measurement" --> E["Estimator"]
    E -- "state" --> C["Controller"]
    C -- "command" --> A["Actuator"]
    E -- "state" --> D["Display"]
```

Each box is an **executor**, with a thread of its own. Each arrow is a **topic**.
No box knows the others, so any can be replaced, tested or left out by itself.

- **One writer per topic**, any number of readers. Checked before anything runs.
- **The latest value, or every value** in order, whichever a topic is for.
- **Waiting instead of polling**: an executor can sleep until a topic is written,
  and wakes up right then, or as soon as it is told to stop.
- **Interchangeable algorithms**: many are ready, one computes, and they can be
  swapped while everything else keeps running. A safe command takes over when none
  has anything to say.
- **Recording**: any topic can be recorded to a file, with no code of its own.
- **Little to learn, and to read**: one trait to implement, no macros, no code
  generation, no asynchronous runtime.

## Is it for you?

| You want | |
|---|---|
| Several loops at different rates in one program, sharing their latest results | Yes |
| To swap or restart parts of a program while it runs | Yes |
| To find out afterwards what happened | Yes |
| Several processes or machines talking to each other | No. It is one process, though an executor can translate to a network |
| Guaranteed reaction times | No. The operating system decides who runs when |
| Thousands of tasks that mostly wait for a network | No. Use an asynchronous runtime |
| To compute one thing faster on many cores | No. Use a thread pool |

## Getting started

```toml
[dependencies]
aurorus = { git = "https://github.com/ubm-driverless/AuRoRus_Core" }
```

It needs Rust 1.95 or later. It is tested on Linux and macOS. One executor that
writes a topic, and one that waits for it:

```rust
use aurorus::{Captain, Executor, Next, Runner, Ticker};
use std::time::Duration;

struct Sensor { id: u16 }

impl Executor for Sensor {
    fn init(&mut self, id: u16) { self.id = id; }

    // Topics are claimed before any thread starts.
    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer("temperature", self.id, || 20.0);
    }

    fn run(&mut self, captain: &Captain) {
        let temperature = captain.topic::<f64>("temperature");
        let mut ticker = Ticker::new(50.0); // Hz
        while captain.is_running(self.id) {
            temperature.write(self.id, 21.5).unwrap();
            ticker.wait();
        }
    }

    fn name(&self) -> String { "Sensor".into() }
    fn fresh(&self) -> Box<dyn Executor> { Box::new(Sensor { id: 0 }) }
}

struct Display { id: u16 }

impl Executor for Display {
    fn init(&mut self, id: u16) { self.id = id; }

    fn run(&mut self, captain: &Captain) {
        let mut temperature = captain.subscribe::<f64>("temperature", self.id);
        loop {
            match temperature.next(Duration::from_millis(100)) {
                Next::New(value) => println!("{} °C", value.value),
                Next::Timeout => println!("the sensor is silent"),
                Next::Stopped => return,
            }
        }
    }

    fn name(&self) -> String { "Display".into() }
    fn fresh(&self) -> Box<dyn Executor> { Box::new(Display { id: 0 }) }
}

fn main() {
    let mut runner = Runner::new();
    runner.add_executor(Sensor { id: 0 }.boxed());
    runner.add_executor(Display { id: 0 }.boxed());
    runner.run_all();
    std::thread::sleep(Duration::from_millis(200));
    runner.stop();
    runner.join_all();
}
```

[Getting started](documentation/getting_started.md) explains every line of a
program like this one, and builds it step by step.

## The words it uses

| | |
|---|---|
| **Executor** | One participant, with its own thread. What you write |
| **Topic** | A named, typed value that one executor writes and others read |
| **Stream** | A topic that keeps every value, not just the latest |
| **Seed** | What a topic holds before it is first written |
| **Captain** | What all executors share: the topics, and the signal to stop |
| **Runner** | What owns the executors, and starts and stops them |
| **Subscription** | An executor's view of a topic, to wait for its next value |
| **Group** | Executors started and stopped together while the others run |
| **Orchestrator** | What lets one of several algorithms compute, and switches between them |
| **Turn** | An algorithm's right to command, from being selected to being deselected |

## Documentation

| Guide | About |
|---|---|
| [Getting started](documentation/getting_started.md) | A first program, step by step |
| [Executors and the runner](documentation/executors.md) | Starting, stopping, Ctrl-C, groups, restarts, and what happens when something fails |
| [Topics](documentation/topics.md) | The two kinds, what they can hold, how old a value is |
| [Waiting for topics](documentation/waiting.md) | Subscriptions, timeouts, several topics at once, and when to poll instead |
| [Interchangeable algorithms](documentation/algorithms.md) | Writing algorithms, selecting them, and what happens on a switch |
| [Recording and inspecting](documentation/recording.md) | Recording topics, reading them back, looking at them live, the file format |
| [Testing](documentation/testing.md) | Testing executors and algorithms, reliably |
| [Design](documentation/design.md) | What it promises and what not, why it is as it is, how it works inside |
| [Benchmarks](documentation/benchmarks.md) | How long reading and writing takes |

Every public type and method is documented too: `cargo doc --no-deps --open`.

## Examples

| Example | Shows |
|---|---|
| `cargo run --example thermostat` | The program of the first guide. Ends on Ctrl-C |
| `cargo run --example waiting` | Reacting to a topic the moment it is written |
| `cargo run --example switching` | Two algorithms swapped while everything runs |
| `cargo run --example recording` | Recording topics, and reading the file back |
| `cargo run --release --example benchmark_communication_time` | How long reading and writing a topic takes |
| `cargo run --release --example benchmark_data_freshness` | How old the data is that a polling reader gets |

## Working on it

```sh
cargo test                  # includes the code in this file and in the guides
cargo clippy --all-targets
cargo fmt
```

These are what the continuous integration checks, with warnings as errors.
[Design](documentation/design.md#where-things-are) says what is in which file. A
change to what the framework does should come with a test, and with a change to
the guide that describes it.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or
the [MIT license](LICENSE-MIT), at your option.
