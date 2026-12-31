//! Where the boxes go and how the lines run: from left to right, whoever reads a
//! topic to the right of whoever writes it. Where topics go round in a circle, some
//! have to run back: those pass below everything.

use std::collections::BTreeSet;

/// Per character, of a box's name and of a topic's.
const NAME_CHAR: f64 = 7.9;
const LABEL_CHAR: f64 = 6.7;
/// Between two topics that start or end at the same box.
const ROW: f64 = 24.0;
/// Between two boxes, one above the other.
const SPACING: f64 = 30.0;
/// Between two lines that run next to each other.
const CHANNEL: f64 = 8.0;
/// How often the order in the columns is improved.
const SWEEPS: usize = 24;

/// A topic as written by one executor.
pub struct Net {
    pub label: String,
    /// Indices of boxes.
    pub from: usize,
    pub to: Vec<usize>,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Route {
    /// Where the topic's name starts, and the height it is at.
    pub label: (f64, f64),
    /// As SVG paths, one per [`Net::to`]. If there is none, one that leads
    /// nowhere. All start out the same.
    pub paths: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Layout {
    pub boxes: Vec<Rect>,
    pub routes: Vec<Route>,
}

/// What takes up space in a column.
struct Item {
    column: usize,
    /// The box, or none for a line passing through to a later column.
    node: Option<usize>,
    height: f64,
    /// Of its middle.
    y: f64,
}

/// Where a column is.
#[derive(Default)]
struct Column {
    x: f64,
    /// Where its boxes end, and the names of the topics after them.
    boxes_end: f64,
    end: f64,
}

pub fn place(names: &[String], nets: &[Net]) -> Layout {
    let mut layout = Layout {
        boxes: vec![Rect::default(); names.len()],
        routes: Vec::new(),
    };
    let linked: BTreeSet<usize> = nets
        .iter()
        .flat_map(|net| net.to.iter().copied().chain([net.from]))
        .collect();
    let columns_of = columns(names.len(), nets);
    let count = linked.iter().map(|&n| columns_of[n] + 1).max().unwrap_or(0);

    // The boxes come first, so that a box's item is easy to find.
    let mut items: Vec<Item> = (0..names.len())
        .map(|node| {
            let writes = nets.iter().filter(|net| net.from == node).count();
            let reads = nets.iter().filter(|net| net.to.contains(&node)).count();
            Item {
                column: columns_of[node],
                node: Some(node),
                height: (writes.max(reads) as f64 * ROW + 12.0).max(44.0),
                y: 0.0,
            }
        })
        .collect();
    // For each net, its item in every column it leaves to the right.
    let mut carriers: Vec<Vec<usize>> = Vec::new();
    let mut links: Vec<(usize, usize)> = Vec::new();
    for net in nets {
        let first = columns_of[net.from];
        let last = net.to.iter().map(|&to| columns_of[to]).max().unwrap_or(0);
        let mut carrier = vec![net.from];
        for column in first + 1..last {
            items.push(Item {
                column,
                node: None,
                height: 12.0,
                y: 0.0,
            });
            links.push((
                *carrier.last().expect("it starts with one"),
                items.len() - 1,
            ));
            carrier.push(items.len() - 1);
        }
        for &to in net.to.iter().filter(|&&to| columns_of[to] > first) {
            links.push((carrier[columns_of[to] - first - 1], to));
        }
        carriers.push(carrier);
    }

    let mut rows: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (index, item) in items.iter().enumerate() {
        if item.node.is_none_or(|node| linked.contains(&node)) {
            rows[item.column].push(index);
        }
    }
    order(&mut rows, &links, items.len());
    set_heights(&rows, &links, &mut items);

    // Which topics run back, and next to which others.
    let is_back = |net: &Net, to: usize| columns_of[to] <= columns_of[net.from];
    let mut leaving = vec![0; count];
    let mut arriving = vec![0; count];
    let mut lanes = 0;
    let mut backs = Vec::new();
    for net in nets {
        let mut arrivals = Vec::new();
        for &to in &net.to {
            arrivals.push(is_back(net, to).then(|| {
                arriving[columns_of[to]] += 1;
                arriving[columns_of[to]]
            }));
        }
        backs.push(arrivals.iter().any(Option::is_some).then(|| {
            leaving[columns_of[net.from]] += 1;
            lanes += 1;
            (leaving[columns_of[net.from]], lanes, arrivals)
        }));
    }

    let mut places: Vec<Column> = Vec::new();
    for column in 0..count {
        let x = places.last().map_or(0.0, |last| {
            let channels = leaving[column - 1] + arriving[column];
            last.end + 70.0 + CHANNEL * f64::from(channels)
        });
        let boxes = rows[column].iter().filter_map(|&item| items[item].node);
        let width = boxes.map(|node| width_of(&names[node])).fold(0.0, f64::max);
        let labels = nets
            .iter()
            .filter(|net| columns_of[net.from] == column)
            .map(|net| net.label.chars().count() as f64 * LABEL_CHAR + 24.0)
            .fold(0.0, f64::max);
        places.push(Column {
            x,
            boxes_end: x + width,
            end: x + width + labels,
        });
    }
    let mut bottom = 0.0_f64;
    for &node in &linked {
        let (item, place) = (&items[node], &places[columns_of[node]]);
        layout.boxes[node] = Rect {
            x: place.x,
            y: item.y - item.height / 2.0,
            w: place.boxes_end - place.x,
            h: item.height,
        };
    }
    for row in &rows {
        for &item in row {
            bottom = bottom.max(items[item].y + items[item].height / 2.0);
        }
    }

    // Where at a box each topic starts and ends: in the order of where it comes
    // from or goes to, so that few cross. Those running back at the bottom.
    let port = |node: usize, mut at: Vec<(f64, usize)>, index: usize| {
        at.sort_by(|a, b| a.partial_cmp(b).expect("heights are numbers"));
        let place = at.iter().position(|&(_, net)| net == index);
        let place = place.expect("the net is one of the box's") as f64;
        items[node].y + (place - (at.len() - 1) as f64 / 2.0) * ROW
    };
    let start_of = |index: usize| {
        let node = nets[index].from;
        let writes = nets.iter().enumerate().filter(|(_, net)| net.from == node);
        let at = writes.map(|(index, net)| {
            let first = columns_of[node];
            let next: Vec<f64> = match carriers[index].get(1) {
                Some(&carrier) => vec![items[carrier].y],
                None => {
                    let ahead = net.to.iter().filter(|&&to| columns_of[to] > first);
                    ahead.map(|&to| items[to].y).collect()
                }
            };
            let mean = next.iter().sum::<f64>() / next.len() as f64;
            (if next.is_empty() { f64::MAX } else { mean }, index)
        });
        port(node, at.collect(), index)
    };
    let end_of = |index: usize, node: usize| {
        let reads = nets.iter().enumerate();
        let reads = reads.filter(|(_, net)| net.to.contains(&node));
        let at = reads.map(|(index, net)| {
            let from = if is_back(net, node) {
                f64::MAX
            } else {
                items[carriers[index][columns_of[node] - columns_of[net.from] - 1]].y
            };
            (from, index)
        });
        port(node, at.collect(), index)
    };

    for (index, net) in nets.iter().enumerate() {
        let first = columns_of[net.from];
        let y = start_of(index);
        let start = format!("M{:.1} {y:.1}", places[first].boxes_end);
        let mut paths = Vec::new();
        for (nth, &to) in net.to.iter().enumerate() {
            let column = columns_of[to];
            let (to_x, to_y) = (places[column].x, end_of(index, to));
            let back = backs[index].as_ref();
            let back = back.and_then(|(out, lane, ins)| Some((*out, *lane, ins[nth]?)));
            let mut path = start.clone();
            if let Some((out, lane, arrival)) = back {
                let down = places[first].end + CHANNEL * f64::from(out);
                let lane = bottom + 16.0 + 12.0 * f64::from(lane);
                let up = to_x - 12.0 - CHANNEL * f64::from(arrival);
                path += &around(&[(down, y), (down, lane), (up, lane), (up, to_y)], to_x);
            } else {
                path += &format!("L{:.1} {y:.1}", places[first].end);
                let mut at = (places[first].end, y);
                for (carrier, place) in carriers[index].iter().zip(&places[first..column]).skip(1) {
                    path += &curve(at, (place.x, items[*carrier].y));
                    at = (place.end, items[*carrier].y);
                    path += &format!("L{:.1} {:.1}", at.0, at.1);
                }
                path += &curve(at, (to_x, to_y));
            }
            paths.push(path);
        }
        if paths.is_empty() {
            paths.push(format!("{start}L{:.1} {y:.1}", places[first].end));
        }
        layout.routes.push(Route {
            label: (places[first].boxes_end + 12.0, y),
            paths,
        });
    }

    // Whoever has nothing to do with any topic: below, in rows.
    let right = places.last().map_or(0.0, |last| last.end).max(900.0);
    let mut at = (0.0, 0.0);
    if count > 0 {
        at.1 = bottom + 16.0 + 12.0 * f64::from(lanes) + 50.0;
    }
    for node in (0..names.len()).filter(|node| !linked.contains(node)) {
        let w = width_of(&names[node]);
        if at.0 > 0.0 && at.0 + w > right {
            at = (0.0, at.1 + 44.0 + SPACING);
        }
        let (x, y) = at;
        layout.boxes[node] = Rect { x, y, w, h: 44.0 };
        at.0 += w + SPACING;
    }
    layout
}

fn width_of(name: &str) -> f64 {
    (name.chars().count() as f64 * NAME_CHAR + 28.0).max(90.0)
}

/// A line that leaves `from` and reaches `to` level.
fn curve(from: (f64, f64), to: (f64, f64)) -> String {
    let middle = (from.0 + to.0) / 2.0;
    format!(
        "C{middle:.1} {:.1} {middle:.1} {:.1} {:.1} {:.1}",
        from.1, to.1, to.0, to.1
    )
}

/// Straight lines through `corners`, which are rounded, and on to `end_x`.
fn around(corners: &[(f64, f64)], end_x: f64) -> String {
    const RADIUS: f64 = 6.0;
    let towards = |from: (f64, f64), to: (f64, f64)| {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let distance = dx.hypot(dy).max(1e-9);
        let part = RADIUS.min(distance / 2.0) / distance;
        (from.0 + dx * part, from.1 + dy * part)
    };
    let mut path = String::new();
    let last = corners[corners.len() - 1];
    let mut before = (f64::MIN, corners[0].1);
    for (index, &corner) in corners.iter().enumerate() {
        if index == 0 {
            before.0 = corner.0 - 2.0 * RADIUS;
        }
        let after = corners.get(index + 1).copied().unwrap_or((end_x, last.1));
        let (enter, leave) = (towards(corner, before), towards(corner, after));
        path += &format!(
            "L{:.1} {:.1}Q{:.1} {:.1} {:.1} {:.1}",
            enter.0, enter.1, corner.0, corner.1, leave.0, leave.1
        );
        before = corner;
    }
    path + &format!("L{end_x:.1} {:.1}", last.1)
}

/// The column of each box: right of everybody it reads from, unless that goes
/// round in a circle.
fn columns(count: usize, nets: &[Net]) -> Vec<usize> {
    let edges: BTreeSet<(usize, usize)> = nets
        .iter()
        .flat_map(|net| net.to.iter().map(|&to| (net.from, to)))
        .filter(|(from, to)| from != to)
        .collect();
    // An order that few edges go against: again and again, who reads nothing
    // that is left goes to the front, who writes nothing for them to the back,
    // or else who writes to more than it reads from to the front.
    let mut left: BTreeSet<usize> = (0..count).collect();
    let (mut front, mut back) = (Vec::new(), Vec::new());
    while !left.is_empty() {
        let degrees = |node: usize| {
            let inside = edges
                .iter()
                .filter(|(from, to)| left.contains(from) && left.contains(to));
            inside.fold((0_i32, 0_i32), |(ins, outs), &(from, to)| {
                (ins + i32::from(to == node), outs + i32::from(from == node))
            })
        };
        let all: Vec<(usize, (i32, i32))> = left.iter().map(|&n| (n, degrees(n))).collect();
        let source = all.iter().find(|(_, (ins, _))| *ins == 0);
        let sink = all.iter().find(|(_, (_, outs))| *outs == 0);
        let node = if let Some(&(node, _)) = source {
            front.push(node);
            node
        } else if let Some(&(node, _)) = sink {
            back.push(node);
            node
        } else {
            // The first of several, which was added first.
            let best = all.iter().rev().max_by_key(|(_, (ins, outs))| outs - ins);
            let node = best.expect("somebody is left").0;
            front.push(node);
            node
        };
        left.remove(&node);
    }
    front.extend(back.into_iter().rev());
    let mut rank = vec![0; count];
    for (place, &node) in front.iter().enumerate() {
        rank[node] = place;
    }
    let mut columns = vec![0; count];
    for &node in &front {
        for &(_, to) in edges.iter().filter(|(from, _)| *from == node) {
            if rank[to] > rank[node] {
                columns[to] = columns[to].max(columns[node] + 1);
            }
        }
    }
    columns
}

/// Orders the items of each column, for few lines to cross.
fn order(rows: &mut Vec<Vec<usize>>, links: &[(usize, usize)], count: usize) {
    let mut best = (crossings(rows, links, count), rows.clone());
    for sweep in 0..SWEEPS {
        let is_forward = sweep % 2 == 0;
        for step in 1..rows.len() {
            let column = if is_forward {
                step
            } else {
                rows.len() - 1 - step
            };
            let place = places(rows, count);
            let mean = |item: usize| {
                let next: Vec<f64> = links
                    .iter()
                    .filter_map(|&(from, to)| match is_forward {
                        true => (to == item).then_some(from),
                        false => (from == item).then_some(to),
                    })
                    .map(|other| place[other] as f64)
                    .collect();
                if next.is_empty() {
                    place[item] as f64
                } else {
                    next.iter().sum::<f64>() / next.len() as f64
                }
            };
            let mut row: Vec<(f64, usize)> = rows[column]
                .iter()
                .map(|&item| (mean(item), item))
                .collect();
            row.sort_by(|a, b| a.0.total_cmp(&b.0));
            rows[column] = row.into_iter().map(|(_, item)| item).collect();
        }
        let now = crossings(rows, links, count);
        if now < best.0 {
            best = (now, rows.clone());
        }
    }
    *rows = best.1;
}

/// Which place each item has in its column.
fn places(rows: &[Vec<usize>], count: usize) -> Vec<usize> {
    let mut places = vec![0; count];
    for row in rows {
        for (place, &item) in row.iter().enumerate() {
            places[item] = place;
        }
    }
    places
}

fn crossings(rows: &[Vec<usize>], links: &[(usize, usize)], count: usize) -> usize {
    let place = places(rows, count);
    let mut column = vec![0; count];
    for (index, row) in rows.iter().enumerate() {
        for &item in row {
            column[item] = index;
        }
    }
    let mut crossings = 0;
    for (index, a) in links.iter().enumerate() {
        for b in &links[index + 1..] {
            let starts = place[a.0].cmp(&place[b.0]);
            let ends = place[a.1].cmp(&place[b.1]);
            if column[a.0] == column[b.0] && starts.is_ne() && starts == ends.reverse() {
                crossings += 1;
            }
        }
    }
    crossings
}

/// Moves every item level with those it is linked to, as far as its neighbours in
/// the column let it.
fn set_heights(rows: &[Vec<usize>], links: &[(usize, usize)], items: &mut [Item]) {
    for sweep in 0..=SWEEPS {
        for row in rows {
            let wanted: Vec<f64> = row
                .iter()
                .map(|&item| {
                    let others: Vec<f64> = links
                        .iter()
                        .filter_map(|&(from, to)| {
                            if from == item {
                                Some(items[to].y)
                            } else {
                                (to == item).then(|| items[from].y)
                            }
                        })
                        .collect();
                    if others.is_empty() || sweep == 0 {
                        items[item].y
                    } else {
                        others.iter().sum::<f64>() / others.len() as f64
                    }
                })
                .collect();
            let apart = |above: usize, below: usize| {
                (items[above].height + items[below].height) / 2.0 + SPACING
            };
            // Pushing down who is too close, and pushing up. Halfway between, all
            // are far enough apart as well.
            let mut down = wanted.clone();
            for i in 1..row.len() {
                down[i] = down[i].max(down[i - 1] + apart(row[i - 1], row[i]));
            }
            let mut up = wanted;
            for i in (1..row.len()).rev() {
                up[i - 1] = up[i - 1].min(up[i] - apart(row[i - 1], row[i]));
            }
            for (i, &item) in row.iter().enumerate() {
                items[item].y = (down[i] + up[i]) / 2.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(count: usize, nets: &[(usize, &[usize])]) -> Layout {
        let names: Vec<String> = (0..count).map(|i| format!("Executor {i}")).collect();
        let nets: Vec<Net> = nets
            .iter()
            .enumerate()
            .map(|(i, (from, to))| Net {
                label: format!("topic {i}"),
                from: *from,
                to: to.to_vec(),
            })
            .collect();
        let layout = place(&names, &nets);
        for (i, a) in layout.boxes.iter().enumerate() {
            for b in &layout.boxes[i + 1..] {
                let is_apart =
                    a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                assert!(is_apart, "{a:?} {b:?}");
            }
        }
        for (net, route) in nets.iter().zip(&layout.routes) {
            assert_eq!(route.paths.len(), net.to.len().max(1));
            assert!(route.paths.iter().all(|path| !path.contains("NaN")));
        }
        layout
    }

    #[test]
    fn readers_are_right_of_writers() {
        let layout = layout(4, &[(2, &[1, 3]), (1, &[0]), (2, &[0]), (0, &[])]);
        let x = |node: usize| layout.boxes[node].x;
        assert!(x(2) < x(1) && x(1) < x(0) && x(2) < x(3));
    }

    #[test]
    fn a_circle_has_one_line_running_back() {
        // Sensor, estimator, controller, and back to the sensor.
        let layout = layout(3, &[(0, &[1]), (1, &[2, 1]), (2, &[0])]);
        let x = |node: usize| layout.boxes[node].x;
        assert!(x(0) < x(1) && x(1) < x(2));
        let bottom = layout.boxes.iter().map(|b| b.y + b.h).fold(0.0, f64::max);
        let is_below = |path: &String| {
            path.split(['M', 'L', 'Q', ' '])
                .filter_map(|n| n.parse::<f64>().ok())
                .any(|n| (n - bottom - 28.0).abs() < 13.0)
        };
        assert!(is_below(&layout.routes[2].paths[0]));
        assert!(is_below(&layout.routes[1].paths[1]), "to itself");
        assert!(!is_below(&layout.routes[0].paths[0]));
    }

    #[test]
    fn many_are_placed_apart() {
        // Everybody reads from three others, and some from nobody.
        let to: Vec<Vec<usize>> = (0..40)
            .map(|i| vec![(i * 7 + 1) % 40, (i * 3 + 5) % 40, (i + 11) % 40])
            .collect();
        let nets: Vec<(usize, &[usize])> =
            to.iter().enumerate().map(|(i, to)| (i, &to[..])).collect();
        layout(45, &nets);
        layout(3, &[]);
        layout(0, &[]);
    }
}
