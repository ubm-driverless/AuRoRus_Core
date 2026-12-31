# Watching a recording

`aurorus-view` turns a [recording](recording.md) into a page that plays it back: a box
for every executor, a line for every topic from who writes it to who reads it, and
a light running along the line whenever it was written.

```sh
cargo install aurorus
aurorus-view session.debug
```

This writes `session.html` next to the recording, and opens it in the browser. The page
is a single file that needs neither a server nor the internet, so it can be passed on
as it is.

| Option | |
|---|---|
| `--topic-values` | Also puts the topics' values in the page |
| `--from <SECONDS>`, `--to <SECONDS>` | Only a part, for a long recording |
| `-o`, `--output <FILE>` | Where to write the page |
| `--no-open` | Doesn't open the browser, e.g. on a robot |

A page made before is overwritten. Any other file isn't.

**Before passing a page on:** without `--topic-values` it holds the names of the
executors and topics, when each was written, how many bytes that took, and the names
and types of the fields. With it, it holds the data as well.

## In the page

- **Drag** to move around, **scroll** to zoom. *Show all* goes back.
- **Click a line** for its topic: who writes and reads it, how often, and how its values
  are made up. With `--topic-values`, the value at that time, with what changed since
  the one before in color. *Previous write* and *Next write* go from one to the other.
- **Click a box** for an executor's topics.
- **The timeline** shows how much was written when, or only the chosen topic. Click or
  drag to go somewhere.
- **The speed** goes from 0.01× to 10×. Click the number to go back to 1×.
- **Keys**: space plays and pauses, the arrows step (further with shift), Home and End
  go to the ends, Escape closes the panel.

## What it shows, and what it doesn't

- **A light starts when the value was written. How long it takes is made up**: just
  under half a second, whatever the speed. Really, a waiting executor is at work within a
  fraction of a millisecond.
- **A topic written too often to tell the values apart** has dashes running along its
  line instead. Slow down to see each.
- **A line leads to who asked for the topic**, whether or not it ever looked at a value:
  see [who writes and reads what](recording.md#who-writes-and-reads-what).
- **Of a latest-value topic written faster than the recorder looked**, some values are
  missing. The panel tells how many, and counts them in how often it is written.
- **Dashed** is a box while its executor doesn't run, a line while its reader doesn't,
  and whatever starts at *nobody*: a topic that was registered but that no executor
  claimed.
- **Topics that go round in a circle** need a line that runs back. It passes below.
- An executor that was stopped and started again is one box.
- Long lists and texts are cut, and tell how long they were.
- Of a recording made with 0.3.2 or before, only the writers are known.
