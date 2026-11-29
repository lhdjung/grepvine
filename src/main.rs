use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, HighlightSpacing, List, ListItem, ListState, Padding, Paragraph, Wrap,
};
use ratatui::{DefaultTerminal, Frame};
use regex::{Regex, RegexBuilder};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(100);
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(50);
/// Preview wait while results stream in and re-sort, so the top row changing doesn't restart it.
const PREVIEW_SETTLE: Duration = Duration::from_millis(300);
/// How long notes like "opened x" stay in the footer (errors stay until the next search).
const MESSAGE_TIME: Duration = Duration::from_secs(3);
/// Max matching lines rga returns for one preview.
const PREVIEW_MAX_MATCHES: &str = "300";
/// Max files listed in a directory's preview.
const PREVIEW_MAX_FILES: usize = 1000;
/// File list width in percent of the window: default and limits.
const SPLIT: (u16, u16, u16) = (40, 15, 85);
const USAGE: &str = "\
usage: grepvine [-c|--contents] [-n|--names] [-b|--both] [--] [query...]
  -c, --contents  search file contents (default)
  -n, --names     search file names
  -b, --both      search both, same as -c -n (name search also finds directories)
  -a, --all       include ignored and hidden files (.git stays out)
  --sort KEY      hits (default), name, path, type, modified or size
  -r, --reverse   reverse the sort order
  --theme NAME    grape (default), lagoon, vintage or brass (also $GREPVINE_THEME)
A query ending in / finds directories only by name, e.g. plan/ (/ alone: all of them).
In the TUI, Tab / Shift-Tab (or a click) switch modes, Ctrl-O toggles --all,
Ctrl-S cycles the sort order, Ctrl-R reverses it, and Ctrl-T cycles themes.
Sort order and theme are remembered in ~/.config/grepvine/.";

/// Colors by role. Truecolor; downsampled to xterm-256 where COLORTERM doesn't say truecolor.
#[derive(Clone, Copy)]
struct Theme {
    name: &'static str,
    accent: Color,    // prompt, active mode, selection bar, brand
    hit: Color,       // matches: matching names, line numbers of hit lines
    mark: (Color, Color), // hit highlights in the preview: (text, background)
    title: Color,     // title pill background
    title_fg: Color,  // title pill text
    border: Color,
    secondary: Color, // secondary text
    muted: Color,     // directories, line numbers
    count: Color,     // hit counts
    selected: Color,  // selected row background
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Built-in themes; the first is the default.
const THEMES: [Theme; 4] = [
    Theme {
        name: "grape", // deep purple and soft violet, matches in red like rga
        accent: rgb(0xB49CFF),
        hit: rgb(0xFF5C6C),
        mark: (rgb(0xFF6B78), rgb(0x4C1430)),
        title: rgb(0x4A2A8A),
        title_fg: rgb(0xEFE6FF),
        border: rgb(0x46377A),
        secondary: rgb(0xD2C8F5),
        muted: rgb(0x8C82B4),
        count: rgb(0xA99BE0),
        selected: rgb(0x2E1F57),
    },
    Theme {
        name: "lagoon", // sky blue with amber
        accent: rgb(0x7DD3FC),
        hit: rgb(0xFDE68A),
        mark: (INK, rgb(0xFDE68A)),
        title: rgb(0x2F5FA8),
        title_fg: rgb(0xEEF2FF),
        border: rgb(0x3E5577),
        secondary: rgb(0xBFD7F2),
        muted: rgb(0x7F98B5),
        count: rgb(0xFCD34D),
        selected: rgb(0x1E3A5F),
    },
    Theme {
        name: "vintage", // wine, coral and gold
        accent: rgb(0xFF9F6B),
        hit: rgb(0xFFD866),
        mark: (INK, rgb(0xFFD866)),
        title: rgb(0x8C3B4A),
        title_fg: rgb(0xFFE9DE),
        border: rgb(0x6B4A4F),
        secondary: rgb(0xF2D3C4),
        muted: rgb(0xA88A85),
        count: rgb(0xFFD866),
        selected: rgb(0x4A2A33),
    },
    Theme {
        name: "brass", // gold on slate teal
        accent: rgb(0xE9C46A),
        hit: rgb(0xF4A261),
        mark: (INK, rgb(0xF4A261)),
        title: rgb(0x2A5D6B),
        title_fg: rgb(0xEAF4F4),
        border: rgb(0x3D5A66),
        secondary: rgb(0xCDE3E3),
        muted: rgb(0x86A3AB),
        count: rgb(0xE9C46A),
        selected: rgb(0x1F3A44),
    },
];
const INK: Color = rgb(0x1C1B22); // text on light pills
const RED: Color = rgb(0xFF6B6B); // errors

/// Nearest xterm-256 color-cube entry, for terminals without truecolor.
/// The grey ramp (232–255) is used where it's closer, so dark tints don't turn into navy or olive.
fn to_256(c: Color) -> Color {
    let Color::Rgb(r, g, b) = c else { return c };
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let q = |v: u8| if v < 48 { 0 } else if v < 115 { 1 } else { (v - 35) / 40 };
    let (qr, qg, qb) = (q(r), q(g), q(b));
    let dist = |(x, y, z): (i32, i32, i32)| {
        (x - r as i32).pow(2) + (y - g as i32).pow(2) + (z - b as i32).pow(2)
    };
    let cube = (LEVELS[qr as usize], LEVELS[qg as usize], LEVELS[qb as usize]);
    let grey = ((r as i32 + g as i32 + b as i32) / 3 - 3).clamp(0, 230) / 10; // levels 8, 18, …, 238
    let level = 8 + 10 * grey;
    if dist((level, level, level)) < dist(cube) {
        Color::Indexed(232 + grey as u8)
    } else {
        Color::Indexed(16 + 36 * qr + 6 * qg + qb)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Contents,
    Names,
    Both,
}

const MODES: [Mode; 3] = [Mode::Contents, Mode::Names, Mode::Both];

impl Mode {
    fn cycle(self, step: usize) -> Self {
        MODES[(MODES.iter().position(|&m| m == self).unwrap() + step) % MODES.len()]
    }
    fn label(self) -> &'static str {
        match self {
            Mode::Contents => "Contents",
            Mode::Names => "Names",
            Mode::Both => "Both",
        }
    }
    fn contents(self) -> bool {
        self != Mode::Names
    }
    fn names(self) -> bool {
        self != Mode::Contents
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Sort {
    Hits,
    Name,
    Path,
    Type,
    Modified,
    Size,
}

const SORTS: [Sort; 6] = [Sort::Hits, Sort::Name, Sort::Path, Sort::Type, Sort::Modified, Sort::Size];

impl Sort {
    fn label(self) -> &'static str {
        match self {
            Sort::Hits => "hits",
            Sort::Name => "name",
            Sort::Path => "path",
            Sort::Type => "type",
            Sort::Modified => "modified",
            Sort::Size => "size",
        }
    }
}

struct FileHit {
    path: String,
    /// Content hits (0 if the file only matched by name).
    hits: u64,
    name_match: bool,
    /// A directory (found by name search).
    dir: bool,
    size: u64,
    modified: SystemTime,
}

/// A finished search, kept per mode so switching back restores it instantly.
struct Cached {
    query: String,
    files: Vec<FileHit>,
    selected: Option<String>,
}

struct PreviewLine {
    number: Option<u64>,
    text: String,
    /// Byte ranges of the hits in `text`.
    hits: Vec<(usize, usize)>,
}

enum Msg {
    Found(FileHit),
    Preview(PreviewLine),
    Info(String),
    /// What rga said on stderr (see `telling_line`).
    Error(String),
    Done,
}

/// A child process; dropping it kills its whole process group (rga → rg → rga-preproc).
struct Group(Child);

/// Process groups of the running children, for `on_quit_signal`.
// ponytail: 8 slots, at most 3 groups run at once; a 9th would go unregistered.
static GROUPS: [AtomicI32; 8] = [const { AtomicI32::new(0) }; 8];

impl Group {
    fn new(child: Child) -> Self {
        let pid = child.id() as i32;
        let _ = GROUPS.iter().find(|s| s.compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst).is_ok());
        Group(child)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let pid = self.0.id() as i32;
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        // Unregistered only now, before the pid is reaped and could be reused.
        let _ = GROUPS.iter().find(|s| s.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok());
        let _ = self.0.wait();
    }
}

struct App {
    query: String,
    /// Byte offset of the cursor in `query`.
    cursor: usize,
    /// The query the current results belong to.
    searched: String,
    mode: Mode,
    files: Vec<FileHit>,
    /// path -> index into `files`, to merge name and content hits.
    index: HashMap<String, usize>,
    list: ListState,
    /// The user moved the selection; keep it on that file while results stream in and get re-sorted.
    touched: bool,
    /// Results arrived since the last sort; re-sorting waits for `sort_cost` (see `receive`).
    unsorted: bool,
    sorted_at: Instant,
    sort_cost: Duration,
    sort: Sort,
    reverse: bool,
    /// Include ignored and hidden files (--all / Ctrl-O).
    all: bool,
    all_rect: Rect,
    cache: [Option<Cached>; 3],
    /// Every search/preview job gets a fresh id; messages from older jobs are dropped.
    next_id: u64,
    search_id: u64,
    searches: Vec<Group>,
    /// Search processes of the current search that haven't finished yet.
    pending: usize,
    search_due: Option<Instant>,
    /// rga's error for the current search, shown if it finds nothing.
    search_error: Option<String>,
    /// Footer message: text, color, and when it was shown if it's a note that expires.
    message: Option<(String, Color, Option<Instant>)>,
    preview_id: u64,
    preview_error: Option<String>,
    preview_path: Option<String>,
    preview_due: Option<Instant>,
    preview_proc: Option<Group>,
    preview: Vec<PreviewLine>,
    preview_loading: bool,
    preview_scroll: u16,
    info: String,
    /// Index into THEMES.
    theme: usize,
    truecolor: bool,
    /// File list width in percent.
    split: u16,
    dragging: bool,
    // Screen areas from the last draw, for mouse handling.
    body: Rect,
    list_area: Rect,
    list_inner: Rect,
    preview_area: Rect,
    pills: Vec<(Rect, Mode)>,
    sort_rect: Rect,
    tx: Sender<(u64, Msg)>,
    rx: Receiver<(u64, Msg)>,
}

impl App {
    fn new(query: String, mode: Mode) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            cursor: query.len(),
            query,
            searched: String::new(),
            mode,
            files: Vec::new(),
            index: HashMap::new(),
            list: ListState::default(),
            touched: false,
            unsorted: false,
            sorted_at: Instant::now(),
            sort_cost: Duration::ZERO,
            sort: Sort::Hits,
            reverse: false,
            all: false,
            all_rect: Rect::default(),
            cache: Default::default(),
            next_id: 0,
            search_id: 0,
            searches: Vec::new(),
            pending: 0,
            search_due: None,
            search_error: None,
            message: None,
            preview_id: 0,
            preview_error: None,
            preview_path: None,
            preview_due: None,
            preview_proc: None,
            preview: Vec::new(),
            preview_loading: false,
            preview_scroll: 0,
            info: String::new(),
            theme: 0,
            truecolor: std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit"),
            split: SPLIT.0,
            dragging: false,
            body: Rect::default(),
            list_area: Rect::default(),
            list_inner: Rect::default(),
            preview_area: Rect::default(),
            pills: Vec::new(),
            sort_rect: Rect::default(),
            tx,
            rx,
        }
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn selected(&self) -> Option<&FileHit> {
        self.list.selected().and_then(|i| self.files.get(i))
    }

