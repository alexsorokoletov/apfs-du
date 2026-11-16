//! Queries on a scan: top, tree, explain, diff. All output is JSON text.
use crate::sys;
use crate::tree::*;
use std::collections::{BinaryHeap, HashMap};

#[derive(Clone, Copy, PartialEq)]
pub enum Metric { Reclaim, Alloc, Logical }

impl Metric {
    pub fn parse(s: &str) -> Option<Metric> {
        match s { "reclaimable" | "reclaim" => Some(Metric::Reclaim), "allocated" | "alloc" => Some(Metric::Alloc), "logical" => Some(Metric::Logical), _ => None }
    }
    pub fn name(self) -> &'static str { match self { Metric::Reclaim => "reclaimable", Metric::Alloc => "allocated", Metric::Logical => "logical" } }
    fn of(self, n: &Node) -> u64 { match self { Metric::Reclaim => n.reclaim, Metric::Alloc => n.alloc, Metric::Logical => n.logical } }
}

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn kind(n: &Node) -> &'static str { if n.flags & F_DIR != 0 { "dir" } else { "file" } }

fn flag_names(f: u16) -> Vec<&'static str> {
    let mut v = Vec::new();
    for (bit, name) in [(F_UNREADABLE, "unscanned"), (F_OTHER_VOLUME, "other_volume"), (F_DATALESS, "dataless"), (F_COMPRESSED, "compressed"), (F_CLONE, "clone"), (F_HARDLINK, "hard_link"), (F_SPARSE, "sparse")] {
        if f & bit != 0 { v.push(name); }
    }
    v
}

/// Size fields for list output. Fields with no information are left out to save tokens.
fn sizes(reclaim: u64, alloc: u64, logical: u64, uncertain: u64, shared_out: u64) -> String {
    let mut s = format!("\"reclaimable\":{reclaim},\"allocated\":{alloc},\"logical\":{logical}");
    if uncertain > 0 { s += &format!(",\"reclaimable_max\":{}", reclaim + uncertain); }
    if shared_out > 0 { s += &format!(",\"shared_outside\":{shared_out}"); }
    s
}

fn node_sizes(n: &Node) -> String { sizes(n.reclaim, n.alloc, n.logical, n.uncertain, n.shared_out) }

/// All size fields, always present. Used by `explain` and the scan summary.
pub fn full_sizes(n: &Node) -> String {
    format!("\"reclaimable\":{},\"reclaimable_max\":{},\"allocated\":{},\"logical\":{},\"shared_outside\":{},\"files\":{},\"exact\":{}",
        n.reclaim, n.reclaim + n.uncertain, n.alloc, n.logical, n.shared_out, n.files, n.uncertain == 0)
}

fn flags_json(f: u16) -> String {
    let v = flag_names(f);
    if v.is_empty() { String::new() } else { format!(",\"flags\":[{}]", v.iter().map(|x| format!("\"{x}\"")).collect::<Vec<_>>().join(",")) }
}

pub fn age(t: &Tree) -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).saturating_sub(t.hdr.scanned_at)
}

// ---------- top ----------

struct Item { node: u32, rest: bool, val: u64, reclaim: u64, alloc: u64, logical: u64, uncertain: u64, shared_out: u64, files: u32 }

fn item(t: &Tree, i: u32, m: Metric) -> Item {
    let n = &t.nodes[i as usize];
    Item { node: i, rest: false, val: m.of(n), reclaim: n.reclaim, alloc: n.alloc, logical: n.logical, uncertain: n.uncertain, shared_out: n.shared_out, files: n.files }
}

/// The part of directory `d` that its listed children do not cover (small files, shared blocks).
fn rest_of(t: &Tree, d: u32, m: Metric) -> Item {
    let n = &t.nodes[d as usize];
    let (mut r, mut a, mut l, mut u, mut f) = (n.reclaim, n.alloc, n.logical, n.uncertain, n.files);
    for c in t.children(d) {
        let k = &t.nodes[c as usize];
        r = r.saturating_sub(k.reclaim); a = a.saturating_sub(k.alloc); l = l.saturating_sub(k.logical); u = u.saturating_sub(k.uncertain); f = f.saturating_sub(k.files);
    }
    let val = match m { Metric::Reclaim => r, Metric::Alloc => a, Metric::Logical => l };
    Item { node: d, rest: true, val, reclaim: r, alloc: a, logical: l, uncertain: u, shared_out: 0, files: f }
}

