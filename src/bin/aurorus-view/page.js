"use strict";
const data = JSON.parse(document.getElementById("data").textContent);
const $ = (id) => document.getElementById(id);
const START = data.from_us, END = data.to_us;
/** How long a value takes to its farthest reader: made up, or nobody would see it. */
const TRAVEL_MS = 450;
/** With more values than this on the way, a line is shown as flowing instead. */
const MAX_PULSES = 10;
const SVG = "http://www.w3.org/2000/svg";

let now = START, playing = false, speed = 1;
/** What the panel shows: {topic}, {node}, {list: true} or null. */
let shown = null;
let view = { x: 0, y: 0, scale: 1 }, hasMoved = false;
let dirty = true, colors = {};

// ---- What there is ----

for (const topic of data.topics) {
  let at = 0;
  topic.at = Float64Array.from(topic.times, (step) => (at += step));
  topic.nodes = new Set();
  for (const net of topic.nets) {
    for (const link of [net.from, ...net.to]) topic.nodes.add(link.node);
    net.lines = net.route.paths.map(measure);
    net.length = Math.max(...net.lines.map((line) => line.length));
  }
}

/** A path as points a few pixels apart, each with how far along it is. */
function measure(d) {
  const path = document.createElementNS(SVG, "path");
  path.setAttribute("d", d);
  const length = path.getTotalLength(), points = [];
  const count = Math.max(1, Math.ceil(length / 5));
  for (let i = 0; i <= count; i++) {
    const { x, y } = path.getPointAtLength((length * i) / count);
    points.push([x, y]);
  }
  return { shape: new Path2D(d), length, points };
}

/** How many values were written up to `time`, that included. */
function countAt(topic, time) {
  let low = 0, high = topic.at.length;
  while (low < high) {
    const middle = (low + high) >> 1;
    if (topic.at[middle] <= time) low = middle + 1; else high = middle;
  }
  return low;
}

const isIn = (spans, time) => spans.some(([from, to]) => from <= time && (to === null || time <= to));

/** Who wrote at `time`: whoever ran then, or else the last one that began. */
function netAt(topic, time) {
  return topic.nets.find((net) => isIn(net.from.spans, time))
    ?? topic.nets.findLast((net) => net.from.spans[0][0] <= time) ?? topic.nets[0];
}

/** Writes per second over the last one, those missed included. */
function rateAt(topic, time) {
  const from = Math.max(START, time - 1e6), span = time - from;
  if (span < 1e5) return 0;
  const first = countAt(topic, from), last = countAt(topic, time);
  let count = last - first;
  for (let i = first; i < last; i++) count += topic.missed[i] ?? 0;
  return (count * 1e6) / span;
}

const sizeOf = (topic, index) => topic.sizes[topic.sizes.length > 1 ? index : 0];

// ---- Text ----

const digits = () => (speed <= 0.1 ? 6 : 3);
const seconds = (us, decimals = digits()) => (us / 1e6).toFixed(decimals) + " s";
const hertz = (hz) => (hz >= 10 ? Math.round(hz) : +hz.toFixed(1)) + " Hz";
const bytes = (n) => n < 1000 ? n + " B" : n < 1e6 ? (n / 1e3).toFixed(1) + " kB" : (n / 1e6).toFixed(1) + " MB";
const plural = (n, one) => `${n.toLocaleString("en")} ${one}${n === 1 ? "" : "s"}`;
function duration(us) {
  if (us < 1000) return Math.round(us) + " µs";
  return us < 1e6 ? (us / 1000).toFixed(1) + " ms" : (us / 1e6).toFixed(1) + " s";
}

// ---- The diagram ----

const diagram = $("diagram"), timeline = $("timeline");

function bounds() {
  let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity];
  const add = (x, y) => {
    left = Math.min(left, x); right = Math.max(right, x);
    top = Math.min(top, y); bottom = Math.max(bottom, y);
  };
  for (const { rect } of data.nodes) { add(rect.x, rect.y); add(rect.x + rect.w, rect.y + rect.h); }
  for (const topic of data.topics)
    for (const net of topic.nets) for (const line of net.lines) line.points.forEach(([x, y]) => add(x, y));
  return left === Infinity ? [0, 0, 1, 1] : [left, top, right, bottom];
}
const extent = bounds();