    /// A note in the footer that goes away after MESSAGE_TIME.
    fn notify(&mut self, text: String) {
        self.message = Some((text, THEMES[self.theme].accent, Some(Instant::now())));
    }

    /// An error in the footer; stays until the next search.
    fn error(&mut self, text: String) {
        self.message = Some((text, RED, None));
    }

    /// Clears an expired note; true if it did (the footer needs a redraw).
    fn expire_message(&mut self) -> bool {
        let expired = self.message.as_ref().is_some_and(|m| m.2.is_some_and(|t| t.elapsed() >= MESSAGE_TIME));
        if expired {
            self.message = None;
        }
        expired
    }

    fn start_search(&mut self) {
        self.searches.clear(); // kills the previous search
        self.search_due = None; // e.g. Tab right after typing: this search covers the typing
        self.search_id = self.new_id();
        self.pending = 0;
        self.searched = self.query.clone();
        self.files.clear();
        self.index.clear();
        self.list.select(None);
        self.touched = false;
        self.message = None;
        self.search_error = None;
        self.preview_path = None;
        self.start_preview(); // clears it, as nothing is selected
        if self.query.is_empty() {
            return;
        }
        // A trailing / limits name search to folders (an escaped \/ is just a slash).
        let folders = self.query.ends_with('/') && !self.query.ends_with("\\/");
        let name_query = if folders { &self.query[..self.query.len() - 1] } else { &self.query };
        // Validate the regex once for both modes; rga's own errors go to /dev/null.
        let re = match name_regex(name_query) {
            Ok(re) => re,
            Err(e) => {
                let msg = e.to_string();
                self.error(msg.lines().last().unwrap_or(&msg).to_string());
                return;
            }
        };
        let id = self.search_id;
        if self.mode.contents() {
            let mut cmd = self.command("rga");
            cmd.args(["--json", "--", &self.query]);
            let job = self.spawn(id, cmd, parse_end);
            self.searches.extend(job);
        }
        if self.mode.names() {
            let mut cmd = self.command("rg");
            cmd.arg("--files");
            let mut seen = HashSet::new();
            let job = self.spawn(id, cmd, move |path| name_matches(&re, folders, path, &mut seen));
            self.searches.extend(job);
        }
        self.pending = self.searches.len();
    }