fn splittable(t: &Tree, it: &Item, m: Metric) -> bool {
    let n = &t.nodes[it.node as usize];
    if it.rest || n.flags & F_DIR == 0 || n.child_count == 0 { return false; }
    let sum: u64 = t.children(it.node).map(|c| m.of(&t.nodes[c as usize])).sum();
    sum.saturating_mul(2) >= it.val && sum > 0
}

fn split_into(t: &Tree, d: u32, m: Metric, out: &mut Vec<Item>) {
    for c in t.children(d) { out.push(item(t, c, m)); }
    let r = rest_of(t, d, m);
    if r.val > 0 { out.push(r); }
}

fn item_json(t: &Tree, it: &Item, base: u32) -> String {
    let n = &t.nodes[it.node as usize];
    let mut path = t.rel_path(it.node, base);
    let k = if it.rest { path = if path.is_empty() { "*".into() } else { format!("{path}/*") }; "rest" } else { kind(n) };
    let mut s = format!("{{\"path\":{},\"kind\":\"{k}\",{}", esc(&path), sizes(it.reclaim, it.alloc, it.logical, it.uncertain, it.shared_out));
    if k != "file" { s += &format!(",\"files\":{}", it.files); }
    if !it.rest { s += &flags_json(n.flags & !(F_DIR | F_FILE)); }
    s + "}"
}

pub fn top(t: &Tree, base: u32, n: usize, m: Metric, files_only: bool) -> String {
    let total = m.of(&t.nodes[base as usize]);
    let mut items: Vec<Item> = Vec::new();
    if files_only {
        let mut heap: BinaryHeap<(u64, std::cmp::Reverse<u32>)> = BinaryHeap::new();
        heap.push((total, std::cmp::Reverse(base)));
        while let Some((v, std::cmp::Reverse(i))) = heap.pop() {
            if items.len() >= n || v == 0 { break; }
            let nd = &t.nodes[i as usize];
            if nd.flags & F_DIR == 0 { items.push(item(t, i, m)); continue; }
            for c in t.children(i) { let cv = m.of(&t.nodes[c as usize]); if cv > 0 { heap.push((cv, std::cmp::Reverse(c))); } }
        }
    } else {
        split_into(t, base, m, &mut items);
        let limit = total / n.max(1) as u64;
        for _ in 0..20_000 {
            let mut best: Option<usize> = None;
            for (k, it) in items.iter().enumerate() {
                if (items.len() < n || it.val > limit) && best.map_or(true, |b| it.val > items[b].val) && splittable(t, it, m) { best = Some(k); }
            }
            let Some(b) = best else { break };
            let d = items.swap_remove(b).node;
            split_into(t, d, m, &mut items);
        }
    }
    let mut keyed: Vec<(String, Item)> = items.into_iter().map(|it| (t.rel_path(it.node, base), it)).collect();
    keyed.sort_by(|a, b| b.1.val.cmp(&a.1.val).then_with(|| a.0.cmp(&b.0)).then(a.1.rest.cmp(&b.1.rest)));
    let shown: u64 = keyed.iter().take(n).map(|x| x.1.val).sum();
    let rows: Vec<String> = keyed.iter().take(n).map(|x| item_json(t, &x.1, base)).collect();
    format!("{{\"schema\":1,\"command\":\"top\",\"base\":{},\"by\":\"{}\",\"scan_age_s\":{},\"total\":{},\"shown\":{},\"items\":[\n{}\n]}}",
        esc(&t.abs_path(base)), m.name(), age(t), total, shown, rows.join(",\n"))
}

// ---------- tree ----------

fn tree_node(t: &Tree, i: u32, depth: u32, n: usize, min: u64, m: Metric, top: bool, out: &mut String) {
    let nd = &t.nodes[i as usize];
    out.push('{');
    if !top { out.push_str(&format!("\"name\":{},\"kind\":\"{}\",", esc(&String::from_utf8_lossy(t.name(i))), kind(nd))); }
    out.push_str(&node_sizes(nd));
    if nd.flags & F_DIR != 0 { out.push_str(&format!(",\"files\":{}", nd.files)); }
    out.push_str(&flags_json(nd.flags & !(F_DIR | F_FILE)));
    if nd.flags & F_DIR != 0 && depth > 0 {
        let mut ch: Vec<u32> = t.children(i).filter(|&c| m.of(&t.nodes[c as usize]) >= min).collect();
        if m != Metric::Reclaim { ch.sort_by(|&a, &b| m.of(&t.nodes[b as usize]).cmp(&m.of(&t.nodes[a as usize])).then_with(|| t.name(a).cmp(t.name(b)))); }
        let shown = ch.len().min(n);
        let sum: u64 = ch[..shown].iter().map(|&c| m.of(&t.nodes[c as usize])).sum();
        out.push_str(",\"children\":[");
        for (k, &c) in ch[..shown].iter().enumerate() {
            out.push_str(if k == 0 { "\n" } else { ",\n" });
            tree_node(t, c, depth - 1, n, min, m, false, out);
        }
        out.push_str(&format!("],\"omitted\":{},\"other\":{}", nd.child_count as usize - shown, m.of(nd).saturating_sub(sum)));
    }
    out.push('}');
}

