//! Text output for people. It is a view of the JSON output: the same numbers, rounded.
use serde_json::Value;
use std::fmt::Write;

/// Decimal units, like Finder and `df -H`.
pub fn size(b: u64) -> String {
    const U: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 999.95 && i < U.len() - 1 { v /= 1000.0; i += 1; }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

/// 1331054 -> "1,331,054".
fn count(v: u64) -> String {
    let d = v.to_string();
    let mut t = String::new();
    for (i, c) in d.chars().enumerate() { if i > 0 && (d.len() - i) % 3 == 0 { t.push(','); } t.push(c); }
    t
}

fn plural(v: u64, word: &str) -> String { format!("{} {word}{}", count(v), if v == 1 { "" } else { "s" }) }

fn signed(d: i64) -> String { format!("{}{}", if d < 0 { "-" } else { "+" }, size(d.unsigned_abs())) }

fn age(s: u64) -> String {
    match s {
        0..=89 => format!("{s} s"),
        90..=5399 => format!("{} min", s / 60),
        5400..=172_799 => format!("{} h", s / 3600),
        _ => format!("{} days", s / 86400),
    }
}

fn n(v: &Value, k: &str) -> u64 { v[k].as_u64().unwrap_or(0) }
fn s<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or("") }

/// "12.6 MB", or "4.2 – 12.6 MB"-like range when the value is not exact.
fn reclaim(v: &Value) -> String {
    let lo = n(v, "reclaimable");
    match v["reclaimable_max"].as_u64() { Some(hi) if hi > lo => format!("{} to {}", size(lo), size(hi)), _ => size(lo) }
}

/// Name with "/" for a directory, flags, and the shared bytes.
fn label(v: &Value, name: &str) -> String {
    let mut t = name.to_string();
    if s(v, "kind") == "dir" && !t.ends_with('/') { t.push('/'); }
    if let Some(f) = v["flags"].as_array() {
        let f: Vec<&str> = f.iter().filter_map(|x| x.as_str()).collect();
        if !f.is_empty() { let _ = write!(t, "  [{}]", f.join(", ")); }
    }
    if n(v, "shared_outside") > 0 { let _ = write!(t, "  ({} shared outside)", size(n(v, "shared_outside"))); }
    t
}

fn row(out: &mut String, v: &Value, name: &str) {
    let _ = writeln!(out, "{:>11}  {:>9}  {}", size(n(v, "reclaimable")), size(n(v, "allocated")), label(v, name));
}

const HEAD: &str = "RECLAIMABLE  ALLOCATED  PATH\n";

fn top(v: &Value, out: &mut String) {
    let _ = writeln!(out, "{}   sorted by {}, scan is {} old", s(v, "base"), s(v, "by"), age(n(v, "scan_age_s")));
    out.push_str(HEAD);
    for it in v["items"].as_array().into_iter().flatten() { row(out, it, s(it, "path")); }
    let _ = writeln!(out, "Shown: {} of {}", size(n(v, "shown")), size(n(v, "total")));
    notes(v, out);
}

/// "8388608 bytes" -> "8.4 MB", and "between 0 and 8388608 bytes" -> "between 0 B and 8.4 MB".
fn units(note: &str) -> String {
    let w: Vec<&str> = note.split(' ').collect();
    let num = |k: usize| w.get(k).and_then(|x| x.parse::<u64>().ok());
    let unit = |k: usize| w.get(k).is_some_and(|x| x.starts_with("bytes"));
    let mut t: Vec<String> = Vec::with_capacity(w.len());
    let mut k = 0;
    while k < w.len() {
        match num(k) {
            Some(b) if unit(k + 1) => { t.push(format!("{}{}", size(b), &w[k + 1][5..])); k += 2; }
            Some(b) if w.get(k + 1) == Some(&"and") && num(k + 2).is_some() && unit(k + 3) => { t.push(size(b)); k += 1; }
            _ => { t.push(w[k].to_string()); k += 1; }
        }
    }
    t.join(" ")
}

fn notes(v: &Value, out: &mut String) {
    for x in v["notes"].as_array().into_iter().flatten().filter_map(|x| x.as_str()) { let _ = writeln!(out, "Note: {}", units(x)); }
}

