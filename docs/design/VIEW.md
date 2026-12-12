# `view`: design proposal

Status: proposal (2026-11-18). Not built.

Copyright © 2026 Alex Sorokoletov. MIT License.

## 1. Goal

Give a person a graphical tree of a scan, with drill-down, at no token cost to the agent.
No data leaves the computer.

Today an agent runs `tree --json` and builds a page from the result (for example a Claude
artifact). This has two problems:

| Problem | Cause |
|---|---|
| Token cost | The full tree goes through the context of the agent. |
| Privacy | The names of files and directories go to a hosted page. |

With `view`, the tool writes the page itself. The agent receives only a short JSON line
with the path of the file. The agent does not read the tree.

## 2. Options that we examined

| | Option | Advantages | Disadvantages | Decision |
|---|---|---|---|---|
| A | `view`: one static HTML file. All data is in the file. No network. | No tokens. Works offline. No process stays alive. | The file must have a node budget. A full volume (5.5M entries) must be cut. | **v1** |
| B | `serve`: a local HTTP server. It reads the cache and makes pages on request. | Drill-down on a full volume with no limit. | A process stays alive. It needs a port. More attack surface. | Later, only if the node budget of A is a problem. |
| C | Terminal UI (like ncdu) | Good in a terminal. | No use to an agent. | No. |

## 3. Rules for the page

1. No JavaScript. No `<script>`, no inline event handlers (`on…=`).
2. No network. No `http://` or `https://` in the file. No fonts, images or styles from
   other places.
3. The tool never deletes files. The page has no delete function.
4. The page works on a phone and on a desktop, in light mode and in dark mode.

### 3.1 How drill-down works with no JavaScript

- The tool calculates the treemap layout in Rust (squarified layout). It writes each box as
  an SVG `<rect>` in an `<a href="#dID">` link.
- Each directory has one `<section id="dID">`. The CSS `:target` rule shows only the
  section that the URL names. With no fragment, the root section shows.
- Breadcrumbs and "up" links are plain anchors. The back button of the browser works.
- An SVG `<title>` on each box shows the sizes and flags on hover.
- A nested list of `<details><summary>` gives a tree that opens and closes with no script.

### 3.2 Responsive layout

A treemap has one aspect ratio. On a narrow screen the boxes become thin and the labels
become too small. Thus each section has two views of the same data. A CSS media query
selects one:

| Width | View |
|---|---|
| 700 px and more | SVG treemap with links in the boxes, and a list below it. |
| Less than 700 px | A ranked list of bars. The width of each bar is a CSS percentage. |

Both views use the same `#dID` anchors. The layout uses CSS grid. Colors come from tokens
with a `prefers-color-scheme` rule for dark mode.

### 3.3 Contents of each directory section

- Treemap or bar list of the children.
- Breadcrumbs to the root of the scan.
- A table of sizes: `reclaimable`, `reclaimable_max`, `allocated`, `logical`,
  `shared_outside`.
- Flags: clone, hard_link, sparse, compressed, dataless, unscanned, other_volume.
- The `rest` row and its parts (shared_between_children, small_files, not_shown).
- Share groups (`shared_inside`): the items in each group and the bytes that the group
  frees when all its items are deleted.

### 3.4 What is not possible with no JavaScript

| Function | Replacement in v1 |
|---|---|
| Select many items and show the bytes that they free together | Share groups with "frees together" values, calculated by the scan. For other sets: `chonkmap explain a b c`. |
| Change the metric on the page | `--by` selects the metric when the tool writes the file. |

## 4. Command

```
chonkmap view PATH [--nodes N] [--by M] [--depth D] [-o FILE] [--no-open]
```