pub fn tree(t: &Tree, base: u32, depth: u32, n: usize, min: u64, m: Metric) -> String {
    let mut body = String::new();
    tree_node(t, base, depth, n, min, m, true, &mut body);
    format!("{{\"schema\":1,\"command\":\"tree\",\"path\":{},\"by\":\"{}\",\"scan_age_s\":{},{}", esc(&t.abs_path(base)), m.name(), age(t), &body[1..])
}

// ---------- explain ----------

/// Data of one file from a live read.
pub struct Live { pub alloc: u64, pub total: u64, pub private: u64, pub nlink: u32, pub refcnt: u32, pub ext: u64, pub flags: u16, pub is_dir: bool }

pub fn live(path: &[u8]) -> Result<Live, String> {
    let mut buf = vec![0u8; 4096];
    sys::stat_one(path, &mut buf).map_err(|e| format!("cannot read {}: {}", String::from_utf8_lossy(path), sys::errno_text(e)))?;
    let (e, _) = sys::parse_entry(&buf, 0);
    let mut f = 0u16;
    if e.typ == sys::VREG && e.nlink > 1 { f |= F_HARDLINK; }
    if e.ext & sys::EF_MAY_SHARE_BLOCKS != 0 || e.refcnt > 1 { f |= F_CLONE; }
    if e.flags & sys::UF_COMPRESSED != 0 { f |= F_COMPRESSED; }
    if e.flags & sys::SF_DATALESS != 0 { f |= F_DATALESS; }
    if e.ext & sys::EF_IS_SPARSE != 0 { f |= F_SPARSE; }
    Ok(Live { alloc: e.alloc, total: e.total, private: e.private.min(e.alloc), nlink: e.nlink, refcnt: e.refcnt.max(1), ext: e.ext, flags: f, is_dir: e.typ == sys::VDIR })
}

fn live_json(l: &Live) -> String {
    format!(",\"live\":{{\"frees_now\":{},\"links\":{},\"clones\":{},\"ext_flags\":{}}}", l.private, l.nlink, l.refcnt, l.ext)
}

fn notes(reclaim: u64, uncertain: u64, shared_out: u64, flags: u16, snapshots: i32, whole: bool, frees_now: Option<u64>) -> String {
    let mut v: Vec<String> = Vec::new();
    if shared_out > 0 { v.push(format!("{shared_out} bytes are also used by clones or hard links outside this path. They stay in use after a delete.")); }
    if uncertain > 0 {
        let why = if whole { "Small files that can share blocks were not mapped. Run scan with --exact for an exact value." } else { "Some files can share blocks with files outside the scanned directory. Scan the full volume for an exact value." };
        v.push(format!("The delete frees between {reclaim} and {} bytes. {why}", reclaim + uncertain));
    }
    if flags & F_UNREADABLE != 0 { v.push("This path was not read. Its sizes are not complete.".into()); }
    if flags & F_OTHER_VOLUME != 0 { v.push("This is a mount point of a different volume. It was not scanned.".into()); }
    if flags & F_DATALESS != 0 { v.push("Dataless (cloud) item. The data is not on this disk.".into()); }
    match frees_now {
        Some(now) if snapshots > 0 && now < reclaim => v.push(format!("Only {now} bytes become free at once. Snapshots hold the other blocks until the snapshots are deleted.")),
        None if snapshots > 0 => v.push(format!("The volume has {snapshots} snapshot(s). Blocks that a snapshot holds become free only when the snapshot is deleted.")),
        _ => {}
    }
    format!("[{}]", v.iter().map(|x| esc(x)).collect::<Vec<_>>().join(","))
}

