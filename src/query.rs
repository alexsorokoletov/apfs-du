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

struct Item { node: u32, rest: bool, /// rest: the bytes that children share with each other.
    shared: u64, val: u64, reclaim: u64, alloc: u64, logical: u64, uncertain: u64, shared_out: u64, files: u32 }

fn item(t: &Tree, i: u32, m: Metric) -> Item {
    let n = &t.nodes[i as usize];
    Item { node: i, rest: false, shared: 0, val: m.of(n), reclaim: n.reclaim, alloc: n.alloc, logical: n.logical, uncertain: n.uncertain, shared_out: n.shared_out, files: n.files }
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
    Item { node: d, rest: true, shared: 0, val, reclaim: r, alloc: a, logical: l, uncertain: u, shared_out: 0, files: f }
}

/// For each directory of `dirs`: the reclaimable bytes that its children share with each
/// other. These are the groups with all items below the directory and not in one child.
/// One pass over the groups.
fn shared_between(t: &Tree, dirs: &[u32]) -> HashMap<u32, u64> {
    let mut sum: HashMap<u32, u64> = dirs.iter().map(|&d| (d, 0)).collect();
    if sum.is_empty() { return sum; }
    for (flags, bytes, nodes) in t.groups() {
        if flags & SHARE_NOT_FREE != 0 { continue; }
        // The lowest directory above all the nodes. A parent has a smaller ID than its children.
        let mut a = nodes[0];
        for &n in &nodes[1..] {
            let mut b = n;
            while a != b { if a > b { a = t.nodes[a as usize].parent; } else { b = t.nodes[b as usize].parent; } }
        }
        if let Some(v) = sum.get_mut(&a) { *v += bytes; }
    }
    sum
}

/// True if node `i` is `d` or below it.
fn below(t: &Tree, d: u32, mut i: u32) -> bool {
    loop { if i == d { return true; } if i == 0 { return false; } i = t.nodes[i as usize].parent; }
}