| Option | Default | Meaning |
|---|---|---|
| `--nodes N` | 50000 | Largest number of items in the file. Each directory keeps a `rest` row, thus the sums stay correct. |
| `--by M` | reclaimable | Metric for the box sizes and the order: reclaimable, allocated or logical. |
| `--depth D` | no limit | Levels below PATH. The node budget applies first. |
| `-o FILE` | `./chonkmap-view-ID.html` | Path of the file. |
| `--no-open` | off | Do not open the file in the browser. |

The data comes from the kept scan or from a new scan, with the same rules as `tree`
(`--max-age`, `--cache`, `--no-cache`, `--threads`, `--background`, `--exact`).

`view` = the tree model of `tree` + a different renderer. There is no new data model and
no transform of the JSON output.

### 4.1 Output on stdout

```json
{"schema":1,"file":"./chonkmap-view-ID.html","nodes":48213,"total":123456789,"exact":true,"scan_root":"/Users/x/proj","scan_age_s":12}
```

The line is shorter than 300 bytes. It has no file names from the tree.

### 4.2 The file

The file holds names of files and directories. It follows the rules of a kept scan
(`--keep`):

- It goes to the current directory, in plain view.
- Mode 600. The open file is checked (no symlink, this user) before the write.
- `chonkmap clean` deletes it. A run of the tool in that directory deletes it after 24
  hours.

The tool writes the file only when the caller runs `view`. This agrees with the rule "no
file unless the caller asks".

## 5. Binary size

The release binary is 900 KB now. A Rust program that only prints "hello" is 302 KB with
the same release profile. The other 600 KB is our code, serde_json and blake3.

| Part | Size added |
|---|---|
| HTML and CSS template (`include_str!`) | about 5–10 KB |
| Treemap layout and HTML writer | about 10–40 KB |
| New crates | none |

Limit: the binary grows by less than 60 KB.

For option B (later): a server on `std::net::TcpListener` with a small GET handler adds
about 30 KB. `tiny_http` adds about 200–400 KB. axum and tokio add 1.5–3 MB and are
not acceptable.

### 5.1 Options for option B (later)

| Option | Default | Meaning |
|---|---|---|
| `--host H` | 127.0.0.1 | Address to listen on. Other addresses need `--allow-remote`. |
| `--port P` | 0 | 0 = a random free port. |
| (token) | random | A random token in the URL. A request without the token gets 403. |

Pages from the server also need no JavaScript: each click loads a new page.

## 6. Steps

1. Write the tests of section 7 (red).
2. Treemap layout: pure functions with unit tests.
3. HTML writer that takes the tree of `tree`.
4. `view` sub-command, file rules, `--help` text.
5. Check in browsers (section 7.2).
6. Amendment to SPEC.md: `view` in the agent surface (section 4).

## 7. Verification

### 7.1 Automatic tests

| Case | Check |
|---|---|
| No script | The file has no `<script` and no `on…=` attribute. |
| No network | The file has no `http://` and no `https://`. |
| Sums | For each directory: sum of the children + rest = the value of the directory. |
| Layout | Each box is inside its parent box. Boxes do not overlap. Area of a box is proportional to its size (±1%). |
| Links | Each `href="#…"` points to an `id` in the file. |
| Deterministic | Two runs on the same cache give the same bytes. |
| Agent output | Stdout is shorter than 300 bytes and has no names from the tree. |
| File rules | Mode 600. `clean` deletes the file. |
| Budget | The number of items in the file ≤ `--nodes`. |
| Binary | The release binary grows by less than 60 KB. |

### 7.2 Checks in browsers

Only on the fixture disk images and on small folders. Do not scan a full volume or a home
folder without the approval of the owner (see REPORT.md, the panic on 2026-11-16).

- Safari and Chrome.
- Widths 390 px and 1440 px. Light mode and dark mode.
- Go down 3 levels, then back with the back button and with the breadcrumbs.
- Contrast and accessibility: axe, with no serious findings.
- Screenshots of the four combinations go in the pull request.

### 7.3 Load

- With the default budget (50,000 items) the file is smaller than 15 MB.
- The browser shows the page in less than 2 s.
