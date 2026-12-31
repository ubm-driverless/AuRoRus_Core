//! The `.debug` session file format: a hand-rolled, length-prefixed framing (only
//! each record's *payload* is bincode-encoded - the outer structure is fixed-width
//! so a reader always knows exactly how many bytes to expect next) written by
//! [`crate::DebugRecorder`] and read back with [`DebugFileReader`].
//!
//! Deliberately tolerant of a hard kill mid-write: there is no trailing
//! footer/index a reader depends on, so [`DebugFileReader::open`] simply reads
//! records until EOF or the first incomplete one, and keeps whatever parsed
//! cleanly.
//!
//! Byte layout (all multi-byte integers little-endian):
//!
//! Header (29 bytes, written once):
//! - `magic: [u8; 4]` = [`MAGIC`]
//! - `format_version: u8` = [`FORMAT_VERSION`]
//! - `frequency_hz: f64`
//! - `session_start_unix_micros: u128`
//!
//! Then a stream of records, each a 1-byte tag, the length of its body as a `u32`,
//! and the body. A reader skips the tags it doesn't know. Text is a `u16` length
//! and that much UTF-8, "since the start" is in microseconds since
//! `session_start_unix_micros`:
//! - `Topic` (`0x01`, once per topic name, before its first sample):
//!   `topic_id: u16` (assigned sequentially from 0), the topic's name, its
//!   writer's name.
//! - `Sample` (`0x02`, one per recorded write): `topic_id: u16`,
//!   `timestamp_us: u64` (when the value was *written* to its topic, since the
//!   start), `write_count: u64` (which write it was, 0 for none), and for the rest
//!   the value, bincode-encoded with `bincode::config::standard()`.
//! - `Started` (`0x03`, once per executor): its id as a `u16`, when as a `u64`
//!   since the start, its name.
//! - `Stopped` (`0x04`): its id as a `u16`, when as a `u64` since the start.
//! - `Link` (`0x05`, once per executor, topic and role): the executor's id as a
//!   `u16`, `0` for its writer or `1` for a reader as a `u8`, since when as a `u64`
//!   since the start, the topic's name.
//! - `Details` (`0x06`, again whenever more is known, the last one counting): `1`
//!   for a stream or `0` as a `u8`, the topic's name, and for the rest its
//!   [`Structure`] as JSON.
//!
//! In version 1 there were only the first two, without the length of their body
//! nor `write_count`, and with the length of the value as a `u32` before it. It is
//! still read.

use crate::graph::Role;
use crate::structure::{Decoder, Structure, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// How many bytes of a sample's body come before the value.
const SAMPLE_START: usize = 18;

/// Magic bytes at the start of every `.debug` file.
pub const MAGIC: [u8; 4] = *b"ADBG";
/// The format version this module writes. It reads those before as well.
pub const FORMAT_VERSION: u8 = 2;

const TAG_TOPIC_DEF: u8 = 0x01;
const TAG_SAMPLE: u8 = 0x02;
const TAG_STARTED: u8 = 0x03;
const TAG_STOPPED: u8 = 0x04;
const TAG_LINK: u8 = 0x05;
const TAG_DETAILS: u8 = 0x06;

/// How often [`DebugFileWriter::maybe_flush`] flushes unconditionally, regardless
/// of [`FLUSH_EVERY_RECORDS`] - bounds how much a hard kill can lose even during a
/// lull with no new samples.
const FLUSH_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
/// How many records [`DebugFileWriter::maybe_flush`] lets accumulate before
/// flushing early, even if [`FLUSH_EVERY`] hasn't elapsed yet.
const FLUSH_EVERY_RECORDS: u32 = 200;

/// One topic's identity, as recorded by a `TopicDef` record - `index == topic_id`
/// in [`DebugFileReader::topics`].
#[derive(Debug, Clone)]
pub struct TopicMeta {
    /// The topic's name.
    pub name: String,
    /// What the executor writing it is called.
    pub writer_name: String,
}

/// One recorded change, as written by a `Sample` record.
#[derive(Debug, Clone)]
pub struct Sample {
    /// Whose value it is: an index into [`DebugFileReader::topics`].
    pub topic_id: u16,
    /// When it was written, in microseconds since the recording started.
    pub timestamp_us: u64,
    /// Which write of its topic it was, counting from 1: where it jumps, writes
    /// were missed. It starts over if the topic did. `0` for a seed or a preamble,
    /// and in recordings of format version 1.
    pub write_count: u64,
    /// The value, encoded: see [`Self::decode`].
    pub payload: Vec<u8>,
}

impl Sample {
    /// The value that was recorded, as long as `T` is still what it was then.
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, String> {
        bincode::serde::decode_from_slice(&self.payload, bincode::config::standard())
            .map(|(value, _)| value)
            .map_err(|err| err.to_string())
    }

    /// The value that was recorded, without its type: with its topic's
    /// [`TopicDetails::structure`] instead.
    pub fn decode_with(&self, structure: &Structure) -> Result<Value, String> {
        Decoder::decode(&self.payload, structure)
    }
}

/// An executor that ran during the recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedExecutor {
    /// Its id, different from every other's.
    pub id: u16,
    /// Its name, which another may have as well.
    pub name: String,
    /// When it started, in microseconds since the recording did. `0` if before.
    pub started_us: u64,
    /// When it stopped, or `None` if it hadn't yet when the recording ended.
    pub stopped_us: Option<u64>,
}