/// The sums of all files below `base` that have a record: (reclaimable, allocated, logical, files).
fn file_sums(t: &Tree, base: u32) -> (u64, u64, u64, u32) {
    let (mut s, mut stack) = ((0, 0, 0, 0), vec![base]);
    while let Some(i) = stack.pop() {
        let n = &t.nodes[i as usize];
        if n.flags & F_DIR != 0 { stack.extend(t.children(i)); } else { s.0 += n.reclaim; s.1 += n.alloc; s.2 += n.logical; s.3 += n.files; }
    }
    s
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
    // A rest row of shared blocks has no allocated or logical bytes of its own: the rows of
    // the items hold them. A 0 there reads as an error.
    if it.rest { s = s.replace(",\"allocated\":0", "").replace(",\"logical\":0", ""); }
    if k != "file" { s += &format!(",\"files\":{}", it.files); }
    if it.shared > 0 { s += &format!(",\"shared_between_children\":{}", it.shared); }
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
    keyed.truncate(n);
    let shown: u64 = keyed.iter().map(|x| x.1.val).sum();
    if files_only {
        // One last row for the bytes that no file row can hold: shared blocks, and files with
        // no record. With it, the rows of all files add up to the total.
        let (b, f) = (&t.nodes[base as usize], file_sums(t, base));
        let mut r = Item { node: base, rest: true, shared: 0, val: 0, reclaim: b.reclaim.saturating_sub(f.0), alloc: b.alloc.saturating_sub(f.1), logical: b.logical.saturating_sub(f.2), uncertain: 0, shared_out: 0, files: b.files.saturating_sub(f.3) };
        r.val = match m { Metric::Reclaim => r.reclaim, Metric::Alloc => r.alloc, Metric::Logical => r.logical };
        if r.val > 0 && b.flags & F_DIR != 0 { keyed.push((String::new(), r)); }
    }
    let rest_dirs: Vec<u32> = keyed.iter().filter(|x| x.1.rest).map(|x| x.1.node).collect();
    let between = shared_between(t, &rest_dirs);
    for x in keyed.iter_mut().filter(|x| x.1.rest) {
        // In the files view the rest row stands for the full tree below the base.
        x.1.shared = if files_only { t.groups().filter(|g| g.0 & SHARE_NOT_FREE == 0 && g.2.iter().all(|&i| below(t, base, i))).map(|g| g.1).sum::<u64>().min(x.1.reclaim) } else { between[&x.1.node] };
    }
    let rows: Vec<String> = keyed.iter().map(|x| item_json(t, &x.1, base)).collect();
    let mut notes: Vec<&str> = Vec::new();
    if files_only { notes.push("Only files with a record of their own are rows (default: 1 MB and larger, see --min-file). With --by reclaimable, a file that frees nothing alone (clone, hard link) is not a row: use --by allocated. The last row, kind rest, holds the bytes that are in no file row."); }
    if keyed.iter().any(|x| x.1.shared_out > 0) { notes.push("shared_outside bytes become free only together with the partners. Partners: chonkmap explain PATH. Value of a set: chonkmap explain PATH1 PATH2 ..."); }
    if keyed.iter().any(|x| x.1.shared > 0) { notes.push("kind rest, shared_between_children: blocks that items of the directory share with each other. They become free when all those items are deleted. The groups: chonkmap explain DIR (shared_inside)."); }
    if shown > total { notes.push("shown is larger than total: each row counts a hard-linked file in full, the total counts it one time."); }
    format!("{{\"schema\":1,\"command\":\"top\",\"base\":{},\"by\":\"{}\",\"scan_root\":{},\"scan_age_s\":{},\"total\":{},\"shown\":{},\"items\":[\n{}\n]{}}}",
        esc(&t.abs_path(base)), m.name(), esc(&String::from_utf8_lossy(t.root)), age(t), total, shown, rows.join(",\n"),
        if notes.is_empty() { String::new() } else { format!(",\"notes\":[{}]", notes.iter().map(|x| esc(x)).collect::<Vec<_>>().join(",")) })
}

// ---------- tree ----------

/// The children of `i` that the tree shows, in the order of the output.
fn shown_children(t: &Tree, i: u32, n: usize, min: u64, m: Metric) -> Vec<u32> {
    let mut ch: Vec<u32> = t.children(i).filter(|&c| m.of(&t.nodes[c as usize]) >= min).collect();
    if m != Metric::Reclaim { ch.sort_by(|&a, &b| m.of(&t.nodes[b as usize]).cmp(&m.of(&t.nodes[a as usize])).then_with(|| t.name(a).cmp(t.name(b)))); }
    ch.truncate(n);
    ch
}

/// The directories for which the tree shows children.
fn open_dirs(t: &Tree, i: u32, depth: u32, n: usize, min: u64, m: Metric, out: &mut Vec<u32>) {
    if t.nodes[i as usize].flags & F_DIR == 0 || depth == 0 { return; }
    out.push(i);
    for c in shown_children(t, i, n, min, m) { open_dirs(t, c, depth - 1, n, min, m, out); }
}