function showAll() {
  const [left, top, right, bottom] = extent, { clientWidth: w, clientHeight: h } = diagram;
  // Never so small that the names can't be read: the rest is a drag away.
  const scale = Math.min(1.25, Math.max(0.55, Math.min((w - 60) / (right - left), (h - 60) / (bottom - top))));
  const place = (size, from, to) => size / scale >= to - from ? (size / scale - to - from) / 2 : 30 / scale - from;
  view = { scale, x: place(w, left, right), y: place(h, top, bottom) };
  dirty = true;
}

function prepare(canvas) {
  const { clientWidth: w, clientHeight: h } = canvas, ratio = devicePixelRatio || 1;
  if (canvas.width !== Math.round(w * ratio) || canvas.height !== Math.round(h * ratio)) {
    canvas.width = Math.round(w * ratio);
    canvas.height = Math.round(h * ratio);
  }
  const g = canvas.getContext("2d");
  g.setTransform(ratio, 0, 0, ratio, 0, 0);
  g.clearRect(0, 0, w, h);
  return [g, w, h];
}

/** Draws `line` between two distances from its start. */
function stretch(g, line, from, to) {
  from = Math.max(0, from); to = Math.min(line.length, to);
  if (from >= to) return;
  const step = line.length / (line.points.length - 1);
  const at = (distance) => {
    const index = Math.min(line.points.length - 2, Math.floor(distance / step));
    const part = distance / step - index, [a, b] = [line.points[index], line.points[index + 1]];
    return [a[0] + (b[0] - a[0]) * part, a[1] + (b[1] - a[1]) * part];
  };
  g.beginPath();
  g.moveTo(...at(from));
  for (let i = Math.floor(from / step) + 1; i * step < to; i++) g.lineTo(...line.points[i]);
  g.lineTo(...at(to));
  g.stroke();
}