    /// `rga` or `rg`, with `--all` applied.
    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        if self.all {
            cmd.args(["--no-ignore", "--hidden", "--glob=!.git"]);
        }
        cmd
    }

    /// Runs `cmd` and sends whatever `parse` picks out of its output lines, then `Done`.
    /// A `Done` from `parse` ends the job early (the process dies of SIGPIPE).
    fn spawn<I: IntoIterator<Item = Msg>>(
        &mut self,
        id: u64,
        mut cmd: Command,
        mut parse: impl FnMut(&str) -> I + Send + 'static,
    ) -> Option<Group> {
        // rga's stderr says why a search or preview came up empty; rg's only lists unreadable dirs.
        let rga = cmd.get_program() == "rga";
        let spawned = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(if rga { Stdio::piped() } else { Stdio::null() })
            .process_group(0)
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                let prog = cmd.get_program().to_string_lossy().into_owned();
                self.error(format!("failed to run {prog}: {e}"));
                return None;
            }
        };
        if let Some(stderr) = child.stderr.take() {
            let tx = self.tx.clone();
            thread::spawn(move || {
                if let Some(line) = telling_line(BufReader::new(stderr)) {
                    let _ = tx.send((id, Msg::Error(format!("rga: {line}"))));
                }
            });
        }
        let stdout = child.stdout.take().expect("stdout is piped");
        let tx = self.tx.clone();
        thread::spawn(move || {
            // A line that isn't UTF-8 is skipped, not the end of the output (only `rg --files`
            // prints raw bytes). ponytail: so non-UTF-8 file names aren't found by name; that
            // needs byte paths throughout.
            for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
                let Ok(line) = std::str::from_utf8(&line) else { continue };
                for msg in parse(line) {
                    let done = matches!(msg, Msg::Done);
                    if tx.send((id, msg)).is_err() || done {
                        return;
                    }
                }
            }
            let _ = tx.send((id, Msg::Done));
        });
        Some(Group::new(child))
    }

    /// Starts a new preview once the selection has rested for PREVIEW_DEBOUNCE (PREVIEW_SETTLE
    /// while results stream in and the untouched top row keeps changing). True if it started one.
    fn sync_preview(&mut self) -> bool {
        if self.selected().map(|f| &f.path) != self.preview_path.as_ref() {
            self.preview_path = self.selected().map(|f| f.path.clone());
            self.preview_due = Some(Instant::now());
        }
        let wait = if self.touched || self.pending == 0 { PREVIEW_DEBOUNCE } else { PREVIEW_SETTLE };
        let due = self.preview_due.is_some_and(|t| t.elapsed() >= wait);
        if due {
            self.start_preview();
        }
        due
    }

    fn start_preview(&mut self) {
        self.preview_due = None;
        self.preview_proc = None;
        self.preview_id = self.new_id();
        self.preview_error = None;
        self.preview.clear();
        self.preview_scroll = 0;
        self.preview_loading = false;
        self.info.clear();
        let Some(f) = self.selected() else { return };
        let (path, hits) = (f.path.clone(), f.hits);
        let id = self.preview_id;

        if f.dir {
            // The files inside, as name search sees them (the info is set once the listing is done).
            let mut cmd = self.command("rg");
            cmd.args(["--files", "--sort=path", "--", &path]);
            let prefix = format!("{path}/");
            let mut n = 0u64;
            self.preview_proc = self.spawn(id, cmd, move |file| {
                n += 1;
                if n > PREVIEW_MAX_FILES as u64 {
                    return vec![Msg::Info(format!("{PREVIEW_MAX_FILES}+ files")), Msg::Done];
                }
                let text = file.strip_prefix(&prefix).unwrap_or(file).to_string();
                vec![Msg::Preview(PreviewLine { number: Some(n), text, hits: vec![] })]
            });
            self.preview_loading = self.preview_proc.is_some();
            return;
        }

        let mut cmd = Command::new("rga");
        cmd.args(["--json", "-n", "-m", PREVIEW_MAX_MATCHES]);
        if hits > 0 {
            cmd.args(["-C", "3", "--", &self.searched]); // hits with context
        } else {
            cmd.args(["-e", "^", "--"]); // name-only match: start of the (extracted) text
        }
        cmd.arg(&path);
        self.preview_proc = self.spawn(id, cmd, parse_preview);
        self.preview_loading = self.preview_proc.is_some();

        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send((id, Msg::Info(file_info(&path))));
        });
    }

    /// Takes in what the jobs sent. True if anything changed (the screen needs a redraw).
    fn receive(&mut self) -> bool {
        let (mut changed, mut new_files) = (false, false);
        while let Ok((id, msg)) = self.rx.try_recv() {
            if id == self.search_id {
                changed = true;
                match msg {
                    Msg::Found(hit) => {
                        self.add(hit);
                        new_files = true;
                    }
                    Msg::Done => self.pending -= 1,
                    Msg::Error(e) => self.search_error = Some(e),
                    _ => {}
                }
            } else if id == self.preview_id {
                changed = true;
                match msg {
                    Msg::Preview(line) => self.preview.push(line),
                    Msg::Info(info) => self.info = info,
                    Msg::Error(e) => self.preview_error = Some(e),
                    Msg::Done => {
                        self.preview_loading = false;
                        if self.info.is_empty() && self.selected().is_some_and(|f| f.dir) {
                            let n = self.preview.len(); // else it's "1000+ files" already
                            self.info = format!("{n} file{}", if n == 1 { "" } else { "s" });
                        }
                    }
                    _ => {}
                }
            }
        }
        // A search that found nothing because rga failed (e.g. pdftotext missing): say why.
        // The error may arrive after Done, so this is checked on every call.
        if self.pending == 0
            && self.files.is_empty()
            && let Some(e) = self.search_error.take()
        {
            self.error(e);
            changed = true;
        }
        // New results are appended unsorted. With many results a full sort per frame would make
        // typing lag, so while a search runs, re-sort only after 4x the last sort's cost.
        self.unsorted |= new_files;
        if self.unsorted && (self.pending == 0 || self.sorted_at.elapsed() >= self.sort_cost * 4) {
            self.sort_files();
            changed = true;
        }
        changed
    }

    /// Adds a result, merging name and content hits for the same file.
    fn add(&mut self, hit: FileHit) {
        match self.index.get(&hit.path) {
            Some(&i) => {
                let f = &mut self.files[i];
                f.hits = f.hits.max(hit.hits);
                f.name_match |= hit.name_match;
            }
            None => {
                self.index.insert(hit.path.clone(), self.files.len());
                self.files.push(hit);
            }
        }
    }

    /// Applies the sort order. The selection stays on its file if the user moved it, else on top.
    fn sort_files(&mut self) {
        let start = Instant::now();
        let keep = if self.touched { self.selected().map(|f| f.path.clone()) } else { None };
        let by_path = |a: &FileHit, b: &FileHit| a.path.cmp(&b.path);
        match self.sort {
            Sort::Hits => self.files.sort_by(|a, b| b.hits.cmp(&a.hits).then_with(|| by_path(a, b))),
            Sort::Name => self
                .files
                .sort_by_cached_key(|f| (basename(&f.path).to_lowercase(), f.path.clone())),
            Sort::Path => self.files.sort_by_cached_key(|f| (f.path.to_lowercase(), f.path.clone())),
            Sort::Type => self.files.sort_by_cached_key(|f| {
                let ext = if f.dir { String::new() } else { extension(&f.path) };
                (!f.dir, ext, basename(&f.path).to_lowercase(), f.path.clone())
            }),
            Sort::Modified => {
                self.files.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| by_path(a, b)))
            }
            Sort::Size => self.files.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| by_path(a, b))),
        }
        if self.reverse {
            self.files.reverse();
        }
        // ponytail: full re-sort + index rebuild (throttled while streaming, ~90 ms for 200k names);
        // merge sorted batches into the list if that ever matters.
        self.index = self.files.iter().enumerate().map(|(i, f)| (f.path.clone(), i)).collect();
        let at = keep.and_then(|p| self.index.get(&p).copied()).unwrap_or(0);
        self.list.select((!self.files.is_empty()).then_some(at));
        (self.unsorted, self.sorted_at, self.sort_cost) = (false, Instant::now(), start.elapsed());
    }

    fn toggle_all(&mut self) {
        self.all = !self.all;
        self.cache = Default::default(); // cached results were found with the other setting
        self.start_search();
        let what = if self.all { "including" } else { "skipping" };
        self.notify(format!("{what} ignored and hidden files · ctrl-o"));
    }

    fn cycle_sort(&mut self) {
        let i = SORTS.iter().position(|&s| s == self.sort).unwrap();
        self.sort = SORTS[(i + 1) % SORTS.len()];
        self.resort();
    }

    /// Re-sorts after the user changed the order, and remembers the order for next time.
    fn resort(&mut self) {
        self.touched = true; // keep looking at the same file
        self.sort_files();
        let rev = if self.reverse { " reverse" } else { "" };
        save_config("sort", &format!("{}{rev}", self.sort.label()));
    }

    fn move_selection(&mut self, down: bool) {
        self.touched = true;
        let Some(last) = self.files.len().checked_sub(1) else { return };
        let i = self.list.selected().unwrap_or(0);
        self.list.select(Some(if down { (i + 1).min(last) } else { i.saturating_sub(1) }));
    }

    fn scroll_preview(&mut self, down: bool, step: u16) {
        self.preview_scroll = if down {
            self.preview_scroll.saturating_add(step)
        } else {
            self.preview_scroll.saturating_sub(step)
        };
    }

    fn set_mode(&mut self, mode: Mode) {
        if self.pending == 0 && self.searched == self.query && !self.query.is_empty() {
            let selected = self.touched.then(|| self.selected().map(|f| f.path.clone())).flatten();
            let files = std::mem::take(&mut self.files);
            self.cache[self.mode as usize] = Some(Cached { query: self.searched.clone(), files, selected });
        }
        self.mode = mode;
        match self.cache[mode as usize].take() {
            Some(c) if c.query == self.query => self.restore(c),
            _ => self.start_search(),
        }
    }

    fn restore(&mut self, c: Cached) {
        self.searches.clear();
        self.search_due = None; // the query is the cached one, nothing left to search
        self.search_id = self.new_id();
        self.pending = 0;
        self.search_error = None;
        self.searched = c.query;
        self.files = c.files;
        self.touched = c.selected.is_some();
        self.list.select(c.selected.and_then(|p| self.files.iter().position(|f| f.path == p)));
        self.sort_files(); // the sort order may have changed meanwhile
        self.preview_path = self.selected().map(|f| f.path.clone());
        self.start_preview();
    }

    fn resize(&mut self, delta: i16) {
        self.split = (self.split as i16 + delta).clamp(SPLIT.1 as i16, SPLIT.2 as i16) as u16;
    }

    // Query editing. `cursor` always sits on a char boundary.
    fn changed(&mut self) {
        self.search_due = Some(Instant::now());
    }
    fn insert(&mut self, c: char) {
        self.query.insert(self.cursor, c);
        self.cursor += c.len_utf8();
        self.changed();
    }
    fn backspace(&mut self) {
        if let Some(c) = self.query[..self.cursor].chars().next_back() {
            self.cursor -= c.len_utf8();
            self.query.remove(self.cursor);
            self.changed();
        }
    }
    fn delete(&mut self) {
        if self.cursor < self.query.len() {
            self.query.remove(self.cursor);
            self.changed();
        }
    }
    fn delete_range(&mut self, from: usize, to: usize) {
        if from < to {
            self.query.replace_range(from..to, "");
            self.cursor = from;
            self.changed();
        }
    }
    /// Pasted text goes into the query (with bracketed paste, a newline in it isn't Enter).
    fn paste(&mut self, text: &str) {
        for c in text.trim_matches(['\r', '\n']).chars() {
            self.insert(if c.is_control() { ' ' } else { c });
        }
    }
    fn move_cursor(&mut self, right: bool) {
        if right {
            self.cursor += self.query[self.cursor..].chars().next().map_or(0, char::len_utf8);
        } else {
            self.cursor -= self.query[..self.cursor].chars().next_back().map_or(0, char::len_utf8);
        }
    }

    fn open_selected(&mut self) {
        let Some(f) = self.selected() else { return };
        let path = f.path.clone();
        let target = obsidian_url(Path::new(&path)).unwrap_or_else(|| as_arg(&path));
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let spawned = Command::new(opener)
            .arg(&target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Ok(mut child) => {
                thread::spawn(move || child.wait()); // reap it without blocking the UI
                let via = if target.starts_with("obsidian:") { " in Obsidian" } else { "" };
                self.notify(format!("opened {}{via}", basename(&path)));
            }
            Err(e) => self.error(format!("failed to run {opener}: {e}")),
        }
    }

    /// Returns true to quit.
    fn handle_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Cmd arrives only from terminals speaking the kitty keyboard protocol; most macOS
        // terminals instead send the shell keys below (Ghostty: ⌘⌫ → Ctrl-U, ⌥← → Esc b).
        let cmd = key.modifiers.intersects(KeyModifiers::SUPER | KeyModifiers::META);
        // Word-wise: Option on macOS, Ctrl on Linux; either works everywhere.
        let word = alt || ctrl;
        let (q, at) = (&self.query, self.cursor);
        let (word_start, word_end) = (word_left(q, at), word_right(q, at));
        match key.code {
            KeyCode::Esc => return true,
            KeyCode::Char('c') if ctrl => return true,
            KeyCode::Enter => self.open_selected(),
            KeyCode::Down => self.move_selection(true),
            KeyCode::Char('n') if ctrl => self.move_selection(true),
            KeyCode::Up => self.move_selection(false),
            KeyCode::Char('p') if ctrl => self.move_selection(false),
            KeyCode::PageDown => self.scroll_preview(true, self.preview_area.height / 2),
            KeyCode::PageUp => self.scroll_preview(false, self.preview_area.height / 2),
            KeyCode::Char('t') if ctrl => {
                self.theme = (self.theme + 1) % THEMES.len();
                let name = THEMES[self.theme].name;
                save_config("theme", name);
                self.notify(format!("theme: {name} · ctrl-t for next"));
            }
            KeyCode::Char('s') if ctrl => self.cycle_sort(),
            KeyCode::Char('o') if ctrl => self.toggle_all(),
            KeyCode::Char('r') if ctrl => {
                self.reverse = !self.reverse;
                self.resort();
            }
            KeyCode::Tab => self.set_mode(self.mode.cycle(1)),
            KeyCode::BackTab => self.set_mode(self.mode.cycle(MODES.len() - 1)),
            KeyCode::Left if shift => self.resize(-5),
            KeyCode::Right if shift => self.resize(5),
            KeyCode::Left if cmd => self.cursor = 0,
            KeyCode::Right if cmd => self.cursor = self.query.len(),
            KeyCode::Backspace if cmd => self.delete_range(0, at),
            KeyCode::Delete if cmd => self.delete_range(at, self.query.len()),
            KeyCode::Left if word => self.cursor = word_start,
            KeyCode::Right if word => self.cursor = word_end,
            KeyCode::Backspace if word => self.delete_range(word_start, at),
            KeyCode::Delete if word => self.delete_range(at, word_end),
            // Shell (readline) keys.
            KeyCode::Char('b') if alt => self.cursor = word_start,
            KeyCode::Char('f') if alt => self.cursor = word_end,
            KeyCode::Char('d') if alt => self.delete_range(at, word_end),
            // Ctrl-H is what Linux terminals send for Ctrl+Backspace.
            KeyCode::Char('w' | 'h') if ctrl => self.delete_range(word_start, at),
            KeyCode::Char('u') if ctrl => self.delete_range(0, at),
            KeyCode::Char('k') if ctrl => self.delete_range(at, self.query.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::End => self.cursor = self.query.len(),
            KeyCode::Char('e') if ctrl => self.cursor = self.query.len(),
            KeyCode::Left => self.move_cursor(false),
            KeyCode::Right => self.move_cursor(true),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            // Neither modifier, or both (AltGr, e.g. for @ on German keyboards).
            KeyCode::Char(c) if ctrl == alt => self.insert(c),
            _ => {}
        }
        false
    }

    fn handle_mouse(&mut self, m: MouseEvent) {
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let on_divider = self.body.contains(pos)
                    && (m.column + 1 == self.list_area.right() || m.column == self.preview_area.x);
                if on_divider {
                    self.dragging = true;
                } else if self.sort_rect.contains(pos) {
                    self.cycle_sort();
                } else if self.all_rect.contains(pos) {
                    self.toggle_all();
                } else if let Some(&(_, mode)) = self.pills.iter().find(|(r, _)| r.contains(pos)) {
                    if mode != self.mode {
                        self.set_mode(mode);
                    }
                } else if self.list_inner.contains(pos) {
                    let i = self.list.offset() + (m.row - self.list_inner.y) as usize;
                    if i < self.files.len() {
                        self.list.select(Some(i));
                        self.touched = true;
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                let left = m.column.saturating_sub(self.body.x) as u32 + 1;
                let pct = left * 100 / self.body.width.max(1) as u32;
                self.split = (pct as u16).clamp(SPLIT.1, SPLIT.2);
            }
            MouseEventKind::Up(MouseButton::Left) => self.dragging = false,
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let down = m.kind == MouseEventKind::ScrollDown;
                if self.preview_area.contains(pos) {
                    self.scroll_preview(down, 3);
                } else if self.list_area.contains(pos) {
                    self.move_selection(down);
                }
            }
            _ => {}
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [input, body, footer] =
            Layout::vertical([Constraint::Length(3), Constraint::Min(0), Constraint::Length(1)])
                .areas(frame.area());
        let [list_area, preview_area] =
            Layout::horizontal([Constraint::Percentage(self.split), Constraint::Fill(1)])
                .areas(body);
        (self.body, self.list_area, self.preview_area) = (body, list_area, preview_area);
        self.draw_search(frame, input);
        self.draw_list(frame, list_area);
        self.draw_preview(frame, preview_area);
        self.draw_footer(frame, footer);
        if !self.truecolor {
            for cell in &mut frame.buffer_mut().content {
                (cell.fg, cell.bg) = (to_256(cell.fg), to_256(cell.bg));
            }
        }
    }

    fn draw_search(&mut self, frame: &mut Frame, area: Rect) {
        let t = THEMES[self.theme];
        let block = panel(t.border).title(pill("grepvine", INK, t.accent)).padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        // Mode menu on the right, with its key hint right next to it. Click areas are measured
        // from the spans: (x within the menu, width).
        let mut menu: Vec<Span> = Vec::new();
        let at = |menu: &[Span], s: &Span| (menu.iter().map(|s| s.width() as u16).sum::<u16>(), s.width() as u16);
        let mut offsets = Vec::new();
        for m in MODES {
            let label = format!(" {} ", m.label());
            let pill = if m == self.mode { label.fg(INK).bg(t.accent).bold() } else { label.fg(t.secondary) };
            offsets.push((at(&menu, &pill), m));
            menu.extend([pill, Span::raw(" ")]);
        }
        menu.extend([" ⇆ ".fg(t.muted), "tab".fg(t.accent).bold(), "   ".into()]);
        let all = if self.all { " ✓ all files ".fg(INK).bg(t.accent).bold() } else { " ○ all files ".fg(t.secondary) };
        let (all_x, all_w) = at(&menu, &all);
        menu.extend([all, " ".into(), "^o".fg(t.accent).bold()]);
        let menu = Line::from(menu);
        let [prompt_area, query_area, menu_area] = Layout::horizontal([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(menu.width() as u16 + 2),
        ])
        .areas(inner);
        self.pills = offsets
            .into_iter()
            .map(|((x, w), m)| (Rect::new(menu_area.x + 2 + x, menu_area.y, w, 1), m))
            .collect();
        self.all_rect = Rect::new(menu_area.x + 2 + all_x, menu_area.y, all_w, 1);
        frame.render_widget(menu.right_aligned(), menu_area);

        frame.render_widget("❯ ".fg(t.accent).bold(), prompt_area);
        if self.query.is_empty() {
            frame.render_widget("type to search…".fg(t.muted).italic(), query_area);
        }
        let col = self.query[..self.cursor].width() as u16;
        let scroll = col.saturating_sub(query_area.width.saturating_sub(1));
        frame.render_widget(Paragraph::new(self.query.as_str()).scroll((0, scroll)), query_area);
        frame.set_cursor_position((query_area.x + col - scroll, query_area.y));
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let t = THEMES[self.theme];
        let n = self.files.len();
        let mut title = vec![pill(&format!("{n} result{}", if n == 1 { "" } else { "s" }), t.title_fg, t.title)];
        if self.pending > 0 {
            title.push(" searching…".fg(t.accent).italic());
        }
        // The word "sort" goes first when the title gets crowded (e.g. a long count + "searching…").
        let room = (area.width as usize).saturating_sub(Line::from(title.clone()).width() + 14);
        let prefix = if self.sort.label().len() + if self.reverse { 4 } else { 0 } <= room { " sort " } else { " " };
        let sort = Line::from(vec![
            prefix.fg(t.muted),
            self.sort.label().fg(t.secondary).bold(),
            if self.reverse { " rev".fg(t.accent).bold() } else { "".into() },
            " ^s ".fg(t.accent),
        ]);
        let w = sort.width() as u16;
        self.sort_rect = Rect::new(area.right().saturating_sub(w + 1), area.y, w, 1);
        let block = panel(if self.dragging { t.accent } else { t.border })
            .title(Line::from(title))
            .title(sort.right_aligned());
        self.list_inner = block.inner(area);

        if self.query.is_empty() {
            let hint = vec![
                Line::raw(""),
                Line::from(vec![" Start typing to search".fg(t.secondary)]),
                Line::from(vec![" everything in this folder.".fg(t.secondary)]),
                Line::raw(""),
                Line::from(vec![" End with ".fg(t.muted), "/".fg(t.accent).bold(), " to find folders".fg(t.muted)]),
                Line::from(vec![" by name, e.g. ".fg(t.muted), "plan/".fg(t.accent).bold()]),
            ];
            frame.render_widget(Paragraph::new(hint).block(block), area);
            return;
        }

        let show_hits = self.mode.contents();
        // Hit count column: at least 4 wide, wider if a count needs it (keeps the rows aligned).
        let hits_w = if show_hits { self.files.iter().map(|f| f.hits).max().unwrap_or(0).to_string().len().max(4) } else { 0 };
        // Room for the path: minus selection marker, badge and hit count.
        let room = (self.list_inner.width as usize).saturating_sub(2 + 6 + if show_hits { hits_w + 1 } else { 0 });
        let selected = self.list.selected();
        // Build only the visible rows (a full list of 100k+ items per frame is slow), scrolling
        // like List would: just enough to keep the selection in view.
        let height = self.list_inner.height as usize;
        let mut offset = self.list.offset();
        if let Some(sel) = selected {
            offset = offset.min(sel).max((sel + 1).saturating_sub(height));
        }
        let offset = offset.min(n.saturating_sub(height));
        let end = (offset + height).min(n);
        let items = self.files[offset..end].iter().zip(offset..).map(|(f, i)| {
            let (dir, base) = f.path.split_at(f.path.len() - basename(&f.path).len());
            let mut spans = vec![badge(f), Span::raw(" ")];
            if show_hits {
                let hits = if f.hits > 0 { f.hits.to_string() } else { String::new() };
                spans.push(format!("{hits:>hits_w$} ").fg(t.count));
            }
            spans.push(fit_dir(dir, base, room).fg(t.muted));
            spans.push(if f.name_match { base.fg(t.hit).bold() } else { Span::raw(base) });
            if f.dir {
                spans.push("/".fg(t.muted));
            }
            // Row background as item style (not highlight_style), so the badge keeps its color.
            let item = ListItem::new(Line::from(spans));
            if Some(i) == selected { item.style(Style::new().bg(t.selected)) } else { item }
        });
        let list = List::new(items)
            .block(block)
            .highlight_symbol(Line::from("┃ ".fg(t.accent)))
            .highlight_spacing(HighlightSpacing::Always);
        let mut visible = ListState::default().with_selected(selected.map(|i| i - offset));
        frame.render_stateful_widget(list, area, &mut visible);
        *self.list.offset_mut() = offset; // used by mouse clicks

    }

    fn draw_preview(&mut self, frame: &mut Frame, area: Rect) {
        let t = THEMES[self.theme];
        let mut lines = Vec::with_capacity(self.preview.len());
        let mut last = None;
        for l in &self.preview {
            if let (Some(prev), Some(n)) = (last, l.number)
                && n > prev + 1
            {
                lines.push(Line::from("   ┈┈┈".fg(t.border)));
            }
            last = l.number;
            let num = format!("{:>5}  ", l.number.map_or(String::new(), |n| n.to_string()));
            let mut spans = vec![if l.hits.is_empty() { num.fg(t.muted) } else { num.fg(t.hit).bold() }];
            let mut pos = 0;
            for &(a, b) in &l.hits {
                if let (Some(before), Some(hit)) = (l.text.get(pos..a), l.text.get(a..b)) {
                    spans.push(Span::raw(before));
                    spans.push(hit.fg(t.mark.0).bg(t.mark.1).bold());
                    pos = b;
                }
            }
            spans.push(Span::raw(l.text.get(pos..).unwrap_or("")));
            lines.push(Line::from(spans));
        }
        if lines.is_empty() && !self.preview_loading && self.selected().is_some() {
            lines.push(match &self.preview_error {
                Some(e) => Line::from(e.as_str().fg(RED)),
                None => Line::from("no text preview".fg(t.secondary).italic()),
            });
        }
        let name = self.selected().map_or("preview", |f| basename(&f.path));
        let mut block = panel(if self.dragging { t.accent } else { t.border }).title(pill(name, t.title_fg, t.title));
        if self.preview_loading {
            block = block.title(Line::from("loading… ".fg(t.accent).italic()).right_aligned());
        }
        let preview = Paragraph::new(lines).wrap(Wrap { trim: false }).block(block);
        if self.preview_scroll > 0 {
            // Not past the end (line_count includes the borders but wants the inner width).
            let rows = preview.line_count(area.width.saturating_sub(2));
            let max = rows.saturating_sub(area.height as usize);
            self.preview_scroll = self.preview_scroll.min(max.try_into().unwrap_or(u16::MAX));
        }
        frame.render_widget(preview.scroll((self.preview_scroll, 0)), area);
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        let t = THEMES[self.theme];
        // Key hints, or the latest message, on the right.
        let right = match &self.message {
            Some((text, color, _)) => Line::from(pill(text, INK, *color)),
            None => {
                let keys = [("⏎", "open"), ("⇧←→", "resize"), ("pgup/dn", "scroll"), ("^t", "theme"), ("esc", "quit")];
                let mut spans = Vec::new();
                for (i, (key, what)) in keys.into_iter().enumerate() {
                    if i > 0 {
                        spans.push(" • ".fg(t.border));
                    }
                    spans.extend([key.fg(t.secondary).bold(), " ".into(), what.fg(t.muted)]);
                }
                spans.push(" ".into());
                Line::from(spans)
            }
        };
        // Priority: file name + size/length, then the right side, then the path (cut first).
        let mut info = Vec::new();
        if let Some(f) = self.selected() {
            info.extend([Span::raw(" "), badge(f), " ".into(), basename(&f.path).bold()]);
            if f.dir {
                info.push("/".bold());
            }
            if !self.info.is_empty() {
                info.push(format!("  {}", self.info).fg(t.secondary));
            }
        }
        let core = Line::from(info.clone()).width();
        let room = area.width as usize;
        let right_w = if self.message.is_some() || core + 2 + right.width() <= room { right.width() } else { 0 };
        let [info_area, right_area] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(right_w as u16)])
                .spacing(2)
                .areas(area);
        frame.render_widget(right, right_area);
        if let Some(f) = self.selected() {
            info.push(format!("  {}", f.path).fg(t.muted));
        }
        frame.render_widget(Line::from(info), info_area);
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Start of the word left of `at` (skipping separators first), like ⌥← in macOS text fields.
fn word_left(s: &str, at: usize) -> usize {
    let (mut pos, mut in_word) = (at, false);
    for (i, c) in s[..at].char_indices().rev() {
        if in_word && !is_word_char(c) {
            break;
        }
        in_word |= is_word_char(c);
        pos = i;
    }
    pos
}

