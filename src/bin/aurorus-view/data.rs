//! What the page is told of a recording, as JSON.

use crate::layout::{self, Net, Rect, Route};
use aurorus::debug_format::{DebugFileReader, Sample};
use aurorus::{Role, Structure, Value};
use serde::Serialize;
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};

/// How many items of a list are shown, and how many characters of a text.
const MAX_ITEMS: usize = 20;
const MAX_CHARS: usize = 300;
/// The longest topic's name that is written out in the diagram.
const MAX_LABEL: usize = 36;

/// What to put in the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub with_values: bool,
    /// In microseconds since the recording started.
    pub from_us: u64,
    pub to_us: u64,
}

/// From when to when, in microseconds since the recording started. Without an
/// end, until the end of the recording.
type Span = (u64, Option<u64>);

#[derive(Serialize)]
pub struct Data {
    title: String,
    /// Whether it is known who reads what, and how the values are made up.
    has_graph: bool,
    has_values: bool,
    started_unix_ms: u64,
    from_us: u64,
    to_us: u64,
    nodes: Vec<Node>,
    topics: Vec<Topic>,
}

#[derive(Serialize)]
struct Node {
    name: String,
    /// Stands for the missing writer of a topic.
    is_nobody: bool,
    /// More than one if it was started again.
    lives: Vec<Span>,
    rect: Rect,
}

#[derive(Serialize)]
struct Topic {
    name: String,
    label: String,
    is_stream: Option<bool>,
    structure: Option<Structure>,
    /// One per executor that ever wrote it: usually one.
    nets: Vec<TopicNet>,
    /// When each value was written: the first in microseconds since the recording
    /// started, the others since the one before.
    times: Vec<u64>,
    /// How many bytes each value takes, or just one number if all are the same.
    sizes: Vec<usize>,
    /// How many writes before each one were missed. Empty if none was.
    missed: Vec<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    values: Option<Vec<Json>>,
}

#[derive(Serialize)]
struct TopicNet {
    from: Link,
    to: Vec<Link>,
    route: Route,
}

/// An executor that writes or reads a topic.
#[derive(Serialize, Clone)]
struct Link {
    node: usize,
    spans: Vec<Span>,
}

pub fn collect(title: String, recording: &DebugFileReader, options: Options) -> Data {
    let mut samples: BTreeMap<&str, Vec<&Sample>> = BTreeMap::new();
    for sample in &recording.samples {
        let topic = &recording.topics[usize::from(sample.topic_id)];
        samples.entry(&topic.name).or_default().push(sample);
    }
    let times = recording.samples.iter().map(|it| it.timestamp_us);
    let lives = recording
        .executors
        .iter()
        .flat_map(|it| [Some(it.started_us), it.stopped_us])
        .flatten();
    let end_us = times.chain(lives).max().unwrap_or(0);
    let from_us = options.from_us.min(end_us);
    let to_us = options.to_us.clamp(from_us, end_us);

    let (mut nodes, node_of) = nodes(recording);
    let names: BTreeSet<&str> = recording
        .details
        .keys()
        .map(String::as_str)
        .chain(recording.topics.iter().map(|topic| topic.name.as_str()))
        .chain(recording.links.iter().map(|link| link.topic.as_str()))
        .collect();
    let mut topics = Vec::new();
    for name in names {
        let links = |role: Role| {
            let mut links: Vec<Link> = Vec::new();
            for link in &recording.links {
                if link.topic != name || link.role != role {
                    continue;
                }
                let Some(&node) = node_of.get(&link.executor_id) else {
                    continue;
                };
                let executor = recording.executors.iter();
                let stopped_us = executor
                    .filter(|it| it.id == link.executor_id)
                    .find_map(|it| it.stopped_us);
                let span = (link.since_us, stopped_us);
                match links.iter_mut().find(|link| link.node == node) {
                    Some(link) => link.spans.push(span),
                    None => links.push(Link {
                        node,
                        spans: vec![span],
                    }),
                }
            }
            links
        };
        let mut writers = links(Role::Writer);
        if writers.is_empty() {
            // Written down by name only, in old recordings and of preambles.
            let writer = recording.topics.iter().find(|topic| topic.name == name);
            let writer = writer.map(|topic| topic.writer_name.as_str());
            let known = nodes
                .iter()
                .position(|node| Some(node.name.as_str()) == writer && !node.is_nobody);
            let node = known.unwrap_or_else(|| {
                nodes.push(Node {
                    name: writer.unwrap_or("nobody").to_string(),
                    is_nobody: writer.is_none(),
                    lives: vec![(0, None)],
                    rect: Rect::default(),
                });
                nodes.len() - 1
            });
            writers.push(Link {
                node,
                spans: vec![(0, None)],
            });
        }
        let readers = links(Role::Reader);
        let nets = writers.into_iter().map(|from| TopicNet {
            from,
            to: readers.clone(),
            route: Route::default(),
        });
        let details = recording.details.get(name);
        let samples = samples.get(name).map_or(&[][..], |samples| samples);
        let mut topic = Topic {
            name: name.to_string(),
            label: shortened(name, MAX_LABEL),
            is_stream: details.map(|details| details.is_stream),
            structure: details.map(|details| details.structure.clone()),
            nets: nets.collect(),
            times: Vec::new(),
            sizes: Vec::new(),
            missed: Vec::new(),
            values: options.with_values.then(Vec::new),
        };
        topic.add_samples(samples, from_us, to_us);
        topics.push(topic);
    }
    lay_out(&mut nodes, &mut topics);
    Data {
        title,
        has_graph: recording.format_version > 1,
        has_values: options.with_values,
        started_unix_ms: (recording.session_start_unix_micros / 1000) as u64,
        from_us,
        to_us,
        nodes,
        topics,
    }
}