fn tree_node(t: &Tree, i: u32, depth: u32, n: usize, min: u64, m: Metric, top: bool, between: &HashMap<u32, u64>, out: &mut String) {
    let nd = &t.nodes[i as usize];
    out.push('{');
    if !top { out.push_str(&format!("\"name\":{},\"kind\":\"{}\",", esc(&String::from_utf8_lossy(t.name(i))), kind(nd))); }
    out.push_str(&node_sizes(nd));
    if nd.flags & F_DIR != 0 { out.push_str(&format!(",\"files\":{}", nd.files)); }
    out.push_str(&flags_json(nd.flags & !(F_DIR | F_FILE)));
    if nd.flags & F_DIR != 0 && depth > 0 {
        let ch = shown_children(t, i, n, min, m);
        let sum: u64 = ch.iter().map(|&c| m.of(&t.nodes[c as usize])).sum();
        out.push_str(",\"children\":[");
        for (k, &c) in ch.iter().enumerate() {
            out.push_str(if k == 0 { "\n" } else { ",\n" });
            tree_node(t, c, depth - 1, n, min, m, false, between, out);
        }
        out.push(']');
        // rest: the bytes of the directory that are not in the children shown.
        let all: u64 = t.children(i).map(|c| m.of(&t.nodes[c as usize])).sum();
        let (bytes, hidden) = (m.of(nd).saturating_sub(sum), nd.child_count as usize - ch.len());
        if bytes > 0 || hidden > 0 {
            let shared = if m == Metric::Reclaim { between.get(&i).copied().unwrap_or(0) } else { 0 };
            let small = m.of(nd).saturating_sub(all).saturating_sub(shared);
            out.push_str(&format!(",\"rest\":{{\"bytes\":{bytes},\"not_shown\":{hidden}"));
            for (name, v) in [("not_shown_bytes", all - sum), ("shared_between_children", shared), ("small_files", small)] { if v > 0 { out.push_str(&format!(",\"{name}\":{v}")); } }
            out.push('}');
        }
    }
    out.push('}');
}

pub fn tree(t: &Tree, base: u32, depth: u32, n: usize, min: u64, m: Metric) -> String {
    let mut body = String::new();
    let mut dirs = Vec::new();
    if m == Metric::Reclaim { open_dirs(t, base, depth, n, min, m, &mut dirs); }
    tree_node(t, base, depth, n, min, m, true, &shared_between(t, &dirs), &mut body);
    format!("{{\"schema\":1,\"command\":\"tree\",\"path\":{},\"by\":\"{}\",\"scan_root\":{},\"scan_age_s\":{},{}", esc(&t.abs_path(base)), m.name(), esc(&String::from_utf8_lossy(t.root)), age(t), &body[1..])
}

// ---------- explain ----------

/// Data of one file from a live read.
pub struct Live { pub alloc: u64, pub total: u64, pub private: u64, pub nlink: u32, pub refcnt: u32, pub flags: u16, pub is_dir: bool }

pub fn live(path: &[u8]) -> Result<Live, String> {
    let mut buf = vec![0u8; 4096];
    sys::stat_one(path, &mut buf).map_err(|e| format!("cannot read {}: {}", String::from_utf8_lossy(path), sys::errno_text(e)))?;
    let (e, _) = sys::parse_entry(&buf, 0);
    let mut f = 0u16;
    if e.typ == sys::VREG && e.nlink > 1 { f |= F_HARDLINK; }
    // A hard-linked file is a clone only if the kernel counts more than one file for its blocks.
    if e.refcnt > 1 || (e.ext & sys::EF_MAY_SHARE_BLOCKS != 0 && f & F_HARDLINK == 0) { f |= F_CLONE; }
    if e.flags & sys::UF_COMPRESSED != 0 { f |= F_COMPRESSED; }
    if e.flags & sys::SF_DATALESS != 0 { f |= F_DATALESS; }
    if e.ext & sys::EF_IS_SPARSE != 0 { f |= F_SPARSE; }
    Ok(Live { alloc: e.alloc, total: e.total, private: e.private.min(e.alloc), nlink: e.nlink, refcnt: e.refcnt.max(1), flags: f, is_dir: e.typ == sys::VDIR })
}

fn live_json(l: &Live) -> String {
    format!(",\"live\":{{\"frees_now\":{},\"links\":{},\"clones\":{}}}", l.private, l.nlink, l.refcnt)
}

/// What a note needs to know about one item.
struct About { reclaim: u64, uncertain: u64, shared_out: u64, alloc: u64, logical: u64, flags: u16, links: u32, snapshots: i32, whole: bool, frees_now: Option<u64> }