/// End of the word right of `at` (skipping separators first), like ⌥→.
fn word_right(s: &str, at: usize) -> usize {
    let mut in_word = false;
    for (i, c) in s[at..].char_indices() {
        if in_word && !is_word_char(c) {
            return at + i;
        }
        in_word |= is_word_char(c);
    }
    s.len()
}

fn panel<'a>(border: Color) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border))
}

fn pill(text: &str, fg: Color, bg: Color) -> Span<'static> {
    format!(" {text} ").fg(fg).bg(bg).bold()
}

/// Shortens `dir` from the left ("…/deep/sub/") so that `dir` + `base` fit into `width`
/// columns, keeping as much of the file name visible as possible.
fn fit_dir(dir: &str, base: &str, width: usize) -> String {
    if dir.width() + base.width() <= width {
        return dir.to_string();
    }
    let room = width.saturating_sub(base.width() + 1); // 1 for the "…"
    let (mut used, mut start) = (0, dir.len());
    for (i, c) in dir.char_indices().rev() {
        used += c.width().unwrap_or(0);
        if used > room {
            break;
        }
        start = i;
    }
    format!("…{}", &dir[start..])
}

/// Picks the per-file summary out of an `rga --json` line: (path, hit count).
fn parse_end(line: &str) -> Option<Msg> {
    // Cheap check first: "match" lines can be huge and the list doesn't need them.
    if !line.starts_with(r#"{"type":"end""#) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let data = &v["data"];
    // ponytail: non-UTF-8 paths arrive as {"bytes": base64} and are skipped.
    let path = data["path"]["text"].as_str()?.to_string();
    Some(found(path, data["stats"]["matches"].as_u64()?, false))
}

/// A search result with the file's size and modification time (for sorting).
fn found(path: String, hits: u64, name_match: bool) -> Msg {
    let meta = fs::metadata(&path).ok();
    let size = meta.as_ref().map_or(0, |m| m.len());
    let dir = meta.as_ref().is_some_and(|m| m.is_dir());
    let modified = meta.and_then(|m| m.modified().ok()).unwrap_or(UNIX_EPOCH);
    Msg::Found(FileHit { path, hits, name_match, dir, size, modified })
}

/// Name search on one `rg --files` line: the file, plus each directory above it the first time
/// it shows up (rg doesn't list directories, and this way ignored ones stay out too).
fn name_matches(re: &Regex, folders_only: bool, path: &str, seen: &mut HashSet<String>) -> Vec<Msg> {
    let mut out = Vec::new();
    let mut dir = path;
    while let Some(i) = dir.rfind('/') {
        dir = &dir[..i];
        if !seen.insert(dir.to_string()) {
            break; // seen before, and so were its parents
        }
        if re.is_match(basename(dir)) {
            out.push(found(dir.to_string(), 0, true));
        }
    }
    if !folders_only && re.is_match(basename(path)) {
        out.push(found(path.to_string(), 0, true));
    }
    out
}

/// The most telling line of rga's stderr: the innermost "Caused by" entry (`2: Could not find
/// executable "pdftotext".`), else the last line that isn't a separator or a JSON record.
/// Streams, as a search over many broken files can print a lot.
fn telling_line(stderr: impl BufRead) -> Option<String> {
    let (mut cause, mut last) = (None, None);
    for line in stderr.split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line);
        let l = line.trim();
        if l.is_empty() || l.starts_with('{') || l.starts_with("---") {
            continue;
        }
        match l.split_once(": ") {
            Some((n, rest)) if n.parse::<u32>().is_ok() => cause = Some(rest.to_string()),
            _ => last = Some(l.to_string()),
        }
    }
    cause.or(last)
}

