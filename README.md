# AuRoRus Core

**Write robots, simulators and controllers as independent threads that share
data through topics.** In Rust, in one process, with next to no overhead.

```text
              measurement             state              command
  ┌────────┐             ┌───────────┐       ┌────────────┐       ┌──────────┐
  │ Sensor │ ──────────▶ │ Estimator │ ────▶ │ Controller │ ────▶ │ Actuator │
  └────────┘             └───────────┘   │   └────────────┘       └──────────┘
                                         │   ┌─────────┐
                                         └─▶ │ Display │
                                             └─────────┘
```

Each box is an *executor*, with a thread of its own and its own pace. Each arrow
is a *topic*: a name, a type, one writer, any number of readers. No box knows the
others, so any can be replaced, tested or left out by itself.

## What you get

- **Fast reactions.** An executor sleeps until the topic it needs is written, and
  is typically at work within 0.2 ms. No polling, no fixed delays.
- **The latest value, or every value.** A controller wants the newest state; an
  estimator must not miss a sample. Each topic is one or the other.
- **Algorithms you can swap while everything runs.** All are ready, one computes.
  A switch usually takes less than a millisecond, and a safe command takes over if
  an algorithm finishes, crashes or goes silent.
- **Recordings for free.** Any topic can be recorded to a file and read back,
  without code of its own.
- **Mistakes found at the start.** Two writers for one topic, a misspelled name or
  a wrong type stop the program with a message that says who did what.
- **Little to learn.** One trait to implement. No macros, no code generation, no
  asynchronous runtime.

## A first program

```toml
[dependencies]
aurorus = "0.4"
```

A sensor that writes a temperature 50 times a second, and a display that reacts to
every one:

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

Next, [Getting started](documentation/getting_started.md) builds a program like this
one step by step, and explains every line.

## How fast is it?

Measured on a laptop (Intel i5-1334U) that was doing other things as well:

| Operation | Time |
|---|---|
| Wake up an executor after a write | typically under 0.2 ms |
| Read a topic of 1000 `f32` | 3 µs on average |
| Write it, including making up its values | 13 µs on average |

These are typical times, and no upper limit: on an ordinary operating system, a
busy machine may now and then hold up any thread for some milliseconds. That is
fine for controlling a robot, as long as it is planned for. Give the threads that
matter a real-time priority if you need to, act only on commands that are
[fresh](documentation/topics.md#how-old-is-it), and leave the last line of defense,
such as stopping the motors when nobody commands them, to the hardware.

More in [Benchmarks](documentation/benchmarks.md) and
[Design](documentation/design.md#what-it-doesnt).

## Guides

1. [Getting started](documentation/getting_started.md): a first program, step by step
2. [Executors and the runner](documentation/executors.md): starting, stopping,
   Ctrl-C, groups, restarts, and what happens when something fails
3. [Topics](documentation/topics.md): the two kinds, what they can hold, how old a
   value is
4. [Waiting for topics](documentation/waiting.md): one or several, with a timeout,
   and when to poll instead
5. [Interchangeable algorithms](documentation/algorithms.md): writing them,
   selecting them, and what happens on a switch
6. [Recording and inspecting](documentation/recording.md): to a file, back again,
   and live
7. [Watching a recording](documentation/viewing.md): in the browser, as a diagram
   whose topics light up as they were written
8. [Testing](documentation/testing.md): executors and algorithms, reliably
9. [Design](documentation/design.md): what it promises, and why it is as it is
10. [Benchmarks](documentation/benchmarks.md): what they measure

Every public type and method is described on [docs.rs](https://docs.rs/aurorus).

## Examples

Clone the repository, and run any of them with `cargo run --example <name>`:

- `thermostat`: the program of the first guide, until Ctrl-C
- `waiting`: reacting to a topic the moment it is written
- `switching`: two algorithms swapped while everything runs
- `recording`: recording topics, and reading the file back
- `benchmark_communication_time` and `benchmark_data_freshness`, with `--release`

## When to use something else

- **Several processes or machines** have to talk to each other: this is one
  process. An executor can translate between topics and a network, though.
- **Missing a deadline even once** is a disaster: use a hard real-time system.
- **Thousands of tasks** mostly wait for a network: use an asynchronous runtime.
- **One computation** should use every core: use a thread pool.

## Contributing

`cargo test` also compiles the code in this file and in the guides. The continuous
integration checks that, `cargo clippy --all-targets` and `cargo fmt --check`, on
Linux and macOS, with Rust 1.95 or later. What is in which file is listed in
[Design](documentation/design.md#where-things-are).

## License

Either the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.