function drawDiagram() {
  const [g] = prepare(diagram);
  g.scale(view.scale, view.scale);
  g.translate(view.x, view.y);
  g.lineCap = "round";
  g.textBaseline = "middle";
  const travel = TRAVEL_MS * 1000 * speed;
  /** When each node last wrote. */
  const wrote = new Map(), labels = [];

  for (const topic of data.topics) {
    const isChosen = shown?.topic === topic;
    const isRelated = shown?.node === undefined || topic.nodes.has(shown.node);
    const last = countAt(topic, now), first = countAt(topic, Math.max(START - 1, now - travel));
    const lastAt = last > 0 && topic.at[last - 1] >= START ? topic.at[last - 1] : -Infinity;
    const isFlowing = last - first > MAX_PULSES;
    const current = netAt(topic, now);
    for (const net of topic.nets) {
      const isCurrent = net === current;
      const readers = (i) => !net.to.length || isIn(net.to[i].spans, now);
      const color = isChosen ? colors.chosen : colors.line;
      g.globalAlpha = isRelated ? 1 : 0.25;
      net.lines.forEach((line, i) => {
        g.strokeStyle = color;
        g.lineWidth = isChosen ? 2.5 : 1.5;
        g.setLineDash(readers(i) && !data.nodes[net.from.node].is_nobody ? [] : [3, 5]);
        g.stroke(line.shape);
        g.setLineDash([]);
        const [x, y] = line.points.at(-1);
        g.fillStyle = color;
        g.beginPath();
        if (net.to.length) { g.moveTo(x, y); g.lineTo(x - 8, y - 4); g.lineTo(x - 8, y + 4); }
        else g.arc(x, y, 3, 0, 7);
        g.fill();
      });
      g.strokeStyle = colors.lit;
      // It glows on for a moment, so that also one value alone is noticed.
      const glow = isCurrent ? Math.max(0, 1 - (now - lastAt) / (travel * 2)) : 0;
      if (glow > 0) {
        g.globalAlpha = 0.35 * glow * (isRelated ? 1 : 0.4);
        g.lineWidth = 2.5;
        net.lines.forEach((line, i) => readers(i) && g.stroke(line.shape));
      }
      g.globalAlpha = isRelated ? 1 : 0.4;
      g.lineWidth = 3.5;
      if (isFlowing && isCurrent) {
        g.setLineDash([12, 14]);
        g.lineDashOffset = -(((now / travel) * net.length) % 26);
        net.lines.forEach((line, i) => readers(i) && g.stroke(line.shape));
        g.setLineDash([]);
      } else if (!isFlowing) {
        const long = Math.min(26, net.length / 3);
        for (let n = first; n < last; n++) {
          const at = topic.at[n];
          if (at < START || (topic.nets.length > 1 && netAt(topic, at) !== net)) continue;
          // As far on all branches: they start out as one line.
          const head = ((now - at) / travel) * (net.length + long);
          net.lines.forEach((line, i) => {
            if (!net.to.length || isIn(net.to[i].spans, at)) stretch(g, line, head - long, head);
          });
        }
      }
      if (isCurrent) wrote.set(net.from.node, Math.max(wrote.get(net.from.node) ?? -Infinity, lastAt));
      labels.push([topic, net, isChosen, isRelated, isFlowing && isCurrent]);
    }
  }

  g.font = "11px ui-monospace, 'SF Mono', Menlo, Consolas, monospace";
  for (const [topic, net, isChosen, isRelated, isFlowing] of labels) {
    const [x, y] = net.route.label;
    g.globalAlpha = 1;
    net.width = g.measureText(topic.label).width;
    g.fillStyle = colors.ground;
    g.fillRect(x - 4, y - 8, net.width + 8, 16);
    g.globalAlpha = isRelated ? 1 : 0.35;
    g.fillStyle = isChosen ? colors.chosen : isFlowing ? colors.lit : colors.ink;
    g.fillText(topic.label, x, y + 0.5);
  }

  g.textAlign = "center";
  data.nodes.forEach((node, index) => {
    const { x, y, w, h } = node.rect, runs = isIn(node.lives, now);
    const isChosen = shown?.node === index;
    const flash = Math.max(0, 1 - (now - (wrote.get(index) ?? -Infinity)) / (travel / 2));
    g.globalAlpha = runs && !node.is_nobody ? 1 : 0.5;
    g.beginPath();
    g.roundRect(x, y, w, h, 4);
    g.fillStyle = colors.surface;
    g.fill();
    g.setLineDash(runs && !node.is_nobody ? [] : [4, 4]);
    g.strokeStyle = isChosen ? colors.chosen : colors.quiet;
    g.lineWidth = isChosen ? 2.5 : 1.25;
    g.stroke();
    g.setLineDash([]);
    if (flash > 0 && !node.is_nobody) {
      g.globalAlpha = flash;
      g.strokeStyle = colors.lit;
      g.lineWidth = 2;
      g.stroke();
      g.globalAlpha = 1;
    }
    g.font = "600 13px ui-monospace, 'SF Mono', Menlo, Consolas, monospace";
    g.fillStyle = colors.ink;
    g.fillText(node.name, x + w / 2, y + h / 2 + 0.5, w - 12);
  });
  g.textAlign = "start";
  g.globalAlpha = 1;
}

/** What is at a point of the diagram's canvas. */
function find(px, py) {
  const x = px / view.scale - view.x, y = py / view.scale - view.y;
  const node = data.nodes.findIndex(({ rect: r }) => x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h);
  if (node >= 0) return { node };
  const reach = 7 / view.scale;
  let best = null, least = reach * reach;
  for (const topic of data.topics) for (const net of topic.nets) {
    const [left, middle] = net.route.label;
    if (x >= left - 4 && x <= left + (net.width ?? 0) + 4 && Math.abs(y - middle) <= 9) return { topic };
    for (const line of net.lines) for (const [ax, ay] of line.points) {
      const distance = (ax - x) ** 2 + (ay - y) ** 2;
      if (distance < least) { least = distance; best = { topic }; }
    }
  }
  return best;
}