/// One node per executor, but for those of the same name that ran one after the
/// other: they are one that was started again. Also returns the node of each id.
fn nodes(recording: &DebugFileReader) -> (Vec<Node>, BTreeMap<u16, usize>) {
    let mut nodes: Vec<Node> = Vec::new();
    let mut node_of = BTreeMap::new();
    let mut executors: Vec<_> = recording.executors.iter().collect();
    executors.sort_by_key(|executor| (executor.started_us, executor.id));
    for executor in executors {
        let life = (executor.started_us, executor.stopped_us);
        let before = nodes.iter().position(|node| {
            let last = node.lives.last().and_then(|life| life.1);
            node.name == executor.name && last.is_some_and(|stopped| stopped <= life.0)
        });
        let node = before.unwrap_or_else(|| {
            nodes.push(Node {
                name: executor.name.clone(),
                is_nobody: false,
                lives: Vec::new(),
                rect: Rect::default(),
            });
            nodes.len() - 1
        });
        nodes[node].lives.push(life);
        node_of.insert(executor.id, node);
    }
    (nodes, node_of)
}

fn lay_out(nodes: &mut [Node], topics: &mut [Topic]) {
    let names: Vec<String> = nodes.iter().map(|node| node.name.clone()).collect();
    let nets: Vec<Net> = topics
        .iter()
        .flat_map(|topic| {
            topic.nets.iter().map(|net| Net {
                label: topic.label.clone(),
                from: net.from.node,
                to: net.to.iter().map(|link| link.node).collect(),
            })
        })
        .collect();
    let layout = layout::place(&names, &nets);
    for (node, rect) in nodes.iter_mut().zip(layout.boxes) {
        node.rect = rect;
    }
    let nets = topics.iter_mut().flat_map(|topic| &mut topic.nets);
    for (net, route) in nets.zip(layout.routes) {
        net.route = route;
    }
}

impl Topic {
    /// Those from `from_us` to `to_us`, and the one before: it still held.
    fn add_samples(&mut self, samples: &[&Sample], from_us: u64, to_us: u64) {
        let first = samples.partition_point(|it| it.timestamp_us < from_us);
        let first = first.saturating_sub(1);
        let end = samples.partition_point(|it| it.timestamp_us <= to_us);
        let mut before: Option<&Sample> = None;
        for &sample in samples.get(first..end).unwrap_or_default() {
            let (time, count) = before.map_or((0, 0), |it| (it.timestamp_us, it.write_count));
            self.times.push(sample.timestamp_us.saturating_sub(time));
            self.sizes.push(sample.payload.len());
            // Unknown without a count before; and it may have started over.
            let is_next = count > 0 && sample.write_count > count;
            self.missed.push(if is_next {
                sample.write_count - count - 1
            } else {
                0
            });
            if let Some(values) = &mut self.values {
                values.push(match &self.structure {
                    Some(structure) => match sample.decode_with(structure) {
                        Ok(value) => to_json(&value),
                        Err(error) => json!({ "error": error }),
                    },
                    None => json!({ "error": "how it is made up wasn't recorded" }),
                });
            }
            before = Some(sample);
        }
        if self.missed.iter().all(|&missed| missed == 0) {
            self.missed.clear();
        }
        self.sizes.dedup();
        if self.sizes.len() > 1 {
            let samples = samples[first..end].iter();
            self.sizes = samples.map(|it| it.payload.len()).collect();
        }
    }
}