/// Turns an `rga --json` match/context record into a preview line.
fn parse_preview(line: &str) -> Option<Msg> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if !matches!(v["type"].as_str()?, "match" | "context") {
        return None;
    }
    let data = &v["data"];
    // Lines that aren't valid UTF-8 arrive base64-encoded.
    let lines = &data["lines"];
    let bytes = match lines["text"].as_str() {
        Some(text) => text.as_bytes().to_vec(),
        None => base64_decode(lines["bytes"].as_str()?)?,
    };
    let (text, offsets) = line_text(&bytes);
    let hits = data["submatches"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let at = |key: &str| offsets.get(m[key].as_u64()? as usize).copied();
            Some((at("start")?, at("end")?))
        })
        .filter(|(a, b)| b > a) // the `^` of a name-only preview matches empty strings
        .collect();
    Some(Msg::Preview(PreviewLine { number: data["line_number"].as_u64(), text, hits }))
}

/// A line's raw bytes as display text: control chars become spaces, bytes that aren't UTF-8 are
/// read as Latin-1 (the usual culprit). Also returns where each byte offset ends up in the text,
/// for the hit ranges.
fn line_text(bytes: &[u8]) -> (String, Vec<usize>) {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    let mut text = String::with_capacity(end);
    let mut offsets = Vec::with_capacity(bytes.len() + 1);
    for chunk in bytes[..end].utf8_chunks() {
        for c in chunk.valid().chars() {
            offsets.extend(std::iter::repeat_n(text.len(), c.len_utf8()));
            text.push(if c.is_ascii_control() { ' ' } else { c });
        }
        for &b in chunk.invalid() {
            offsets.push(text.len());
            text.push(if b >= 0xA0 { char::from(b) } else { '?' });
        }
    }
    offsets.resize(bytes.len() + 1, text.len()); // the trimmed line end, and one past it
    (text, offsets)
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut buf, mut bits) = (0u32, 0);
    for c in s.bytes().take_while(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6 | u32::from(v)) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// The query as a regex, with smart case like rga: case-insensitive unless it has uppercase.