pub fn explain_node(t: &Tree, i: u32, live: Option<&Live>, source: &str) -> String {
    let n = &t.nodes[i as usize];
    let whole = t.hdr.flags & HEADER_VOLUME_ROOT != 0;
    format!("{{\"schema\":1,\"command\":\"explain\",\"path\":{},\"kind\":\"{}\",\"source\":\"{source}\",\"scan_age_s\":{},{}{}{},\"notes\":{}}}",
        esc(&t.abs_path(i)), kind(n), age(t), full_sizes(n), flags_json(n.flags & !(F_DIR | F_FILE)), live.map(live_json).unwrap_or_default(),
        notes(n.reclaim, n.uncertain, n.shared_out, n.flags, t.hdr.snapshots, whole, live.map(|l| l.private)))
}

/// Explains one file that is not in the cache (smaller than the --min-file size, or new).
/// One file alone cannot show which other files share its blocks, so a file that can share
/// blocks gets a range.
pub fn explain_live(path: &[u8], l: &Live, snapshots: i32) -> Result<String, String> {
    if l.is_dir { return Err("this directory is not in the scan; run scan again".into()); }
    let hard = l.flags & F_HARDLINK != 0;
    let share = l.flags & F_CLONE != 0;
    let (reclaim, max, shared) = if hard { (0, 0, l.alloc) } else if share { (l.private, l.alloc, 0) } else { (l.alloc, l.alloc, 0) };
    let mut notes_v = notes(reclaim, 0, shared, l.flags, snapshots, true, if share || hard { None } else { Some(l.private) });
    if share && !hard { notes_v = format!("[{}{}", esc("This file can share blocks with other files. The file is not in the scan cache, so its partners are not known."), if notes_v.len() > 2 { format!(",{}", &notes_v[1..]) } else { "]".into() }); }
    Ok(format!("{{\"schema\":1,\"command\":\"explain\",\"path\":{},\"kind\":\"file\",\"source\":\"live\",\"reclaimable\":{reclaim},\"reclaimable_max\":{max},\"allocated\":{},\"logical\":{},\"shared_outside\":{shared},\"files\":1,\"exact\":{}{}{},\"notes\":{notes_v}}}",
        esc(&String::from_utf8_lossy(path)), l.alloc, l.total, reclaim == max, flags_json(l.flags), live_json(l)))
}

// ---------- diff ----------

struct DItem { path: String, old: Option<u32>, new: Option<u32>, rest: bool, delta: i64, oldv: u64, newv: u64 }

fn dval(t: &Tree, i: Option<u32>, m: Metric) -> u64 { i.map_or(0, |i| m.of(&t.nodes[i as usize])) }

fn dsplit(a: &Tree, b: &Tree, it: &DItem, m: Metric) -> Vec<DItem> {
    let mut out = Vec::new();
    let mut olds: HashMap<&[u8], u32> = HashMap::new();
    if let Some(o) = it.old { for c in a.children(o) { olds.insert(a.name(c), c); } }
    let join = |name: &[u8]| { let n = String::from_utf8_lossy(name); if it.path.is_empty() { n.into_owned() } else { format!("{}/{}", it.path, n) } };
    let (mut so, mut sn) = (0u64, 0u64);
    if let Some(nw) = it.new {
        for c in b.children(nw) {
            let o = olds.remove(b.name(c));
            let (ov, nv) = (dval(a, o, m), dval(b, Some(c), m));
            so += ov; sn += nv;
            out.push(DItem { path: join(b.name(c)), old: o, new: Some(c), rest: false, delta: nv as i64 - ov as i64, oldv: ov, newv: nv });
        }
    }
    for (name, o) in olds {
        let ov = dval(a, Some(o), m);
        so += ov;
        out.push(DItem { path: join(name), old: Some(o), new: None, rest: false, delta: -(ov as i64), oldv: ov, newv: 0 });
    }
    let (ro, rn) = (it.oldv.saturating_sub(so), it.newv.saturating_sub(sn));
    if ro != rn { out.push(DItem { path: if it.path.is_empty() { "*".into() } else { format!("{}/*", it.path) }, old: it.old, new: it.new, rest: true, delta: rn as i64 - ro as i64, oldv: ro, newv: rn }); }
    out.retain(|x| x.delta != 0);
    out
}

