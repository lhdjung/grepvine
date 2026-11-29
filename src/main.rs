use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, HighlightSpacing, List, ListItem, ListState, Padding, Paragraph,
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
/// Rows left above a hit line after jumping to it (Shift-↓/↑), like rga's `-C 3` context.
const HIT_MARGIN: usize = 3;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Tab stops in the preview (bat's default).
const TAB_WIDTH: usize = 4;
/// Max matching lines rga returns for one preview.
const PREVIEW_MAX_MATCHES: usize = 300;
/// Bytes of a preview line shown (around its first hit); see `clip_line`.
const PREVIEW_LINE_MAX: usize = 4096;
/// How long name searches reuse the folder listing (`rg --files`) instead of walking it again.
const LISTING_TTL: Duration = Duration::from_secs(30);
/// Room the query keeps before the mode menu drops its key hints (and, if that's not enough,
/// shortens "all files"); below the smaller amount the menu goes.
const QUERY_ROOM: (u16, u16) = (16, 8);
/// Max files listed in a directory's preview.
const PREVIEW_MAX_FILES: usize = 1000;
/// File list width in percent of the window: default and limits.
const SPLIT: (u16, u16, u16) = (40, 15, 85);
const USAGE: &str = "\
usage: grepvine [options] [--] [query...]
  -c, --contents  search file contents (default)
  -n, --names     search file names
  -b, --both      search both, same as -c -n (name search also finds directories)
  -a, --all       include ignored and hidden files (.git stays out)
  -F, --fixed-strings  match the query as plain text, not as a regex
  -s, --case-sensitive match case (without it, case is ignored)
  -w, --word-regexp    match whole words only
  -g, --glob GLOB search only files matching GLOB, e.g. '*.pdf' ('!*.log' skips files;
                  several go in one argument, separated by spaces, or in several -g)
  --sort KEY      hits (default), name, path, type, modified or size
  -r, --reverse   reverse the sort order
  --theme NAME    grape (default), lagoon, vintage, brass or terminal (the terminal's own
                  colors; also $GREPVINE_THEME)
A query ending in / finds directories only by name, e.g. plan/ (/ alone: all of them).
In the TUI, Ctrl-C stops a running search (again: quits), Ctrl-X lists the files rga couldn't read,
Tab / Shift-Tab (or a click) switch modes, Ctrl-O toggles --all, Ctrl-L toggles -F,
Ctrl-Y toggles -s, Ctrl-D toggles -w,
Ctrl-G edits the file patterns (-g), Ctrl-F filters the results,
Shift-Up/Down jump between hits in the preview,
Ctrl-S cycles the sort order, Ctrl-R reverses it, and Ctrl-T cycles themes.
Settings changed in the TUI (sort order, theme, mode, toggles, panel width) are remembered in
~/.config/grepvine/; options override them for one run.";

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
const THEMES: [Theme; 5] = [
    Theme {
        name: "grape", // deep purple and soft violet, matches in red like rga
        accent: rgb(0xB49CFF),
        hit: rgb(0xFF5C6C),
        mark: (rgb(0xFF6B78), rgb(0x4C1430)),
        title: rgb(0x4A2A8A),
        title_fg: rgb(0xEFE6FF),
        border: rgb(0x7E6BC2),
        secondary: rgb(0xD2C8F5),
        muted: rgb(0x8C82B4),
        count: rgb(0xA99BE0),
        selected: rgb(0x4A2A8A),
    },
    Theme {
        name: "lagoon", // sky blue with amber
        accent: rgb(0x7DD3FC),
        hit: rgb(0xFDE68A),
        mark: (INK, rgb(0xFDE68A)),
        title: rgb(0x2F5FA8),
        title_fg: rgb(0xEEF2FF),
        border: rgb(0x5A93B4),
        secondary: rgb(0xBFD7F2),
        muted: rgb(0x7F98B5),
        count: rgb(0xFCD34D),
        selected: rgb(0x2F5FA8),
    },
    Theme {
        name: "vintage", // wine, coral and gold
        accent: rgb(0xFF9F6B),
        hit: rgb(0xFFD866),
        mark: (INK, rgb(0xFFD866)),
        title: rgb(0x8C3B4A),
        title_fg: rgb(0xFFE9DE),
        border: rgb(0xB0705A),
        secondary: rgb(0xF2D3C4),
        muted: rgb(0xA88A85),
        count: rgb(0xFFD866),
        selected: rgb(0x8C3B4A),
    },
    Theme {
        name: "brass", // gold on slate teal
        accent: rgb(0xE9C46A),
        hit: rgb(0xF4A261),
        mark: (INK, rgb(0xF4A261)),
        title: rgb(0x2A5D6B),
        title_fg: rgb(0xEAF4F4),
        border: rgb(0xA08A55),
        secondary: rgb(0xCDE3E3),
        muted: rgb(0x86A3AB),
        count: rgb(0xE9C46A),
        selected: rgb(0x2A5D6B),
    },
    Theme {
        // The terminal's own 16 colors, so it follows its color scheme, light or dark.
        name: "terminal",
        accent: Color::LightMagenta,
        hit: Color::Red,
        mark: (Color::Black, Color::Yellow),
        title: Color::Blue,
        title_fg: Color::White, // bright white
        border: Color::Blue,
        secondary: Color::Reset, // the terminal's text color
        muted: Color::DarkGray,  // bright black
        count: Color::Magenta,
        selected: Color::Blue,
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

/// The text field that gets the typing.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Focus {
    Query,
    /// The list filter (Ctrl-F).
    Filter,
    /// The file patterns (Ctrl-G).
    Globs,
}

/// A clickable part of the search bar.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Button {
    Mode(Mode),
    Case,
    Word,
    Fixed,
    All,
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
    /// What rga said on stderr (see `read_errors`).
    Error(String),
    /// Files rga couldn't read, with why.
    Unread(Vec<(String, String)>),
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
    query: Input,
    /// Fuzzy filter over the result paths (Ctrl-F).
    filter: Input,
    /// Globs that limit which files are searched (-g / Ctrl-G), separated by spaces.
    globs: Input,
    focus: Focus,
    /// Match the query as plain text, not as a regex (-F / Ctrl-L).
    fixed: bool,
    /// Match case (-s / Ctrl-Y); otherwise case is ignored.
    case: bool,
    /// Match whole words only (-w / Ctrl-D).
    word: bool,
    /// The query the current results belong to.
    searched: String,
    mode: Mode,
    /// Results in arrival order; only ever appended to, so indices into it stay valid.
    files: Vec<FileHit>,
    /// path -> index into `files`, to merge name and content hits.
    index: HashMap<String, usize>,
    /// Indices into `files` in sort order.
    order: Vec<usize>,
    /// The rows of the list: the entries of `order` that pass the filter.
    /// `list`'s selection and offset count rows of `view`.
    view: Vec<usize>,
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
    cache: [Option<Cached>; 3],
    /// The folder listing, reused by name searches for LISTING_TTL.
    listing: Option<(Instant, Arc<Vec<String>>)>,
    /// Collects the listing while the current name search walks the folder.
    walk: Option<Arc<Mutex<Vec<String>>>>,
    /// `search_id`, for threads that filter a cached listing: they stop once it changes.
    current: Arc<AtomicU64>,
    /// Every search/preview job gets a fresh id; messages from older jobs are dropped.
    next_id: u64,
    search_id: u64,
    searches: Vec<Group>,
    /// Search processes of the current search that haven't finished yet.
    pending: usize,
    search_due: Option<Instant>,
    /// rga's error for the current search, shown if it finds nothing.
    search_error: Option<String>,
    /// Why the query isn't a valid regex; shown in the list, with the search bar in red.
    query_error: Option<String>,
    /// Why rg rejected a file pattern; shown like `query_error`.
    glob_error: Option<String>,
    /// Files the search couldn't read, with why; listed over the panels by Ctrl-X (`show_unread`).
    unread: Vec<(String, String)>,
    show_unread: bool,
    unread_scroll: u16,
    /// The search was stopped (Ctrl-C), so the results may be incomplete.
    stopped: bool,
    /// Where the footer's message was drawn (a click on an error lists the unread files).
    message_rect: Rect,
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
    /// The clickable parts of the search bar.
    buttons: Vec<(Rect, Button)>,
    sort_rect: Rect,
    /// For double-clicks: when and which file was clicked last (not the row: rows move on re-sort).
    last_click: Option<(Instant, String)>,
    tx: Sender<(u64, Msg)>,
    rx: Receiver<(u64, Msg)>,
}

impl App {
    fn new(query: String, mode: Mode) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            query: Input::new(query),
            filter: Input::default(),
            globs: Input::default(),
            focus: Focus::Query,
            fixed: false,
            case: false,
            word: false,
            searched: String::new(),
            mode,
            files: Vec::new(),
            index: HashMap::new(),
            order: Vec::new(),
            view: Vec::new(),
            list: ListState::default(),
            touched: false,
            unsorted: false,
            sorted_at: Instant::now(),
            sort_cost: Duration::ZERO,
            sort: Sort::Hits,
            reverse: false,
            all: false,
            cache: Default::default(),
            listing: None,
            walk: None,
            current: Arc::default(),
            next_id: 0,
            search_id: 0,
            searches: Vec::new(),
            pending: 0,
            search_due: None,
            search_error: None,
            query_error: None,
            glob_error: None,
            unread: Vec::new(),
            show_unread: false,
            unread_scroll: 0,
            stopped: false,
            message_rect: Rect::default(),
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
            buttons: Vec::new(),
            sort_rect: Rect::default(),
            last_click: None,
            tx,
            rx,
        }
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn selected(&self) -> Option<&FileHit> {
        self.list.selected().and_then(|i| self.view.get(i)).and_then(|&j| self.files.get(j))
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
        self.walk = None; // an unfinished listing
        self.search_id = self.new_id();
        self.current.store(self.search_id, Ordering::Relaxed);
        self.pending = 0;
        self.searched = self.query.text.clone();
        self.files.clear();
        self.index.clear();
        self.order.clear();
        self.view.clear();
        self.list.select(None);
        self.touched = false;
        self.message = None;
        self.search_error = None;
        self.query_error = None;
        self.glob_error = None;
        self.unread.clear();
        self.stopped = false;
        self.preview_path = None;
        self.start_preview(); // clears it, as nothing is selected
        let query = self.query.text.clone();
        if query.is_empty() {
            return;
        }
        // A trailing / limits name search to folders (an escaped \/ is just a slash).
        let folders = query.ends_with('/') && !query.ends_with("\\/");
        let name_query = if folders { &query[..query.len() - 1] } else { &query };
        let name_query = if self.fixed { regex::escape(name_query) } else { name_query.to_string() };
        // Validate the regex once for both modes, so rga's errors are rarely about the query.
        let re = match name_regex(&name_query, self.case, self.word) {
            Ok(re) => re,
            Err(e) => {
                let msg = e.to_string();
                let why = msg.lines().last().unwrap_or(&msg);
                self.query_error = Some(why.strip_prefix("error: ").unwrap_or(why).to_string());
                return;
            }
        };
        let id = self.search_id;
        let mut threads = 0;
        if self.mode.contents() {
            let mut cmd = self.command("rga");
            // Counts only: --json would also print every matching line (gigabytes for `e`).
            cmd.args(["--count-matches", "--null", "--", &query]);
            let job = self.spawn(id, cmd, parse_count);
            self.searches.extend(job);
        }
        if self.mode.names() {
            let listing = self.listing.as_ref().filter(|(t, _)| t.elapsed() < LISTING_TTL);
            if let Some((_, list)) = listing {
                self.filter_listing(id, list.clone(), re, folders);
                threads += 1;
            } else {
                // Walk the folder, keeping the listing for the next searches (see `receive`).
                // ponytail: the whole listing in memory (~100 bytes a file); fine below millions.
                let mut cmd = self.command("rg");
                cmd.arg("--files");
                let walk = Arc::new(Mutex::new(Vec::new()));
                let collect = walk.clone();
                let mut seen = HashSet::new();
                let job = self.spawn(id, cmd, move |path| {
                    collect.lock().unwrap().push(path.to_string());
                    name_matches(&re, folders, path, &mut seen)
                });
                if job.is_some() {
                    self.walk = Some(walk);
                }
                self.searches.extend(job);
            }
        }
        self.pending = self.searches.len() + threads;
    }

    /// Name search over a cached listing, in a thread that stops once a newer search starts.
    fn filter_listing(&self, id: u64, list: Arc<Vec<String>>, re: Regex, folders: bool) {
        let (tx, current) = (self.tx.clone(), self.current.clone());
        thread::spawn(move || {
            let mut seen = HashSet::new();
            for path in list.iter() {
                if current.load(Ordering::Relaxed) != id {
                    return;
                }
                for msg in name_matches(&re, folders, path, &mut seen) {
                    let _ = tx.send((id, msg));
                }
            }
            let _ = tx.send((id, Msg::Done));
        });
    }

    /// `rga` or `rg`, with `--all`, the file patterns and (for rga) how to match applied.
    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        if self.all {
            cmd.args(["--no-ignore", "--hidden", "--glob=!.git"]);
        }
        // Case-insensitive, as `*.pdf` should find `SCAN.PDF` too.
        // ponytail: split on spaces, so a pattern can't contain one; `?` stands in for it.
        cmd.args(self.globs.text.split_whitespace().map(|g| format!("--iglob={g}")));
        if program == "rga" {
            cmd.args(self.match_args());
        }
        cmd
    }

    /// How rga matches the query: case, whole words, plain text. Explicit both ways, so a
    /// ripgrep config with --smart-case doesn't change it.
    fn match_args(&self) -> Vec<&'static str> {
        let mut args = vec![if self.case { "--case-sensitive" } else { "--ignore-case" }];
        if self.word {
            args.push("--word-regexp");
        }
        if self.fixed {
            args.push("--fixed-strings");
        }
        args
    }

    /// Runs `cmd` and sends whatever `parse` picks out of its output lines, then `Done`.
    /// A `Done` from `parse` ends the job early (the process dies of SIGPIPE).
    fn spawn<I: IntoIterator<Item = Msg>>(
        &mut self,
        id: u64,
        mut cmd: Command,
        mut parse: impl FnMut(&str) -> I + Send + 'static,
    ) -> Option<Group> {
        // rga's stderr says why a search or preview came up empty; rg's only matters for a bad
        // file pattern (else it lists unreadable dirs).
        let rga = cmd.get_program() == "rga";
        let spawned = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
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
                let (line, unread) = read_errors(BufReader::new(stderr));
                if rga && !unread.is_empty() {
                    let _ = tx.send((id, Msg::Unread(unread))); // before the summary, which mentions them
                }
                match line {
                    Some(line) if rga => _ = tx.send((id, Msg::Error(format!("rga: {line}")))),
                    Some(line) if line.contains(GLOB_ERROR) => _ = tx.send((id, Msg::Error(line))),
                    _ => {}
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
        cmd.args(["--json", "-n", "-m", &PREVIEW_MAX_MATCHES.to_string()]);
        if hits > 0 {
            cmd.args(self.match_args());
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
                    Msg::Unread(files) => {
                        self.unread.extend(files);
                        self.unread.sort();
                    }
                    Msg::Error(e) => match glob_cause(&e) {
                        Some(cause) => self.glob_error = Some(cause),
                        None => self.search_error = Some(e),
                    },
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
        if self.pending == 0
            && let Some(walk) = self.walk.take()
        {
            self.listing = Some((Instant::now(), Arc::new(std::mem::take(&mut *walk.lock().unwrap()))));
        }
        // rga failed on some files (e.g. pdftotext missing): say so, also when other files matched,
        // or PDFs would vanish without a word. The error may arrive after Done, so this is
        // checked on every call.
        if self.pending == 0
            && let Some(e) = self.search_error.take()
        {
            self.error(if self.unread.is_empty() { e } else { format!("{e} · ^x lists them") });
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
                let i = self.files.len();
                if self.passes_filter(&hit) {
                    self.view.push(i); // a new row at the end, until the next sort
                }
                self.index.insert(hit.path.clone(), i);
                self.order.push(i);
                self.files.push(hit);
            }
        }
    }

    /// Applies the sort order. The selection stays on its file if the user moved it, else on top.
    fn sort_files(&mut self) {
        let start = Instant::now();
        let keep = if self.touched { self.selected().map(|f| f.path.clone()) } else { None };
        let (files, order) = (&self.files, &mut self.order);
        // Sorts `order` by a comparison of the files, ties broken by path.
        let mut by = |cmp: fn(&FileHit, &FileHit) -> std::cmp::Ordering| {
            order.sort_by(|&a, &b| {
                let (a, b) = (&files[a], &files[b]);
                cmp(a, b).then_with(|| a.path.cmp(&b.path))
            })
        };
        match self.sort {
            Sort::Hits => by(|a, b| b.hits.cmp(&a.hits)),
            Sort::Modified => by(|a, b| b.modified.cmp(&a.modified)),
            Sort::Size => by(|a, b| b.size.cmp(&a.size)),
            Sort::Name => order.sort_by_cached_key(|&i| (basename(&files[i].path).to_lowercase(), &files[i].path)),
            Sort::Path => order.sort_by_cached_key(|&i| (files[i].path.to_lowercase(), &files[i].path)),
            Sort::Type => order.sort_by_cached_key(|&i| {
                let f = &files[i];
                let ext = if f.dir { String::new() } else { extension(&f.path) };
                (!f.dir, ext, basename(&f.path).to_lowercase(), &f.path)
            }),
        }
        if self.reverse {
            self.order.reverse();
        }
        // ponytail: full re-sort (throttled while streaming); merge sorted batches if that ever matters.
        self.rebuild_view(keep);
        (self.unsorted, self.sorted_at, self.sort_cost) = (false, Instant::now(), start.elapsed());
    }

    fn passes_filter(&self, f: &FileHit) -> bool {
        self.filter.text.is_empty() || fuzzy_match(&self.filter.text, &f.path)
    }

    /// Rebuilds the list rows from `files` and the filter. The selection goes to `keep` if that
    /// file is shown, else to the top.
    fn rebuild_view(&mut self, keep: Option<String>) {
        self.view = self.order.iter().copied().filter(|&i| self.passes_filter(&self.files[i])).collect();
        let kept = keep.and_then(|p| self.index.get(&p).copied());
        let at = kept.and_then(|j| self.view.iter().position(|&i| i == j)).unwrap_or(0);
        self.list.select((!self.view.is_empty()).then_some(at));
    }

    fn toggle_all(&mut self) {
        self.all = !self.all;
        remember("all", self.all);
        self.cache = Default::default(); // cached results were found with the other setting
        self.listing = None;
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
        let Some(last) = self.view.len().checked_sub(1) else { return };
        let i = self.list.selected().unwrap_or(0);
        self.list.select(Some(if down { (i + 1).min(last) } else { i.saturating_sub(1) }));
    }

    /// Alt-↑/↓, the wheel over the list: scrolls it by `n` rows. The selection stays on its file
    /// unless that would leave the view; then it moves along at the edge.
    fn scroll_list(&mut self, down: bool, n: usize) {
        let height = self.list_inner.height as usize;
        let offset = self.list.offset();
        let offset = if down { (offset + n).min(self.view.len().saturating_sub(height)) } else { offset.saturating_sub(n) };
        *self.list.offset_mut() = offset;
        if let Some(sel) = self.list.selected() {
            let kept = sel.clamp(offset, (offset + height).saturating_sub(1));
            if kept != sel {
                self.touched = true;
                self.list.select(Some(kept));
            }
        }
    }

    fn scroll_preview(&mut self, down: bool, step: u16) {
        self.preview_scroll = if down {
            self.preview_scroll.saturating_add(step)
        } else {
            self.preview_scroll.saturating_sub(step)
        };
    }

    /// Tab, Shift-Tab, a click on a mode: switch to it, and remember it.
    fn switch_mode(&mut self, mode: Mode) {
        self.set_mode(mode);
        remember_mode(mode);
    }

    fn set_mode(&mut self, mode: Mode) {
        if self.pending == 0 && !self.stopped && self.searched == self.query.text && !self.query.text.is_empty() {
            let selected = self.touched.then(|| self.selected().map(|f| f.path.clone())).flatten();
            let files = std::mem::take(&mut self.files);
            self.view.clear();
            self.cache[self.mode as usize] = Some(Cached { query: self.searched.clone(), files, selected });
        }
        self.mode = mode;
        match self.cache[mode as usize].take() {
            Some(c) if c.query == self.query.text => self.restore(c),
            _ => self.start_search(),
        }
    }

    fn restore(&mut self, c: Cached) {
        self.searches.clear();
        self.walk = None;
        self.search_due = None; // the query is the cached one, nothing left to search
        self.search_id = self.new_id();
        self.current.store(self.search_id, Ordering::Relaxed);
        self.pending = 0;
        self.search_error = None;
        self.unread.clear(); // ponytail: not cached with the results; search again to see them
        self.stopped = false;
        self.searched = c.query;
        self.files = c.files;
        self.index = self.files.iter().enumerate().map(|(i, f)| (f.path.clone(), i)).collect();
        self.order = (0..self.files.len()).collect();
        self.view = self.order.clone(); // unfiltered for now, so `selected` finds it
        self.touched = c.selected.is_some();
        self.list.select(c.selected.and_then(|p| self.files.iter().position(|f| f.path == p)));
        self.sort_files(); // the sort order or the filter may have changed meanwhile
        self.preview_path = self.selected().map(|f| f.path.clone());
        self.start_preview();
    }

    /// Ctrl-C while searching: stop, keeping what was found so far.
    fn stop_search(&mut self) {
        self.searches.clear(); // kills them
        self.walk = None; // an incomplete listing
        self.search_due = None;
        self.search_id = self.new_id(); // drops what they still send
        self.current.store(self.search_id, Ordering::Relaxed); // stops `filter_listing`
        self.pending = 0;
        self.stopped = true;
        self.notify("stopped searching · ctrl-c again quits".into());
    }

    /// Ctrl-X: list the files the search couldn't read.
    fn toggle_unread(&mut self) {
        if self.unread.is_empty() && !self.show_unread {
            self.notify("no unreadable files in this search".into());
        } else {
            self.show_unread = !self.show_unread;
            self.unread_scroll = 0;
        }
    }

    fn resize(&mut self, delta: i16) {
        self.split = (self.split as i16 + delta).clamp(SPLIT.1 as i16, SPLIT.2 as i16) as u16;
        save_config("split", &self.split.to_string());
    }

    /// The text field that has the focus.
    fn input(&mut self) -> &mut Input {
        match self.focus {
            Focus::Query => &mut self.query,
            Focus::Filter => &mut self.filter,
            Focus::Globs => &mut self.globs,
        }
    }

    /// After the focused field's text changed: search again (debounced), or re-filter the list.
    fn edited(&mut self) {
        match self.focus {
            Focus::Filter => {
                let keep = self.touched.then(|| self.selected().map(|f| f.path.clone())).flatten();
                self.rebuild_view(keep);
            }
            Focus::Globs => {
                self.cache = Default::default(); // found in other files
                self.listing = None;
                self.search_due = Some(Instant::now());
            }
            Focus::Query => self.search_due = Some(Instant::now()),
        }
    }

    /// Pasted text goes into the focused field (with bracketed paste, a newline in it isn't Enter).
    fn paste(&mut self, text: &str) {
        let input = self.input();
        for c in text.trim_matches(['\r', '\n']).chars() {
            input.insert(if c.is_control() { ' ' } else { c });
        }
        self.edited();
    }

    /// Ctrl-F / Ctrl-G: focus the list filter or the file patterns, or go back to the query
    /// (what's in the field stays applied).
    fn toggle_focus(&mut self, field: Focus) {
        self.focus = if self.focus == field { Focus::Query } else { field };
    }

    /// Esc in the filter or the file patterns: clear it and go back to the query.
    fn clear_field(&mut self) {
        if !self.input().text.is_empty() {
            *self.input() = Input::default();
            self.edited();
        }
        self.focus = Focus::Query;
    }

    /// Ctrl-Y / Ctrl-D / Ctrl-L (or a click on its pill): match case, whole words, or the
    /// query as plain text (rg's -s, -w, -F), or not, and search again.
    fn toggle_match(&mut self, button: Button) {
        let (on, word, yes, no) = match button {
            Button::Case => (&mut self.case, "case", "matching case · ^y", "ignoring case · ^y"),
            Button::Word => (&mut self.word, "word", "matching whole words only · ^d", "matching parts of words too · ^d"),
            Button::Fixed => (&mut self.fixed, "plain", "matching the query as plain text · ^l", "matching the query as a regex · ^l"),
            _ => return,
        };
        *on = !*on;
        remember(word, *on);
        let note = if *on { yes } else { no };
        self.cache = Default::default(); // cached results were found the other way
        self.start_search();
        self.notify(note.into());
    }

    /// Shift-↓/↑: scrolls the preview to the next or previous hit line, a few rows below the top.
    fn jump_to_hit(&mut self, down: bool) {
        let width = self.preview_area.width.saturating_sub(2); // inside the borders
        let rows = self.preview_rows(width as usize);
        let targets: Vec<_> = (0..rows.len()).filter(|&i| rows[i].1).map(|i| i.saturating_sub(HIT_MARGIN)).collect();
        let now = self.preview_scroll as usize;
        let target = if down {
            targets.into_iter().find(|&t| t > now)
        } else {
            targets.into_iter().rev().find(|&t| t < now)
        };
        if let Some(t) = target {
            self.preview_scroll = t.try_into().unwrap_or(u16::MAX); // draw_preview stops it at the end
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
        if self.show_unread {
            // The list of unread files scrolls; Esc closes it, and so does any other key, which
            // then does what it always does.
            let page = self.body.height / 2;
            match key.code {
                KeyCode::Down => self.unread_scroll = self.unread_scroll.saturating_add(1),
                KeyCode::Up => self.unread_scroll = self.unread_scroll.saturating_sub(1),
                KeyCode::PageDown => self.unread_scroll = self.unread_scroll.saturating_add(page),
                KeyCode::PageUp => self.unread_scroll = self.unread_scroll.saturating_sub(page),
                KeyCode::Esc => self.show_unread = false,
                KeyCode::Char('x') if ctrl => self.show_unread = false,
                _ => {
                    self.show_unread = false;
                    return self.handle_key(key);
                }
            }
            return false;
        }
        match key.code {
            KeyCode::Esc if self.focus != Focus::Query => self.clear_field(),
            KeyCode::Esc => return true,
            KeyCode::Char('c') if ctrl && self.pending > 0 => self.stop_search(),
            KeyCode::Char('c') if ctrl => return true,
            KeyCode::Char('x') if ctrl => self.toggle_unread(),
            KeyCode::Enter => self.open_selected(),
            KeyCode::Down if alt => self.scroll_list(true, 1),
            KeyCode::Up if alt => self.scroll_list(false, 1),
            KeyCode::Down if shift => self.jump_to_hit(true),
            KeyCode::Up if shift => self.jump_to_hit(false),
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
            KeyCode::Char('l') if ctrl => self.toggle_match(Button::Fixed),
            KeyCode::Char('y') if ctrl => self.toggle_match(Button::Case),
            KeyCode::Char('d') if ctrl => self.toggle_match(Button::Word),
            KeyCode::Char('f') if ctrl => self.toggle_focus(Focus::Filter),
            KeyCode::Char('g') if ctrl => self.toggle_focus(Focus::Globs),
            KeyCode::Char('r') if ctrl => {
                self.reverse = !self.reverse;
                self.resort();
            }
            KeyCode::Tab => self.switch_mode(self.mode.cycle(1)),
            KeyCode::BackTab => self.switch_mode(self.mode.cycle(MODES.len() - 1)),
            KeyCode::Left if shift => self.resize(-5),
            KeyCode::Right if shift => self.resize(5),
            _ => {
                if self.input().edit(key) {
                    self.edited();
                }
            }
        }
        false
    }

    fn handle_mouse(&mut self, m: MouseEvent) {
        let pos = Position::new(m.column, m.row);
        if self.show_unread {
            match m.kind {
                MouseEventKind::ScrollDown => self.unread_scroll = self.unread_scroll.saturating_add(3),
                MouseEventKind::ScrollUp => self.unread_scroll = self.unread_scroll.saturating_sub(3),
                MouseEventKind::Down(_) => self.show_unread = false,
                _ => {}
            }
            return;
        }
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let on_divider = self.body.contains(pos)
                    && (m.column + 1 == self.list_area.right() || m.column == self.preview_area.x);
                if on_divider {
                    self.dragging = true;
                } else if self.sort_rect.contains(pos) {
                    self.cycle_sort();
                } else if let Some(&(_, button)) = self.buttons.iter().find(|(r, _)| r.contains(pos)) {
                    match button {
                        Button::Mode(mode) if mode != self.mode => self.switch_mode(mode),
                        Button::Mode(_) => {}
                        Button::All => self.toggle_all(),
                        b => self.toggle_match(b),
                    }
                } else if self.message_rect.contains(pos) && !self.unread.is_empty() {
                    self.toggle_unread();
                } else if self.list_inner.contains(pos) {
                    let i = self.list.offset() + (m.row - self.list_inner.y) as usize;
                    if i < self.view.len() {
                        self.list.select(Some(i));
                        self.touched = true;
                        let path = self.selected().map(|f| f.path.clone()).unwrap_or_default();
                        let double = self.last_click.as_ref().is_some_and(|(t, p)| *p == path && t.elapsed() < DOUBLE_CLICK);
                        self.last_click = if double { None } else { Some((Instant::now(), path)) };
                        if double {
                            self.open_selected();
                        }
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                let left = m.column.saturating_sub(self.body.x) as u32 + 1;
                let pct = left * 100 / self.body.width.max(1) as u32;
                self.split = (pct as u16).clamp(SPLIT.1, SPLIT.2);
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.dragging = false;
                save_config("split", &self.split.to_string());
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let down = m.kind == MouseEventKind::ScrollDown;
                if self.preview_area.contains(pos) {
                    self.scroll_preview(down, 3);
                } else if self.list_area.contains(pos) {
                    self.scroll_list(down, 3);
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
        self.message_rect = self.draw_footer(frame, footer);
        if self.show_unread {
            self.draw_unread(frame, body);
        }
        if !self.truecolor {
            for cell in &mut frame.buffer_mut().content {
                (cell.fg, cell.bg) = (to_256(cell.fg), to_256(cell.bg));
            }
        }
    }

    fn draw_search(&mut self, frame: &mut Frame, area: Rect) {
        let t = THEMES[self.theme];
        let bad = self.query_error.is_some();
        let globs = self.field_title("^g", "files", &self.globs, self.focus == Focus::Globs, self.glob_error.is_some());
        let globs_w = globs.width() as u16;
        let hint = self.field_hint("^g", self.focus == Focus::Globs, &self.globs, area.width, globs_w);
        let block = panel(if bad { RED } else { t.border })
            .title(pill("grepvine", INK, t.accent))
            .title_bottom(globs)
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let example = "e.g. *.pdf !old/".fg(t.muted).italic();
        draw_field(frame, area, globs_w, hint, &self.globs, self.focus == Focus::Globs, example);

        // The menu on the right, as roomy as the query allows (see QUERY_ROOM).
        let avail = inner.width.saturating_sub(2); // right of the prompt
        let width = |menu: &[(Span, Option<Button>)]| menu.iter().map(|(s, _)| s.width() as u16).sum::<u16>() + 2;
        let mut menus: Vec<_> = (0..5).map(|level| self.search_menu(level)).collect();
        let fit = |room: u16| menus.iter().position(|m| width(m) + room <= avail);
        let menu = match fit(QUERY_ROOM.0).or_else(|| fit(QUERY_ROOM.1)) {
            Some(level) => menus.swap_remove(level),
            None => Vec::new(),
        };
        let menu_w = if menu.is_empty() { 0 } else { width(&menu) };
        let prompt_area = Rect { width: inner.width.min(2), ..inner };
        let query_area = Rect { x: inner.x + 2, width: avail - menu_w, ..inner };
        let menu_area = Rect { x: query_area.right() + 2, width: menu_w.saturating_sub(2), ..inner };
        let (mut x, mut spans) = (menu_area.x, Vec::new());
        self.buttons.clear();
        for (span, button) in menu {
            let w = span.width() as u16;
            if let Some(b) = button {
                self.buttons.push((Rect::new(x, inner.y, w, 1), b));
            }
            x += w;
            spans.push(span);
        }
        frame.render_widget(Line::from(spans), menu_area);

        frame.render_widget("❯ ".fg(if bad { RED } else { t.accent }).bold(), prompt_area);
        if self.query.text.is_empty() {
            frame.render_widget("type to search…".fg(t.muted).italic(), query_area);
        }
        let col = self.query.text[..self.query.cursor].width() as u16;
        let scroll = col.saturating_sub(query_area.width.saturating_sub(1));
        frame.render_widget(Paragraph::new(self.query.text.as_str()).scroll((0, scroll)), query_area);
        if self.focus == Focus::Query {
            frame.set_cursor_position((query_area.x + col - scroll, query_area.y));
        }
    }

    /// The search bar's menu: modes, the case, whole-word, regex and all-files toggles, each with
    /// its key hint. Higher levels are narrower: 1 drops the hints but `tab`, 2 drops that too, 3 shortens "all files",
    /// 4 hides the case and whole-word toggles while they're off.
    fn search_menu(&self, level: usize) -> Vec<(Span<'static>, Option<Button>)> {
        let t = THEMES[self.theme];
        let pill = |text: String, lit: bool| if lit { text.fg(INK).bg(t.accent).bold() } else { text.fg(t.secondary) };
        let key = |k: &'static str| (k.fg(t.accent).bold(), None);
        let gap = |n: usize| (" ".repeat(n).into(), None);
        let mut menu = Vec::new();
        for m in MODES {
            menu.push((pill(format!(" {} ", m.label()), m == self.mode), Some(Button::Mode(m))));
            menu.push(gap(1));
        }
        if level < 2 {
            menu.extend([(" ⇆ ".fg(t.muted), None), key("tab"), gap(3)]);
        } else {
            menu.push(gap(1));
        }
        // As in editors' search boxes: match case, whole words, regex (lit while it is one, the
        // default).
        let toggles = [(" Aa ", self.case, Button::Case, "^y"), (" ab ", self.word, Button::Word, "^d"), (" .* ", !self.fixed, Button::Fixed, "^l")];
        for (i, (label, lit, button, k)) in toggles.into_iter().enumerate() {
            if level == 4 && !lit && button != Button::Fixed {
                continue; // off, as by default
            }
            let label = pill(label.into(), lit);
            menu.push((if button == Button::Word { label.underlined() } else { label }, Some(button)));
            menu.extend(match (level, i) {
                (0, 2) => vec![gap(1), key(k), gap(3)],
                (0, _) => vec![gap(1), key(k), gap(2)],
                (_, 2) => vec![gap(2)],
                _ => vec![gap(1)],
            });
        }
        let (mark, what) = (if self.all { '✓' } else { '○' }, if level < 3 { "all files" } else { "all" });
        menu.push((pill(format!(" {mark} {what} "), self.all), Some(Button::All)));
        if level == 0 {
            menu.extend([gap(1), key("^o")]);
        }
        menu
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let t = THEMES[self.theme];
        let (n, shown) = (self.files.len(), self.view.len());
        let count = if self.filter.text.is_empty() { String::new() } else { format!("{shown} of ") };
        let mut title = vec![pill(&format!("{count}{n} result{}", if n == 1 { "" } else { "s" }), t.title_fg, t.title)];
        if self.pending > 0 {
            title.extend([" searching… ".fg(t.accent).italic(), "^c".fg(t.accent).bold(), " stops".fg(t.muted)]);
        } else if self.stopped {
            title.push(" stopped".fg(t.muted).italic());
        }
        // When the title gets crowded (e.g. a long count + "searching…"), the word "sort" goes
        // first, then the whole sort order: the count matters more.
        let left = Line::from(title.clone()).width() + 4; // + corners and some border between
        let sort = [" sort ", " "].into_iter().map(|prefix| {
            Line::from(vec![
                prefix.fg(t.muted),
                self.sort.label().fg(t.secondary).bold(),
                if self.reverse { " rev".fg(t.accent).bold() } else { "".into() },
                " ^s ".fg(t.accent),
            ])
        });
        let sort = sort.into_iter().find(|l| left + l.width() <= area.width as usize).unwrap_or_default();
        let w = sort.width() as u16;
        self.sort_rect = if w == 0 { Rect::default() } else { Rect::new(area.right().saturating_sub(w + 1), area.y, w, 1) };
        // The filter field sits in the bottom border; its text is drawn last (see the end).
        let filter = self.field_title("^f", "filter", &self.filter, self.focus == Focus::Filter, false);
        let filter_w = filter.width() as u16;
        let hint = self.field_hint("^f", self.focus == Focus::Filter, &self.filter, area.width, filter_w);
        let block = panel(if self.dragging { t.accent } else { t.border })
            .title(Line::from(title))
            .title(sort.right_aligned())
            .title_bottom(filter);
        self.list_inner = block.inner(area);

        if self.query.text.is_empty() {
            let hint = vec![
                Line::raw(""),
                Line::from(vec![" Start typing to search".fg(t.secondary)]),
                Line::from(vec![" everything in this folder.".fg(t.secondary)]),
                Line::raw(""),
                Line::from(vec![" End with ".fg(t.muted), "/".fg(t.accent).bold(), " to find folders".fg(t.muted)]),
                Line::from(vec![" by name, e.g. ".fg(t.muted), "plan/".fg(t.accent).bold()]),
            ];
            frame.render_widget(Paragraph::new(hint).block(block), area);
        } else if let Some(lines) = self.empty_list_note() {
            let rows: Vec<_> = lines.iter().flat_map(|l| wrap(l, self.list_inner.width as usize, 1)).collect();
            frame.render_widget(Paragraph::new(rows).block(block), area);
        } else {
            self.draw_rows(frame, block, area);
        }
        draw_field(frame, area, filter_w, hint, &self.filter, self.focus == Focus::Filter, "".into());
    }

    /// What the list says instead of results: why the query or a file pattern is invalid, or
    /// that nothing was found, with what to try next.
    fn empty_list_note(&self) -> Option<Vec<Line<'static>>> {
        let t = THEMES[self.theme];
        let key = |k: &'static str| k.fg(t.accent).bold();
        let bad = self.query_error.as_ref().map(|e| ("regex", e, "^l", " searches for it as plain text."));
        let bad = bad.or(self.glob_error.as_ref().map(|e| ("file pattern", e, "^g", " edits the file patterns.")));
        if let Some((what, why, k, fix)) = bad {
            return Some(vec![
                Line::raw(""),
                Line::from(format!(" Not a valid {what}:").fg(RED).bold()),
                Line::from(format!(" {why}").fg(RED)),
                Line::raw(""),
                Line::from(vec![" ".into(), key(k), fix.fg(t.muted)]),
            ]);
        }
        if !self.view.is_empty() || self.pending > 0 || self.searched != self.query.text {
            return None;
        }
        if !self.files.is_empty() {
            return Some(vec![Line::raw(""), " Nothing passes the filter.".fg(t.secondary).into()]);
        }
        if self.stopped {
            return Some(vec![Line::raw(""), " Stopped before anything was found.".fg(t.secondary).into()]);
        }
        let mut lines = vec![Line::raw(""), " No matches.".fg(t.secondary).into(), Line::raw("")];
        if self.case {
            lines.push(Line::from(vec![" ".into(), key("^y"), " ignores case.".fg(t.muted)]));
        }
        if self.word {
            lines.push(Line::from(vec![" ".into(), key("^d"), " also finds parts of words.".fg(t.muted)]));
        }
        let globs = self.globs.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !globs.is_empty() {
            lines.push(Line::from(vec![" ".into(), key("^g"), " limits the search to ".fg(t.muted), globs.fg(t.secondary).bold(), ".".fg(t.muted)]));
        }
        if self.mode != Mode::Both {
            let next = format!(" switches to {}.", self.mode.cycle(1).label());
            lines.push(Line::from(vec![" ".into(), key("tab"), next.fg(t.muted)]));
        }
        if !self.all {
            lines.push(Line::from(vec![" ".into(), key("^o"), " also searches ignored and hidden files.".fg(t.muted)]));
        }
        Some(lines)
    }

    /// The title of a text field in a panel's bottom border (the list filter, the file
    /// patterns): its key while it's empty and unfocused. `draw_field` draws the text.
    fn field_title(&self, key: &'static str, name: &'static str, input: &Input, focused: bool, bad: bool) -> Line<'static> {
        let t = THEMES[self.theme];
        if focused || !input.text.is_empty() {
            let (label, prompt) = if bad { (RED, RED) } else { (t.muted, t.accent) };
            Line::from(vec![format!(" {name} ").fg(label), "❯ ".fg(prompt).bold()])
        } else {
            Line::from(vec![format!(" {key} ").fg(t.accent), format!("{name} ").fg(t.muted)])
        }
    }

    /// Right after a field's text: how to leave the field while it has the cursor,
    /// how to get back into it while it has text. Shorter, then gone, rather than leave its text
    /// under 12 cells (`width`: the panel's, `title_w`: the field title's).
    fn field_hint(&self, key: &'static str, focused: bool, input: &Input, width: u16, title_w: u16) -> Line<'static> {
        let t = THEMES[self.theme];
        let (k, m) = (|s: &'static str| s.fg(t.accent).bold(), |s: &'static str| s.fg(t.muted));
        let hints = if focused {
            vec![
                Line::from(vec![" ".into(), k(key), m(" back to query · "), k("esc"), m(" clear ")]),
                Line::from(vec![" ".into(), k(key), m(" back · "), k("esc"), m(" clear ")]),
                Line::from(vec![" ".into(), k(key), m(" back ")]),
            ]
        } else if !input.text.is_empty() {
            vec![Line::from(vec![" ".into(), k(key), m(" edit ")])]
        } else {
            vec![]
        };
        // Corners, the title, the text, a cell of border on each side of the hint.
        let fits = |l: &Line| 2 + title_w as usize + 12 + 2 + l.width() <= width as usize;
        hints.into_iter().find(fits).unwrap_or_default()
    }

    /// The result rows of the list, inside `block`.
    fn draw_rows(&mut self, frame: &mut Frame, block: Block, area: Rect) {
        let t = THEMES[self.theme];
        let shown = self.view.len();

        // Sorting by size or date shows them in a column, instead of the hit counts; either goes
        // when it would leave the path less than 16 cells.
        let room = (self.list_inner.width as usize).saturating_sub(2 + 6); // minus marker and badge
        let column = match self.sort {
            Sort::Size => 9,      // "1023.9 KB"
            Sort::Modified => 12, // "Nov 29 14:05"
            // Hit counts: at least 4 wide, wider if a count needs it (keeps the rows aligned).
            _ if self.mode.contents() => self.files.iter().map(|f| f.hits).max().unwrap_or(0).to_string().len().max(4),
            _ => 0,
        };
        let column = if room >= column + 1 + 16 { column } else { 0 };
        let room = if column > 0 { room - column - 1 } else { room };
        let selected = self.list.selected();
        // Build only the visible rows (a full list of 100k+ items per frame is slow), scrolling
        // like List would: just enough to keep the selection in view.
        let height = self.list_inner.height as usize;
        let mut offset = self.list.offset();
        if let Some(sel) = selected {
            offset = offset.min(sel).max((sel + 1).saturating_sub(height));
        }
        let offset = offset.min(shown.saturating_sub(height));
        let end = (offset + height).min(shown);
        let items = self.view[offset..end].iter().map(|&j| &self.files[j]).zip(offset..).map(|(f, i)| {
            let (dir, base) = f.path.split_at(f.path.len() - basename(&f.path).len());
            // The selected row is all in the title pill's text color, which suits its
            // background (the same in the terminal theme), whatever the palette.
            let sel = Some(i) == selected;
            let fg = |c| if sel { t.title_fg } else { c };
            let mut spans = vec![badge(f), Span::raw(" ")];
            if column > 0 {
                spans.push(match self.sort {
                    Sort::Size => {
                        let size = if f.dir { String::new() } else { human_size(f.size) };
                        format!("{size:>column$} ").fg(fg(t.secondary))
                    }
                    Sort::Modified => format!("{:>column$} ", short_date(f.modified)).fg(fg(t.secondary)),
                    _ => {
                        let hits = if f.hits > 0 { f.hits.to_string() } else { String::new() };
                        format!("{hits:>column$} ").fg(fg(t.count))
                    }
                });
            }
            spans.push(fit_dir(dir, base, room).fg(fg(t.muted)));
            spans.push(match (f.name_match, sel) {
                (true, true) => base.fg(t.title_fg).bold().underlined(), // the match color may not show on the bar
                (true, false) => base.fg(t.hit).bold(),
                (false, true) => base.fg(t.title_fg).bold(),
                (false, false) => Span::raw(base),
            });
            if f.dir {
                spans.push("/".fg(fg(t.muted)));
            }
            // Row background as item style (not highlight_style), so the badge keeps its color.
            let item = ListItem::new(Line::from(spans));
            if sel { item.style(Style::new().bg(t.selected)) } else { item }
        });
        let list = List::new(items)
            .block(block)
            .highlight_symbol(Line::from("┃ ".fg(t.accent)))
            .highlight_spacing(HighlightSpacing::Always);
        let mut visible = ListState::default().with_selected(selected.map(|i| i - offset));
        frame.render_stateful_widget(list, area, &mut visible);
        *self.list.offset_mut() = offset; // used by mouse clicks

    }

    /// The preview as rows `width` cells wide (wrapped lines go on below the text, not the line
    /// numbers), each with whether it starts a hit line (for Shift-↓/↑).
    fn preview_rows(&self, width: usize) -> Vec<(Line<'static>, bool)> {
        let t = THEMES[self.theme];
        let mut lines = Vec::with_capacity(self.preview.len());
        let mut last = None;
        for l in &self.preview {
            if let (Some(prev), Some(n)) = (last, l.number)
                && n > prev + 1
            {
                lines.push((Line::from("   ┈┈┈".fg(t.border)), false));
            }
            last = l.number;
            let num = format!("{:>5}  ", l.number.map_or(String::new(), |n| n.to_string()));
            let gutter = num.len();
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
            let hit = !l.hits.is_empty();
            lines.extend(wrap(&Line::from(spans), width, gutter).into_iter().enumerate().map(|(i, row)| (row, hit && i == 0)));
        }
        lines
    }

    fn draw_preview(&mut self, frame: &mut Frame, area: Rect) {
        let t = THEMES[self.theme];
        let width = area.width.saturating_sub(2) as usize;
        let rows = self.preview_rows(width);
        let hit_rows: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].1).collect();
        let mut lines: Vec<Line> = rows.into_iter().map(|(line, _)| line).collect();
        if lines.is_empty() && !self.preview_loading && self.selected().is_some() {
            lines = wrap(&match &self.preview_error {
                Some(e) => Line::from(e.as_str().fg(RED)),
                None => Line::from("no text preview".fg(t.secondary).italic()),
            }, width, 0);
        }
        // Not past the end.
        let max = lines.len().saturating_sub(area.height.saturating_sub(2) as usize);
        let scroll = self.preview_scroll.min(max.try_into().unwrap_or(u16::MAX));
        let name = self.selected().map_or("preview", |f| basename(&f.path));
        let mut block = panel(if self.dragging { t.accent } else { t.border }).title(pill(name, t.title_fg, t.title));
        if self.preview_loading {
            block = block.title(Line::from("loading… ".fg(t.accent).italic()).right_aligned());
        } else if let Some(hits) = self.selected().map(|f| f.hits).filter(|&n| n > 0) {
            // "12 hits · 3/9": rga's count, then which hit line is near the top (the one
            // Shift-↓/↑ last jumped to) of the hit lines shown, or that rga stopped at the cap.
            let n = hit_rows.len();
            // At the top that's the first, even with more hit lines in the margin above it.
            let reached = hit_rows.iter().filter(|&&i| i.saturating_sub(HIT_MARGIN) <= scroll as usize).count();
            let at = if scroll == 0 { 1 } else { reached.max(1) };
            let place = if n >= PREVIEW_MAX_MATCHES { format!("first {n} lines") } else { format!("{at}/{n}") };
            let count = format!("{hits} hit{}", if hits == 1 { "" } else { "s" });
            let full = Line::from(vec![format!(" {count}").fg(t.count).bold(), " · ".fg(t.muted), place.fg(t.secondary), " ".into()]);
            let short = Line::from(vec![format!(" {count} ").fg(t.count).bold()]);
            // Corners, the name pill and a cell of border before each title.
            let fits = |l: &Line| 4 + name.width() + 2 + l.width() <= area.width as usize;
            let options = if n > 0 { vec![full, short] } else { vec![short] }; // no hit lines (yet)
            if let Some(l) = options.into_iter().find(fits) {
                block = block.title(l.right_aligned());
            }
        }
        frame.render_widget(Paragraph::new(lines).block(block).scroll((scroll, 0)), area);
        self.preview_scroll = scroll;
    }

    /// The files the search couldn't read, each with why, over the middle of `area`.
    fn draw_unread(&mut self, frame: &mut Frame, area: Rect) {
        let t = THEMES[self.theme];
        let (w, h) = ((area.width * 4 / 5).max(30).min(area.width), (area.height * 4 / 5).max(6).min(area.height));
        let popup = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
        let n = self.unread.len();
        let title = format!("couldn't read {n} file{}", if n == 1 { "" } else { "s" });
        let block = panel(t.accent)
            .title(pill(&title, t.title_fg, t.title))
            .title_bottom(Line::from(vec![" esc ".fg(t.accent).bold(), "close ".fg(t.muted)]))
            .padding(Padding::horizontal(1));
        let inner = block.inner(popup);
        let mut rows = Vec::new();
        for (path, why) in &self.unread {
            rows.extend(wrap(&Line::from(path.as_str().fg(t.secondary).bold()), inner.width as usize, 0));
            rows.extend(wrap(&Line::from(format!("  {why}").fg(t.muted)), inner.width as usize, 2));
        }
        let max = rows.len().saturating_sub(inner.height as usize);
        self.unread_scroll = self.unread_scroll.min(max.try_into().unwrap_or(u16::MAX));
        frame.render_widget(Clear, popup);
        frame.render_widget(Paragraph::new(rows).block(block).scroll((self.unread_scroll, 0)), popup);
    }

    /// Returns where the message went, if there's one.
    fn draw_footer(&self, frame: &mut Frame, area: Rect) -> Rect {
        let t = THEMES[self.theme];
        // Key hints, or the latest message, on the right.
        let right = match &self.message {
            Some((text, color, _)) => Line::from(pill(text, INK, *color)),
            None => {
                let keys = [("⏎", "open"), ("⇧↑↓", "next hit"), ("⇧←→", "resize"), ("pgup/dn", "scroll"), ("^t", "theme"), ("esc", if self.focus == Focus::Query { "quit" } else { "clear" })];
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
        if let Some(f) = self.selected()
            && f.path != basename(&f.path)
        {
            info.push(format!("  {}", f.path).fg(t.muted));
        }
        frame.render_widget(Line::from(info), info_area);
        if self.message.is_some() { right_area } else { Rect::default() }
    }
}

/// A one-line text field (the query, the list filter). `cursor` is a byte offset that always
/// sits on a char boundary.
#[derive(Default)]
struct Input {
    text: String,
    cursor: usize,
}

impl Input {
    fn new(text: String) -> Self {
        Input { cursor: text.len(), text }
    }

    fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    fn delete_range(&mut self, from: usize, to: usize) {
        if from < to {
            self.text.replace_range(from..to, "");
            self.cursor = from;
        }
    }

    fn prev_char(&self) -> usize {
        self.text[..self.cursor].chars().next_back().map_or(0, char::len_utf8)
    }

    fn next_char(&self) -> usize {
        self.text[self.cursor..].chars().next().map_or(0, char::len_utf8)
    }

    /// Handles an editing key. True if the text changed. Every edit inserts or deletes, so a
    /// change shows in the length.
    fn edit(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Cmd arrives only from terminals speaking the kitty keyboard protocol; most macOS
        // terminals instead send the shell keys below (Ghostty: ⌘⌫ → Ctrl-U, ⌥← → Esc b).
        let cmd = key.modifiers.intersects(KeyModifiers::SUPER | KeyModifiers::META);
        // Word-wise: Option on macOS, Ctrl on Linux; either works everywhere.
        let word = alt || ctrl;
        let (at, len) = (self.cursor, self.text.len());
        let (word_start, word_end) = (word_left(&self.text, at), word_right(&self.text, at));
        match key.code {
            KeyCode::Left if cmd => self.cursor = 0,
            KeyCode::Right if cmd => self.cursor = len,
            KeyCode::Backspace if cmd => self.delete_range(0, at),
            KeyCode::Delete if cmd => self.delete_range(at, len),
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
            KeyCode::Char('k') if ctrl => self.delete_range(at, len),
            KeyCode::Home => self.cursor = 0,
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::End => self.cursor = len,
            KeyCode::Char('e') if ctrl => self.cursor = len,
            KeyCode::Left => self.cursor -= self.prev_char(),
            KeyCode::Right => self.cursor += self.next_char(),
            KeyCode::Backspace => self.delete_range(at - self.prev_char(), at),
            KeyCode::Delete => self.delete_range(at, at + self.next_char()),
            // Neither modifier, or both (AltGr, e.g. for @ on German keyboards).
            KeyCode::Char(c) if ctrl == alt => self.insert(c),
            _ => {}
        }
        self.text.len() != len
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

/// The text of a field in the bottom border of `area`, after its title (`title_w` cells, see
/// `App::field_title`) and followed by its hint (`App::field_hint`), leaving a cell of border
/// before the corner; scrolls like the query. `example` shows while it's empty and focused.
fn draw_field(frame: &mut Frame, area: Rect, title_w: u16, hint: Line, input: &Input, focused: bool, example: Span) {
    if !focused && input.text.is_empty() {
        return;
    }
    let hint_w = hint.width() as u16;
    let x = area.x + 1 + title_w;
    let room = area.right().saturating_sub(x + 2 + hint_w);
    let col = input.text[..input.cursor].width() as u16;
    let scroll = col.saturating_sub(room.saturating_sub(1));
    let y = area.bottom().saturating_sub(1);
    let text = if input.text.is_empty() { example } else { Span::raw(input.text.as_str()) };
    let line = Line::from(vec![text, " ".into()]); // a space before the border goes on
    let w = (line.width() as u16 - scroll).min(room);
    frame.render_widget(Paragraph::new(line).scroll((0, scroll)), Rect::new(x, y, w, 1));
    frame.render_widget(hint, Rect::new(x + w, y, hint_w, 1));
    if focused {
        frame.set_cursor_position((x + col - scroll, y));
    }
}

fn pill(text: &str, fg: Color, bg: Color) -> Span<'static> {
    format!(" {text} ").fg(fg).bg(bg).bold()
}

/// Wraps `line` into rows of `width` cells, at spaces where it can, continuing past the first
/// `indent` cells (the line numbers). Paragraph's own wrapping can't indent.
fn wrap(line: &Line, width: usize, indent: usize) -> Vec<Line<'static>> {
    let cells: Vec<(char, Style)> = line.spans.iter().flat_map(|s| s.content.chars().map(move |c| (c, s.style))).collect();
    let hang = if width > indent + 8 { indent } else { 0 }; // too narrow: use the whole row
    let (mut rows, mut start) = (Vec::new(), 0);
    while start < cells.len() || rows.is_empty() {
        let pad = if rows.is_empty() { 0 } else { hang };
        let (mut end, mut w, mut space) = (start, pad, None);
        while let Some(&(c, _)) = cells.get(end) {
            w += c.width().unwrap_or(0);
            if w > width {
                break;
            }
            end += 1;
            if c == ' ' && end > indent {
                space = Some(end); // break after it (not inside the line numbers)
            }
        }
        if end < cells.len() && let Some(s) = space {
            end = s;
        }
        end = end.max(start + 1).min(cells.len()); // a char wider than the row gets one anyway
        let mut spans = vec![Span::raw(" ".repeat(pad))];
        for &(c, style) in &cells[start..end] {
            match spans.last_mut() {
                Some(s) if s.style == style => s.content.to_mut().push(c),
                _ => spans.push(Span::styled(c.to_string(), style)),
            }
        }
        rows.push(Line::from(spans));
        start = end;
    }
    rows
}

/// fzf-style filter: each space-separated term of `filter` appears in `path` in order, not
/// necessarily together ("rdmp" finds ROADMAP.md). Smart case, like the query.
fn fuzzy_match(filter: &str, path: &str) -> bool {
    let fold = !filter.chars().any(char::is_uppercase);
    // ASCII fast path: Unicode lowercasing made this 4x slower (55 ms per keystroke at 200k).
    let norm = |c: char| match c {
        _ if !fold => c,
        _ if c.is_ascii() => c.to_ascii_lowercase(),
        _ => c.to_lowercase().next().unwrap_or(c),
    };
    filter.split_whitespace().all(|term| {
        let mut rest = path.chars().map(norm);
        term.chars().map(norm).all(|c| rest.any(|p| p == c))
    })
}

/// Local time like `ls -l`: "Nov 29 14:05" within the last half year, else "Nov 29  2024".
fn short_date(t: SystemTime) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    let month = MONTHS[tm.tm_mon.clamp(0, 11) as usize];
    let recent = SystemTime::now().duration_since(t).is_ok_and(|age| age.as_secs() < 182 * 86400);
    if recent {
        format!("{month} {:>2} {:02}:{:02}", tm.tm_mday, tm.tm_hour, tm.tm_min)
    } else {
        format!("{month} {:>2}  {}", tm.tm_mday, tm.tm_year + 1900)
    }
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

/// A line of `rga --count-matches --null`: "PATH\0COUNT".
fn parse_count(line: &str) -> Option<Msg> {
    let (path, count) = line.split_once('\0')?;
    Some(found(path.to_string(), count.parse().ok()?, false))
}

/// A search result with the file's size and modification time (for sorting).
fn found(path: String, hits: u64, name_match: bool) -> Msg {
    let meta = fs::metadata(&path).ok();
    let dir = meta.as_ref().is_some_and(|m| m.is_dir());
    // A directory's own size is filesystem bookkeeping; 0 keeps folders together when sorting.
    let size = if dir { 0 } else { meta.as_ref().map_or(0, |m| m.len()) };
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

/// How rg starts its message about a file pattern it can't parse.
const GLOB_ERROR: &str = "error parsing glob '";

/// The reason in rg's message about a bad file pattern, e.g. "unclosed character class; missing ']'".
fn glob_cause(error: &str) -> Option<String> {
    let (_, rest) = error.split_once(GLOB_ERROR)?;
    Some(rest.split_once("': ").map_or(rest, |(_, why)| why).to_string())
}

/// Boils rga's stderr down to one line for the footer: "couldn't read FILE and N more files:
/// CAUSE" (the innermost "Caused by" line that says something), else the last line. Also lists
/// each file it couldn't read with why: what the extracting tool said last (e.g. pdftotext's
/// "Couldn't read xref table"), else that file's innermost cause. Streams, as a search over
/// many broken files can print a lot.
fn read_errors(stderr: impl BufRead) -> (Option<String>, Vec<(String, String)>) {
    let (mut cause, mut last, mut failed, mut first) = (None, None, 0, None);
    // Path, the tool's last word, the innermost cause; `in_file` while lines are about the last one.
    let (mut files, mut in_file) = (Vec::<(String, Option<String>, Option<String>)>::new(), false);
    for line in stderr.split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line);
        let l = line.trim();
        if l.is_empty() || l.starts_with('{') || l.starts_with("---") {
            continue;
        }
        if let Some(rest) = l.strip_prefix("rg: ") {
            if let Some((path, _)) = rest.split_once(": preprocessor command failed") {
                failed += 1;
                first.get_or_insert_with(|| basename(path).to_string()); // the footer is narrow
                files.push((path.to_string(), None, None));
                in_file = true;
                continue;
            }
            in_file = false;
            if let Some((path, why)) = rest.split_once(": ")
                && why.contains("(os error") // e.g. "Permission denied (os error 13)"
            {
                files.push((path.to_string(), Some(why.to_string()), None));
            }
        }
        let file = files.last_mut().filter(|_| in_file);
        match l.split_once(": ") {
            Some((n, rest)) if n.parse::<u32>().is_ok() => {
                let noise = ["ExitStatus(", "subprocess: ", "adapting "].iter().any(|p| rest.starts_with(p));
                if !noise {
                    cause = Some(rest.to_string());
                    if let Some(f) = file {
                        f.2 = Some(rest.to_string());
                    }
                }
            }
            _ => {
                let rga_says = l.contains(" adapter: ") || l.starts_with("Error: ") || l == "Caused by:";
                if let Some(f) = file.filter(|_| !rga_says) {
                    f.1 = Some(l.to_string());
                }
                last = Some(l.to_string());
            }
        }
    }
    let unread = files.into_iter().map(|(path, said, why)| (path, said.or(why).unwrap_or_else(|| "no reason given".into())));
    let unread = unread.collect();
    let Some(first) = first else { return (cause.or(last), unread) };
    let more = match failed - 1 {
        0 => String::new(),
        1 => " and 1 more file".into(),
        n => format!(" and {n} more files"),
    };
    let why = cause.map_or(String::new(), |c| format!(": {c}"));
    (Some(format!("couldn't read {first}{more}{why}")), unread)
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
    let (text, hits) = clip_line(text, hits);
    Some(Msg::Preview(PreviewLine { number: data["line_number"].as_u64(), text, hits }))
}

/// Cuts a line longer than PREVIEW_LINE_MAX down to that many bytes, starting a little before
/// its first hit, with "…" where text was cut. The preview re-wraps every line on each draw, so
/// a minified file's one 5 MB line would otherwise take 100 ms per frame.
fn clip_line(text: String, hits: Vec<(usize, usize)>) -> (String, Vec<(usize, usize)>) {
    if text.len() <= PREVIEW_LINE_MAX {
        return (text, hits);
    }
    let first = hits.iter().map(|h| h.0).min().unwrap_or(0);
    let mut start = first.saturating_sub(PREVIEW_LINE_MAX / 8); // some context before the hit
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + PREVIEW_LINE_MAX).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let lead = if start > 0 { "…" } else { "" };
    let tail = if end < text.len() { "…" } else { "" };
    let hits = hits.into_iter().filter(|&(a, b)| a >= start && b <= end);
    let hits = hits.map(|(a, b)| (a - start + lead.len(), b - start + lead.len())).collect();
    (format!("{lead}{}{tail}", &text[start..end]), hits)
}

/// A line's raw bytes as display text: tabs go to the next stop, other control chars become
/// spaces, bytes that aren't UTF-8 are read as Latin-1 (the usual culprit). Also returns where
/// each byte offset ends up in the text, for the hit ranges.
fn line_text(bytes: &[u8]) -> (String, Vec<usize>) {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    let mut text = String::with_capacity(end);
    let mut offsets = Vec::with_capacity(bytes.len() + 1);
    let mut col = 0; // display column, for tab stops
    for chunk in bytes[..end].utf8_chunks() {
        for c in chunk.valid().chars() {
            offsets.extend(std::iter::repeat_n(text.len(), c.len_utf8()));
            if c == '\t' {
                let n = TAB_WIDTH - col % TAB_WIDTH;
                text.extend(std::iter::repeat_n(' ', n));
                col += n;
            } else {
                let c = if c.is_ascii_control() { ' ' } else { c };
                text.push(c);
                col += c.width().unwrap_or(0);
            }
        }
        for &b in chunk.invalid() {
            offsets.push(text.len());
            text.push(if b >= 0xA0 { char::from(b) } else { '?' });
            col += 1;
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

/// The query as a regex for name search, matching like rga with `-s` (`case`) and `-w`
/// (`word`: as rg does it, between non-word characters or the ends).
fn name_regex(query: &str, case: bool, word: bool) -> Result<Regex, regex::Error> {
    RegexBuilder::new(query).build()?; // errors about the query, not the wrapping below
    let query = if word { format!(r"(?:^|\W)(?:{query})(?:$|\W)") } else { query.to_string() };
    RegexBuilder::new(&query).case_insensitive(!case).build()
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
    // Reads in chunks, so memory stays flat; skips files over 64 MB to stay snappy.
    if size > 64 << 20 {
        return None;
    }
    let mut file = BufReader::with_capacity(64 << 10, fs::File::open(path).ok()?);
    let (mut lines, mut last, mut first) = (0, b'\n', true);
    loop {
        let chunk = file.fill_buf().ok()?;
        if chunk.is_empty() {
            break;
        }
        if first && chunk[..chunk.len().min(8192)].contains(&0) {
            return None; // binary (also zip-based office docs)
        }
        lines += chunk.iter().filter(|&&b| b == b'\n').count();
        (last, first) = (chunk[chunk.len() - 1], false);
        let n = chunk.len();
        file.consume(n);
    }
    lines += usize::from(last != b'\n'); // a last line without a newline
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

/// Remembered settings (theme, sort, search, split): $XDG_CONFIG_HOME/grepvine/NAME or
/// ~/.config/grepvine/NAME. None in tests, which must not touch the user's settings.
fn config_file(name: &str) -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute()) // the XDG spec: ignore an empty or relative one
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

/// The mode and toggles remembered in `search`, e.g. "names all case": the mode's name and
/// the toggles that are on (all, case, word, plain).
const MODE_WORDS: [&str; 3] = ["contents", "names", "both"];

/// Remembers that toggle `word` was turned on or off, leaving the rest as saved (not as it is
/// now, which may come from options for this run).
fn remember(word: &str, on: bool) {
    let saved = load_config("search").unwrap_or_default();
    save_config("search", &updated_words(&saved, &[word], on.then_some(word)));
}

fn remember_mode(mode: Mode) {
    let saved = load_config("search").unwrap_or_default();
    save_config("search", &updated_words(&saved, &MODE_WORDS, Some(&mode.label().to_lowercase())));
}

/// `saved` without the words in `drop`, plus `add`.
fn updated_words(saved: &str, drop: &[&str], add: Option<&str>) -> String {
    let mut words: Vec<&str> = saved.split_whitespace().filter(|w| !drop.contains(w)).collect();
    words.extend(add);
    words.join(" ")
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

/// Spells options out one per word: `--sort=size` → `--sort size`, `-nr` → `-n -r`.
/// Everything after `--` stays as it is.
fn split_flags(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let (mut out, mut args) = (Vec::new(), args.into_iter());
    while let Some(arg) = args.next() {
        match arg.split_once('=') {
            _ if arg == "--" => {
                out.push(arg);
                out.extend(args.by_ref());
            }
            Some((key, value)) if key.starts_with("--") => out.extend([key.to_string(), value.to_string()]),
            _ if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2 => {
                out.extend(arg[1..].chars().map(|c| format!("-{c}")))
            }
            _ => out.push(arg),
        }
    }
    out
}

struct Args {
    mode: Mode,
    query: String,
    theme: usize,
    sort: Sort,
    reverse: bool,
    all: bool,
    fixed: bool,
    case: bool,
    word: bool,
    globs: String,
    split: u16,
}

fn parse_args() -> Args {
    let (mut contents, mut names) = (false, false); // -c and -n add up
    let mut theme = None; // from --theme
    // --sort replaces the remembered order (including its direction); -r flips either.
    let (mut sort, mut reverse) = load_config("sort").as_deref().and_then(parse_sort).unwrap_or((Sort::Hits, false));
    let mut cli_reverse = false;
    // Options turn toggles on and pick the mode for this run; otherwise the remembered ones.
    let search = load_config("search").unwrap_or_default();
    let saved = |w: &str| search.split_whitespace().any(|s| s == w);
    let (mut all, mut fixed, mut case, mut word) = (saved("all"), saved("plain"), saved("case"), saved("word"));
    let (mut words, mut globs) = (Vec::new(), Vec::new());
    let mut args = split_flags(std::env::args().skip(1)).into_iter();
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
            "-F" | "--fixed-strings" => fixed = true,
            "-s" | "--case-sensitive" => case = true,
            "-w" | "--word-regexp" => word = true,
            "-g" | "--glob" => globs.push(args.next().unwrap_or_default()),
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
        (true, false) => Mode::Contents,
        _ => MODES.into_iter().zip(MODE_WORDS).find(|&(_, w)| saved(w)).map_or(Mode::Contents, |(m, _)| m),
    };
    let split = load_config("split").and_then(|s| s.trim().parse().ok()).map_or(SPLIT.0, |p: u16| p.clamp(SPLIT.1, SPLIT.2));
    let (query, globs, reverse) = (words.join(" "), globs.join(" "), reverse != cli_reverse);
    Args { mode, query, theme, sort, reverse, all, fixed, case, word, globs, split }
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
        let (mut timeout, mut next) = (Duration::from_millis(30), None);
        while next.is_some() || event::poll(timeout)? {
            timeout = Duration::ZERO;
            let mut ev = match next.take() {
                Some(ev) => ev,
                None => event::read()?,
            };
            // An Esc that comes together with another key is that key with Alt (nobody presses
            // Esc that fast). With Option as Meta, ⌥↓ arrives as Esc Esc [ B, which crossterm
            // reads as Esc, '[', 'B': Esc alone would quit, so put Alt+↓ back together.
            if let Event::Key(k) = ev
                && (k.code, k.modifiers, k.kind) == (KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press)
                && event::poll(Duration::ZERO)?
            {
                match event::read()? {
                    Event::Key(mut key) if key.kind == KeyEventKind::Press => {
                        key.modifiers |= KeyModifiers::ALT;
                        if matches!(key.code, KeyCode::Char('[' | 'O')) && event::poll(Duration::ZERO)? {
                            match event::read()? {
                                Event::Key(k) if csi_key(k.code).is_some() => key.code = csi_key(k.code).unwrap(),
                                other => next = Some(other),
                            }
                        }
                        ev = Event::Key(key);
                    }
                    other => next = Some(other),
                }
            }
            // Any event redraws (a resize too), except mouse movement: mouse capture reports
            // every move, and nothing reacts to it.
            dirty |= !matches!(ev, Event::Mouse(MouseEvent { kind: MouseEventKind::Moved, .. }));
            match ev {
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

/// The key that ends an arrow-key escape sequence (`Esc [ B` is ↓).
fn csi_key(c: KeyCode) -> Option<KeyCode> {
    Some(match c {
        KeyCode::Char('A') => KeyCode::Up,
        KeyCode::Char('B') => KeyCode::Down,
        KeyCode::Char('C') => KeyCode::Right,
        KeyCode::Char('D') => KeyCode::Left,
        KeyCode::Char('H') => KeyCode::Home,
        KeyCode::Char('F') => KeyCode::End,
        _ => return None,
    })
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
    (app.fixed, app.case, app.word, app.split) = (args.fixed, args.case, args.word, args.split);
    app.globs = Input::new(args.globs);
    handle_quit_signals();
    app.start_search();
    let mut terminal = ratatui::init();
    // ratatui's panic hook restores the terminal but doesn't know about mouse and paste.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        hook(info);
    }));
    // Through `and_then`, so the terminal is restored even if this fails.
    let result = execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste).and_then(|_| run(&mut terminal, &mut app));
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
    fn parses_match_counts() {
        assert!(matches!(parse_count("sub/a b:c.txt\x002"), Some(Msg::Found(f)) if f.path == "sub/a b:c.txt" && f.hits == 2));
        assert!(parse_count("no count").is_none());
    }

    #[test]
    fn flags_are_spelled_out() {
        let split = |args: &[&str]| split_flags(args.iter().map(|s| s.to_string())).join(" ");
        assert_eq!(split(&["--sort=size", "-nr", "x=1", "-a"]), "--sort size -n -r x=1 -a");
        assert_eq!(split(&["--", "-nr", "--a=b"]), "-- -nr --a=b");
    }

    #[test]
    fn name_search_reuses_the_listing() {
        let _serial = serial();
        let wait = |app: &mut App| {
            let start = Instant::now();
            while app.pending > 0 && start.elapsed() < Duration::from_secs(10) {
                app.receive();
            }
        };
        let mut app = App::new("main".into(), Mode::Names);
        app.start_search(); // walks the folder (this repository)
        wait(&mut app);
        assert!(app.files.iter().any(|f| f.path == "src/main.rs"));
        assert!(app.listing.is_some());
        app.query = Input::new("cargo".into());
        app.start_search();
        assert!(app.searches.is_empty() && app.pending == 1); // no rg this time
        wait(&mut app);
        assert!(app.files.iter().any(|f| f.path == "Cargo.toml"));
        app.query = Input::new("x".into());
        app.start_search();
        app.query = Input::new("y".into());
        app.start_search(); // the "x" thread stops; its messages are dropped anyway
        wait(&mut app);
        app.toggle_all(); // other files: walk again
        assert!(app.listing.is_none() && app.walk.is_some());
    }

    #[test]
    fn parses_preview_lines() {
        let m = r#"{"type":"match","data":{"path":{"text":"c.txt"},"lines":{"text":"l6 hello\tx\n"},"line_number":6,"absolute_offset":21,"submatches":[{"match":{"text":"hello"},"start":3,"end":8}]}}"#;
        let Some(Msg::Preview(l)) = parse_preview(m) else { panic!("no preview line") };
        assert_eq!((l.number, l.text.as_str(), l.hits), (Some(6), "l6 hello    x", vec![(3, 8)])); // tab to col 12
        assert_eq!(line_text(b"a\tb\xc3\xbc\tc").0, "a   bü  c"); // stops count columns, not bytes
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
    fn long_preview_lines_are_cut_around_the_first_hit() {
        let short = ("short".to_string(), vec![(0, 5)]);
        assert_eq!(clip_line(short.0.clone(), short.1.clone()), short);
        // A hit deep inside a long line of multibyte chars, and one too far after it.
        let text = format!("{}needle{}needle", "ü".repeat(10_000), "ü".repeat(10_000));
        let (a, b) = (20_000, 40_006);
        let (clipped, hits) = clip_line(text.clone(), vec![(a, a + 6), (b, b + 6)]);
        assert!(clipped.starts_with('…') && clipped.ends_with('…'));
        assert!(clipped.len() <= PREVIEW_LINE_MAX + 2 * '…'.len_utf8());
        assert_eq!(hits.len(), 1);
        assert_eq!(&clipped[hits[0].0..hits[0].1], "needle");
        // No hits (a context line): its start.
        let (clipped, _) = clip_line(text, vec![]);
        assert!(clipped.starts_with('ü') && clipped.ends_with('…'));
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
    fn case_and_whole_words_match_like_rga() {
        let re = |q, case, word| name_regex(q, case, word).unwrap();
        assert!(re("report", false, false).is_match(basename("docs/Q3-Report.pdf")));
        assert!(!re("report", false, false).is_match(basename("report/notes.md"))); // directory doesn't count
        assert!(re("Report", false, false).is_match("report.pdf")); // case is ignored, even with uppercase
        assert!(!re("report", true, false).is_match("Report.pdf") && re("Report", true, false).is_match("Report.pdf"));
        // Whole words: between non-word characters or the ends; `_` and digits are word characters.
        assert!(re("plan", false, true).is_match("my plan.md") && re("plan", false, true).is_match("plan"));
        assert!(!re("plan", false, true).is_match("plans.md") && !re("plan", false, true).is_match("my_plan"));
        assert!(re("a|plan", false, true).is_match("plan-b")); // the whole alternation is wrapped
        assert!(re(&regex::escape("c++"), false, true).is_match("c++ notes")); // ends in a non-word char
        assert!(name_regex("(", false, true).unwrap_err().to_string().contains("unclosed group"));
        // rga gets the same, explicitly (a ripgrep config may say --smart-case).
        let mut app = App::new("q".into(), Mode::Contents);
        assert_eq!(app.match_args(), ["--ignore-case"]);
        (app.case, app.word, app.fixed) = (true, true, true);
        assert_eq!(app.command("rga").get_args().collect::<Vec<_>>(), ["--case-sensitive", "--word-regexp", "--fixed-strings"]);
        assert_eq!(app.command("rg").get_args().count(), 0); // rg --files has no pattern
    }

    #[test]
    fn long_dirs_are_shortened_from_the_left() {
        assert_eq!(fit_dir("a/b/", "c.txt", 20), "a/b/");
        assert_eq!(fit_dir("very/deep/sub/", "c.txt", 12), "…p/sub/");
        assert_eq!(fit_dir("dir/", "a-very-long-name.pdf", 10), "…");
    }

    #[test]
    fn cursor_editing_handles_multibyte_chars() {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut input = Input::new("aü".into());
        assert!(!input.edit(key(KeyCode::Left)));
        assert!(input.edit(key(KeyCode::Char('x'))));
        assert_eq!((input.text.as_str(), input.cursor), ("axü", 2));
        input.edit(key(KeyCode::Right));
        input.edit(key(KeyCode::Backspace));
        input.edit(key(KeyCode::Left));
        input.edit(key(KeyCode::Delete));
        assert_eq!((input.text.as_str(), input.cursor), ("a", 1));
        assert!(!input.edit(key(KeyCode::Delete))); // nothing right of the cursor
    }

    fn hit(path: &str, hits: u64, size: u64) -> FileHit {
        let modified = UNIX_EPOCH + Duration::from_secs(size);
        FileHit { path: path.into(), hits, name_match: false, dir: false, size, modified }
    }

    #[test]
    fn name_search_finds_directories_once() {
        let re = name_regex("plan", false, false).unwrap();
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
        let order = |app: &App| app.order.iter().map(|&i| app.files[i].path.as_str()).collect::<Vec<_>>().join(" ");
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
        let _serial = serial(); // the name searches it starts run `rg --files`
        let mut app = App::new("zzqq-no-such-name".into(), Mode::Contents);
        app.searched = app.query.text.clone();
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
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)); // typing, then Tab
        assert!(app.search_due.is_some()); // within the debounce: one search, not two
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
    fn preview_border_counts_hits() {
        let mut app = App::new("q".into(), Mode::Contents);
        let Msg::Found(f) = found("a.txt".into(), 12, false) else { unreachable!() };
        app.files.push(f);
        app.view.push(0);
        app.list.select(Some(0));
        let hit = |n| PreviewLine { number: Some(n), text: "x".into(), hits: if n % 5 == 0 { vec![(0, 1)] } else { vec![] } };
        app.preview = (1..=30).map(hit).collect(); // hit lines 5, 10, …, 30
        let top = |app: &mut App, width| {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 8)).unwrap();
            terminal.draw(|f| app.draw_preview(f, Rect::new(0, 0, width, 8))).unwrap();
            (0..width).map(|x| terminal.backend().buffer()[(x, 0)].symbol().to_string()).collect::<String>()
        };
        assert!(top(&mut app, 40).ends_with("─ 12 hits · 1/6 ╮"), "{}", top(&mut app, 40));
        app.preview[1].hits = vec![(0, 1)]; // a second hit line within the top margin
        assert!(top(&mut app, 40).ends_with(" 12 hits · 1/7 ╮"));
        app.preview[1].hits.clear();
        app.preview_area = Rect::new(0, 0, 40, 8);
        app.jump_to_hit(true); // to hit line 5, already counted: it was on screen from the start
        app.jump_to_hit(true);
        assert!(top(&mut app, 40).ends_with(" 12 hits · 2/6 ╮"));
        assert!(top(&mut app, 22).ends_with(" 12 hits ╮")); // narrow: the count alone
        app.preview = (1..=PREVIEW_MAX_MATCHES as u64).map(|n| PreviewLine { number: Some(n), text: "x".into(), hits: vec![(0, 1)] }).collect();
        assert!(top(&mut app, 50).ends_with(" 12 hits · first 300 lines ╮"));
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
        assert_eq!(read_errors(missing_tool.as_bytes()).0.unwrap(), "couldn't read x.pdf: Could not find executable \"pdftotext\".");
        let broken = "rg: a.pdf: preprocessor command failed: '\"rga-preproc\" \"a.pdf\"': \n\
            Syntax Error: Couldn't read xref table\nError: copying adapter output to stdout\n\nCaused by:\n    \
            0: adapting /a/a.pdf.txt via postprocpagebreaks failed\n    \
            1: subprocess: Command { std: \"pdftotext\" \"-\" \"-\", kill_on_drop: false }\n    \
            2: ExitStatus(unix_wait_status(256))\n\
            rg: b.pdf: preprocessor command failed: '\"rga-preproc\" \"b.pdf\"': \n";
        assert_eq!(read_errors(broken.as_bytes()).0.unwrap(), "couldn't read a.pdf and 1 more file");
        let regex = "regex parse error:\n    (?:a{2,1})\n        ^^^^^\nerror: invalid repetition count range\n";
        assert_eq!(read_errors(regex.as_bytes()).0.unwrap(), "error: invalid repetition count range");
        assert_eq!(read_errors(&b""[..]), (None, vec![]));
        // Each unread file with what its tool said, else the innermost cause.
        let unread = |s: &str| read_errors(s.as_bytes()).1;
        assert_eq!(unread(missing_tool), [("x.pdf".into(), "Could not find executable \"pdftotext\".".into())]);
        assert_eq!(
            unread(broken),
            [("a.pdf".into(), "Syntax Error: Couldn't read xref table".into()), ("b.pdf".into(), "no reason given".into())]
        );
        let denied = "rg: ./secret.txt: Permission denied (os error 13)\n";
        assert_eq!(unread(denied), [("./secret.txt".into(), "Permission denied (os error 13)".into())]);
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
        app.add(hit("a.txt", 1, 1)); // other files matched: still say that some were skipped
        app.tx.send((7, Msg::Error("rga: x".into()))).unwrap();
        app.receive();
        assert_eq!(app.message.as_ref().unwrap().0, "rga: x");
    }

    #[test]
    fn click_areas_cover_their_labels_at_any_width() {
        // Width, whether "all files" is shortened, and how much of the query shows (it scrolls).
        for (width, short, query) in [(120, false, 32), (80, false, 15), (66, true, 17), (60, true, 11), (40, true, 33)] {
            for all in [false, true] {
                let mut app = App::new("x".repeat(60), Mode::Names);
                app.all = all;
                let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 12)).unwrap();
                terminal.draw(|f| app.draw(f)).unwrap();
                let buf = terminal.backend().buffer();
                let text = |r: Rect| (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect::<String>();
                let row = text(Rect::new(0, 1, width, 1));
                assert_eq!(row.matches('x').count(), query, "{width}: {row}");
                let label = |b| app.buttons.iter().find(|&&(_, x)| x == b).map(|&(r, _)| text(r));
                if width == 40 {
                    assert!(app.buttons.is_empty()); // no room for the menu
                    continue;
                }
                let what = if short { "all" } else { "all files" };
                assert_eq!(label(Button::All).unwrap(), format!(" {} {what} ", if all { '✓' } else { '○' }));
                assert_eq!(label(Button::Fixed).unwrap(), " .* ");
                let toggles = (label(Button::Case), label(Button::Word));
                if width > 66 {
                    assert_eq!(toggles, (Some(" Aa ".into()), Some(" ab ".into())));
                } else {
                    assert_eq!(toggles, (None, None)); // off, so hidden when narrow
                }
                for m in MODES {
                    assert_eq!(label(Button::Mode(m)).unwrap(), format!(" {} ", m.label()));
                }
                assert!(row.ends_with(" │"), "{width}: {row}"); // the menu ends at the border
                assert!(text(app.sort_rect).contains("hits") || width < 60);
            }
        }
    }

    #[test]
    fn long_filters_scroll_to_the_cursor() {
        let mut app = App::new("q".into(), Mode::Contents);
        app.add(hit("a.txt", 1, 1));
        app.sort_files();
        (app.focus, app.filter) = (Focus::Filter, Input::new("abcdefghijklmnopqrstuvwxyz".into()));
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 6)).unwrap();
        terminal.draw(|f| app.draw_list(f, Rect::new(0, 0, 30, 6))).unwrap();
        let buf = terminal.backend().buffer();
        let bottom: String = (0..30).map(|x| buf[(x, 5)].symbol()).collect();
        assert!(bottom.starts_with("╰ filter ❯ ") && bottom.contains("xyz ─╯"), "{bottom}");
        terminal.backend_mut().assert_cursor_position((28 - 1, 5)); // after "z", before " ─╯"
    }

    #[test]
    fn remembering_a_setting_keeps_the_others() {
        assert_eq!(updated_words("", &["case"], Some("case")), "case");
        assert_eq!(updated_words("names all case", &["case"], None), "names all");
        assert_eq!(updated_words("names all", &MODE_WORDS, Some("both")), "all both");
        assert_eq!(updated_words("case case", &["case"], Some("case")), "case"); // no duplicates
    }

    #[test]
    fn fields_say_how_to_leave_them() {
        let mut app = App::new("q".into(), Mode::Contents);
        let bottom = |app: &mut App, width| {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 12)).unwrap();
            terminal.draw(|f| app.draw_search(f, Rect::new(0, 0, width, 3))).unwrap();
            (0..width).map(|x| terminal.backend().buffer()[(x, 2)].symbol().to_string()).collect::<String>()
        };
        assert!(bottom(&mut app, 80).starts_with("╰ ^g files ─") && !bottom(&mut app, 80).contains("back"));
        app.focus = Focus::Globs;
        let row = bottom(&mut app, 80);
        assert!(row.starts_with("╰ files ❯ e.g. *.pdf !old/  ^g back to query · esc clear ─"), "{row}");
        assert!(bottom(&mut app, 50).contains("!old/  ^g back · esc clear ─"));
        assert!(bottom(&mut app, 36).contains("!old ^g back ─")); // the example cut short
        assert!(!bottom(&mut app, 30).contains("^g back")); // no room: 12 cells for the text first
        (app.focus, app.globs) = (Focus::Query, Input::new("*.pdf".into()));
        assert!(bottom(&mut app, 80).starts_with("╰ files ❯ *.pdf  ^g edit ─")); // how to get back in
    }

    #[test]
    fn scrolling_the_list_keeps_the_selection_while_it_can() {
        use KeyModifiers as M;
        let mut app = App::new("q".into(), Mode::Contents);
        for i in 0..20 {
            app.add(hit(&format!("f{i:02}.txt"), 1, 1));
        }
        app.sort_files();
        app.list_inner = Rect::new(1, 1, 20, 5);
        app.list.select(Some(2));
        app.list_area = Rect::new(0, 0, 22, 7);
        let wheel_down = |app: &mut App| {
            app.handle_mouse(MouseEvent { kind: MouseEventKind::ScrollDown, column: 2, row: 2, modifiers: M::NONE })
        };
        let state = |app: &App| (app.list.offset(), app.list.selected().unwrap());
        wheel_down(&mut app);
        assert_eq!(state(&app), (3, 3)); // the wheel scrolls 3 rows; row 2 left the view, so it moves along
        app.handle_key(KeyEvent::new(KeyCode::Up, M::ALT));
        assert_eq!(state(&app), (2, 3)); // still in view: stays
        for _ in 0..10 {
            wheel_down(&mut app);
        }
        assert_eq!(state(&app), (15, 15)); // no further than the end
        app.handle_key(KeyEvent::new(KeyCode::Up, M::ALT));
        assert_eq!(state(&app), (14, 15));
        assert!(app.touched);
    }

    #[test]
    fn double_clicks_follow_the_file_not_the_row() {
        let mut app = App::new("q".into(), Mode::Contents);
        for h in [hit("a.txt", 2, 1), hit("b.txt", 1, 1)] {
            app.add(h);
        }
        app.sort_files();
        app.list_inner = Rect::new(1, 1, 20, 5);
        let click = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: 2, row: 1, modifiers: KeyModifiers::NONE };
        app.handle_mouse(click); // a.txt
        app.view.swap(0, 1); // a re-sort moves b.txt into that row
        app.handle_mouse(click);
        assert!(app.message.is_none()); // not opened
        assert_eq!(app.last_click.as_ref().unwrap().1, "b.txt");
        let Msg::Found(dir) = found(std::env::temp_dir().to_str().unwrap().into(), 0, true) else { unreachable!() };
        assert_eq!((dir.dir, dir.size), (true, 0)); // folders sort as size 0
    }

    #[test]
    fn fuzzy_filter_matches_terms_in_order() {
        assert!(fuzzy_match("rdmp", "plans/ROADMAP.md"));
        assert!(fuzzy_match("plan  road", "plans/ROADMAP.md")); // every term, any order between them
        assert!(!fuzzy_match("pmdr", "plans/ROADMAP.md")); // letters out of order
        assert!(!fuzzy_match("plan xyz", "plans/ROADMAP.md"));
        assert!(!fuzzy_match("rd", "src/main.rs")); // no d
        assert!(!fuzzy_match("Rd", "plans/roadmap.md")); // uppercase: case-sensitive
    }

    #[test]
    fn file_patterns_limit_the_search_and_bad_ones_say_so() {
        let _serial = serial();
        use KeyModifiers as M;
        let press = |app: &mut App, code, mods| app.handle_key(KeyEvent::new(code, mods));
        let mut app = App::new("q".into(), Mode::Names);
        app.globs = Input::new("*.pdf  !old/".into());
        assert_eq!(app.command("rg").get_args().collect::<Vec<_>>(), ["--iglob=*.pdf", "--iglob=!old/"]);
        // Editing them (Ctrl-G) drops the listing name search reuses; Esc clears them.
        app.listing = Some((Instant::now(), Arc::new(Vec::new())));
        press(&mut app, KeyCode::Char('g'), M::CONTROL);
        press(&mut app, KeyCode::Char('['), M::NONE);
        assert_eq!((app.globs.text.as_str(), app.query.text.as_str()), ("*.pdf  !old/[", "q"));
        assert!(app.listing.is_none() && app.search_due.is_some());
        // rg's complaint (here from `rg --files`, whose other errors are dropped) shows as such.
        app.start_search();
        let start = Instant::now();
        // The error comes from the stderr thread, so it may arrive after Done.
        while (app.pending > 0 || app.glob_error.is_none()) && start.elapsed() < Duration::from_secs(10) {
            app.receive();
        }
        assert_eq!(app.glob_error.as_deref(), Some("unclosed character class; missing ']'"));
        assert!(app.search_error.is_none());
        press(&mut app, KeyCode::Esc, M::NONE);
        assert_eq!((app.globs.text.as_str(), app.focus), ("", Focus::Query));
    }

    #[test]
    fn ctrl_c_stops_a_search_and_ctrl_x_lists_unread_files() {
        let _serial = serial(); // switching modes searches
        use KeyModifiers as M;
        let press = |app: &mut App, code, mods| app.handle_key(KeyEvent::new(code, mods));
        let mut app = App::new("q".into(), Mode::Contents);
        (app.search_id, app.pending, app.searched) = (7, 1, "q".into());
        app.add(hit("a.txt", 1, 1));
        app.tx.send((7, Msg::Unread(vec![("b.pdf".into(), "broken".into()), ("a.pdf".into(), "broken".into())]))).unwrap();
        app.receive();
        assert!(!press(&mut app, KeyCode::Char('c'), M::CONTROL)); // stops, doesn't quit
        assert!(app.stopped && app.pending == 0 && app.files.len() == 1);
        app.tx.send((7, Msg::Found(hit("late.txt", 1, 1)))).unwrap(); // from the stopped search
        app.receive();
        assert_eq!(app.files.len(), 1);
        app.set_mode(Mode::Names);
        assert!(app.cache[Mode::Contents as usize].is_none()); // incomplete: not kept
        // The list of unread files, sorted; arrows scroll it, other keys close it and still work.
        app.unread = vec![("a.pdf".into(), "broken".into()), ("b.pdf".into(), "broken".into())];
        press(&mut app, KeyCode::Char('x'), M::CONTROL);
        assert!(app.show_unread);
        press(&mut app, KeyCode::Down, M::NONE);
        assert_eq!((app.show_unread, app.unread_scroll), (true, 1));
        press(&mut app, KeyCode::Char('z'), M::NONE);
        assert!(!app.show_unread && app.query.text == "qz");
        app.pending = 0;
        assert!(press(&mut app, KeyCode::Char('c'), M::CONTROL)); // nothing running: quits
    }

    #[test]
    fn the_filter_narrows_the_list_without_searching() {
        use KeyModifiers as M;
        let press = |app: &mut App, code, mods| app.handle_key(KeyEvent::new(code, mods));
        let mut app = App::new("q".into(), Mode::Contents);
        for h in [hit("plans/ROADMAP.md", 3, 1), hit("src/main.rs", 2, 1), hit("README.md", 1, 1)] {
            app.add(h);
        }
        app.sort_files();
        let rows = |app: &App| app.view.iter().map(|&i| app.files[i].path.as_str()).collect::<Vec<_>>().join(" ");
        press(&mut app, KeyCode::Char('f'), M::CONTROL);
        for c in "rmd".chars() {
            press(&mut app, KeyCode::Char(c), M::NONE);
        }
        assert_eq!((app.query.text.as_str(), app.filter.text.as_str()), ("q", "rmd"));
        assert!(app.search_due.is_none()); // typing went to the filter
        assert_eq!(rows(&app), "plans/ROADMAP.md README.md");
        press(&mut app, KeyCode::Down, M::NONE);
        assert_eq!(app.selected().unwrap().path, "README.md");
        app.add(hit("docs/rmd.txt", 1, 1)); // streaming in: shown if it passes
        app.add(hit("src/lib.rs", 1, 1));
        assert_eq!(rows(&app), "plans/ROADMAP.md README.md docs/rmd.txt");
        assert!(!press(&mut app, KeyCode::Esc, M::NONE)); // clears the filter, doesn't quit
        assert_eq!((app.focus, app.view.len()), (Focus::Query, 5));
        assert_eq!(app.selected().unwrap().path, "README.md"); // still on it
        assert!(press(&mut app, KeyCode::Esc, M::NONE)); // now Esc quits
    }

    #[test]
    fn shift_arrows_jump_between_hits() {
        let mut app = App::new("q".into(), Mode::Contents);
        app.preview = (1..=30)
            .map(|n| PreviewLine { number: Some(n), text: "x".into(), hits: if n % 15 == 10 { vec![(0, 1)] } else { vec![] } })
            .collect();
        app.preview_area = Rect::new(0, 0, 42, 10);
        let mut jumps = Vec::new();
        for down in [true, true, true, false, false] {
            app.jump_to_hit(down);
            jumps.push(app.preview_scroll);
        }
        // Hits on lines 10 and 25 (rows 9 and 24), shown 3 rows below the top; no hit further on.
        assert_eq!(jumps, [6, 21, 21, 6, 6]);
    }

    #[test]
    fn wrapped_preview_lines_stay_right_of_the_line_numbers() {
        let rows = |text: &str, width| -> Vec<String> {
            wrap(&Line::from(text.to_string()), width, 7).iter().map(|l| l.to_string()).collect()
        };
        assert_eq!(rows("   12  one two three four", 18), ["   12  one two ", "       three four"]);
        assert_eq!(rows("   12  abcdefghijklmnopq", 18), ["   12  abcdefghijk", "       lmnopq"]); // no space: hard break
        assert_eq!(rows("    1  ab", 18), ["    1  ab"]);
        assert_eq!(rows("", 18), [""]);
        assert_eq!(rows("   12  abcdef", 10), ["   12  abc", "def"]); // too narrow to indent
        assert_eq!(rows("ab界c", 3), ["ab", "界c"]); // wide chars don't get split
    }

    #[test]
    fn fixed_strings_take_regex_characters_literally() {
        let _serial = serial();
        let mut app = App::new("(draft".into(), Mode::Names);
        app.start_search();
        assert_eq!(app.query_error.as_deref(), Some("unclosed group"));
        app.fixed = true;
        app.start_search();
        assert!(app.query_error.is_none() && app.pending == 1);
        let mut cmd = app.command("rga");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--ignore-case", "--fixed-strings"]);
        cmd = app.command("rg"); // rg --files has no pattern
        assert_eq!(cmd.get_args().count(), 0);
        // A file found only by name still previews its start (`-e ^` isn't taken literally).
        let f = std::env::temp_dir().join(format!("grepvine-fixed-{}.txt", std::process::id()));
        fs::write(&f, "first\nsecond\n").unwrap();
        app.searches.clear();
        app.add(FileHit { path: f.to_str().unwrap().into(), ..hit("", 0, 0) });
        app.list.select(Some(0));
        app.start_preview();
        let start = Instant::now();
        while app.preview_loading && start.elapsed() < Duration::from_secs(10) {
            app.receive();
        }
        fs::remove_file(&f).unwrap();
        assert_eq!(app.preview.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["first", "second"]);
    }

    #[test]
    fn dates_like_ls() {
        let old = short_date(UNIX_EPOCH + Duration::from_secs(1_000_000_000)); // 2001-09-09 UTC
        assert!(old.starts_with("Sep ") && old.ends_with("  2001") && old.len() == 12, "{old}");
        let now = short_date(SystemTime::now());
        assert!(now.len() == 12 && now.as_bytes()[9] == b':', "{now}");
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
        assert_eq!(app.query.cursor, 4);
        press(&mut app, KeyCode::Right, M::CONTROL); // Ctrl+→ on Linux
        assert_eq!(app.query.cursor, 7);
        press(&mut app, KeyCode::Backspace, M::ALT); // ⌥⌫
        assert_eq!((app.query.text.as_str(), app.query.cursor), ("one  three", 4));
        press(&mut app, KeyCode::Char('h'), M::CONTROL); // Ctrl+Backspace on Linux
        assert_eq!(app.query.text, " three");
        press(&mut app, KeyCode::End, M::NONE);
        press(&mut app, KeyCode::Char('u'), M::CONTROL); // ⌘⌫ as Ghostty/iTerm2 send it
        assert_eq!((app.query.text.as_str(), app.query.cursor), ("", 0));
        press(&mut app, KeyCode::Char('x'), M::NONE);
        press(&mut app, KeyCode::Char('@'), M::CONTROL | M::ALT); // AltGr
        press(&mut app, KeyCode::Char('q'), M::ALT); // stray Alt combo: ignored
        assert_eq!(app.query.text, "x@");
        app.paste("a\tb\n"); // a copied line: the newline isn't Enter, the tab isn't Tab
        assert_eq!((app.query.text.as_str(), app.mode), ("x@a b", Mode::Contents));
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
        let lines = |text: &[u8]| {
            fs::write(&f, text).unwrap();
            length(f.to_str().unwrap(), text.len() as u64)
        };
        assert_eq!(lines(b"a\nb\nc").as_deref(), Some("3 lines"));
        assert_eq!(lines(b"a\nb\n").as_deref(), Some("2 lines"));
        assert_eq!(lines(b"").as_deref(), Some("0 lines"));
        assert_eq!(lines(&b"x\n".repeat(100_000)).as_deref(), Some("100000 lines")); // several chunks
        assert_eq!(lines(b"PK\x03\x04\0\0"), None); // binary
        fs::remove_file(&f).unwrap();
    }
}