// ponytail: escapes like \W count as uppercase here (rg ignores them); fine until it bites.
fn name_regex(query: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(query)
        .case_insensitive(!query.chars().any(char::is_uppercase))
        .build()
}

/// A path to pass to a program without `--`: `-x.pdf` would read as an option, `./-x.pdf` doesn't.
/// (rg's paths are relative, so only those can start with `-`.)
fn as_arg(path: &str) -> String {
    if path.starts_with('-') { format!("./{path}") } else { path.to_string() }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// A colored, fixed-width file type label, e.g. " PDF ".
fn badge(f: &FileHit) -> Span<'static> {
    if f.dir {
        return " DIR ".fg(INK).bg(rgb(0x9DE0C8)).bold(); // mint
    }
    let ext = extension(&f.path);
    // Soft pastels, so they sit well next to any theme.
    let color = rgb(match ext.as_str() {
        "pdf" => 0xF28B82,                                            // coral
        "doc" | "docx" | "odt" | "rtf" | "pages" => 0x8AB4F8,         // blue
        "xls" | "xlsx" | "ods" | "csv" | "numbers" => 0x81C995,       // green
        "ppt" | "pptx" | "odp" | "key" => 0xFCAD70,                   // orange
        "md" | "markdown" => 0xC5A3F5,                                // lilac
        "txt" | "org" | "rst" | "tex" => 0xA8D1E7,                    // pale blue
        "epub" | "mobi" | "fb2" => 0xFDD663,                          // gold
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" => 0xE6A8D7, // mauve
        _ => 0xBCCCDC,                                                // slate
    });
    let label: String = if ext.is_empty() { "-".into() } else { ext.to_uppercase().chars().take(4).collect() };
    format!("{label:^5}").fg(INK).bg(color).bold()
}

/// "2.3 MB · 14 pages" / "4.1 KB · 120 lines" / "1.0 MB".
fn file_info(path: &str) -> String {
    let Ok(meta) = fs::metadata(path) else { return String::new() };
    match length(path, meta.len()) {
        Some(len) => format!("{} · {len}", human_size(meta.len())),
        None => human_size(meta.len()),
    }
}

fn length(path: &str, size: u64) -> Option<String> {
    if extension(path) == "pdf" {
        let out = Command::new("pdfinfo").arg(as_arg(path)).stderr(Stdio::null()).output().ok()?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let pages = stdout.lines().find_map(|l| l.strip_prefix("Pages:"))?.trim();
        return Some(format!("{pages} page{}", if pages == "1" { "" } else { "s" }));
    }
    // ponytail: reads the whole file; skips files over 64 MB to stay snappy.
    if size > 64 << 20 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None; // binary (also zip-based office docs)
    }
    let lines = bytes.iter().filter(|&&b| b == b'\n').count()
        + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
    Some(format!("{lines} line{}", if lines == 1 { "" } else { "s" }))
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut size, mut unit) = (bytes as f64, 0);
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{size:.1} {}", UNITS[unit]) }
}

/// `obsidian://` URL for a Markdown note inside an Obsidian vault (a parent dir has `.obsidian/`).
fn obsidian_url(path: &Path) -> Option<String> {
    if !path.extension()?.eq_ignore_ascii_case("md") {
        return None;
    }
    let abs = fs::canonicalize(path).ok()?;
    if !abs.ancestors().any(|dir| dir.join(".obsidian").is_dir()) {
        return None;
    }
    Some(format!("obsidian://open?path={}", percent_encode(abs.to_str()?)))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Programs grepvine needs that aren't on PATH. Just a few stat calls, so startup stays instant.
fn missing_tools() -> Vec<&'static str> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let on_path = |name: &str| {
        std::env::split_paths(&path).any(|dir| {
            fs::metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    };
    ["rga", "rg"].into_iter().filter(|name| !on_path(name)).collect()
}

/// Remembered settings (theme, sort): $XDG_CONFIG_HOME/grepvine/NAME or ~/.config/grepvine/NAME.
fn config_file(name: &str) -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".config")))?;
    Some(config.join("grepvine").join(name))
}

fn load_config(name: &str) -> Option<String> {
    fs::read_to_string(config_file(name)?).ok()
}

fn save_config(name: &str, value: &str) {
    if let Some(file) = config_file(name) {
        let _ = fs::create_dir_all(file.parent().unwrap()); // best effort
        let _ = fs::write(file, value);
    }
}

fn find_sort(key: &str) -> Option<Sort> {
    SORTS.iter().copied().find(|s| s.label() == key)
}

/// A remembered sort order: "KEY" or "KEY reverse".
fn parse_sort(saved: &str) -> Option<(Sort, bool)> {
    let mut words = saved.split_whitespace();
    let sort = find_sort(words.next()?)?;
    Some((sort, words.next() == Some("reverse")))
}

struct Args {
    mode: Mode,
    query: String,
    theme: usize,
    sort: Sort,
    reverse: bool,
    all: bool,
}

fn parse_args() -> Args {
    let (mut contents, mut names) = (false, false); // -c and -n add up
    let mut theme = None; // from --theme
    // --sort replaces the remembered order (including its direction); -r reverses either.
    let (mut sort, mut reverse) = load_config("sort").as_deref().and_then(parse_sort).unwrap_or((Sort::Hits, false));
    let mut cli_reverse = false;
    let mut all = false;
    let mut words = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--contents" => contents = true,
            "-n" | "--names" => names = true,
            "-b" | "--both" => (contents, names) = (true, true),
            "--theme" => theme = Some(("--theme", args.next().unwrap_or_default())),
            "--sort" => {
                let key = args.next().unwrap_or_default();
                sort = find_sort(&key).unwrap_or_else(|| {
                    eprintln!("unknown sort: {key}\n{USAGE}");
                    std::process::exit(2);
                });
                reverse = false;
            }
            "-r" | "--reverse" => cli_reverse = true,
            "-a" | "--all" => all = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "--" => words.extend(args.by_ref()),
            s if s.starts_with('-') => {
                eprintln!("unknown option: {s}\n{USAGE}");
                std::process::exit(2);
            }
            _ => words.push(arg),
        }
    }
    // Precedence: --theme, then $GREPVINE_THEME (both must name a theme), then the last Ctrl-T choice.
    let find_theme = |name: &str| THEMES.iter().position(|t| t.name == name.trim());
    let env_theme = std::env::var("GREPVINE_THEME").ok().filter(|v| !v.is_empty());
    let theme = match theme.or(env_theme.map(|v| ("$GREPVINE_THEME", v))) {
        Some((from, name)) => find_theme(&name).unwrap_or_else(|| {
            eprintln!("unknown theme in {from}: {name}\n{USAGE}");
            std::process::exit(2);
        }),
        None => load_config("theme").and_then(|name| find_theme(&name)).unwrap_or(0),
    };
    let mode = match (contents, names) {
        (true, true) => Mode::Both,
        (false, true) => Mode::Names,
        _ => Mode::Contents,
    };
    Args { mode, query: words.join(" "), theme, sort, reverse: reverse || cli_reverse, all }
}

/// Set by SIGTERM or SIGINT: quit through the normal path, which restores the terminal.
static QUIT: AtomicBool = AtomicBool::new(false);

/// The children live in their own process groups, so these signals don't reach them: kill them
/// here. On SIGHUP the terminal is gone, and crossterm spins forever reading a closed tty, so the
/// main loop would never see a flag: die right away instead, as without this handler.
extern "C" fn on_quit_signal(sig: libc::c_int) {
    for slot in &GROUPS {
        let pid = slot.load(Ordering::SeqCst);
        if pid > 0 {
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
    }
    if sig == libc::SIGHUP {
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig); // delivered once the handler returns
        }
    }
    QUIT.store(true, Ordering::Relaxed);
}

