//! Shared test-support validators for **Point at...** and semantic UI inventory providers.

use crate::source_location::in_shared_crate;
use crate::widget::{
    build_id, shared_build_id, SceneRect, WidgetInspectionPayload as Payload,
    WidgetSourcePurpose::Action, MAX_INVENTORY_NODES, MAX_LABEL_CHARS, MAX_NODES,
    MAX_SOURCES_PER_NODE, SCENE_UNITS_PER_PIXEL,
};
use seeddesk_app_ui::inventory::{Inventory, Node};
use serde_json::{to_string, to_value, Value};
use std::collections::BTreeSet;

/// `(point, "role/chain[!]", label_spec, interactive)`: `/` splits roles (empty skips; trailing `!`
/// requires `Action`); label `""` any, `"pre*"` prefix, `"*mid*"` contains, else exact.
pub type Probe<'a> = ((f64, f64), &'a str, &'a str, bool);

fn label_ok(got: &str, want: &str) -> bool {
    match want.as_bytes() {
        [] => true,
        [b'*', .., b'*'] => got.contains(&want[1..want.len() - 1]),
        [.., b'*'] => got.starts_with(&want[..want.len() - 1]),
        _ => got == want,
    }
}
#[must_use]
pub fn roles(a: &Payload) -> Vec<&'static str> {
    a.nodes.iter().map(|n| n.role).collect()
}
#[must_use]
pub fn labels(a: &Payload) -> Vec<&str> {
    a.nodes.iter().map(|n| n.label.as_str()).collect()
}

#[track_caller]
pub fn assert_valid_source(file: &str, build: &str, line: u32, col: u32, own: &str) {
    let shared = in_shared_crate(file);
    let want = if shared { shared_build_id() } else { own };
    assert!(build == want && line > 0 && col > 0, "{file}:{line}:{col}");
    let b_ok = |b: u8| b.is_ascii_alphanumeric() || b"/_-.".contains(&b);
    let segs = !file.split('/').any(|p| matches!(p, "" | "." | ".."));
    let ok = shared || (!file.ends_with("/src/inspect.rs") && file != "src/inspect.rs");
    assert!(file.bytes().all(b_ok) && segs && ok, "bad source {file}");
}

#[track_caller]
pub fn assert_payload(a: &Payload, pt: (f64, f64)) {
    assert!(a.build_id == build_id() && !a.nodes.is_empty() && a.nodes.len() <= MAX_NODES);
    for n in &a.nodes {
        assert!(!n.label.is_empty() && n.label.chars().count() <= MAX_LABEL_CHARS);
        assert!(!n.label.chars().any(char::is_control) && !n.role.is_empty() && n.role.len() <= 48);
        let r_ok = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
        assert!(n.role.bytes().all(r_ok) && !n.sources.is_empty());
        assert!(n.sources.len() <= MAX_SOURCES_PER_NODE && n.region.contains(pt.0, pt.1));
        assert!(n.region.spans.iter().all(|s| s.coverage > 0));
        for s in &n.sources {
            assert_valid_source(s.file, s.build_id(), s.line, s.column, a.build_id);
        }
    }
}
#[track_caller]
pub fn assert_nested(a: &Payload) {
    for p in a.nodes.windows(2) {
        let o = p[0].region.spans[0].rectangle;
        let i = p[1].region.spans[0].rectangle;
        assert!(i.x >= o.x && i.y >= o.y && i.x + i.width <= o.x + o.width);
        assert!(i.y + i.height <= o.y + o.height, "{} escapes", p[1].label);
    }
}
#[track_caller]
pub fn assert_app_sources(a: &Payload, prefix: &str, shared: bool) {
    for s in a.nodes.iter().flat_map(|n| &n.sources) {
        assert_valid_source(s.file, s.build_id(), s.line, s.column, a.build_id);
        let ok = s.file.starts_with(prefix) && s.file.ends_with(".rs");
        assert!(ok || (shared && in_shared_crate(s.file)), "{}", s.file);
    }
}

