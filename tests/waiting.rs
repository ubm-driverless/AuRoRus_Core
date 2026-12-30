//! Waiting for topics: nothing is missed, and a stop ends it at once.

use aurorus::{Captain, Next, wait_any};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(10);

/// The executor that waits, and the one that writes.
const READER: u16 = 1;
const WRITER: u16 = 2;

fn captain() -> Arc<Captain> {
    let captain = Captain::new();
    captain.claim_writer::<u32>("number", WRITER, || 0);
    captain.claim_writer::<String>("word", WRITER, String::new);
    captain.claim_stream::<u32>("samples", WRITER, 4);
    Arc::new(captain)
}

fn write(captain: &Captain, number: u32) {
    let topic = captain.topic::<u32>("number");
    topic.write(WRITER, number).unwrap();
}

fn value(next: Next<aurorus::Stamped<u32>>) -> u32 {
    next.new_value().expect("nothing new").into_value()
}

#[test]
fn what_was_published_meanwhile_is_handed_out_at_once_and_only_once() {
    let captain = captain();
    let mut numbers = captain.subscribe::<u32>("number", READER);
    // The seed is nothing new.
    assert_eq!(numbers.next(SHORT), Next::Timeout);
    write(&captain, 1);
    write(&captain, 2);
    assert_eq!(value(numbers.next(LONG)), 2);
    assert_eq!(numbers.next(SHORT), Next::Timeout);
    assert!(numbers.take().is_none());
    write(&captain, 3);
    assert_eq!(numbers.latest().into_value(), 3);
    assert!(numbers.take().is_none());
    assert_eq!(numbers.latest().into_value(), 3);
}

#[test]
fn a_missing_topic_is_none() {
    let captain = captain();
    assert!(captain.try_subscribe::<u32>("nothing", READER).is_none());
    assert!(captain.try_subscribe::<u32>("word", READER).is_none());
    assert!(captain.subscribe_stream::<u32>("number", READER).is_none());
}

#[test]
fn a_stop_ends_waiting_forever() {
    let captain = captain();
    let waiting = {
        let captain = captain.clone();
        thread::spawn(move || {
            let mut numbers = captain.subscribe::<u32>("number", READER);
            let mut samples = captain.subscribe_stream::<u32>("samples", READER).unwrap();
            assert!(numbers.next(Duration::MAX).is_stopped());
            assert!(samples.next(Duration::MAX).is_stopped());
            assert!(wait_any(&[&numbers, &samples], Duration::MAX).is_stopped());
        })
    };
    thread::sleep(Duration::from_millis(50));
    assert!(!waiting.is_finished());
    // Even with something new, the stop comes first.
    captain.stop();
    write(&captain, 1);
    waiting.join().unwrap();
}

#[test]
fn a_stream_hands_out_everything() {
    let captain = captain();
    let stream = captain.claim_stream::<u32>("samples", WRITER, 4);
    let mut samples = captain.subscribe_stream::<u32>("samples", READER).unwrap();
    assert_eq!(samples.next(SHORT), Next::Timeout);
    for i in 0..6 {
        stream.write(WRITER, i).unwrap();
    }
    let batch = samples.next(LONG).new_value().unwrap();
    assert_eq!(batch.missed, 2);
    assert_eq!(batch.values.len(), 4);
    assert!(samples.take().values.is_empty());
}

#[test]
fn whichever_topic_is_written_ends_waiting_for_any() {
    let captain = captain();
    let mut numbers = captain.subscribe::<u32>("number", READER);
    let mut words = captain.subscribe::<String>("word", READER);
    assert_eq!(wait_any(&[&numbers, &words], SHORT), Next::Timeout);
    let writer = {
        let captain = captain.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            let words = captain.topic::<String>("word");
            words.write(WRITER, "hello".to_string()).unwrap();
        })
    };
    assert_eq!(wait_any(&[&numbers, &words], LONG), Next::New(()));
    assert!(numbers.take().is_none());
    assert_eq!(words.take().unwrap().into_value(), "hello");
    writer.join().unwrap();
}

#[test]
#[should_panic(expected = "different executors")]
fn waiting_for_somebody_elses_subscription_is_refused() {
    let captain = captain();
    let mine = captain.subscribe::<u32>("number", READER);
    let other = captain.subscribe::<u32>("number", READER + 1);
    wait_any(&[&mine, &other], SHORT);
}

/// Two threads that each only go on once the other wrote: a single ring lost
/// would leave both waiting.
#[test]
fn no_ring_is_ever_lost() {
    const ROUNDS: u32 = 20_000;
    let captain = Arc::new(Captain::new());
    let ping = captain.claim_writer::<u32>("ping", 1, || 0);
    let pong = captain.claim_writer::<u32>("pong", 2, || 0);
    let other = {
        let captain = captain.clone();
        thread::spawn(move || {
            let mut pings = captain.subscribe::<u32>("ping", 2);
            for round in 1..=ROUNDS {
                assert_eq!(value(pings.next(LONG)), round);
                pong.write(2, round).unwrap();
            }
        })
    };
    let mut pongs = captain.subscribe::<u32>("pong", 1);
    let started = Instant::now();
    for round in 1..=ROUNDS {
        ping.write(1, round).unwrap();
        assert_eq!(value(pongs.next(LONG)), round);
    }
    other.join().unwrap();
    println!("{:?} there and back", started.elapsed() / ROUNDS);
}
