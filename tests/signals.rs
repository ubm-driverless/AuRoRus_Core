//! Asked to end from outside, a program does what it still has to. In a file of
//! its own: a signal is for the whole process, other tests as well.
#![cfg(unix)]

use aurorus::signals::asked_to_end;
use aurorus::{Captain, Executor, Runner};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Something that has to be put in order at the end: a machine to be stopped.
#[derive(Clone)]
struct Machine {
    id: u16,
    moves: Arc<AtomicBool>,
    stands: Arc<AtomicBool>,
}

impl Executor for Machine {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn run(&mut self, captain: &Captain) {
        self.moves.store(true, Ordering::SeqCst);
        while captain.is_running(self.id) {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(100));
        self.stands.store(true, Ordering::SeqCst);
    }
    fn name(&self) -> String {
        "Machine".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(self.clone())
    }
}

#[test]
fn asked_to_end_it_ends_in_order() {
    let machine = Machine {
        id: 0,
        moves: Arc::default(),
        stands: Arc::default(),
    };
    let mut runner = Runner::new();
    runner.add_executor(Box::new(machine.clone()));
    let stop = runner.stop_handle();
    stop.on_signals().unwrap();
    assert!(!asked_to_end());

    let moves = machine.moves.clone();
    let somebody = std::thread::spawn(move || {
        while !moves.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        // What Ctrl-C does.
        // SAFETY: it has a handler by now.
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
    });
    let started = Instant::now();
    runner.run_until_stopped();
    somebody.join().unwrap();
    assert!(asked_to_end() && stop.is_stopped());
    assert!(machine.stands.load(Ordering::SeqCst), "it was left moving");
    assert!(started.elapsed() < Duration::from_secs(5));
}
