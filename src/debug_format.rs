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
//! Then a stream of records, each starting with a 1-byte tag:
//! - `TopicDef` (`tag = 0x01`, once per topic name, the first time it's seen):
//!   `topic_id: u16` (assigned sequentially from 0, in first-seen order),
//!   `topic_name_len: u16` + UTF-8 name, `writer_name_len: u16` + UTF-8 writer
//!   executor name (captured once via `Captain::name_of`).
//! - `Sample` (`tag = 0x02`, one per recorded write): `topic_id: u16`,
//!   `timestamp_us: u64` (when the value was *written* to its topic, as elapsed
//!   microseconds since `session_start_unix_micros`),
//!   `payload_len: u32`, `payload: [u8; payload_len]` (bincode-encoded value, via
//!   `bincode::serde::encode_to_vec`/`decode_from_slice` with
//!   `bincode::config::standard()`).

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Magic bytes at the start of every `.debug` file.
pub const MAGIC: [u8; 4] = *b"ADBG";
/// The only format version this module currently reads/writes.
pub const FORMAT_VERSION: u8 = 1;

const TAG_TOPIC_DEF: u8 = 0x01;
const TAG_SAMPLE: u8 = 0x02;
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

        self.file.write_all(&TAG_TOPIC_DEF.to_le_bytes())?;
        self.file.write_all(&id.to_le_bytes())?;
        write_str(&mut self.file, name)?;
        write_str(&mut self.file, writer_name)?;

        self.topic_ids.insert(name.to_string(), id);
        self.records_since_flush += 1;
        Ok(id)
    }

    /// Writes one value of the topic `topic_id`, written `timestamp_us` after the
    /// recording started. `payload` is what [`encode`] returns.
    pub fn write_sample(
        &mut self,
        topic_id: u16,
        timestamp_us: u64,
        payload: &[u8],
    ) -> io::Result<()> {
        self.file.write_all(&TAG_SAMPLE.to_le_bytes())?;
        self.file.write_all(&topic_id.to_le_bytes())?;
        self.file.write_all(&timestamp_us.to_le_bytes())?;
        let len = u32::try_from(payload.len()).map_err(|_| io_err("payload larger than 4 GiB"))?;
        self.file.write_all(&len.to_le_bytes())?;
        self.file.write_all(payload)?;
        self.records_since_flush += 1;
        Ok(())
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
    /// How often the recorder looked for new values, in Hz.
    pub frequency_hz: f64,
    /// When the recording started, on the recording program's [`crate::clock`].
    pub session_start_unix_micros: u128,
    /// `index == topic_id`.
    pub topics: Vec<TopicMeta>,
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
        if version != FORMAT_VERSION {
            return Err(io_err(format!(
                "unsupported debug file format version {version} (expected {FORMAT_VERSION})"
            )));
        }
        let mut session = Self {
            frequency_hz: f64::from_le_bytes(read(&mut file)?),
            session_start_unix_micros: u128::from_le_bytes(read(&mut file)?),
            topics: Vec::new(),
            samples: Vec::new(),
        };
        // Ends with the file, or where it was cut short: what came before is good.
        while session.read_record(&mut file, keep).is_ok() {}
        Ok(session)
    }

    fn read_record(
        &mut self,
        file: &mut BufReader<File>,
        keep: &dyn Fn(&str) -> bool,
    ) -> io::Result<()> {
        let [tag] = read(file)?;
        let topic_id = u16::from_le_bytes(read(file)?);
        match tag {
            TAG_TOPIC_DEF => {
                if usize::from(topic_id) != self.topics.len() {
                    return Err(io_err("topic ids are not sequential"));
                }
                self.topics.push(TopicMeta {
                    name: read_str(file)?,
                    writer_name: read_str(file)?,
                });
            }
            TAG_SAMPLE => {
                let timestamp_us = u64::from_le_bytes(read(file)?);
                let len = u32::from_le_bytes(read(file)?);
                let topic = self
                    .topics
                    .get(usize::from(topic_id))
                    .ok_or_else(|| io_err("a sample of an undefined topic"))?;
                if keep(&topic.name) {
                    let payload = read_bytes(file, len as usize)?;
                    self.samples.push(Sample {
                        topic_id,
                        timestamp_us,
                        payload,
                    });
                } else {
                    file.seek_relative(len.into())?;
                }
            }
            _ => return Err(io_err("unknown record tag")),
        }
        Ok(())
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
        writer.write_sample(id_a, 0, &[1, 2, 3]).unwrap();
        writer.write_sample(id_b, 10_000, &[4, 5]).unwrap();
        writer.write_sample(id_a, 20_000, &[9]).unwrap();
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
    }

    #[test]
    fn open_tolerates_a_truncated_tail() {
        let path = temp_path("truncated.debug");
        let mut writer = DebugFileWriter::create(&path, 50.0).unwrap();
        let id = writer.topic_id("x", "Writer").unwrap();
        writer.write_sample(id, 0, &[1, 2, 3, 4]).unwrap();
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