#[track_caller]
pub fn check_probes(
    scale: i32,
    probes: &[Probe<'_>],
    mut inspect: impl FnMut(f64, f64) -> Option<Payload>,
) -> Vec<Payload> {
    let sc = f64::from(scale.max(1));
    let mut out = Vec::with_capacity(probes.len());
    for &(pt, spec, want, inter) in probes {
        let ans = inspect(pt.0, pt.1).unwrap_or_else(|| panic!("no answer at {pt:?}"));
        assert_payload(&ans, (pt.0 / sc, pt.1 / sc));
        let (spec, act) = spec.strip_suffix('!').map_or((spec, false), |r| (r, true));
        if !spec.is_empty() {
            assert_eq!(roles(&ans), spec.split('/').collect::<Vec<_>>(), "{pt:?}");
        }
        let last = ans.nodes.last().expect("a node");
        assert!(label_ok(&last.label, want) && last.interactive == inter);
        assert!(!act || last.sources.iter().any(|s| s.purpose == Action));
        out.push(ans);
    }
    out
}

#[track_caller]
pub fn assert_oob(w: i32, h: i32, mut f: impl FnMut(f64, f64) -> Option<Payload>) {
    let (wf, hf) = (f64::from(w), f64::from(h));
    let xs = [-1., wf, wf + 1., f64::NAN];
    let ys = [-1., hf, hf + 1., f64::INFINITY, 1e6];
    assert!(xs.iter().all(|&x| f(x, 10.).is_none()));
    assert!(ys.iter().all(|&y| f(10., y).is_none()));
}
#[track_caller]
pub fn assert_wire_schema(a: &Payload, idx: usize, r: SceneRect, max: usize) -> Value {
    assert!(SCENE_UNITS_PER_PIXEL == 1024 && to_string(a).unwrap().len() < max);
    let enc = to_value(a).unwrap();
    let (n, j) = (&a.nodes[idx], &enc["nodes"][idx]);
    assert!(enc["build_id"] == a.build_id && j["role"] == n.role && j["label"] == n.label);
    assert!(j["interactive"] == n.interactive && j["sources"][0]["package"].is_null());
    let sp = &j["region"]["spans"][0];
    assert!(sp["coverage"] == 255 && sp["rectangle"] == to_value(r).unwrap());
    enc
}
#[track_caller]
pub fn assert_grid(
    size: (i32, i32),
    step: (usize, usize),
    max: usize,
    all: bool,
    mut f: impl FnMut(f64, f64) -> Option<Payload>,
) {
    let mut hit = false;
    for y in (0..size.1).step_by(step.1) {
        for x in (0..size.0).step_by(step.0) {
            match f(f64::from(x), f64::from(y)) {
                Some(ans) => {
                    assert_payload(&ans, (f64::from(x), f64::from(y)));
                    hit = true;
                    assert!(max == 0 || to_string(&ans).unwrap().len() < max);
                }
                None => assert!(!all, "no answer at ({x}, {y})"),
            }
        }
    }
    assert!(max == 0 || hit, "no grid answers");
}

#[track_caller]
pub fn assert_inventory(inv: &Inventory, mut f: impl FnMut(f64, f64) -> Option<Payload>) {
    assert!(!inv.nodes.is_empty() && inv.nodes.len() <= MAX_INVENTORY_NODES);
    assert_eq!(inv.nodes_complete, inv.nodes_total == Some(inv.nodes.len()));
    let mut ids = BTreeSet::new();
    for (i, n) in inv.nodes.iter().enumerate() {
        assert!(n.parent.is_none_or(|p| p < i) && !n.label.is_empty() && !n.sources.is_empty());
        assert!(n.control_id.as_deref().is_none_or(|id| ids.insert(id)));
        for s in &n.sources {
            assert_valid_source(&s.file, &s.build_id, s.line, s.column, &inv.build_id);
        }
        if n.interaction.supports_press {
            assert!(n.interaction.enabled && n.interaction.interactive);
            let (x, y) = node_center(n);
            let (src, reg) = (to_value(&n.sources).unwrap(), to_value(&n.region).unwrap());
            let ans = f(x, y).expect("press point");
            let ok = ans.nodes.iter().any(|c| {
                let same = c.interactive && c.label == n.label && c.role == n.role;
                same && to_value(&c.sources).unwrap() == src && to_value(&c.region).unwrap() == reg
            });
            assert!(ok, "{} not reconfirmed", n.label);
        }
    }
}
#[track_caller]
pub fn assert_truncation(full: &Inventory, cut: &Inventory, n: usize) {
    assert!(cut.nodes.len() == n && !cut.nodes_complete && cut.nodes_total == full.nodes_total);
    assert!(cut.nodes_total.is_some_and(|t| t > n));
    assert!((0..n).all(|i| cut.nodes[i].parent.is_none_or(|p| p < i)));
}
#[must_use]
pub fn node_center(n: &Node) -> (f64, f64) {
    let r = &n.region.spans[0].rectangle;
    let c = |a, b| (f64::from(a) + f64::from(b) / 2.0) / f64::from(SCENE_UNITS_PER_PIXEL);
    (c(r.x, r.width), c(r.y, r.height))
}
#[must_use]
pub fn find_opt<'a>(inv: &'a Inventory, r: &str, l: &str) -> Option<&'a Node> {
    inv.nodes
        .iter()
        .find(|n| (r.is_empty() || n.role == r) && label_ok(&n.label, l))
}
#[track_caller]
#[must_use]
pub fn find<'a>(inv: &'a Inventory, r: &str, l: &str) -> &'a Node {
    find_opt(inv, r, l).unwrap_or_else(|| panic!("no ({r:?}, {l:?})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{geom::Rect, widget::Hierarchy};
    use seeddesk_app_ui::inventory::collect;

    #[test]
    fn validators_accept_valid_payload_and_inventory() {
        let (src, win) = (crate::widget_source!(Action), Rect::new(0, 0, 100, 100));
        let btn = Rect::new(10, 20, 40, 20);
        let f = |x: f64, y: f64| {
            win.holds(x, y).then(|| {
                let mut h = Hierarchy::new();
                h.push_rect("Win", "window", false, win, &[src]);
                if btn.holds(x, y) {
                    h.push_rect("Go", "button", true, btn, &[src]);
                }
                h.finish(x, y).unwrap()
            })
        };
        let a = check_probes(1, &[(btn.middle(), "window/button!", "Go", true)], f);
        assert_nested(&a[0]);
        assert_wire_schema(&a[0], 1, SceneRect::from_logical(btn), 4096);
        assert_oob(100, 100, f);
        let inv = collect(build_id(), 16, [btn.middle()], f, &[], |n| n.interaction());
        assert_inventory(&inv, f);
        assert_eq!(find(&inv, "button", "Go*").label, "Go");
    }
}