fn tree_rows(v: &Value, name: &str, depth: usize, out: &mut String) {
    row(out, v, &format!("{}{}", "  ".repeat(depth), name));
    let Some(ch) = v["children"].as_array() else { return };
    for c in ch { tree_rows(c, s(c, "name"), depth + 1, out); }
    let r = &v["rest"];
    if r.is_object() {
        let mut what: Vec<String> = Vec::new();
        if n(r, "not_shown") > 0 { what.push(format!("{} not shown: {}", plural(n(r, "not_shown"), "item"), size(n(r, "not_shown_bytes")))); }
        if n(r, "shared_between_children") > 0 { what.push(format!("shared between the items above: {}", size(n(r, "shared_between_children")))); }
        if n(r, "small_files") > 0 { what.push(format!("small files: {}", size(n(r, "small_files")))); }
        let _ = writeln!(out, "{:>11}  {:>9}  {}(rest: {})", size(n(r, "bytes")), "", "  ".repeat(depth + 1), what.join(", "));
    }
}

fn tree(v: &Value, out: &mut String) {
    let _ = writeln!(out, "Sorted by {}, scan is {} old", s(v, "by"), age(n(v, "scan_age_s")));
    out.push_str(HEAD);
    tree_rows(v, s(v, "path"), 0, out);
}

fn volume_lines(v: &Value, out: &mut String) {
    let _ = writeln!(out, "Volume {}: container {}, free {}, used by this volume {}, snapshots {}",
        s(v, "mount"), size(n(v, "container_size")), size(n(v, "container_free")), size(n(v, "volume_used")),
        v["snapshots"].as_i64().map_or("unknown".into(), |x| x.to_string()));
    let r = &v["reconcile"];
    if r.is_object() {
        let _ = writeln!(out, "The scan explains {} of {}. Gap: {} ({}%) = {}.",
            size(n(r, "scanned_max")), size(n(r, "volume_used_at_scan")), size(n(r, "gap")), r["gap_pct"], s(r, "gap_causes"));
    } else if let Some(h) = v["reconcile_hint"].as_str() { let _ = writeln!(out, "{h}"); }
}

fn scan(v: &Value, out: &mut String) {
    let (root, sc) = (&v["root"], &v["scan"]);
    let _ = writeln!(out, "Scanned {}: {} entries, {} directories in {:.1} seconds ({})",
        s(root, "path"), count(n(sc, "entries")), count(n(sc, "dirs")), n(sc, "elapsed_ms") as f64 / 1000.0, plural(n(sc, "threads"), "thread"));
    let _ = writeln!(out, "Reclaimable  {}{}", reclaim(root), if root["exact"] == true { "" } else { "  (a range: see --help, NOTES)" });
    let _ = writeln!(out, "Allocated    {}   (same as du)", size(n(root, "allocated")));
    let _ = writeln!(out, "Logical      {}   in {}", size(n(root, "logical")), plural(n(root, "files"), "file"));
    volume_lines(&v["volume"], out);
    let un = &v["unscanned"];
    if n(un, "count") > 0 {
        let _ = writeln!(out, "Not read: {}. Give the terminal Full Disk Access to read them. First ones:", plural(n(un, "count"), "path"));
        for p in un["paths"].as_array().into_iter().flatten().take(5) { let _ = writeln!(out, "  {}  ({})", s(p, "path"), s(p, "reason")); }
    }
    let top = v["top"].as_array().map(|a| a.as_slice()).unwrap_or(&[]);
    if !top.is_empty() {
        out.push_str("Largest items:\n");
        for it in top { let _ = writeln!(out, "{:>11}  {}", size(n(it, "reclaimable")), label(it, s(it, "path"))); }
    }
    if v["cache"].is_object() {
        match v["cache"]["fresh_for_s"].as_u64() {
            Some(f) => { let _ = writeln!(out, "Saved. top, tree and explain use it for {}, then they scan again.", age(f)); }
            None => out.push_str("Saved. top, tree and explain use it until you run scan again.\n"),
        }
        let _ = writeln!(out, "File: {}", s(&v["cache"], "path"));
        let _ = writeln!(out, "It holds names of your files and directories. Delete it when you are done: chonkmap clean");
    } else {
        out.push_str("Not saved: no file was written. To save the scan for queries: add --keep\n");
    }
    out.push_str("Next: chonkmap top PATH, chonkmap tree PATH, chonkmap explain PATH\n");
}

fn shared_with(v: &Value, out: &mut String) {
    let Some(p) = v["shared_with"].as_array() else { return };
    out.push_str("Shares blocks with:\n");
    for it in p { let _ = writeln!(out, "{:>11}  {}", size(n(it, "bytes")), s(it, "path")); }
    if n(v, "shared_with_more") > 0 { let _ = writeln!(out, "{:>11}  and {} more", "", count(n(v, "shared_with_more"))); }
}