fn notes(a: &About, more: Vec<String>) -> String {
    let mut v: Vec<String> = Vec::new();
    if a.flags & F_HARDLINK != 0 && a.links > 1 { v.push(format!("This is one name of a file with {} hard links. The blocks become free when all the names are deleted.", a.links)); }
    if a.shared_out > 0 { v.push(format!("{} bytes are also used by clones or hard links that are not below this path. They stay in use until those are deleted too.", a.shared_out)); }
    if a.uncertain > 0 {
        let why = if a.whole { "Small files that can share blocks were not mapped. Run scan with --exact for an exact value." } else { "Some files can share blocks with files outside the scanned directory. Scan the full volume for an exact value." };
        v.push(format!("The delete frees between {} and {} bytes. {why}", a.reclaim, a.reclaim + a.uncertain));
    }
    if a.flags & F_SPARSE != 0 { v.push(format!("Sparse file: the apparent size is {} bytes, but only {} bytes are on the disk.", a.logical, a.alloc)); }
    if a.flags & F_COMPRESSED != 0 { v.push(format!("Compressed file: {} bytes of data use {} bytes on the disk.", a.logical, a.alloc)); }
    if a.flags & F_UNREADABLE != 0 { v.push("This path was not read. Its sizes are not complete.".into()); }
    if a.flags & F_OTHER_VOLUME != 0 { v.push("This is a mount point of a different volume. It was not scanned.".into()); }
    if a.flags & F_DATALESS != 0 { v.push("Dataless (cloud) item. The data is not on this disk.".into()); }
    match a.frees_now {
        Some(now) if a.snapshots > 0 && now < a.reclaim => v.push(format!("Only {now} bytes become free at once. Snapshots hold the other blocks until the snapshots are deleted.")),
        None if a.snapshots > 0 => v.push(format!("The volume has {} snapshot(s). Blocks that a snapshot holds become free only when the snapshot is deleted.", a.snapshots)),
        _ => {}
    }
    v.extend(more);
    format!("[{}]", v.iter().map(|x| esc(x)).collect::<Vec<_>>().join(","))
}

/// Sharing between a set of nodes and the rest of the scan.
#[derive(Default)]
pub struct Shares {
    /// Bytes that become free only when all the nodes of the set are deleted together.
    pub add: u64,
    /// The same, but only possibly free (a scan of a part of a volume).
    pub add_soft: u64,
    /// Nodes outside the set that share blocks with it, and the shared bytes. Largest first.
    pub partners: Vec<(u32, u64)>,
    /// Some owners of shared blocks are not in the scan.
    pub missing: bool,
    /// Bytes that the sum of `allocated` counts more than one time: a hard-linked file with
    /// names in more than one node of the set. (A file that is also a clone: only its own bytes.)
    pub hard_dup: u64,
}

/// `set`: nodes of which none is below another.
pub fn shares(t: &Tree, set: &[u32]) -> Shares {
    let mut s = Shares::default();
    if set.contains(&0) { return s; }
    // Index of the set node at or above node `i`.
    let home = |mut i: u32| loop {
        if let Some(k) = set.iter().position(|&x| x == i) { return Some(k); }
        if i == 0 { return None; }
        i = t.nodes[i as usize].parent;
    };
    let mut out: HashMap<u32, u64> = HashMap::new();
    let mut outside: Vec<u32> = Vec::new();
    let mut homes: Vec<usize> = Vec::new();
    for (flags, bytes, nodes) in t.groups() {
        outside.clear();
        homes.clear();
        for &nd in nodes {
            match home(nd) { Some(k) => homes.push(k), None => outside.push(nd) }
        }
        if homes.is_empty() { continue; }
        homes.sort_unstable();
        homes.dedup();
        let many = homes.len() > 1;
        if flags & (SHARE_HARD | SHARE_ALLOC) != 0 { s.hard_dup += bytes * (homes.len() as u64 - 1); }
        if flags & SHARE_ALLOC != 0 { continue; }
        if flags & SHARE_MISSING != 0 { s.missing = true; }
        // All owners in one node of the set: the bytes are in the value of that node already.
        if outside.is_empty() && many && flags & SHARE_MISSING == 0 { if flags & SHARE_SOFT != 0 { s.add_soft += bytes; } else { s.add += bytes; } }
        for &o in &outside { *out.entry(o).or_insert(0) += bytes; }
    }
    s.partners = out.into_iter().collect();
    s.partners.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    s
}

