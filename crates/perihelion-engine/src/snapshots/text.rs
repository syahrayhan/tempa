//! What an app tells screen readers about one window: T3 Code's limits and
//! shape (MIT, `apps/desktop/src/snapShot/snapShot.ts`). The tree comes from
//! an [`Element`], so tests use a made-up one.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::Bounds;

pub const TEXT_MAX_CHARS: usize = 32_000;
const MAX_NODES: usize = 10_000;
const MAX_SERIALIZED: usize = 32_000;
const MAX_DEPTH: usize = 512;
/// Deepest node kept in a tree: it is saved as JSON, two levels a node, and
/// reading JSON stops at 128. What lies below stays in the flat text.
const MAX_TREE_DEPTH: usize = 48;
/// How long a walk may go on before it gives what it has. Far enough below
/// [`READ_TIMEOUT`] for the calls under way to end.
pub const WALK_TIME: Duration = Duration::from_millis(2000);
/// How long a picture waits for its text.
pub const READ_TIMEOUT: Duration = Duration::from_secs(3);

static READING: AtomicBool = AtomicBool::new(false);

/// Runs `read` on a thread of its own and waits `time` for it, so an app that
/// hangs holds only that thread. While it does, later reads give nothing.
pub fn read_apart<T: Send + 'static>(
    time: Duration,
    read: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    read_apart_as(&READING, time, read)
}

fn read_apart_as<T: Send + 'static>(
    busy: &'static AtomicBool,
    time: Duration,
    read: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    if busy.swap(true, Ordering::SeqCst) {
        return None;
    }
    let (done, wait) = mpsc::sync_channel(1);
    let started = std::thread::Builder::new()
        .name("snapshot-text".into())
        .spawn(move || {
            let found = read();
            busy.store(false, Ordering::SeqCst);
            let _ = done.send(found);
        });
    if started.is_err() {
        busy.store(false, Ordering::SeqCst);
        return None;
    }
    wait.recv_timeout(time).ok().flatten()
}

/// One element of an app's accessibility tree.
pub trait Element: Sized {
    fn role(&self) -> String;
    /// A password field: its value and what is inside are never read.
    fn secret(&self) -> bool;
    fn name(&self) -> Option<String>;
    fn value(&self) -> Option<String>;
    fn description(&self) -> Option<String>;
    /// On the screen, in points.
    fn bounds(&self) -> Option<Bounds>;
    fn state(&self) -> ElementState;
    fn actions(&self) -> Vec<String>;
    fn children(&self) -> Vec<Self>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
}

/// A place in the captured picture, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub bounds: Option<PixelRect>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub state: ElementState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
}

fn is_default(state: &ElementState) -> bool {
    *state == ElementState::default()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "kebab-case")]
pub enum Accessibility {
    FlatText {
        text: String,
        truncated: bool,
    },
    ElementTree {
        image_size: (u32, u32),
        truncated: bool,
        root: Node,
    },
}

/// `text` without NULs, trimmed, cut at `max` characters; None when nothing
/// is left.
fn bounded(text: Option<String>, max: usize, cut: &mut bool) -> Option<String> {
    let text = text?.replace('\0', "");
    let text = text.trim();
    let end = text.char_indices().nth(max).map(|(at, _)| at);
    *cut |= end.is_some();
    let text = end.map_or(text, |end| text[..end].trim_end());
    (!text.is_empty()).then(|| text.to_owned())
}