fn handle_quit_signals() {
    for sig in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
        unsafe { libc::signal(sig, on_quit_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

fn run(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    // Draw only when something changed: an idle redraw every 30 ms costs CPU and tty traffic.
    let mut dirty = true;
    loop {
        if QUIT.load(Ordering::Relaxed) {
            return Ok(());
        }
        if dirty {
            terminal.draw(|f| app.draw(f))?;
            dirty = false;
        }

        // Handle every pending event before the next draw (keeps pastes and drags snappy).
        let mut timeout = Duration::from_millis(30);
        while event::poll(timeout)? {
            timeout = Duration::ZERO;
            dirty = true; // any event, including a resize
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if app.handle_key(key) {
                        return Ok(());
                    }
                }
                Event::Mouse(m) => app.handle_mouse(m),
                Event::Paste(text) => app.paste(&text),
                _ => {}
            }
        }

        if app.search_due.is_some_and(|t| t.elapsed() >= SEARCH_DEBOUNCE) {
            app.start_search();
            dirty = true;
        }
        dirty |= app.receive();
        dirty |= app.sync_preview();
        dirty |= app.expire_message();
    }
}

fn main() -> io::Result<()> {
    let args = parse_args();
    let missing = missing_tools();
    if !missing.is_empty() {
        let color = io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let (cmd, url, off) = if color { ("\x1b[1;35m", "\x1b[4m", "\x1b[0m") } else { ("", "", "") };
        eprintln!(
            "grepvine needs rga (ripgrep-all) and rg (ripgrep) on PATH. Missing: {}\n\n\
             Install on macOS:\n    {cmd}brew install ripgrep-all ripgrep{off}\n\
             Elsewhere: {url}https://github.com/phiresky/ripgrep-all#installation{off}",
            missing.join(", ")
        );
        std::process::exit(1);
    }
    let mut app = App::new(args.query, args.mode);
    (app.theme, app.sort, app.reverse, app.all) = (args.theme, args.sort, args.reverse, args.all);
    handle_quit_signals();
    app.start_search();
    let mut terminal = ratatui::init();
    execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    // ratatui's panic hook restores the terminal but doesn't know about mouse and paste.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        hook(info);
    }));
    let result = run(&mut terminal, &mut app);
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    result // dropping `app` kills any running rga
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by tests that run child processes: the quit-signal test kills every registered group.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn parses_end_records_only() {
        let end = r#"{"type":"end","data":{"path":{"text":"a.txt"},"binary_offset":null,"stats":{"elapsed":{"secs":0,"nanos":592791,"human":"0.000593s"},"searches":1,"searches_with_match":1,"bytes_searched":22,"bytes_printed":413,"matched_lines":2,"matches":2}}}"#;
        assert!(matches!(parse_end(end), Some(Msg::Found(f)) if f.path == "a.txt" && f.hits == 2));
        let m = r#"{"type":"match","data":{"path":{"text":"a.txt"},"lines":{"text":"hello\n"},"line_number":null,"absolute_offset":0,"submatches":[]}}"#;
        assert!(parse_end(m).is_none());
    }

    #[test]
    fn parses_preview_lines() {
        let m = r#"{"type":"match","data":{"path":{"text":"c.txt"},"lines":{"text":"l6 hello\tx\n"},"line_number":6,"absolute_offset":21,"submatches":[{"match":{"text":"hello"},"start":3,"end":8}]}}"#;
        let Some(Msg::Preview(l)) = parse_preview(m) else { panic!("no preview line") };
        assert_eq!((l.number, l.text.as_str(), l.hits), (Some(6), "l6 hello x", vec![(3, 8)]));
        let empty = r#"{"type":"match","data":{"path":{"text":"c.txt"},"lines":{"text":"l1\n"},"line_number":1,"absolute_offset":0,"submatches":[{"match":{"text":""},"start":0,"end":0}]}}"#;
        let Some(Msg::Preview(l)) = parse_preview(empty) else { panic!("no preview line") };
        assert!(l.hits.is_empty());
        // Latin-1 "café hello latin1\n", as rga sends lines that aren't UTF-8.
        let latin1 = r#"{"type":"match","data":{"path":{"text":"l1.txt"},"lines":{"bytes":"Y2Fm6SBoZWxsbyBsYXRpbjEK"},"line_number":2,"absolute_offset":0,"submatches":[{"match":{"text":"latin1"},"start":11,"end":17}]}}"#;
        let Some(Msg::Preview(l)) = parse_preview(latin1) else { panic!("no preview line") };
        assert_eq!(l.text, "café hello latin1");
        assert_eq!(&l.text[l.hits[0].0..l.hits[0].1], "latin1");
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
    }

    #[test]
    fn quit_signals_kill_the_children() {
        let _serial = serial();
        use std::os::unix::process::ExitStatusExt;
        let child = Command::new("sleep").arg("10").process_group(0).spawn().unwrap();
        let mut group = Group::new(child);
        handle_quit_signals();
        unsafe { libc::raise(libc::SIGTERM) };
        assert!(QUIT.load(Ordering::Relaxed)); // the main loop quits and restores the terminal
        assert_eq!(group.0.wait().unwrap().signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn name_matching_is_smart_case_on_basename() {
        let lower = name_regex("report").unwrap();
        assert!(lower.is_match(basename("docs/Q3-Report.pdf")));
        assert!(!lower.is_match(basename("report/notes.md"))); // directory doesn't count
        assert!(!name_regex("Report").unwrap().is_match(basename("report.pdf")));
        assert!(name_regex("(").is_err());
    }

    #[test]
    fn long_dirs_are_shortened_from_the_left() {
        assert_eq!(fit_dir("a/b/", "c.txt", 20), "a/b/");
        assert_eq!(fit_dir("very/deep/sub/", "c.txt", 12), "…p/sub/");
        assert_eq!(fit_dir("dir/", "a-very-long-name.pdf", 10), "…");
    }

    #[test]
    fn cursor_editing_handles_multibyte_chars() {
        let mut app = App::new("aü".into(), Mode::Contents);
        app.move_cursor(false);
        app.insert('x');
        assert_eq!((app.query.as_str(), app.cursor), ("axü", 2));
        app.move_cursor(true);
        app.backspace();
        app.move_cursor(false);
        app.delete();
        assert_eq!((app.query.as_str(), app.cursor), ("a", 1));
    }

    fn hit(path: &str, hits: u64, size: u64) -> FileHit {
        let modified = UNIX_EPOCH + Duration::from_secs(size);
        FileHit { path: path.into(), hits, name_match: false, dir: false, size, modified }
    }

    #[test]
    fn name_search_finds_directories_once() {
        let re = name_regex("plan").unwrap();
        let mut seen = HashSet::new();
        let paths = |msgs: Vec<Msg>| {
            msgs.into_iter()
                .map(|m| match m {
                    Msg::Found(f) => f.path,
                    _ => unreachable!(),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(name_matches(&re, false, "a/plans/x/ROADMAP.md", &mut seen)), ["a/plans"]);
        assert!(paths(name_matches(&re, false, "a/plans/x/other.txt", &mut seen)).is_empty()); // already listed
        assert_eq!(paths(name_matches(&re, false, "a/plans/plan.txt", &mut seen)), ["a/plans/plan.txt"]);
        assert_eq!(paths(name_matches(&re, false, "b/plans/y.md", &mut seen)), ["b/plans"]);
        assert!(paths(name_matches(&re, false, "planet.md", &mut seen)).len() == 1);
        let mut seen = HashSet::new(); // folders only
        assert_eq!(paths(name_matches(&re, true, "a/plans/plan.txt", &mut seen)), ["a/plans"]);
        assert!(paths(name_matches(&re, true, "planet.md", &mut seen)).is_empty());
    }

    #[test]
    fn sorting_keeps_the_users_selection() {
        let mut app = App::new("q".into(), Mode::Contents);
        for h in [hit("b/z.txt", 1, 30), hit("a/y.pdf", 5, 10), hit("c/x.md", 3, 20)] {
            app.add(h);
        }
        let order = |app: &App| app.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>().join(" ");
        app.sort_files();
        assert_eq!(order(&app), "a/y.pdf c/x.md b/z.txt"); // hits, descending
        assert_eq!(app.list.selected(), Some(0)); // untouched selection stays on top
        app.move_selection(true); // c/x.md
        for (sort, expected) in [
            (Sort::Name, "c/x.md a/y.pdf b/z.txt"),
            (Sort::Path, "a/y.pdf b/z.txt c/x.md"),
            (Sort::Type, "c/x.md a/y.pdf b/z.txt"),
            (Sort::Size, "b/z.txt c/x.md a/y.pdf"),
            (Sort::Modified, "b/z.txt c/x.md a/y.pdf"),
        ] {
            app.sort = sort;
            app.sort_files();
            assert_eq!(order(&app), expected, "{sort:?}");
            assert_eq!(app.selected().unwrap().path, "c/x.md", "{sort:?}");
        }
        app.reverse = true; // modified, newest last
        app.sort_files();
        assert_eq!(order(&app), "a/y.pdf c/x.md b/z.txt");
        assert_eq!(app.selected().unwrap().path, "c/x.md");
        assert_eq!(parse_sort("size reverse\n"), Some((Sort::Size, true)));
        assert_eq!(parse_sort("name"), Some((Sort::Name, false)));
        assert_eq!(parse_sort("bogus"), None);
        app.add(hit("c/x.md", 0, 20)); // the same file found by name: merged, not duplicated
        assert_eq!(app.files.len(), 3);
    }

    #[test]
    fn switching_modes_back_restores_finished_results() {
        let mut app = App::new("zzqq-no-such-name".into(), Mode::Contents);
        app.searched = app.query.clone();
        for h in [hit("a.txt", 2, 1), hit("b.txt", 1, 1)] {
            app.add(h);
        }
        app.sort_files();
        app.move_selection(true);
        app.set_mode(Mode::Names); // caches the finished contents search, starts a name search
        assert!(app.files.is_empty());
        app.set_mode(Mode::Contents);
        assert_eq!(app.files.len(), 2);
        assert_eq!(app.selected().unwrap().path, "b.txt");
        app.insert('x'); // typing, then Tab within the debounce: one search, not two
        app.set_mode(Mode::Names);
        assert!(app.search_due.is_none());
    }

    #[test]
    fn folder_preview_stops_at_the_limit() {
        let _serial = serial();
        let root = std::env::temp_dir().join(format!("grepvine-dir-{}", std::process::id()));
        let preview = |files: usize| {
            let dir = root.join(files.to_string());
            fs::create_dir_all(&dir).unwrap();
            for i in 0..files {
                fs::write(dir.join(format!("{i}.txt")), "").unwrap();
            }
            let mut app = App::new("q".into(), Mode::Names);
            let Msg::Found(hit) = found(dir.to_str().unwrap().into(), 0, true) else { unreachable!() };
            app.add(hit);
            app.list.select(Some(0));
            app.start_preview();
            let start = Instant::now();
            while app.preview_loading && start.elapsed() < Duration::from_secs(10) {
                app.receive();
            }
            (app.preview.len(), app.info)
        };
        assert_eq!(preview(PREVIEW_MAX_FILES), (PREVIEW_MAX_FILES, "1000 files".into()));
        assert_eq!(preview(PREVIEW_MAX_FILES + 1), (PREVIEW_MAX_FILES, "1000+ files".into()));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn preview_scrolls_no_further_than_its_end() {
        let mut app = App::new("q".into(), Mode::Contents);
        app.preview = (1..=10).map(|n| PreviewLine { number: Some(n), text: "x".into(), hits: vec![] }).collect();
        app.preview_scroll = 100;
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 8)).unwrap();
        terminal.draw(|f| app.draw_preview(f, Rect::new(0, 0, 40, 8))).unwrap();
        assert_eq!(app.preview_scroll, 4); // 10 lines, 6 rows inside the borders
    }

    #[test]
    fn lines_that_arent_utf8_are_skipped_not_the_end() {
        let _serial = serial();
        let mut app = App::new(String::new(), Mode::Names);
        let mut cmd = Command::new("printf");
        cmd.arg(r"a\n\377\nb\n"); // \377: a byte that isn't UTF-8, as in a Latin-1 file name
        let _job = app.spawn(1, cmd, |l| Some(Msg::Info(l.to_string())));
        let lines: Vec<String> = app
            .rx
            .iter()
            .map_while(|(_, m)| if let Msg::Info(l) = m { Some(l) } else { None })
            .collect();
        assert_eq!(lines, ["a", "b"]);
    }

    #[test]
    fn rga_errors_are_boiled_down_to_their_cause() {
        let missing_tool = "rg: x.pdf: preprocessor command failed: '\"rga-preproc\" \"x.pdf\"':\n\
            -------------------------------------------------------------------------------\n\
            x.pdf adapter: poppler\nError: during preprocessing\n\nCaused by:\n    \
            0: run_adapter(/a/x.pdf)\n    1: adapting /a/x.pdf via poppler failed\n    \
            2: Could not find executable \"pdftotext\".\n\
            -------------------------------------------------------------------------------\n\
            {\"data\":{},\"type\":\"summary\"}\n";
        assert_eq!(telling_line(missing_tool.as_bytes()).unwrap(), "Could not find executable \"pdftotext\".");
        let regex = "regex parse error:\n    (?:a{2,1})\n        ^^^^^\nerror: invalid repetition count range\n";
        assert_eq!(telling_line(regex.as_bytes()).unwrap(), "error: invalid repetition count range");
        assert_eq!(telling_line(&b""[..]), None);
    }

    #[test]
    fn errors_show_when_nothing_was_found_and_notes_expire() {
        let mut app = App::new("q".into(), Mode::Contents);
        (app.search_id, app.pending) = (7, 1);
        app.tx.send((7, Msg::Done)).unwrap();
        assert!(app.receive());
        assert!(!app.receive()); // nothing new: no redraw
        app.tx.send((7, Msg::Error("rga: Could not find executable".into()))).unwrap(); // after Done
        assert!(app.receive());
        assert_eq!(app.message.as_ref().unwrap().0, "rga: Could not find executable");
        app.tx.send((8, Msg::Done)).unwrap(); // an old job's message
        assert!(!app.receive());
        assert!(!app.expire_message()); // errors stay
        app.notify("opened x".into());
        assert!(!app.expire_message());
        app.message.as_mut().unwrap().2 = Instant::now().checked_sub(MESSAGE_TIME);
        assert!(app.expire_message() && app.message.is_none());
    }

    #[test]
    fn click_areas_cover_their_labels() {
        for all in [false, true] {
            let mut app = App::new(String::new(), Mode::Names);
            app.all = all;
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 12)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            let buf = terminal.backend().buffer();
            let text = |r: Rect| (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect::<String>();
            assert_eq!(text(app.all_rect), if all { " ✓ all files " } else { " ○ all files " });
            for &(r, m) in &app.pills {
                assert_eq!(text(r), format!(" {} ", m.label()));
            }
            assert!(text(app.sort_rect).contains("hits"));
        }
    }

    #[test]
    fn word_boundaries() {
        assert_eq!(word_left("foo bar", 7), 4);
        assert_eq!(word_left("foo bar  ", 9), 4);
        assert_eq!(word_left("foo.bär", 4), 0);
        assert_eq!(word_right("foo bär baz", 3), 8);
        assert_eq!(word_right("foo", 0), 3);
    }

    #[test]
    fn mac_and_linux_editing_keys() {
        use KeyModifiers as M;
        let press = |app: &mut App, code, mods| {
            app.handle_key(KeyEvent::new(code, mods));
        };
        let mut app = App::new("one two three".into(), Mode::Contents);
        press(&mut app, KeyCode::Left, M::ALT); // ⌥← (CSI form)
        press(&mut app, KeyCode::Char('b'), M::ALT); // ⌥← (Esc b form)
        assert_eq!(app.cursor, 4);
        press(&mut app, KeyCode::Right, M::CONTROL); // Ctrl+→ on Linux
        assert_eq!(app.cursor, 7);
        press(&mut app, KeyCode::Backspace, M::ALT); // ⌥⌫
        assert_eq!((app.query.as_str(), app.cursor), ("one  three", 4));
        press(&mut app, KeyCode::Char('h'), M::CONTROL); // Ctrl+Backspace on Linux
        assert_eq!(app.query, " three");
        press(&mut app, KeyCode::End, M::NONE);
        press(&mut app, KeyCode::Char('u'), M::CONTROL); // ⌘⌫ as Ghostty/iTerm2 send it
        assert_eq!((app.query.as_str(), app.cursor), ("", 0));
        app.insert('x');
        press(&mut app, KeyCode::Char('@'), M::CONTROL | M::ALT); // AltGr
        press(&mut app, KeyCode::Char('q'), M::ALT); // stray Alt combo: ignored
        assert_eq!(app.query, "x@");
        app.paste("a\tb\n"); // a copied line: the newline isn't Enter, the tab isn't Tab
        assert_eq!((app.query.as_str(), app.mode), ("x@a b", Mode::Contents));
    }

    #[test]
    fn obsidian_urls_only_for_notes_in_vaults() {
        let root = std::env::temp_dir().join(format!("grepvine-test-{}", std::process::id()));
        fs::create_dir_all(root.join("vault/.obsidian")).unwrap();
        fs::create_dir_all(root.join("vault/sub dir")).unwrap();
        for f in ["vault/sub dir/nöte.md", "vault/Upper.MD", "vault/doc.pdf", "plain.md"] {
            fs::write(root.join(f), "x").unwrap();
        }
        let url = obsidian_url(&root.join("vault/sub dir/nöte.md")).unwrap();
        assert!(url.starts_with("obsidian://open?path=%2F") && url.ends_with("sub%20dir%2Fn%C3%B6te.md"));
        assert!(obsidian_url(&root.join("vault/Upper.MD")).is_some());
        assert!(obsidian_url(&root.join("vault/doc.pdf")).is_none());
        assert!(obsidian_url(&root.join("plain.md")).is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sizes_and_line_counts() {
        assert_eq!(to_256(rgb(0xFF8700)), Color::Indexed(208));
        assert_eq!(to_256(Color::Indexed(7)), Color::Indexed(7));
        assert_eq!(to_256(rgb(0x808080)), Color::Indexed(244)); // grey ramp
        assert_eq!(to_256(rgb(0x2E1F57)), Color::Indexed(237)); // grape's selection: dark grey, not navy
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2_411_725), "2.3 MB");
        let f = std::env::temp_dir().join(format!("grepvine-lines-{}.txt", std::process::id()));
        fs::write(&f, "a\nb\nc").unwrap();
        assert_eq!(length(f.to_str().unwrap(), 5).as_deref(), Some("3 lines"));
        fs::remove_file(&f).unwrap();
    }
}