pub fn diff(a: &Tree, b: &Tree, ao: u32, bo: u32, n: usize, m: Metric) -> String {
    let (ra, rb) = (&a.nodes[ao as usize], &b.nodes[bo as usize]);
    let root = DItem { path: String::new(), old: Some(ao), new: Some(bo), rest: false, delta: m.of(rb) as i64 - m.of(ra) as i64, oldv: m.of(ra), newv: m.of(rb) };
    let mut items = dsplit(a, b, &root, m);
    for _ in 0..5_000 {
        if items.len() >= n { break; }
        let mut best: Option<(usize, Vec<DItem>)> = None;
        let mut order: Vec<usize> = (0..items.len()).collect();
        order.sort_by_key(|&k| std::cmp::Reverse(items[k].delta.unsigned_abs()));
        for k in order {
            let it = &items[k];
            if it.rest { continue; }
            let has_kids = it.old.map_or(false, |o| a.nodes[o as usize].child_count > 0) || it.new.map_or(false, |x| b.nodes[x as usize].child_count > 0);
            if !has_kids { continue; }
            let parts = dsplit(a, b, it, m);
            let sum: u64 = parts.iter().filter(|p| !p.rest).map(|p| p.delta.unsigned_abs()).sum();
            if sum.saturating_mul(2) >= it.delta.unsigned_abs() && sum > 0 { best = Some((k, parts)); break; }
        }
        let Some((k, parts)) = best else { break };
        items.swap_remove(k);
        items.extend(parts);
    }
    items.sort_by(|x, y| y.delta.unsigned_abs().cmp(&x.delta.unsigned_abs()).then_with(|| x.path.cmp(&y.path)));
    let rows: Vec<String> = items.iter().take(n).map(|it| {
        let k = if it.rest { "rest" } else { it.new.map(|x| kind(&b.nodes[x as usize])).or(it.old.map(|x| kind(&a.nodes[x as usize]))).unwrap_or("file") };
        let st = if it.rest { "changed" } else if it.old.is_none() { "added" } else if it.new.is_none() { "removed" } else { "changed" };
        format!("{{\"path\":{},\"kind\":\"{k}\",\"status\":\"{st}\",\"delta\":{},\"old\":{},\"new\":{}}}", esc(&it.path), it.delta, it.oldv, it.newv)
    }).collect();
    let d = |x: u64, y: u64| y as i64 - x as i64;
    format!("{{\"schema\":1,\"command\":\"diff\",\"by\":\"{}\",\"old\":{{\"path\":{},\"scanned_at\":{}}},\"new\":{{\"path\":{},\"scanned_at\":{}}},\"delta\":{{\"reclaimable\":{},\"allocated\":{},\"logical\":{},\"files\":{}}},\"items\":[\n{}\n]}}",
        m.name(), esc(&a.abs_path(ao)), a.hdr.scanned_at, esc(&b.abs_path(bo)), b.hdr.scanned_at,
        d(ra.reclaim, rb.reclaim), d(ra.alloc, rb.alloc), d(ra.logical, rb.logical), rb.files as i64 - ra.files as i64, rows.join(",\n"))
}

// ---------- volume / unscanned ----------

pub fn unscanned_json(t: &Tree, limit: usize) -> String {
    let rows: Vec<String> = t.unscanned.iter().take(limit).map(|u| format!("{{\"path\":{},\"reason\":{}}}", esc(&t.abs_path(u.id)), esc(&sys::errno_text(u.errno)))).collect();
    format!("{{\"count\":{},\"paths\":[{}]}}", t.unscanned.len(), rows.join(","))
}

/// Compares the scan against the bytes that the volume uses. Only for a scan of a volume root.
pub fn volume_json(t: Option<&Tree>, live: &sys::VolInfo, snapshots: Option<i32>) -> String {
    let mut s = format!("{{\"mount\":{},\"container_size\":{},\"container_free\":{},\"volume_used\":{},\"snapshots\":{}",
        esc(&live.mount), live.size, live.free, live.used, snapshots.map_or("null".into(), |x| x.to_string()));
    if let Some(t) = t {
        if t.hdr.flags & HEADER_VOLUME_ROOT != 0 {
            let r = &t.nodes[0];
            let (lo, hi) = (r.reclaim + r.shared_out, r.reclaim + r.shared_out + r.uncertain);
            let used = t.hdr.vol_used;
            let gap: i64 = if used < lo { used as i64 - lo as i64 } else if used > hi { (used - hi) as i64 } else { 0 };
            let pct = if used > 0 { gap as f64 * 100.0 / used as f64 } else { 0.0 };
            s += &format!(",\"reconcile\":{{\"volume_used_at_scan\":{used},\"scanned_min\":{lo},\"scanned_max\":{hi},\"gap\":{gap},\"gap_pct\":{pct:.2},\"unscanned\":{},\"gap_causes\":\"snapshots, purgeable data, file system metadata, unscanned paths\"}}", t.unscanned.len());
        } else {
            s += ",\"reconcile\":null";
        }
    }
    s + "}"
}