fn pixels(bounds: Option<Bounds>, source: Bounds, image: (u32, u32)) -> Option<PixelRect> {
    let b = bounds?;
    let finite = [b.x, b.y, b.width, b.height].iter().all(|v| v.is_finite());
    if !finite || source.width <= 0. || source.height <= 0. {
        return None;
    }
    let (sx, sy) = (
        f64::from(image.0) / source.width,
        f64::from(image.1) / source.height,
    );
    let left = ((b.x - source.x) * sx).round().max(0.);
    let top = ((b.y - source.y) * sy).round().max(0.);
    let right = ((b.x + b.width - source.x) * sx)
        .round()
        .min(f64::from(image.0));
    let bottom = ((b.y + b.height - source.y) * sy)
        .round()
        .min(f64::from(image.1));
    (right > left && bottom > top).then_some(PixelRect {
        x: left as u32,
        y: top as u32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
}

/// A node while the walk goes, by index, so that clipped frames can be
/// taken back.
struct Flat {
    node: Node,
    children: Vec<usize>,
}

struct Walk {
    nodes: Vec<Flat>,
    truncated: bool,
    until: Instant,
    source: Bounds,
    image: (u32, u32),
    /// Thin frames by the line they lie on: their start, end and node.
    slivers: HashMap<String, Vec<(f64, f64, usize)>>,
    ancestors: HashSet<usize>,
}

impl Walk {
    /// Chromium reports an element clipped away by a scroll container as a
    /// 1 point frame on the container's edge. A lone thin frame may be a real
    /// divider, so only thin frames that overlap on one line are distrusted.
    fn distrust_slivers(&mut self, at: usize, bounds: Option<Bounds>) {
        let Some(b) = bounds.filter(|b| b.width > 0. && b.height > 0.) else {
            return;
        };
        let flat = (b.height <= 1.).then(|| (format!("h{}:{}", b.y, b.height), b.x, b.width));
        let tall = (b.width <= 1.).then(|| (format!("v{}:{}", b.x, b.width), b.y, b.height));
        for (line, start, length) in flat.into_iter().chain(tall) {
            let end = start + length;
            let others = self.slivers.entry(line).or_default();
            for &(from, to, other) in others.iter() {
                if !self.ancestors.contains(&other) && from < end && start < to {
                    self.nodes[other].node.bounds = None;
                    self.nodes[at].node.bounds = None;
                }
            }
            others.push((start, end, at));
        }
    }

    fn visit<E: Element>(&mut self, element: &E, depth: usize) -> Option<usize> {
        let root = depth == 0;
        if !root && (Instant::now() >= self.until || self.nodes.len() >= MAX_NODES) {
            self.truncated = true;
            return None;
        }
        let mut cut = false;
        // Each call may wait on the app, so the time is looked at before each.
        let (until, mut late) = (self.until, false);
        let mut in_time = || {
            // The window itself is always read.
            late |= !root && Instant::now() >= until;
            !late
        };
        // Unknown in time counts as a password field.
        let secret = !in_time() || element.secret();
        let name = bounded(in_time().then(|| element.name()).flatten(), 1000, &mut cut);
        let value = (!secret && in_time())
            .then(|| bounded(element.value(), 8000, &mut cut))
            .flatten()
            .filter(|value| Some(value) != name.as_ref());
        let description = in_time().then(|| element.description()).flatten();
        let description = bounded(description, 2000, &mut cut)
            .filter(|d| Some(d) != name.as_ref() && Some(d) != value.as_ref());
        let mut actions: Vec<String> = Vec::new();
        for action in in_time().then(|| element.actions()).into_iter().flatten() {
            let Some(action) = bounded(Some(action), 100, &mut cut) else {
                continue;
            };
            if !actions.contains(&action) {
                actions.push(action);
            }
        }
        cut |= actions.len() > 32;
        actions.truncate(32);
        let on_screen = in_time().then(|| element.bounds()).flatten();
        let role = in_time().then(|| element.role());
        let state = if in_time() {
            element.state()
        } else {
            ElementState::default()
        };
        let at = self.nodes.len();
        self.nodes.push(Flat {
            node: Node {
                role: bounded(role, 100, &mut cut).unwrap_or_else(|| "unknown".into()),
                name,
                value,
                description,
                bounds: if root {
                    Some(PixelRect {
                        x: 0,
                        y: 0,
                        width: self.image.0,
                        height: self.image.1,
                    })
                } else {
                    pixels(on_screen, self.source, self.image)
                },
                state,
                actions,
                children: Vec::new(),
            },
            children: Vec::new(),
        });
        cut |= late;
        self.truncated |= cut;
        if !root {
            self.distrust_slivers(at, on_screen);
        }
        if secret {
            return Some(at);
        }
        if Instant::now() >= self.until {
            self.truncated = true;
            return Some(at);
        }
        let children = element.children();
        if depth >= MAX_DEPTH && !children.is_empty() {
            self.truncated = true;
            return Some(at);
        }
        self.ancestors.insert(at);
        for child in &children {
            let Some(child) = self.visit(child, depth + 1) else {
                break;
            };
            self.nodes[at].children.push(child);
        }
        self.ancestors.remove(&at);
        Some(at)
    }

    fn tree(&self, at: usize) -> Node {
        let flat = &self.nodes[at];
        Node {
            children: flat.children.iter().map(|&c| self.tree(c)).collect(),
            ..flat.node.clone()
        }
    }
}

/// The names and values of a tree, each once, a line each.
fn words(root: &Node, max: usize) -> String {
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    let (mut text, mut length) = (String::new(), 0);
    while let Some(node) = stack.pop() {
        for value in [&node.name, &node.value].into_iter().flatten() {
            if !seen.insert(value.as_str()) {
                continue;
            }
            let separator = usize::from(length > 0);
            let room = max.saturating_sub(length + separator);
            if room == 0 {
                return text;
            }
            if separator > 0 {
                text.push('\n');
            }
            let part: String = value.chars().take(room).collect();
            let taken = part.chars().count();
            text.push_str(&part);
            length += separator + taken;
            if taken < value.chars().count() {
                return text;
            }
        }
        stack.extend(node.children.iter().rev());
    }
    text
}

fn anonymous_group(node: &Node) -> bool {
    node.role == "group"
        && node.name.is_none()
        && node.value.is_none()
        && node.description.is_none()
        && is_default(&node.state)
        && node.actions.is_empty()
}

/// Groups that say nothing give way to what is in them.
fn compact(mut node: Node, root: bool) -> Vec<Node> {
    node.children = std::mem::take(&mut node.children)
        .into_iter()
        .flat_map(|child| compact(child, false))
        .collect();
    if !root && anonymous_group(&node) && node.children.len() <= 1 {
        return node.children;
    }
    vec![node]
}

/// The first nodes of a tree that fit the node and size limits.
fn limited(
    mut node: Node,
    required: bool,
    depth: usize,
    used: &mut (usize, usize),
    cut: &mut bool,
) -> Option<Node> {
    let children = std::mem::take(&mut node.children);
    let size = serde_json::to_string(&node).map_or(0, |json| json.chars().count()) + 1;
    let full = used.0 >= MAX_NODES || used.1 + size > MAX_SERIALIZED;
    if !required && (full || depth > MAX_TREE_DEPTH) {
        *cut = true;
        return None;
    }
    used.0 += 1;
    used.1 += size;
    for child in children {
        let Some(child) = limited(child, false, depth + 1, used, cut) else {
            break;
        };
        node.children.push(child);
    }
    Some(node)
}

/// What `window` says, its places in a picture of `image` pixels, giving up
/// with what it has after `time`.
pub fn read<E: Element>(window: &E, image: (u32, u32), time: Duration) -> Option<Accessibility> {
    let mut walk = Walk {
        nodes: Vec::new(),
        truncated: false,
        until: Instant::now() + time,
        source: window.bounds().unwrap_or_default(),
        image,
        slivers: HashMap::new(),
        ancestors: HashSet::new(),
    };
    let top = walk.visit(window, 0)?;
    let raw = walk.tree(top);
    let text = words(&raw, TEXT_MAX_CHARS);
    let mut truncated = walk.truncated;
    let root = compact(raw, true).into_iter().next()?;
    let root = limited(root, true, 0, &mut (0, 256), &mut truncated)?;
    let in_tree = words(&root, TEXT_MAX_CHARS);
    if text.is_empty() && in_tree.is_empty() && root.children.is_empty() {
        return None;
    }
    Some(if truncated && !text.is_empty() && text != in_tree {
        Accessibility::FlatText {
            // A walk that stopped early did not collect all of it.
            truncated: walk.truncated || text.chars().count() >= TEXT_MAX_CHARS,
            text,
        }
    } else {
        Accessibility::ElementTree {
            image_size: image,
            truncated,
            root,
        }
    })
}

/// Which of an app's windows was captured: the one with a matching title and
/// place. Chrome appends its name and profile to the title it reports.
pub fn find_window(
    windows: &[(String, Option<Bounds>)],
    title: &str,
    bounds: Bounds,
    bundle_id: Option<&str>,
) -> Option<usize> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let near = |at: &Option<Bounds>| {
        at.is_some_and(|b| {
            (b.x - bounds.x).abs() <= 2.
                && (b.y - bounds.y).abs() <= 2.
                && (b.width - bounds.width).abs() <= 2.
                && (b.height - bounds.height).abs() <= 2.
        })
    };
    let only = |matches: &dyn Fn(&str) -> bool| {
        let mut found = windows
            .iter()
            .enumerate()
            .filter(|(_, (name, at))| matches(name.trim()) && near(at));
        match (found.next(), found.next()) {
            (Some((at, _)), None) => Some(Some(at)),
            (None, _) => None,
            _ => Some(None),
        }
    };
    if let Some(found) = only(&|name| name == title) {
        return found;
    }
    let browser = match bundle_id? {
        id if id == "com.google.Chrome" || id.starts_with("com.google.Chrome.") => "Google Chrome",
        "org.chromium.Chromium" => "Chromium",
        _ => return None,
    };
    let prefix = format!("{title} - {browser}");
    only(&|name| {
        name.strip_prefix(&prefix).is_some_and(|rest| {
            rest.is_empty() || [" - ", " – ", " — "].iter().any(|d| rest.starts_with(d))
        })
    })
    .flatten()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    pub(in crate::snapshots) struct Fake {
        pub(in crate::snapshots) role: &'static str,
        pub(in crate::snapshots) name: Option<String>,
        pub(in crate::snapshots) value: Option<String>,
        pub(in crate::snapshots) secret: bool,
        pub(in crate::snapshots) bounds: Option<Bounds>,
        pub(in crate::snapshots) children: Vec<Fake>,
        pub(in crate::snapshots) value_reads: Rc<Cell<usize>>,
        /// How long its name takes to answer.
        pub(in crate::snapshots) slow: Duration,
    }

    impl Element for Fake {
        fn role(&self) -> String {
            self.role.into()
        }
        fn secret(&self) -> bool {
            self.secret
        }
        fn name(&self) -> Option<String> {
            std::thread::sleep(self.slow);
            self.name.clone()
        }
        fn value(&self) -> Option<String> {
            self.value_reads.set(self.value_reads.get() + 1);
            self.value.clone()
        }
        fn description(&self) -> Option<String> {
            None
        }
        fn bounds(&self) -> Option<Bounds> {
            self.bounds
        }
        fn state(&self) -> ElementState {
            ElementState::default()
        }
        fn actions(&self) -> Vec<String> {
            Vec::new()
        }
        fn children(&self) -> Vec<Self> {
            self.children.clone()
        }
    }

    fn at(x: f64, y: f64, width: f64, height: f64) -> Option<Bounds> {
        Some(Bounds {
            x,
            y,
            width,
            height,
        })
    }

    fn named(role: &'static str, name: &str) -> Fake {
        Fake {
            role,
            name: Some(name.into()),
            ..Fake::default()
        }
    }

    fn tree(read: Option<Accessibility>) -> (Node, bool) {
        match read {
            Some(Accessibility::ElementTree {
                root, truncated, ..
            }) => (root, truncated),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_tree_is_placed_in_the_picture_and_empty_groups_go() {
        let button = Fake {
            bounds: at(110., 120., 50., 20.),
            ..named("button", "Save")
        };
        let group = Fake {
            role: "group",
            children: vec![button],
            ..Fake::default()
        };
        let window = Fake {
            bounds: at(100., 100., 200., 100.),
            children: vec![group],
            ..named("window", "Notes")
        };
        let (root, truncated) = tree(read(&window, (400, 200), WALK_TIME));
        assert!(!truncated);
        assert_eq!(root.children[0].role, "button");
        assert_eq!(
            root.children[0].bounds,
            Some(PixelRect {
                x: 20,
                y: 40,
                width: 100,
                height: 40
            })
        );
    }

    #[test]
    fn a_password_is_never_read() {
        let password = Fake {
            value: Some("hunter2".into()),
            secret: true,
            children: vec![named("static_text", "hunter2")],
            ..named("text_field", "Password")
        };
        let window = Fake {
            children: vec![password.clone()],
            ..named("window", "Sign in")
        };
        let read = read(&window, (10, 10), WALK_TIME);
        assert_eq!(password.value_reads.get(), 0);
        assert!(!serde_json::to_string(&read).unwrap().contains("hunter2"));
    }

    #[test]
    fn the_limits_hold() {
        // Too much for the tree: the flat text stands in, at its own limit.
        let lines = (0..100).map(|n| named("static_text", &format!("{n} {}", "x".repeat(900))));
        let window = Fake {
            children: lines.collect(),
            ..named("window", "Long")
        };
        match read(&window, (10, 10), WALK_TIME) {
            Some(Accessibility::FlatText { text, truncated }) => {
                assert_eq!(text.chars().count(), TEXT_MAX_CHARS);
                assert!(truncated);
            }
            other => panic!("{other:?}"),
        }
        // A name past its limit is cut, and said to be.
        let window = named("window", &"é".repeat(1500));
        let (root, truncated) = tree(read(&window, (10, 10), WALK_TIME));
        assert_eq!(root.name.unwrap().chars().count(), 1000);
        assert!(truncated);
        // Out of time: the window alone.
        let window = Fake {
            children: vec![named("button", "Late")],
            ..named("window", "Slow")
        };
        let (root, truncated) = tree(read(&window, (10, 10), Duration::ZERO));
        assert!(root.children.is_empty() && truncated);
        // A tree that goes on for ever is cut at the depth limit.
        let mut deep = named("button", "Bottom");
        for _ in 0..600 {
            deep = Fake {
                role: "button",
                children: vec![deep],
                ..Fake::default()
            };
        }
        let (_, truncated) = tree(read(&deep, (10, 10), WALK_TIME));
        assert!(truncated);
    }

    #[test]
    fn a_hung_app_holds_neither_the_caller_nor_a_second_read() {
        static BUSY: AtomicBool = AtomicBool::new(false);
        let (release, hold) = mpsc::channel::<()>();
        let start = Instant::now();
        let hung = read_apart_as(&BUSY, Duration::from_millis(50), move || {
            let _ = hold.recv();
            Some(1)
        });
        assert_eq!(hung, None);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(read_apart_as(&BUSY, WALK_TIME, || Some(2)), None);
        drop(release);
        while BUSY.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        assert_eq!(read_apart_as(&BUSY, WALK_TIME, || Some(3)), Some(3));
    }

    #[test]
    fn the_window_is_found_by_title_and_place() {
        let here = at(0., 0., 100., 100.);
        let windows = vec![
            ("Page - Google Chrome - Work".to_owned(), here),
            ("Other".to_owned(), here),
        ];
        let bounds = here.unwrap();
        let chrome = Some("com.google.Chrome");
        assert_eq!(find_window(&windows, "Page", bounds, chrome), Some(0));
        assert_eq!(find_window(&windows, "Page", bounds, None), None);
        assert_eq!(find_window(&windows, "Other", bounds, None), Some(1));
        let far = at(9., 0., 100., 100.).unwrap();
        assert_eq!(find_window(&windows, "Other", far, None), None);
    }

    #[test]
    fn a_slow_app_gives_what_was_read_and_is_asked_no_more() {
        let slow = Fake {
            slow: Duration::from_millis(300),
            value: Some("never asked".into()),
            ..named("text", "slow")
        };
        let asked = slow.value_reads.clone();
        let mut window = named("window", "Window");
        window.children = vec![named("button", "first"), slow, named("button", "after")];
        let read = read(&window, (10, 10), Duration::from_millis(200));
        let json = serde_json::to_string(&read).unwrap();
        assert!(json.contains("first"));
        assert!(!json.contains("after") && !json.contains("never asked"));
        assert!(json.contains(r#""truncated":true"#));
        assert_eq!(asked.get(), 0);
    }

    #[test]
    fn the_deepest_tree_reads_back_from_json() {
        let mut window = named("button", "bottom");
        for level in 0..MAX_DEPTH - 2 {
            let mut parent = named("button", &format!("level {level}"));
            parent.children = vec![window];
            window = parent;
        }
        let read = read(&window, (10, 10), WALK_TIME).unwrap();
        let json = serde_json::to_string(&read).unwrap();
        assert_eq!(serde_json::from_str::<Accessibility>(&json).unwrap(), read);
        // What lies below the tree's bound is still told, as text.
        assert!(matches!(read, Accessibility::FlatText { text, .. } if text.contains("bottom")));
    }
}