/// The names of fields and variants are left out: they are in the structure. What
/// is too long is cut, as `{"length": 1000, "first": ...}`.
fn to_json(value: &Value) -> Json {
    /// The largest integer up to which JavaScript has them all.
    const MAX_EXACT: u128 = 1 << 53;
    fn items<T>(all: &[T], to_json: impl Fn(&T) -> Json) -> Json {
        let first: Vec<Json> = all.iter().take(MAX_ITEMS).map(to_json).collect();
        if all.len() > MAX_ITEMS {
            json!({ "length": all.len(), "first": first })
        } else {
            first.into()
        }
    }
    fn float(value: f64, text: String) -> Json {
        // JSON has neither infinity nor NaN.
        if value.is_finite() {
            text.parse().map_or(Json::String(text), Json::Number)
        } else {
            Json::String(text)
        }
    }
    match value {
        Value::Unit => Json::Null,
        Value::Bool(value) => (*value).into(),
        Value::Int(value) if value.unsigned_abs() <= MAX_EXACT => (*value as i64).into(),
        Value::Int(value) => value.to_string().into(),
        Value::UInt(value) if *value <= MAX_EXACT => (*value as u64).into(),
        Value::UInt(value) => value.to_string().into(),
        // Not by way of an `f64`, which would show digits that aren't there.
        Value::F32(value) => float((*value).into(), format!("{value:?}")),
        Value::F64(value) => float(*value, format!("{value:?}")),
        Value::Char(value) => value.to_string().into(),
        Value::String(value) => {
            let length = value.chars().count();
            if length > MAX_CHARS {
                json!({ "length": length, "first": shortened(value, MAX_CHARS) })
            } else {
                value.as_str().into()
            }
        }
        Value::Bytes(value) => items(value, |&byte| byte.into()),
        Value::Option(None) => Json::Null,
        Value::Option(Some(value)) => json!([to_json(value)]),
        Value::Items(value) => items(value, to_json),
        Value::Map(value) => items(value, |(key, value)| json!([to_json(key), to_json(value)])),
        Value::Variant(index, value) => json!([index, to_json(value)]),
    }
}

fn shortened(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max - 1).chain(['…']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurorus::debug_format::{DebugFileWriter, Link, TopicDetails, encode};

    fn recording(name: &str, write: impl FnOnce(&mut DebugFileWriter)) -> DebugFileReader {
        let path = std::env::temp_dir().join(format!("aurorus_{name}_{}", std::process::id()));
        let mut writer = DebugFileWriter::create(&path, 100.0).unwrap();
        write(&mut writer);
        writer.flush().unwrap();
        let recording = DebugFileReader::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        recording
    }

    fn link(executor_id: u16, role: Role, since_us: u64) -> Link {
        Link {
            executor_id,
            topic: "speed".to_string(),
            role,
            since_us,
        }
    }

    const ALL: Options = Options {
        with_values: true,
        from_us: 0,
        to_us: u64::MAX,
    };

    #[test]
    fn an_executor_started_again_is_one_node() {
        let recording = recording("again", |writer| {
            for (id, name, started_us) in [(0, "Motor", 0), (1, "Twin", 0), (2, "Twin", 0)] {
                writer.write_started(id, started_us, name).unwrap();
                writer.write_link(&link(id, Role::Reader, 0)).unwrap();
            }
            writer.write_stopped(0, 10).unwrap();
            writer.write_started(3, 20, "Motor").unwrap();
            writer.write_link(&link(3, Role::Reader, 25)).unwrap();
        });
        let data = collect(String::new(), &recording, ALL);
        let names: Vec<_> = data.nodes.iter().map(|node| &node.name[..]).collect();
        assert_eq!(names, ["Motor", "Twin", "Twin", "nobody"]);
        assert_eq!(data.nodes[0].lives, [(0, Some(10)), (20, None)]);
        let [topic] = &data.topics[..] else { panic!() };
        assert_eq!(topic.nets[0].from.node, 3, "nobody writes it");
        assert_eq!(topic.nets[0].to[0].spans, [(0, Some(10)), (25, None)]);
    }

    #[test]
    fn a_part_starts_with_what_held_and_tells_what_was_missed() {
        let recording = recording("part", |writer| {
            writer.write_started(0, 0, "Motor").unwrap();
            writer.write_link(&link(0, Role::Writer, 0)).unwrap();
            let details = TopicDetails {
                is_stream: false,
                structure: Structure::Option(Box::new(Structure::F32)),
            };
            writer.write_details("speed", &details).unwrap();
            let id = writer.topic_id("speed", "Motor").unwrap();
            for (at_us, count, value) in [
                (10, 1, None),
                (20, 2, Some(0.1)),
                (30, 6, Some(f32::NAN)),
                (40, 7, None),
            ] {
                let payload = encode::<Option<f32>>(&value);
                writer.write_sample(id, at_us, count, &payload).unwrap();
            }
        });
        let options = Options {
            from_us: 25,
            to_us: 35,
            ..ALL
        };
        let data = collect(String::new(), &recording, options);
        let topic = &data.topics[0];
        assert_eq!(topic.times, [20, 10]);
        assert_eq!(topic.missed, [0, 3]);
        assert_eq!(topic.sizes, [5]);
        let values = json!(topic.values);
        assert_eq!(values.to_string(), r#"[[0.1],["NaN"]]"#);

        let without = Options {
            with_values: false,
            ..ALL
        };
        let data = collect(String::new(), &recording, without);
        let topic = &data.topics[0];
        assert!(topic.values.is_none() && topic.structure.is_some());
        assert_eq!(topic.sizes, [1, 5, 5, 1]);
    }

    #[test]
    fn what_is_long_is_cut() {
        let list = Value::Items((0..1000).map(Value::Int).collect());
        let json = to_json(&list);
        assert_eq!(json["length"], 1000);
        assert_eq!(json["first"].as_array().unwrap().len(), MAX_ITEMS);
        assert_eq!(to_json(&Value::UInt(u64::MAX.into())), u64::MAX.to_string());
    }
}