/// `explain PATH1 PATH2 ...`: the value of the set.
fn explain_set(v: &Value, out: &mut String) {
    let t = &v["together"];
    let _ = writeln!(out, "Deleted together, these items free {}  (each one alone: {} in sum)", reclaim(t), size(n(v, "sum_of_items_alone")));
    out.push_str(HEAD);
    for it in v["items"].as_array().into_iter().flatten() {
        if it["counted_in"].is_string() { let _ = writeln!(out, "{:>11}  {:>9}  {}  (inside {})", "", "", s(it, "path"), s(it, "counted_in")); }
        else { row(out, it, s(it, "path")); }
    }
    shared_with(v, out);
    let _ = writeln!(out, "Source          {}, scan is {} old", s(v, "source"), age(n(v, "scan_age_s")));
    notes(v, out);
}

fn explain(v: &Value, out: &mut String) {
    if v["together"].is_object() { return explain_set(v, out); }
    let _ = writeln!(out, "{}", label(v, s(v, "path")));
    let _ = writeln!(out, "Reclaimable     {}", reclaim(v));
    let _ = writeln!(out, "Allocated       {}", size(n(v, "allocated")));
    let _ = writeln!(out, "Logical         {}", size(n(v, "logical")));
    if n(v, "files") > 1 { let _ = writeln!(out, "Files           {}", n(v, "files")); }
    let live = &v["live"];
    if live.is_object() {
        if let Some(f) = live["frees_now"].as_u64() { let _ = writeln!(out, "Frees at once   {}", size(f)); }
        if n(live, "links") > 1 { let _ = writeln!(out, "Hard links      {}", n(live, "links")); }
        if n(live, "clones") > 1 { let _ = writeln!(out, "Clones          {}", n(live, "clones")); }
    }
    let src = s(v, "source");
    if src == "cache" { let _ = writeln!(out, "Source          cache, scan is {} old", age(n(v, "scan_age_s"))); }
    else if !src.is_empty() { let _ = writeln!(out, "Source          {src}"); }
    shared_with(v, out);
    if let Some(g) = v["shared_inside"].as_array() {
        out.push_str("Groups inside that share blocks (a group frees its bytes when all its items are deleted):\n");
        for it in g {
            let p: Vec<&str> = it["paths"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            let more = n(it, "items").saturating_sub(p.len() as u64);
            let _ = writeln!(out, "{:>11}  {}{}", size(n(it, "bytes")), p.join(", "), if more > 0 { format!(", and {} more", count(more)) } else { String::new() });
        }
        if n(v, "shared_inside_more") > 0 { let _ = writeln!(out, "{:>11}  and {} more", "", plural(n(v, "shared_inside_more"), "group")); }
    }
    notes(v, out);
}

fn dupes(v: &Value, out: &mut String) {
    let g = v["groups"].as_array().map(|a| a.as_slice()).unwrap_or(&[]);
    let _ = writeln!(out, "{}: {} of {} and larger, {} with the size of another file. Read: {} (budget {}).",
        s(v, "path"), plural(n(v, "files"), "file"), size(n(v, "min_size")), count(n(v, "candidates")), size(n(v, "read_bytes")), size(n(v, "read_budget")));
    if g.is_empty() { out.push_str("No files with equal content were found.\n"); }
    else { let _ = writeln!(out, "Wasted by copies: {}", size(n(v, "wasted"))); }
    for it in g {
        let _ = writeln!(out, "{:>11}  {} copies of {} ({})", size(n(it, "wasted")), n(it, "copies"), size(n(it, "size")), s(it, "certainty"));
        for p in it["paths"].as_array().into_iter().flatten().filter_map(|x| x.as_str()) { let _ = writeln!(out, "{:>11}  {p}", ""); }
        if n(it, "paths_more") > 0 { let _ = writeln!(out, "{:>11}  and {} more", "", count(n(it, "paths_more"))); }
    }
    if n(v, "groups_more") > 0 { let _ = writeln!(out, "And {} more.", plural(n(v, "groups_more"), "group")); }
    let nc = &v["not_checked"];
    if n(nc, "groups") > 0 { let _ = writeln!(out, "Not checked: {} ({}).", plural(n(nc, "groups"), "group"), size(n(nc, "bytes"))); }
    if n(nc, "files_not_read") > 0 { let _ = writeln!(out, "Not read: {}.", plural(n(nc, "files_not_read"), "file")); }
    if n(nc, "dirs_not_read") > 0 { let _ = writeln!(out, "Not read by the scan: {}.", plural(n(nc, "dirs_not_read"), "path")); }
    notes(v, out);
}

fn diff(v: &Value, out: &mut String) {
    let d = &v["delta"];
    let _ = writeln!(out, "Change from {} to {}", s(&v["old"], "path"), s(&v["new"], "path"));
    let _ = writeln!(out, "Reclaimable {}, allocated {}, logical {}, files {:+}",
        signed(d["reclaimable"].as_i64().unwrap_or(0)), signed(d["allocated"].as_i64().unwrap_or(0)), signed(d["logical"].as_i64().unwrap_or(0)), d["files"].as_i64().unwrap_or(0));
    let _ = writeln!(out, "{:>11}  {:>9}  {:>9}  PATH   (sorted by {})", "CHANGE", "OLD", "NEW", s(v, "by"));
    for it in v["items"].as_array().into_iter().flatten() {
        let st = s(it, "status");
        let _ = writeln!(out, "{:>11}  {:>9}  {:>9}  {}{}", signed(it["delta"].as_i64().unwrap_or(0)), size(n(it, "old")), size(n(it, "new")),
            label(it, s(it, "path")), if st.is_empty() || st == "changed" { String::new() } else { format!("  ({st})") });
    }
}

/// A file name can hold control characters (escape sequences, line breaks). On a terminal they
/// can change or hide the output. Each one becomes "?" in all strings of the result.
fn clean(v: &mut Value) {
    match v {
        Value::String(t) => if t.chars().any(char::is_control) { *t = t.chars().map(|c| if c.is_control() { '?' } else { c }).collect(); },
        Value::Array(a) => a.iter_mut().for_each(clean),
        Value::Object(o) => o.values_mut().for_each(clean),
        _ => {}
    }
}

/// Text for one JSON result of this tool. Text that is not such a result comes back unchanged.
pub fn render(json: &str) -> String {
    let Ok(mut v) = serde_json::from_str::<Value>(json) else { return json.to_string() };
    clean(&mut v);
    let mut out = String::new();
    if let Some(e) = v["error"].as_str() {
        let _ = writeln!(out, "error: {e}");
        if let Some(h) = v["hint"].as_str() { let _ = writeln!(out, "hint: {h}"); }
        return out;
    }
    let r = &v["rescanned"];
    if r.is_object() { let _ = writeln!(out, "The cache was {} old (limit {}): scanned again in {:.1} seconds.", age(n(r, "old_age_s")), age(n(r, "max_age_s")), n(r, "scan_ms") as f64 / 1000.0); }
    if v["scanned"].is_object() { let _ = writeln!(out, "Scanned now in {:.1} seconds.", n(&v["scanned"], "scan_ms") as f64 / 1000.0); }
    let st = &v["stale"];
    if st.is_object() { let _ = writeln!(out, "Warning: this scan is {} old. Deleted or new files are not in it. {}", age(n(st, "age_s")), s(st, "hint")); }
    match s(&v, "command") {
        "scan" => scan(&v, &mut out),
        "top" => top(&v, &mut out),
        "tree" => tree(&v, &mut out),
        "explain" => explain(&v, &mut out),
        "diff" => diff(&v, &mut out),
        "volume" => volume_lines(&v, &mut out),
        "dupes" => dupes(&v, &mut out),
        "batch" => {
            for r in v["results"].as_array().into_iter().flatten() { out.push('\n'); out.push_str(&render(&r.to_string())); }
        }
        "clean" => { let _ = writeln!(out, "Deleted {} ({}).", plural(n(&v, "deleted"), "kept scan file"), size(n(&v, "bytes"))); }
        _ => return json.to_string(),
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn control_characters_in_names_do_not_reach_the_terminal() {
        let json = r#"{"schema":1,"command":"top","base":"/x\u001b[2J","by":"reclaimable","scan_age_s":1,"total":5,"shown":5,"items":[
            {"path":"a\u001b[31mred\u009b1mb\nfake line\r","kind":"file","reclaimable":5,"allocated":5,"logical":5,"flags":["cl\u0007one"]}]}"#;
        let t = super::render(json);
        assert!(t.contains("a?[31mred?1mb?fake line?"), "{t:?}");
        assert!(!t.chars().any(|c| c.is_control() && c != '\n'), "{t:?}");
        assert_eq!(t.lines().count(), 4, "{t:?}");
    }
}
