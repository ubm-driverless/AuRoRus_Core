# Testing

- [Keep the logic apart](#keep-the-logic-apart)
- [One executor, by hand](#one-executor-by-hand)
- [Several, with a runner](#several-with-a-runner)
- [Algorithms](#algorithms)
- [Tests that don't fail now and then](#tests-that-dont-fail-now-and-then)

## Keep the logic apart

Most of what is worth testing doesn't need a thread. Put what an executor
computes in a function that takes values and returns values, and leave `run` with
nothing but reading, calling and writing:

```rust
fn heater_wanted(temperature: f64, is_on: bool) -> bool {
    if is_on { temperature < 21.0 } else { temperature < 20.0 }
}

assert!(heater_wanted(20.5, true));
assert!(!heater_wanted(20.5, false));
```

## One executor, by hand

A `Captain` can be made without a runner. The test does what the runner would: it
calls `init` and `claim_writing_topics`, and gives the executor a thread. It plays
the other executors, with an id of its own.

```rust
use aurorus::{Captain, Executor, Next};
use std::time::Duration;

struct Doubler {
    id: u16,
}

impl Executor for Doubler {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer("output", self.id, || 0.0);
    }
    fn run(&mut self, captain: &Captain) {
        let mut input = captain.subscribe::<f64>("input", self.id);
        let output = captain.topic::<f64>("output");
        while let Next::New(value) = input.next(Duration::MAX) {
            output.write(self.id, 2.0 * value.value).unwrap();
        }
    }
    fn name(&self) -> String {
        "Doubler".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}

let (tested, test) = (0, 1);
let captain = Captain::new();
let input = captain.claim_writer("input", test, || 0.0);
let mut doubler = Doubler { id: 0 };
doubler.init(tested);
doubler.claim_writing_topics(&captain);
let mut output = captain.subscribe::<f64>("output", test);

let answer = std::thread::scope(|scope| {
    scope.spawn(|| doubler.run(&captain));
    input.write(test, 21.0).unwrap();
    let answer = output.next(Duration::from_secs(5));
    captain.stop();
    answer
});
assert_eq!(answer.new_value().unwrap().value, 42.0);
```

**Stop before asserting.** If an assertion fails while the thread still runs, the
test waits for it forever instead of failing.

## Several, with a runner

To test how executors work together, run them with one more that plays the world
around them, and checks what they do. It stops the runner with `captain.stop()`
when it has seen enough, and the test reads out [what is
left](executors.md#what-is-left-at-the-end).

Each `Runner` has its own topics and threads, so tests can run in parallel.
Signals are the exception, as they are for the whole process: put a test of those
in a file of its own.

## Algorithms

An algorithm needs an `Orchestrator`, which gives it its turn. Select it from the
start, and wait for the output:

```rust
use aurorus::{Algorithm, Captain, Orchestrator, Runner, Turn};
use std::time::{Duration, Instant};

struct Constant;

impl Algorithm<f64> for Constant {
    fn name(&self) -> String {
        "constant".to_string()
    }
    fn run(&mut self, turn: &Turn<f64>, _: &Captain) {
        while turn.is_active() {
            turn.publish(3.0);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn fresh(&self) -> Box<dyn Algorithm<f64>> {
        Box::new(Constant)
    }
}

let mut runner = Runner::new();
Orchestrator::new("control", "command", 0.0, Duration::from_millis(500))
    .with(Constant.boxed())
    .selected("constant")
    .add_to(&mut runner);
runner.run_all();

let command = runner.topic::<f64>("command");
let deadline = Instant::now() + Duration::from_secs(5);
while command.read().value != 3.0 && Instant::now() < deadline {
    std::thread::sleep(Duration::from_millis(1));
}
let reached = command.read().value;
runner.stop();
runner.join_all();

assert_eq!(reached, 3.0);
assert_eq!(command.read().value, 0.0, "it ends with the safe command");
```

Worth testing for every algorithm: that it leaves soon after it is deselected.
`last_switch.left_after_us` in the [status](algorithms.md#watching-it) says how
soon.

## Tests that don't fail now and then

- **Wait for what should happen, not for a time.** `next(5 s)` returns as soon as
  it is there. A `sleep(50 ms)` is too short on a busy machine, and too long on
  every other.
- **Make timeouts generous.** They only matter when the test fails.
- **Don't rely on seeing every value** of a latest-value topic. Two writes in a
  row may be seen as one. Record what an executor did in a stream, or behind an
  `Arc<Mutex<..>>`.
- **A mistake such as a missing topic ends the whole test process**, not one test.
  If `cargo test` ends with *process didn't exit successfully* and without a
  summary, run it with `-- --nocapture`: the message says which topic.