/// That an executor writes or reads a topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The [`RecordedExecutor::id`].
    pub executor_id: u16,
    /// The topic's name. It may never have been written.
    pub topic: String,
    /// Which of the two.
    pub role: Role,
    /// Since when, in microseconds since the recording started. `0` if before.
    pub since_us: u64,
}

/// What is known of a topic besides its values.
#[derive(Debug, Clone, PartialEq)]
pub struct TopicDetails {
    /// Whether it is a [`crate::StreamTopic`], rather than a
    /// [`crate::RwLockTopic`].
    pub is_stream: bool,
    /// How its values are made up.
    pub structure: Structure,
}

/// `value`, as a sample's payload holds it.
///
/// # Panics
///
/// Panics if `value` can't be encoded: only a type that asks for its length and
/// doesn't know it can't, and none here does.
pub fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    bincode::serde::encode_to_vec(value, bincode::config::standard())
        .expect("encoding a value for a recording should never fail")
}

/// A name for a file made now, without an extension: `YYYY_MM_DD__HH_mm_ss`,
/// local time.
pub fn generated_stem() -> String {
    let now = crate::log::local_now();
    format!(
        "{:04}_{:02}_{:02}__{:02}_{:02}_{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

/// The file name for a recording somebody asked to call `requested`, e.g. in a
/// user interface: a [generated](generated_stem) one if blank, and with
/// `extension` (without its dot) added if missing. Fails unless it is a plain
/// name: no folders, no leading dot.
///
/// ```
/// use aurorus::debug_format::file_name;
///
/// assert_eq!(file_name("lap", "debug").unwrap(), "lap.debug");
/// assert_eq!(file_name("lap.debug", "debug").unwrap(), "lap.debug");
/// assert!(file_name("../lap", "debug").is_err());
/// ```
pub fn file_name(requested: &str, extension: &str) -> Result<String, String> {
    let requested = requested.trim();
    if requested.starts_with('.') || requested.contains(['/', '\\']) {
        return Err(format!(
            "{requested:?} isn't a plain file name - no folders, no leading dot"
        ));
    }
    let suffix = format!(".{extension}");
    Ok(if requested.is_empty() {
        generated_stem() + &suffix
    } else if requested.ends_with(&suffix) {
        requested.to_string()
    } else {
        format!("{requested}{suffix}")
    })
}

/// `path` if there is nothing there yet, otherwise the first free one of
/// `<stem>_2.<extension>`, `<stem>_3.<extension>`... next to it - as a recording
/// overwrites the file it is given.
pub fn unused_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let suffix = path.extension().map_or(String::new(), |extension| {
        format!(".{}", extension.to_string_lossy())
    });
    (2_u64..)
        .map(|n| path.with_file_name(format!("{stem}_{n}{suffix}")))
        .find(|path| !path.exists())
        .expect("some number is free")
}

fn io_err(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn write_str(w: &mut impl Write, s: &str) -> io::Result<()> {
    let len = u16::try_from(s.len()).map_err(|_| io_err("string longer than 65535 bytes"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(s.as_bytes())
}

/// Exactly `N` bytes, for a number's `from_le_bytes`.
fn read<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut buf = [0; N];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_bytes(r: &mut impl Read, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_str(r: &mut impl Read) -> io::Result<String> {
    let len = u16::from_le_bytes(read(r)?);
    String::from_utf8(read_bytes(r, len.into())?).map_err(|_| io_err("a name isn't UTF-8"))
}

/// Writes a fresh `.debug` session: the header immediately, then `TopicDef`/`Sample`
/// records as [`topic_id`](Self::topic_id)/[`write_sample`](Self::write_sample) are
/// called.
pub struct DebugFileWriter {
    file: BufWriter<File>,
    topic_ids: HashMap<String, u16>,
    session_start_unix_micros: u128,
    records_since_flush: u32,
    last_flush: Instant,
}

impl DebugFileWriter {
    /// Starts a brand-new session file at `path` (creating or truncating it),
    /// writing the header immediately.
    pub fn create(path: &Path, frequency_hz: f64) -> io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        // On the clock topics stamp their writes with.
        let session_start_unix_micros = u128::from(crate::clock::now_unix_us());
        let mut file = BufWriter::new(File::create(path)?);
        file.write_all(&MAGIC)?;
        file.write_all(&FORMAT_VERSION.to_le_bytes())?;
        file.write_all(&frequency_hz.to_le_bytes())?;
        file.write_all(&session_start_unix_micros.to_le_bytes())?;
        file.flush()?;
        Ok(Self {
            file,
            topic_ids: HashMap::new(),
            session_start_unix_micros,
            records_since_flush: 0,
            last_flush: Instant::now(),
        })
    }

    /// When the recording started, on [`crate::clock`].
    pub fn session_start_unix_micros(&self) -> u128 {
        self.session_start_unix_micros
    }

    /// Returns `name`'s topic id, writing a `TopicDef` record the first time this
    /// name is seen.
    pub fn topic_id(&mut self, name: &str, writer_name: &str) -> io::Result<u16> {
        if let Some(&id) = self.topic_ids.get(name) {
            return Ok(id);
        }
        let id = u16::try_from(self.topic_ids.len()).map_err(|_| io_err("too many topics"))?;

        let mut body = id.to_le_bytes().to_vec();
        write_str(&mut body, name)?;
        write_str(&mut body, writer_name)?;
        self.write_record(TAG_TOPIC_DEF, &body, &[])?;

        self.topic_ids.insert(name.to_string(), id);
        Ok(id)
    }

    /// Writes a record, whose body is `start` and then `rest`.
    fn write_record(&mut self, tag: u8, start: &[u8], rest: &[u8]) -> io::Result<()> {
        let len = u32::try_from(start.len() + rest.len())
            .map_err(|_| io_err("a record larger than 4 GiB"))?;
        self.file.write_all(&[tag])?;
        self.file.write_all(&len.to_le_bytes())?;
        self.file.write_all(start)?;
        self.file.write_all(rest)?;
        self.records_since_flush += 1;
        Ok(())
    }

    /// Writes one value of the topic `topic_id`, written `timestamp_us` after the
    /// recording started, as its `write_count`th write, or 0 if that means
    /// nothing. `payload` is what [`encode`] returns.
    pub fn write_sample(
        &mut self,
        topic_id: u16,
        timestamp_us: u64,
        write_count: u64,
        payload: &[u8],
    ) -> io::Result<()> {
        let mut start = [0; SAMPLE_START];
        start[..2].copy_from_slice(&topic_id.to_le_bytes());
        start[2..10].copy_from_slice(&timestamp_us.to_le_bytes());
        start[10..].copy_from_slice(&write_count.to_le_bytes());
        self.write_record(TAG_SAMPLE, &start, payload)
    }

    /// Writes that the executor `id`, called `name`, started `at_us` after the
    /// recording did.
    pub fn write_started(&mut self, id: u16, at_us: u64, name: &str) -> io::Result<()> {
        let mut body = id.to_le_bytes().to_vec();
        body.extend(at_us.to_le_bytes());
        write_str(&mut body, name)?;
        self.write_record(TAG_STARTED, &body, &[])
    }

    /// Writes that the executor `id` stopped `at_us` after the recording started.
    pub fn write_stopped(&mut self, id: u16, at_us: u64) -> io::Result<()> {
        self.write_record(TAG_STOPPED, &id.to_le_bytes(), &at_us.to_le_bytes())
    }

    /// Writes what an executor has to do with a topic.
    pub fn write_link(&mut self, link: &Link) -> io::Result<()> {
        let mut body = link.executor_id.to_le_bytes().to_vec();
        body.push(match link.role {
            Role::Writer => 0,
            Role::Reader => 1,
        });
        body.extend(link.since_us.to_le_bytes());
        write_str(&mut body, &link.topic)?;
        self.write_record(TAG_LINK, &body, &[])
    }

    /// Writes what is known of `topic`, in place of what was written before.
    pub fn write_details(&mut self, topic: &str, details: &TopicDetails) -> io::Result<()> {
        let mut start = vec![u8::from(details.is_stream)];
        write_str(&mut start, topic)?;
        let structure = serde_json::to_vec(&details.structure)?;
        self.write_record(TAG_DETAILS, &start, &structure)
    }

    /// Flushes if `FLUSH_EVERY_RECORDS` records or `FLUSH_EVERY` have passed
    /// since the last flush, whichever comes first - cheap to call once per tick;
    /// a no-op most ticks. Bounds how much a hard kill (no clean Ctrl+C) can lose.
    pub fn maybe_flush(&mut self) -> io::Result<()> {
        if self.records_since_flush >= FLUSH_EVERY_RECORDS
            || self.last_flush.elapsed() >= FLUSH_EVERY
        {
            self.flush()?;
        }
        Ok(())
    }

    /// Hands everything written so far to the operating system. To be called at
    /// the end: dropping it can't report an error.
    pub fn flush(&mut self) -> io::Result<()> {
        self.file.flush()?;
        self.records_since_flush = 0;
        self.last_flush = Instant::now();
        Ok(())
    }
}

/// A fully-decoded `.debug` session, read into memory by [`DebugFileReader::open`].
pub struct DebugFileReader {
    /// The version of the file's format. In 1, there are no
    /// [`executors`](Self::executors), [`links`](Self::links) nor
    /// [`details`](Self::details).
    pub format_version: u8,
    /// How often the recorder looked for new values, in Hz.
    pub frequency_hz: f64,
    /// When the recording started, on the recording program's [`crate::clock`].
    pub session_start_unix_micros: u128,
    /// Those that have samples. `index == topic_id`.
    pub topics: Vec<TopicMeta>,
    /// Who ran, the recorder itself aside.
    pub executors: Vec<RecordedExecutor>,
    /// Who writes and who reads which topic.
    pub links: Vec<Link>,
    /// Of every topic there was, also of those never written, by name.
    pub details: HashMap<String, TopicDetails>,
    /// In file order. Each topic's own samples are in timestamp order (one writer
    /// per topic, stamped at write time); samples of *different* topics recorded in
    /// the same tick may be slightly out of order relative to each other.
    pub samples: Vec<Sample>,
}

impl DebugFileReader {
    /// Reads the whole file into memory. Given the expected scale (minutes to a
    /// couple of hours, up to a few hundred Hz of *changed-value-only* records -
    /// at most a few hundred thousand small records), this is simpler and plenty
    /// fast compared to building an on-disk seek index.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_topics(path, &|_| true)
    }

    /// [`Self::open`], keeping only the samples of the topics `keep` takes. The
    /// others are skipped unread, so that a long session's large values don't
    /// have to fit in memory to read its other topics.
    pub fn open_topics(path: &Path, keep: &dyn Fn(&str) -> bool) -> io::Result<Self> {
        let mut file = BufReader::new(File::open(path)?);
        let magic: [u8; 4] = read(&mut file)?;
        if magic != MAGIC {
            return Err(io_err(format!("not a debug file: bad magic {magic:?}")));
        }
        let [version] = read(&mut file)?;
        if !(1..=FORMAT_VERSION).contains(&version) {
            return Err(io_err(format!(
                "unsupported debug file format version {version} (expected up to {FORMAT_VERSION})"
            )));
        }
        let mut session = Self {
            format_version: version,
            frequency_hz: f64::from_le_bytes(read(&mut file)?),
            session_start_unix_micros: u128::from_le_bytes(read(&mut file)?),
            topics: Vec::new(),
            executors: Vec::new(),
            links: Vec::new(),
            details: HashMap::new(),
            samples: Vec::new(),
        };
        let read_record = match version {
            1 => Self::read_record_v1,
            _ => Self::read_record,
        };
        // Ends with the file, or where it was cut short: what came before is good.
        while read_record(&mut session, &mut file, keep).is_ok() {}
        Ok(session)
    }

    fn read_record(
        &mut self,
        file: &mut BufReader<File>,
        keep: &dyn Fn(&str) -> bool,
    ) -> io::Result<()> {
        let [tag] = read(file)?;
        let len = u32::from_le_bytes(read(file)?);
        if tag == TAG_SAMPLE {
            let start: [u8; SAMPLE_START] = read(file)?;
            let len = len
                .checked_sub(SAMPLE_START as u32)
                .ok_or_else(|| io_err("a sample that is too short"))?;
            let start = &mut &start[..];
            let topic_id = u16::from_le_bytes(read(start)?);
            let timestamp_us = u64::from_le_bytes(read(start)?);
            let write_count = u64::from_le_bytes(read(start)?);
            return self.read_value(file, keep, len, topic_id, timestamp_us, write_count);
        }
        let body = read_bytes(file, len as usize)?;
        let body = &mut &body[..];
        match tag {
            TAG_TOPIC_DEF => self.read_topic(body)?,
            TAG_STARTED => {
                let id = u16::from_le_bytes(read(body)?);
                let started_us = u64::from_le_bytes(read(body)?);
                self.executors.push(RecordedExecutor {
                    id,
                    name: read_str(body)?,
                    started_us,
                    stopped_us: None,
                });
            }
            TAG_STOPPED => {
                let id = u16::from_le_bytes(read(body)?);
                let stopped_us = u64::from_le_bytes(read(body)?);
                if let Some(executor) = self.executors.iter_mut().find(|it| it.id == id) {
                    executor.stopped_us = Some(stopped_us);
                }
            }
            TAG_LINK => {
                let executor_id = u16::from_le_bytes(read(body)?);
                let role = match read(body)? {
                    [0] => Role::Writer,
                    [1] => Role::Reader,
                    _ => return Err(io_err("an executor neither writes nor reads a topic")),
                };
                let since_us = u64::from_le_bytes(read(body)?);
                self.links.push(Link {
                    executor_id,
                    topic: read_str(body)?,
                    role,
                    since_us,
                });
            }
            TAG_DETAILS => {
                let [is_stream] = read(body)?;
                let topic = read_str(body)?;
                let details = TopicDetails {
                    is_stream: is_stream != 0,
                    structure: serde_json::from_slice(body)?,
                };
                self.details.insert(topic, details);
            }
            // Of a later version of this crate.
            _ => {}
        }
        Ok(())
    }

    fn read_record_v1(
        &mut self,
        file: &mut BufReader<File>,
        keep: &dyn Fn(&str) -> bool,
    ) -> io::Result<()> {
        match read(file)? {
            [TAG_TOPIC_DEF] => self.read_topic(file),
            [TAG_SAMPLE] => {
                let topic_id = u16::from_le_bytes(read(file)?);
                let timestamp_us = u64::from_le_bytes(read(file)?);
                let len = u32::from_le_bytes(read(file)?);
                self.read_value(file, keep, len, topic_id, timestamp_us, 0)
            }
            _ => Err(io_err("unknown record tag")),
        }
    }

    fn read_topic(&mut self, from: &mut impl Read) -> io::Result<()> {
        let topic_id = u16::from_le_bytes(read(from)?);
        if usize::from(topic_id) != self.topics.len() {
            return Err(io_err("topic ids are not sequential"));
        }
        self.topics.push(TopicMeta {
            name: read_str(from)?,
            writer_name: read_str(from)?,
        });
        Ok(())
    }

    /// Reads the `len` bytes of a sample's value, or skips them.
    fn read_value(
        &mut self,
        file: &mut BufReader<File>,
        keep: &dyn Fn(&str) -> bool,
        len: u32,
        topic_id: u16,
        timestamp_us: u64,
        write_count: u64,
    ) -> io::Result<()> {
        let topic = self
            .topics
            .get(usize::from(topic_id))
            .ok_or_else(|| io_err("a sample of an undefined topic"))?;
        if keep(&topic.name) {
            let payload = read_bytes(file, len as usize)?;
            self.samples.push(Sample {
                topic_id,
                timestamp_us,
                write_count,
                payload,
            });
            Ok(())
        } else {
            file.seek_relative(len.into())
        }
    }

    /// Default filename for a freshly started session: `YYYY_MM_DD__HH_mm_ss.debug`,
    /// local time.
    pub fn generated_filename() -> String {
        generated_stem() + ".debug"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("aurorus_debug_format_tests_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn a_value_comes_back_as_it_was() {
        let value = (3_u16, vec![1.5, -2.0], "three".to_string());
        let sample = Sample {
            topic_id: 0,
            timestamp_us: 0,
            write_count: 1,
            payload: encode(&value),
        };
        assert_eq!(sample.decode::<(u16, Vec<f64>, String)>(), Ok(value));
        assert!(sample.decode::<(u16, String, [f64; 9])>().is_err());
    }

    #[test]
    fn a_blank_name_is_generated() {
        let name = file_name("  ", "session").unwrap();
        assert_eq!(name.len(), "2026_01_02__03_04_05.session".len());
        assert!(name.ends_with(".session"));
    }

    #[test]
    fn only_plain_names_are_taken() {
        assert_eq!(file_name(" a.b ", "debug").unwrap(), "a.b.debug");
        for name in ["../escape", "sub/file", "sub\\file", ".hidden", ".."] {
            assert!(file_name(name, "debug").is_err(), "{name:?}");
        }
    }

    #[test]
    fn an_unused_path_is_next_to_the_taken_ones() {
        for (name, second, third) in [
            ("taken.1.debug", "taken.1_2.debug", "taken.1_3.debug"),
            ("taken", "taken_2", "taken_3"),
        ] {
            let paths = [name, second, third].map(temp_path);
            for path in &paths {
                std::fs::remove_file(path).ok();
            }
            for expected in &paths {
                assert_eq!(&unused_path(&paths[0]), expected);
                File::create(expected).unwrap();
            }
        }
    }

    #[test]
    fn round_trips_topics_and_samples() {
        let path = temp_path("round_trip.debug");
        let mut writer = DebugFileWriter::create(&path, 100.0).unwrap();
        let id_a = writer.topic_id("position", "Sensor").unwrap();
        let id_b = writer.topic_id("map", "MapServer").unwrap();
        assert_eq!(writer.topic_id("position", "Sensor").unwrap(), id_a);
        writer.write_sample(id_a, 0, 1, &[1, 2, 3]).unwrap();
        writer.write_sample(id_b, 10_000, 1, &[4, 5]).unwrap();
        writer.write_sample(id_a, 20_000, 4, &[9]).unwrap();
        writer.flush().unwrap();

        let reader = DebugFileReader::open(&path).unwrap();
        assert_eq!(reader.frequency_hz, 100.0);
        assert_eq!(reader.topics.len(), 2);
        assert_eq!(reader.topics[0].name, "position");
        assert_eq!(reader.topics[0].writer_name, "Sensor");
        assert_eq!(reader.topics[1].name, "map");
        assert_eq!(reader.samples.len(), 3);
        assert_eq!(reader.samples[0].payload, vec![1, 2, 3]);
        assert_eq!(reader.samples[1].timestamp_us, 10_000);
        assert_eq!(reader.samples[2].payload, vec![9]);
        assert_eq!(reader.samples[2].write_count, 4);

        let only_map = DebugFileReader::open_topics(&path, &|name| name == "map").unwrap();
        assert_eq!(only_map.samples.len(), 1);
        assert_eq!(only_map.samples[0].payload, vec![4, 5]);
    }

    #[test]
    fn round_trips_executors_links_and_details() {
        let path = temp_path("graph.debug");
        let link = Link {
            executor_id: 3,
            topic: "position".to_string(),
            role: Role::Reader,
            since_us: 20,
        };
        let details = |structure| TopicDetails {
            is_stream: true,
            structure,
        };
        let mut writer = DebugFileWriter::create(&path, 100.0).unwrap();
        writer.write_started(3, 10, "Controller").unwrap();
        writer.write_link(&link).unwrap();
        // Of a version yet to come: skipped.
        writer.write_record(0xEE, &[1, 2], &[3]).unwrap();
        for structure in [Structure::Unknown, Structure::F64] {
            writer
                .write_details("position", &details(structure))
                .unwrap();
        }
        writer.write_stopped(3, 30).unwrap();
        writer.flush().unwrap();

        let reader = DebugFileReader::open(&path).unwrap();
        let executor = RecordedExecutor {
            id: 3,
            name: "Controller".to_string(),
            started_us: 10,
            stopped_us: Some(30),
        };
        assert_eq!(reader.executors, [executor]);
        assert_eq!(reader.links, [link]);
        assert_eq!(reader.details["position"], details(Structure::F64));
    }

    #[test]
    fn version_1_is_still_read() {
        let path = temp_path("version_1.debug");
        let mut file = MAGIC.to_vec();
        file.push(1);
        file.extend(100.0_f64.to_le_bytes());
        file.extend(5_u128.to_le_bytes());
        for (id, name) in [(0_u16, "position"), (1, "map")] {
            file.push(TAG_TOPIC_DEF);
            file.extend(id.to_le_bytes());
            write_str(&mut file, name).unwrap();
            write_str(&mut file, "Writer").unwrap();
        }
        for (id, at_us, payload) in [(0_u16, 7_u64, [1, 2]), (1, 8, [3, 4])] {
            file.push(TAG_SAMPLE);
            file.extend(id.to_le_bytes());
            file.extend(at_us.to_le_bytes());
            file.extend(2_u32.to_le_bytes());
            file.extend(payload);
        }
        std::fs::write(&path, file).unwrap();

        let reader = DebugFileReader::open_topics(&path, &|name| name == "map").unwrap();
        assert_eq!(reader.format_version, 1);
        assert_eq!(reader.session_start_unix_micros, 5);
        assert_eq!(reader.topics[0].writer_name, "Writer");
        let [sample] = &reader.samples[..] else {
            panic!("{:?}", reader.samples);
        };
        assert_eq!((sample.topic_id, sample.timestamp_us), (1, 8));
        assert_eq!((sample.write_count, &sample.payload[..]), (0, &[3, 4][..]));
        assert!(reader.executors.is_empty() && reader.links.is_empty());
    }

    #[test]
    fn open_tolerates_a_truncated_tail() {
        let path = temp_path("truncated.debug");
        let mut writer = DebugFileWriter::create(&path, 50.0).unwrap();
        let id = writer.topic_id("x", "Writer").unwrap();
        writer.write_sample(id, 0, 1, &[1, 2, 3, 4]).unwrap();
        writer.flush().unwrap();
        drop(writer);

        // Simulate a hard kill mid-write: chop off the last few bytes of the
        // second (never-written) sample's would-be payload by appending a
        // dangling, incomplete record tag + partial fields.
        {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(&[TAG_SAMPLE]).unwrap();
            file.write_all(&id.to_le_bytes()).unwrap();
            // stop here - no timestamp/payload_len/payload bytes at all.
        }

        let reader = DebugFileReader::open(&path).unwrap();
        assert_eq!(reader.samples.len(), 1);
        assert_eq!(reader.samples[0].payload, vec![1, 2, 3, 4]);
    }
}