let drag = null;
diagram.addEventListener("pointerdown", (event) => {
  if (event.button > 1) return;
  diagram.setPointerCapture(event.pointerId);
  drag = { x: event.offsetX, y: event.offsetY, moved: false };
});
diagram.addEventListener("pointermove", (event) => {
  const { offsetX: x, offsetY: y } = event;
  if (!drag) {
    diagram.classList.toggle("over", find(x, y) !== null);
    return;
  }
  if (!drag.moved && Math.hypot(x - drag.x, y - drag.y) < 4) return;
  drag.moved = hasMoved = true;
  diagram.classList.add("dragged");
  view.x += (x - drag.x) / view.scale;
  view.y += (y - drag.y) / view.scale;
  drag.x = x; drag.y = y;
  dirty = true;
});
diagram.addEventListener("pointerup", (event) => {
  if (drag && !drag.moved) show(find(event.offsetX, event.offsetY));
  endDrag();
});
diagram.addEventListener("pointercancel", endDrag);
function endDrag() { drag = null; diagram.classList.remove("dragged"); }
diagram.addEventListener("wheel", (event) => {
  event.preventDefault();
  const step = event.deltaY * (event.deltaMode === 1 ? 20 : 1);
  const scale = Math.min(4, Math.max(0.1, view.scale * Math.exp(-step * 0.0015)));
  // What is under the pointer stays there.
  view.x += event.offsetX / scale - event.offsetX / view.scale;
  view.y += event.offsetY / scale - event.offsetY / view.scale;
  view.scale = scale;
  hasMoved = dirty = true;
}, { passive: false });

// ---- The timeline ----

/** How much was written in each part of the recording, once per width and topic. */
let density = { key: null };
function densityOf(width, topic) {
  const key = width + "/" + (topic?.name ?? "");
  if (density.key !== key) {
    const counts = new Float64Array(Math.max(1, Math.floor(width / 2)));
    for (const each of topic ? [topic] : data.topics) for (const at of each.at) {
      if (at >= START) counts[Math.min(counts.length - 1, Math.floor(((at - START) / (END - START || 1)) * counts.length))]++;
    }
    density = { key, counts, most: counts.reduce((a, b) => Math.max(a, b), 1) };
  }
  return density;
}

function drawTimeline() {
  const [g, w, h] = prepare(timeline);
  const { counts, most } = densityOf(w, shown?.topic), reached = ((now - START) / (END - START || 1)) * w;
  g.fillStyle = colors.edge;
  g.fillRect(0, h - 6, w, 2);
  counts.forEach((count, i) => {
    if (!count) return;
    const x = (i / counts.length) * w, high = 2 + (count / most) * (h - 14);
    g.fillStyle = x <= reached ? (shown?.topic ? colors.chosen : colors.quiet) : colors.line;
    g.fillRect(x, h - 8 - high, Math.max(1, w / counts.length - 1), high);
  });
  g.fillStyle = colors.lit;
  g.fillRect(Math.min(w - 2, Math.max(0, reached - 1)), 0, 2, h);
  timeline.setAttribute("aria-valuemin", START / 1e6);
  timeline.setAttribute("aria-valuemax", END / 1e6);
  timeline.setAttribute("aria-valuenow", now / 1e6);
  timeline.setAttribute("aria-valuetext", seconds(now));
}

function go(time) { now = Math.min(END, Math.max(START, time)); dirty = true; }
let scrubs = false;
const scrub = (event) => go(START + (event.offsetX / timeline.clientWidth) * (END - START));
timeline.addEventListener("pointerdown", (event) => {
  timeline.setPointerCapture(event.pointerId);
  scrubs = true;
  scrub(event);
});
timeline.addEventListener("pointermove", (event) => scrubs && scrub(event));
for (const end of ["pointerup", "pointercancel"]) timeline.addEventListener(end, () => (scrubs = false));

// ---- Playing ----

function play(on) {
  if (on && now >= END) now = START;
  playing = on;
  $("play").textContent = on ? "Pause" : "Play";
  dirty = true;
}
$("play").addEventListener("click", () => play(!playing));

function setSpeed(exponent) {
  $("speed").value = exponent;
  speed = 10 ** Number($("speed").value);
  const text = speed >= 1 ? speed.toFixed(1) : speed >= 0.1 ? speed.toFixed(2) : speed.toFixed(3);
  $("speed-value").textContent = Number(text) + "×";
  $("speed").setAttribute("aria-valuetext", Number(text) + " times");
  dirty = true;
}
$("speed").addEventListener("input", () => setSpeed(Number($("speed").value)));
$("speed-value").addEventListener("click", () => setSpeed(0));

document.addEventListener("keydown", (event) => {
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  const isControl = event.target.closest?.("button, summary, input");
  if (event.key === " " && !isControl) { play(!playing); event.preventDefault(); }
  else if (event.key === "Escape") show(null);
  else if (!event.target.closest?.("input")) {
    // As much as a tenth of a second of watching.
    const step = (event.shiftKey ? 1e6 : 1e5) * speed;
    if (event.key === "ArrowLeft") go(now - step);
    else if (event.key === "ArrowRight") go(now + step);
    else if (event.key === "Home") go(START);
    else if (event.key === "End") go(END);
  }
});