const PARTNERS: usize = 10;

/// `,"shared_with":[...]` and the notes that go with it.
fn partners_json(t: &Tree, s: &Shares, shared_out: u64, many: bool) -> (String, Vec<String>) {
    let mut notes = Vec::new();
    let mut j = String::new();
    if !s.partners.is_empty() {
        let rows: Vec<String> = s.partners.iter().take(PARTNERS).map(|&(i, b)| format!("{{\"path\":{},\"bytes\":{b}}}", esc(&t.abs_path(i)))).collect();
        j = format!(",\"shared_with\":[{}]", rows.join(","));
        if s.partners.len() > PARTNERS { j += &format!(",\"shared_with_more\":{}", s.partners.len() - PARTNERS); }
        notes.push(if many { "shared_with: items outside this set that use the same blocks. Add them to the set to free those bytes." } else { "shared_with: the items that use the same blocks. For the bytes that a set of items frees together: chonkmap explain PATH1 PATH2 ..." }.to_string());
    }
    if s.missing || (shared_out > 0 && s.partners.is_empty()) { notes.push("Some partners are not in this scan: they are outside the scanned directory, or they are small files that were not mapped.".into()); }
    (j, notes)
}

const GROUPS: usize = 5;
const GROUP_PATHS: usize = 4;

/// `,"shared_inside":[...]`: the groups of items below directory `d` that share blocks only
/// with each other. Largest first.
fn inside_json(t: &Tree, d: u32) -> String {
    let mut g: Vec<(u64, u32, &[u32])> = t.groups().filter(|(f, _, nodes)| f & (SHARE_MISSING | SHARE_ALLOC) == 0 && nodes.iter().all(|&x| below(t, d, x))).map(|(f, b, nodes)| (b, f, nodes)).collect();
    if g.is_empty() { return String::new(); }
    g.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.2.cmp(b.2)));
    let rows: Vec<String> = g.iter().take(GROUPS).map(|&(bytes, flags, nodes)| {
        // The directory itself stands for its small files, which have no record.
        let paths: Vec<String> = nodes.iter().take(GROUP_PATHS).map(|&x| esc(&if x == d { format!("{}/*", t.abs_path(x)) } else { t.abs_path(x) })).collect();
        format!("{{\"bytes\":{bytes},\"items\":{}{},\"paths\":[{}]}}", nodes.len(), if flags & SHARE_SOFT != 0 { ",\"exact\":false" } else { "" }, paths.join(","))
    }).collect();
    format!(",\"shared_inside\":[{}]{}", rows.join(","), if g.len() > GROUPS { format!(",\"shared_inside_more\":{}", g.len() - GROUPS) } else { String::new() })
}

