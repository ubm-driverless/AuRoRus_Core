# Getting started

This guide builds a small program from nothing: a room that cools down, and a
thermostat that keeps it warm. Along the way it meets everything most programs
need. The whole of it is in [`examples/thermostat.rs`](../examples/thermostat.rs):

```sh
cargo run --example thermostat
```

## The idea

A program is made of **executors**. Each has a thread of its own, and goes at
its own pace. They never call each other. They share data through **topics**,
each with a name, a type and exactly one executor that writes it.

```mermaid
flowchart LR
    R["Room<br>50 times a second"] -- "temperature: f64" --> T["Thermostat<br>on every temperature"]
    T -- "heater: bool" --> R
```

So before writing code, answer two questions: *what happens independently of
what?* Those are the executors. *What does each need to know from the others?*
Those are the topics.

## 1. Set up

```toml
[dependencies]
aurorus = { git = "https://github.com/ubm-driverless/AuRoRus_Core" }
serde = { version = "1", features = ["derive"] }
```

`serde` is only needed for topics of your own types. This program does with `f64`
and `bool`.

Give every topic's name a constant. A name misspelled in one place is then a
compile error, rather than something found out at the start.

```rust
const TEMPERATURE: &str = "temperature"; // °C
const HEATER: &str = "heater"; // on or off
```

## 2. An executor that sets its own pace

The room is simulated: it has to move on by itself, 50 times a second.

```rust
use aurorus::{Captain, Executor, Ticker};

const TEMPERATURE: &str = "temperature"; // °C
const HEATER: &str = "heater"; // on or off

/// A simulated room: warms up while the heater is on, cools down otherwise.
struct Room {
    id: u16,
}

impl Executor for Room {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer(TEMPERATURE, self.id, || 15.0);
    }

    fn run(&mut self, captain: &Captain) {
        let temperature = captain.topic::<f64>(TEMPERATURE);
        let heater = captain.topic::<bool>(HEATER);
        let mut ticker = Ticker::new(50.0); // Hz
        let mut now = 15.0;
        while captain.is_running(self.id) {
            let per_second = if heater.read().value { 4.0 } else { -2.0 };
            now += per_second * ticker.interval().as_secs_f64();
            temperature
                .write(self.id, now)
                .expect("it claimed the topic");
            ticker.wait();
        }
    }

    fn name(&self) -> String {
        "Room".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}
```

- **`init`** hands the executor its **id**. It is who the executor is to the
  framework: what it writes with, and what it is told to stop by. The `0` it is
  constructed with is a placeholder.
- **`claim_writing_topics`** makes it the writer of `temperature`. `|| 15.0` is
  the **seed**: what readers get until the first write.
- **`run`** is the loop. The topics are looked up once, before it. `is_running`
  turns `false` when the program is to end.
- **`Ticker`** keeps the pace, however long the work in between takes.
- **`name`** is for people: it is the thread's name, and shows up in messages and
  recordings.
- **`fresh`** makes a new one, for a [restart](executors.md#starting-everything-over).

It reads `heater`, which it didn't claim. Nothing else is needed for reading.

## 3. An executor that reacts

The thermostat has nothing to do until there is a new temperature. So it
**subscribes**, and sleeps until then.

```rust
use aurorus::{Captain, Executor, Next};
use std::time::Duration;

const TEMPERATURE: &str = "temperature"; // °C
const HEATER: &str = "heater"; // on or off

/// Switches the heater on below 20 °C, and off above 21 °C.
struct Thermostat {
    id: u16,
}

impl Executor for Thermostat {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer(HEATER, self.id, || false);
    }

    fn run(&mut self, captain: &Captain) {
        let mut temperatures = captain.subscribe::<f64>(TEMPERATURE, self.id);
        let heater = captain.topic::<bool>(HEATER);
        let mut is_on = false;
        loop {
            let wanted = match temperatures.next(Duration::from_millis(200)) {
                Next::New(temperature) if temperature.value < 20.0 => true,
                Next::New(temperature) if temperature.value > 21.0 => false,
                Next::New(_) => is_on,
                // Nobody knows how warm it is: better cold than on fire.
                Next::Timeout => false,
                Next::Stopped => break,
            };
            if wanted != is_on {
                is_on = wanted;
                println!("heater {}", if is_on { "on" } else { "off" });
                heater.write(self.id, is_on).expect("it claimed the topic");
            }
        }
        heater.write(self.id, false).expect("it claimed the topic");
        println!("heater off for good");
    }

    fn name(&self) -> String {
        "Thermostat".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}
```

`next` ends in one of three ways, and the compiler makes sure that each is dealt
with:

| | Means | Here |
|---|---|---|
| `New` | there is a new temperature | decide |
| `Timeout` | the room has been silent for 200 ms | switch off, to be safe |
| `Stopped` | the program ends | leave the loop |

What comes after the loop is the place to put things in order: here, the heater
is off when the program ends, whatever it was doing.

## 4. Put them together

```rust,ignore
use aurorus::{Executor, Runner};

fn main() -> std::io::Result<()> {
    let mut runner = Runner::new();
    runner.activate_verbose();
    runner.add_executor(Room { id: 0 }.boxed());
    runner.add_executor(Thermostat { id: 0 }.boxed());
    runner.stop_handle().on_signals()?;
    runner.run_until_stopped();
    Ok(())
}
```

- The **`Runner`** owns the executors, and starts a thread for each. The order
  they are added in doesn't matter.
- **`activate_verbose`** prints a line about every topic and executor. Leave it
  out once you know your way around.
- **`on_signals`** has Ctrl-C stop the program in order. Without it, the program
  ends there and then, and the heater stays as it is.
- **`run_until_stopped`** returns once everybody has left `run`.

Let it run for two seconds, and press Ctrl-C:

```text
[Runner 11:24:03] - added executor "Room" (id 0)
[Runner 11:24:03] - added executor "Thermostat" (id 1)
[Runner 11:24:03] - Room registered topic "temperature" [RwLockTopic<f64>]
[Runner 11:24:03] - Thermostat registered topic "heater" [RwLockTopic<bool>]
[Runner 11:24:03] - all executors started
heater on
heater off
heater on
heater off for good
[Runner 11:24:05] - all executors stopped successfully
```

## 5. Break it

It is worth seeing once what the mistakes everybody makes look like.

- **Misspell a name**: read `"temprature"`. The program ends at the start, and
  says who tried to read what.
- **Claim a topic twice**: have the thermostat claim `temperature` as well. It
  ends before any thread starts, and names both executors.
- **Wait in a circle**: have the room wait for `heater` with
  `next(Duration::MAX)`, instead of ticking. Nothing happens any more: the
  thermostat has no temperature to decide on, and the room no decision to go by.
  Of any circle, [one has to go on by itself](waiting.md#things-to-keep-in-mind).

## Where to go from here

| To | Read |
|---|---|
| Send types of your own, large data, or every single value | [Topics](topics.md) |
| Start and stop parts of the program while it runs | [Executors and the runner](executors.md) |
| Wait for several topics | [Waiting for topics](waiting.md) |
| Swap how something is computed, while everything runs | [Interchangeable algorithms](algorithms.md) |
| See what happened, afterwards or live | [Recording and inspecting](recording.md) |
| Test an executor | [Testing](testing.md) |