// ---- The panel ----

const panel = $("panel");
function element(tag, className, ...content) {
  const made = document.createElement(tag);
  if (className) made.className = className;
  made.append(...content);
  return made;
}
function button(text, onClick, className = "") {
  const made = element("button", className, text);
  made.type = "button";
  made.addEventListener("click", onClick);
  return made;
}
const topicLink = (topic) => button(topic.name, () => show({ topic }), "link");
const nodeLink = (node) => data.nodes[node].is_nobody
  ? element("span", "quiet", "nobody") : button(data.nodes[node].name, () => show({ node }), "link");

function show(what) {
  shown = what;
  const wasHidden = panel.hidden;
  panel.hidden = !what;
  $("list").setAttribute("aria-expanded", String(Boolean(what?.list)));
  panel.replaceChildren();
  refresh = () => {};
  if (what?.topic) showTopic(what.topic);
  else if (what?.node !== undefined) showNode(what.node);
  else if (what) showList();
  if (wasHidden !== panel.hidden && !hasMoved) showAll();
  dirty = true;
}
/** Brings the panel up to date with the time. */
let refresh = () => {};

function heading(text) {
  return element("div", "top", element("h2", "", text), button("Close", () => show(null)));
}

function showList() {
  panel.append(heading("Topics"));
  const rates = data.topics.map((topic) => {
    const rate = element("span", "number");
    panel.append(element("div", "row", topicLink(topic), rate));
    return [topic, rate];
  });
  refresh = () => rates.forEach(([topic, rate]) => {
    const text = topic.at.length ? hertz(rateAt(topic, now)) : "never written";
    if (rate.textContent !== text) rate.textContent = text;
  });
}

function showNode(index) {
  const node = data.nodes[index], state = element("p", "quiet");
  panel.append(heading(node.name), state);
  const list = (title, topics) => {
    if (!topics.length) return;
    panel.append(element("h3", "", title), ...topics.map((topic) => element("div", "row", topicLink(topic), "")));
  };
  list("Writes", data.topics.filter((topic) => topic.nets.some((net) => net.from.node === index)));
  list("Reads", data.topics.filter((topic) => topic.nets.some((net) => net.to.some((link) => link.node === index))));
  refresh = () => {
    const life = node.lives.findLast(([from]) => from <= now);
    state.textContent = node.is_nobody ? "No executor claimed what starts here"
      : !life ? "Not started yet"
      : life[1] !== null && life[1] < now ? `Stopped at ${seconds(life[1])}`
      : life[0] > 0 ? `Running since ${seconds(life[0])}` : "Running since the start";
  };
}