pub fn explain_node(t: &Tree, i: u32, live: Option<&Live>, source: &str) -> String {
    let n = &t.nodes[i as usize];
    let whole = t.hdr.flags & HEADER_VOLUME_ROOT != 0;
    let (mut pj, mut more) = partners_json(t, &shares(t, &[i]), n.shared_out, false);
    if n.flags & F_DIR != 0 && n.child_count > 0 {
        let ij = inside_json(t, i);
        if !ij.is_empty() { more.push("shared_inside: groups of items below this path that use the same blocks. A group frees its bytes only when all its items are deleted. All items of a group: chonkmap explain ITEM (shared_with).".into()); }
        pj += &ij;
        let r = rest_of(t, i, Metric::Reclaim);
        if r.reclaim > 0 && t.children(i).any(|c| t.nodes[c as usize].shared_out > 0) {
            more.push(format!("{} bytes of the reclaimable value are not in one child item: blocks that items in this directory share with each other, and small files. tree and top show them as rest.", r.reclaim));
        }
    }
    let a = About { reclaim: n.reclaim, uncertain: n.uncertain, shared_out: n.shared_out, alloc: n.alloc, logical: n.logical, flags: n.flags, links: live.map_or(0, |l| l.nlink), snapshots: t.hdr.snapshots, whole, frees_now: live.map(|l| l.private) };
    format!("{{\"schema\":1,\"command\":\"explain\",\"path\":{},\"kind\":\"{}\",\"source\":\"{source}\",\"scan_root\":{},\"scan_age_s\":{},{}{}{}{pj},\"notes\":{}}}",
        esc(&t.abs_path(i)), kind(n), esc(&String::from_utf8_lossy(t.root)), age(t), full_sizes(n), flags_json(n.flags & !(F_DIR | F_FILE)), live.map(live_json).unwrap_or_default(), notes(&a, more))
}

/// Sizes of one file from a live read: (reclaimable, reclaimable_max, shared_outside).
/// One file alone cannot show which other files share its blocks, so a file that can share
/// blocks gets a range.
pub fn live_sizes(l: &Live) -> (u64, u64, u64) {
    if l.flags & F_HARDLINK != 0 { (0, 0, l.alloc) } else if l.flags & F_CLONE != 0 { (l.private, l.alloc, 0) } else { (l.alloc, l.alloc, 0) }
}

/// Explains one file that is not in the cache (smaller than the --min-file size, or new).
/// `in_scan`: a scan covers the path, but has no record for the file.
pub fn explain_live(path: &[u8], l: &Live, snapshots: i32, in_scan: bool) -> Result<String, String> {
    if l.is_dir { return Err("this directory is not in the scan; run scan again".into()); }
    let hard = l.flags & F_HARDLINK != 0;
    let share = l.flags & F_CLONE != 0;
    let (reclaim, max, shared) = live_sizes(l);
    let mut more = Vec::new();
    if share && !hard {
        let dir = String::from_utf8_lossy(&path[..path.iter().rposition(|&b| b == b'/').unwrap_or(0).max(1)]).into_owned();
        more.push(if in_scan { "This file can share blocks with other files. A scan has no record for one small file (see --min-file), so its partners are not known. The value of its directory includes it.".to_string() }
            else { format!("This file can share blocks with other files (clones). One file alone does not tell which, so the value is a range and shared_outside is not known. For the partners, ask for a directory that holds them: chonkmap explain {dir}") });
    }
    // Shared bytes of a clone are known only with its partners.
    let shared_json = if share && !hard { "null".to_string() } else { shared.to_string() };
    let a = About { reclaim, uncertain: 0, shared_out: shared, alloc: l.alloc, logical: l.total, flags: l.flags, links: l.nlink, snapshots, whole: true, frees_now: if share || hard { None } else { Some(l.private) } };
    Ok(format!("{{\"schema\":1,\"command\":\"explain\",\"path\":{},\"kind\":\"file\",\"source\":\"live\",\"reclaimable\":{reclaim},\"reclaimable_max\":{max},\"allocated\":{},\"logical\":{},\"shared_outside\":{shared_json},\"files\":1,\"exact\":{}{}{},\"notes\":{}}}",
        esc(&String::from_utf8_lossy(path)), l.alloc, l.total, reclaim == max, flags_json(l.flags), live_json(l), notes(&a, more)))
}

