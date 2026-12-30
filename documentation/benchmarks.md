# Benchmarks

Both have one writer and several readers, on one topic of `f32` values. The
readers poll it at 30, 60, 120, 210 and 300 Hz. They need no hardware.

```sh
cargo run --release --example benchmark_communication_time
cargo run --release --example benchmark_data_freshness
```

| Flag | What | Default |
|---|---|---|
| `--topic_size N` | values per message | 1000 |
| `--readers_num N` | readers, spread over the five rates | 10 |
| `--writer_frequency HZ` | how often the topic is written | 50 |
| `--duration SECS` | how long it runs | 10 |

**`benchmark_communication_time`** measures how long one operation takes. A
write includes making up its values, and a read adding them up.

**`benchmark_data_freshness`** measures how old a value is when a reader gets
it.

## Measured

On 13th Gen Intel(R) Core(TM) i5-1334U, with the defaults
but for `--duration 5`:

| | Average | Longest |
|---|---|---|
| Write | 13 µs | 67 µs |
| Read, over all rates | 2.7-2.9 µs | 113 µs |
| Age when polled, over all rates | 8.5-9.7 ms | 20 ms |

The age is what is to be expected: written every 20 ms, a value is 10 ms old on
average at any moment. Polling faster doesn't change that. What does is
[waiting](waiting.md): in the `waiting` example, a value is typically under
0.2 ms old when it is read.

These are single runs on a computer doing other things. Run them where it
matters.