function showTopic(topic) {
  const people = element("p", ""), state = element("p", "number"), more = element("p", "quiet number");
  const before = button("Previous write", () => jump(-1)), after = button("Next write", () => jump(1));
  const tree = element("div", "tree");
  const nobody = () => element("span", "quiet", data.has_graph ? "nobody" : "unknown");
  const names = (nodes) => nodes.length ? nodes.flatMap((node, i) => i ? [", ", nodeLink(node)] : [nodeLink(node)]) : [nobody()];
  people.append("From ", ...names([...new Set(topic.nets.map((net) => net.from.node))]),
    " to ", ...names([...new Set(topic.nets.flatMap((net) => net.to.map((link) => link.node)))]));
  const kind = { true: "Stream", false: "Latest value" }[topic.is_stream];
  panel.append(heading(topic.name), ...(kind ? [element("p", "quiet", kind)] : []), people, state, more);
  if (topic.at.length) panel.append(element("div", "steps", before, after));
  panel.append(element("h3", "", data.has_values ? "Value" : "Structure"), tree);
  if (!topic.structure) tree.append(element("span", "quiet", "Not in this recording"));
  else if (!data.has_values || !topic.at.length) {
    tree.append(branch("", topic.structure, undefined, undefined, true));
  }
  if (!data.has_values && topic.structure && topic.at.length) {
    panel.append(element("p", "quiet", "To see the values, make this page with --topic-values"));
  }

  function jump(by) {
    play(false);
    const count = countAt(topic, now);
    // Several may have been written in the same microsecond.
    const target = by > 0 ? topic.at[count] : topic.at.findLast((at) => at < topic.at[count - 1]);
    if (target !== undefined) go(target);
  }
  let drawn = null;
  refresh = () => {
    const count = countAt(topic, now), last = count - 1;
    after.disabled = count >= topic.at.length || topic.at[count] > END;
    before.disabled = count === 0 || topic.at[0] >= topic.at[last] || topic.at[last] <= START;
    state.textContent = !topic.at.length ? "Never written"
      : count === 0 ? "Not written yet"
      : `Written at ${seconds(topic.at[last])}, ${duration(now - topic.at[last])} ago`;
    const missed = topic.missed[last] ?? 0;
    more.textContent = count === 0 ? "" : [
      `${count.toLocaleString("en")} of ${topic.at.length.toLocaleString("en")}`, bytes(sizeOf(topic, last)), hertz(rateAt(topic, now)),
      ...(missed ? [`${missed} missed before it`] : []),
    ].join(" · ");
    if (!data.has_values || !topic.structure || !topic.at.length || drawn === last) return;
    drawn = last;
    // Whatever was opened or closed stays so.
    const toggled = new Map([...tree.querySelectorAll("details")].map((it) => [it.dataset.path, it.open]));
    const value = count ? topic.values[last] : undefined;
    tree.replaceChildren(value?.error !== undefined
      ? element("span", "quiet", `Can't be shown: ${value.error}`)
      : branch("", topic.structure, value, count > 1 ? topic.values[last - 1] : value, count === 0));
    for (const it of tree.querySelectorAll("details")) it.open = toggled.get(it.dataset.path) ?? it.open;
  };
}

/** A structure's own kind, and what is in it. */
function open(structure) {
  if (typeof structure === "string") return [structure, null];
  return Object.entries(structure)[0];
}
const PLAIN = { string: "String", unit: "()", unknown: "never seen", mixed: "varies", bytes: "bytes" };
function typeName(structure) {
  const [kind, content] = open(structure);
  switch (kind) {
    case "option": return `Option<${typeName(content)}>`;
    case "list": return `[${typeName(content)}]`;
    case "map": return `{${typeName(content[0])}: ${typeName(content[1])}}`;
    case "tuple": {
      const all = content.map(typeName);
      return all.length > 1 && all.every((name) => name === all[0]) ? `[${all[0]}; ${all.length}]` : `(${all.join(", ")})`;
    }
    case "struct": case "tuple_struct": case "enum": return content.name;
    default: return PLAIN[kind] ?? kind;
  }
}