/// One path of `explain PATH1 PATH2 ...`.
pub enum Part {
    /// A node of the scan.
    Node(u32),
    /// Below another path of the set (index into the list).
    Inside(usize),
    /// Not a record in the scan (a small file or a small directory): sizes from a live read.
    Loose { kind: &'static str, reclaim: u64, max: u64, alloc: u64, logical: u64 },
}

/// The bytes that a set of paths frees when all of them are deleted.
pub fn explain_set(t: &Tree, paths: &[Vec<u8>], parts: &[Part], source: &str) -> String {
    let set: Vec<u32> = parts.iter().filter_map(|p| if let Part::Node(i) = p { Some(*i) } else { None }).collect();
    let sh = shares(t, &set);
    let (mut lo, mut hi, mut alloc, mut logical, mut loose) = (0u64, 0u64, 0u64, 0u64, false);
    let mut rows = Vec::new();
    for (p, part) in paths.iter().zip(parts) {
        let path = esc(&String::from_utf8_lossy(p));
        rows.push(match part {
            Part::Node(i) => {
                let n = &t.nodes[*i as usize];
                lo += n.reclaim; hi += n.reclaim + n.uncertain; alloc += n.alloc; logical += n.logical;
                format!("{{\"path\":{path},\"kind\":\"{}\",{}{}}}", kind(n), node_sizes(n), flags_json(n.flags & !(F_DIR | F_FILE)))
            }
            Part::Inside(k) => format!("{{\"path\":{path},\"counted_in\":{}}}", esc(&String::from_utf8_lossy(&paths[*k]))),
            Part::Loose { kind, reclaim, max, alloc: a, logical: l } => {
                lo += reclaim; hi += max; alloc += a; logical += l; loose = true;
                format!("{{\"path\":{path},\"kind\":\"{kind}\",{},\"in_scan\":false}}", sizes(*reclaim, *a, *l, max - reclaim, 0))
            }
        });
    }
    let alone = lo;
    alloc = alloc.saturating_sub(sh.hard_dup);
    lo += sh.add; hi += sh.add + sh.add_soft;
    let (pj, mut notes) = partners_json(t, &sh, 0, true);
    if sh.add > 0 { notes.insert(0, format!("{} bytes become free only because these items are deleted together: they share those blocks with each other.", sh.add)); }
    if loose { notes.push("in_scan false: the scan has no record for this small item. It is counted with its own value, and its shared blocks are not known.".into()); }
    if t.hdr.snapshots > 0 { notes.push(format!("The volume has {} snapshot(s). Blocks that a snapshot holds become free only when the snapshot is deleted.", t.hdr.snapshots)); }
    format!("{{\"schema\":1,\"command\":\"explain\",\"source\":\"{source}\",\"scan_root\":{},\"scan_age_s\":{},\"together\":{{\"reclaimable\":{lo},\"reclaimable_max\":{hi},\"allocated\":{alloc},\"logical\":{logical},\"exact\":{}}},\"sum_of_items_alone\":{alone},\"items\":[\n{}\n]{pj},\"notes\":[{}]}}",
        esc(&String::from_utf8_lossy(t.root)), age(t), lo == hi, rows.join(",\n"), notes.iter().map(|x| esc(x)).collect::<Vec<_>>().join(","))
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
            s += &format!(",\"reconcile\":{{\"volume_used_at_scan\":{used},\"scanned_min\":{lo},\"scanned_max\":{hi},\"gap\":{gap},\"gap_pct\":{pct:.2},\"unscanned\":{},\"gap_causes\":\"{}\"}}", t.unscanned.len(),
                if gap >= 0 { "possible causes: snapshots, purgeable data, file system metadata, unscanned paths" } else if t.hdr.flags & HEADER_EXACT != 0 { "possible causes (the scan counted more than the volume uses): files changed during the scan, or the volume counts its blocks in a different way" } else { "possible causes (the scan counted more than the volume uses): files changed during the scan, or small clone files that were not mapped (scan with --exact)" });
        } else {
            s += ",\"reconcile\":null";
        }
    }
    if !s.contains("\"reconcile\":{") {
        if t.is_none() { s += ",\"reconcile\":null"; }
        s += &format!(",\"reconcile_hint\":{}", esc(&format!("The gap needs a scan of the volume root. Run: chonkmap scan {} --keep  (its result has the gap; volume then reads the kept scan)", live.mount)));
    }
    s + "}"
}