/** One line of the tree, and what is below it. Without a value, only the types. */
function branch(name, structure, value, before, onlyTypes, path = "") {
  const [kind, content] = open(structure);
  // A variant with fields is called as what it holds.
  const type = element("i", "", typeName(structure) === name ? "" : typeName(structure));
  const label = name === "" ? [] : [name + " "];
  path += "/" + name;
  const inner = (name, structure, value, before) => branch(name, structure, value, before, onlyTypes, path);
  const fold = (text, children) => {
    if (!children.length) return leaf(text);
    const made = element("details", "", element("summary", "", ...label, ...(text ? [text, " "] : []), type), ...children);
    made.dataset.path = path;
    made.open = path.split("/").length < 5;
    return made;
  };
  const leaf = (text) => {
    const shown = element("span", "", text);
    if (!onlyTypes && JSON.stringify(value) !== JSON.stringify(before)) shown.className = "changed";
    return element("div", "leaf", ...label, ...(onlyTypes ? [] : [shown, " "]), type);
  };
  // What is long was cut: {length, first}.
  const isCut = value !== null && typeof value === "object" && !Array.isArray(value);
  const items = isCut ? value.first : value, old = before?.first ?? before;
  const length = isCut ? value.length : value?.length;
  const rest = () => isCut ? [element("div", "leaf", element("i", "", `and ${(length - items.length).toLocaleString("en")} more`))] : [];

  switch (kind) {
    case "struct":
      return fold("", content.fields.map((field, i) => inner(field.name, field.structure, items?.[i], old?.[i])));
    case "tuple_struct": case "tuple": {
      const fields = kind === "tuple" ? content : content.fields;
      if (onlyTypes && kind === "tuple") {
        // Of an array, once is enough.
        const isSame = new Set(fields.map((field) => JSON.stringify(field))).size === 1;
        if (fields.every((field) => typeof field === "string")) return leaf("");
        if (isSame) return fold("", [inner("each", fields[0])]);
      }
      return fold("", [...fields.slice(0, onlyTypes ? undefined : items.length).map((field, i) => inner(String(i), field, items?.[i], old?.[i])), ...rest()]);
    }
    case "option":
      if (onlyTypes) return typeof content === "string" ? leaf("") : fold("", [inner("Some", content)]);
      if (value === null) return leaf("None");
      return branch(name, content, value[0], before?.[0], false, path);
    case "list":
      if (onlyTypes) return typeof content === "string" ? leaf("") : fold("", [inner("each", content)]);
      return fold(plural(length, "item"), [...items.map((item, i) => inner(String(i), content, item, old?.[i])), ...rest()]);
    case "map":
      if (onlyTypes) return fold("", [inner("key", content[0]), inner("value", content[1])]);
      return fold(plural(length, "entry").replace("entrys", "entries"), [
        ...items.map((item, i) => inner(plainKey(content[0], item[0]), content[1], item[1], old?.[i]?.[1])), ...rest()]);
    case "enum": {
      if (onlyTypes) return fold("", Object.values(content.variants).map((variant) => inner(variant.name, variant.structure)));
      const variant = content.variants[value[0]];
      if (variant.structure === "unit") return leaf(variant.name);
      const old = before?.[0] === value[0] ? before[1] : undefined;
      if (variant.structure.struct) {
        return fold(variant.name, variant.structure.struct.fields.map((field, i) => inner(field.name, field.structure, value[1][i], old?.[i])));
      }
      return fold(variant.name, [inner(variant.name, variant.structure, value[1], old)]);
    }
    default:
      if (isCut) return leaf(kind === "bytes" ? `${items.join(" ")}… (${bytes(length)})` : `${JSON.stringify(items)} (${plural(length, "character")})`);
      if (kind === "bytes") return leaf((value ?? []).join(" "));
      return leaf(kind === "string" || kind === "char" ? JSON.stringify(value) : kind === "unit" ? "()" : String(value));
  }
}

/** A map's key, in short. */
function plainKey(structure, key) {
  const [kind, content] = open(structure);
  if (kind === "enum") return content.variants[key[0]].name;
  return typeof key === "string" ? key : JSON.stringify(key);
}

// ---- Going ----

function readColors() {
  const style = getComputedStyle(document.documentElement);
  for (const name of ["ground", "surface", "ink", "quiet", "edge", "line", "lit", "chosen"]) {
    colors[name] = style.getPropertyValue("--" + name).trim();
  }
  dirty = true;
}
matchMedia("(prefers-color-scheme: dark)").addEventListener("change", readColors);
new ResizeObserver(() => { if (!hasMoved) showAll(); dirty = true; }).observe(diagram);
new ResizeObserver(() => (dirty = true)).observe(timeline);
$("fit").addEventListener("click", () => { hasMoved = false; showAll(); });
$("list").addEventListener("click", () => show(shown?.list ? null : { list: true }));

let previous = null;
function frame(time) {
  if (playing && previous !== null) {
    // Not all at once what passed while the page was hidden.
    if (!scrubs) go(now + Math.min(100, time - previous) * 1000 * speed);
    if (now >= END) play(false);
  }
  previous = time;
  if (dirty) {
    dirty = false;
    $("clock").textContent = `${seconds(now)} / ${seconds(END, 3)}`;
    refresh();
    drawDiagram();
    drawTimeline();
  }
  requestAnimationFrame(frame);
}

document.title = data.title;
$("title").textContent = data.title;
$("summary").textContent = [
  new Date(data.started_unix_ms).toLocaleString("en-GB", { dateStyle: "medium", timeStyle: "short" }),
  plural(data.nodes.filter((node) => !node.is_nobody).length, "executor"),
  plural(data.topics.length, "topic"),
  plural(data.topics.reduce((sum, topic) => sum + topic.at.length, 0), "write"),
].join(" · ");
if (!data.has_graph) {
  $("notice").hidden = false;
  $("notice").textContent = "This recording was made before AuRoRus noted who reads which topic: only the writers are known.";
}
readColors();
setSpeed(0);
showAll();
requestAnimationFrame(frame);
