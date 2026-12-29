use super::*;

/// Held by tests that run child processes: the quit-signal test kills every registered group.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn parses_match_counts() {
    assert!(
        matches!(parse_count("sub/a b:c.txt\x002"), Some(Msg::Found(f)) if f.path == "sub/a b:c.txt" && f.hits == 2)
    );
    assert!(parse_count("no count").is_none());
}

#[test]
fn flags_are_spelled_out() {
    let split = |args: &[&str]| split_flags(args.iter().map(|s| s.to_string())).join(" ");
    assert_eq!(
        split(&["--sort=size", "-nr", "x=1", "-a"]),
        "--sort size -n -r x=1 -a"
    );
    assert_eq!(split(&["--", "-nr", "--a=b"]), "-- -nr --a=b");
    assert_eq!(
        split(&["-g*.pdf", "-ag.rs", "-ng", "x"]),
        "-g *.pdf -a -g .rs -n -g x"
    );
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
    assert!(app.results.files().iter().any(|f| f.path == "src/main.rs"));
    assert!(app.listing.is_some());
    app.query = Input::new("cargo".into());
    app.start_search();
    assert!(app.searches.is_empty() && app.pending == 1); // no rg this time
    wait(&mut app);
    assert!(app.results.files().iter().any(|f| f.path == "Cargo.toml"));
    app.query = Input::new("x".into());
    app.start_search();
    app.query = Input::new("y".into());
    app.start_search(); // the "x" thread stops; its messages are dropped anyway
    wait(&mut app);
    app.toggle_all(); // other files: walk again
    assert!(app.listing.is_none() && app.walk.is_some());
}

#[test]
fn name_search_counts_the_ignored_matches_it_left_out() {
    let _serial = serial();
    let mut app = App::new(".gitignore".into(), Mode::Names); // hidden, so not found
    let wait = |app: &mut App, done: fn(&App) -> bool| {
        let start = Instant::now();
        while !done(app) && start.elapsed() < Duration::from_secs(10) {
            app.receive();
        }
        assert!(done(app));
    };
    app.start_search();
    assert_eq!(app.skipped(), 0);
    wait(&mut app, |a| a.skipped() > 0);
    assert!(app.pending == 0 && app.results.files().is_empty()); // counted, not listed
    let title = |app: &mut App, width| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 12)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let (buf, r) = (terminal.backend().buffer(), app.list_area);
        (r.x..r.right())
            .map(|x| buf[(x, r.y)].symbol())
            .collect::<String>()
    };
    app.names = (4, 1);
    assert!(title(&mut app, 200).contains("0 results  +3 in ignored or hidden files ^o a"));
    let narrow = title(&mut app, 100);
    assert!(
        narrow.contains(" +3 skipped ^o a") && narrow.contains("hits ^s"),
        "{narrow}"
    );
    app.set_mode(Mode::Contents); // only names are counted
    assert_eq!((app.skipped(), app.skipped_id), (0, 0));
    app.set_mode(Mode::Names); // restored from the cache: counted again
    wait(&mut app, |a| a.skipped() > 0);
    app.toggle_all(); // now they're results
    wait(&mut app, |a| a.pending == 0);
    assert!(app.results.files().iter().any(|f| f.path == ".gitignore"));
    assert_eq!((app.skipped(), app.skipped_id), (0, 0));
}

#[test]
fn parses_preview_lines() {
    let m = r#"{"type":"match","data":{"path":{"text":"c.txt"},"lines":{"text":"l6 hello\tx\n"},"line_number":6,"absolute_offset":21,"submatches":[{"match":{"text":"hello"},"start":3,"end":8}]}}"#;
    let Some(Msg::Preview(l)) = parse_preview(m) else {
        panic!("no preview line")
    };
    assert_eq!(
        (l.number, l.text.as_str(), l.hits),
        (Some(6), "l6 hello    x", vec![(3, 8)])
    ); // tab to col 12
    assert_eq!(line_text(b"a\tb\xc3\xbc\tc").0, "a   bü  c"); // stops count columns, not bytes
    let empty = r#"{"type":"match","data":{"path":{"text":"c.txt"},"lines":{"text":"l1\n"},"line_number":1,"absolute_offset":0,"submatches":[{"match":{"text":""},"start":0,"end":0}]}}"#;
    let Some(Msg::Preview(l)) = parse_preview(empty) else {
        panic!("no preview line")
    };
    assert!(l.hits.is_empty());
    // Latin-1 "café hello latin1\n", as rga sends lines that aren't UTF-8.
    let latin1 = r#"{"type":"match","data":{"path":{"text":"l1.txt"},"lines":{"bytes":"Y2Fm6SBoZWxsbyBsYXRpbjEK"},"line_number":2,"absolute_offset":0,"submatches":[{"match":{"text":"latin1"},"start":11,"end":17}]}}"#;
    let Some(Msg::Preview(l)) = parse_preview(latin1) else {
        panic!("no preview line")
    };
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
    let child = Command::new("sleep")
        .arg("10")
        .process_group(0)
        .spawn()
        .unwrap();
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
    assert!(
        !re("report", true, false).is_match("Report.pdf")
            && re("Report", true, false).is_match("Report.pdf")
    );
    // Whole words: between non-word characters or the ends; `_` and digits are word characters.
    assert!(
        re("plan", false, true).is_match("my plan.md") && re("plan", false, true).is_match("plan")
    );
    assert!(
        !re("plan", false, true).is_match("plans.md")
            && !re("plan", false, true).is_match("my_plan")
    );
    assert!(re("a|plan", false, true).is_match("plan-b")); // the whole alternation is wrapped
    assert!(re(&regex::escape("c++"), false, true).is_match("c++ notes")); // ends in a non-word char
    assert!(
        name_regex("(", false, true)
            .unwrap_err()
            .to_string()
            .contains("unclosed group")
    );
    // rga gets the same, explicitly (a ripgrep config may say --smart-case).
    let mut app = App::new("q".into(), Mode::Contents);
    assert_eq!(app.match_args(), ["--ignore-case"]);
    (app.case, app.word, app.fixed) = (true, true, true);
    assert_eq!(
        app.command("rga").get_args().collect::<Vec<_>>(),
        ["--case-sensitive", "--word-regexp", "--fixed-strings"]
    );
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
    FileHit {
        path: path.into(),
        hits,
        name_match: false,
        dir: false,
        size,
        modified,
    }
}

#[test]
fn name_search_finds_directories_once() {
    let re = name_regex("plan", false, false).unwrap();
    let mut seen = HashSet::new();
    assert_eq!(
        name_matches(&re, false, "a/plans/x/ROADMAP.md", &mut seen),
        ["a/plans"]
    );
    assert!(name_matches(&re, false, "a/plans/x/other.txt", &mut seen).is_empty()); // already listed
    assert_eq!(
        name_matches(&re, false, "a/plans/plan.txt", &mut seen),
        ["a/plans/plan.txt"]
    );
    assert_eq!(
        name_matches(&re, false, "b/plans/y.md", &mut seen),
        ["b/plans"]
    );
    assert!(name_matches(&re, false, "planet.md", &mut seen).len() == 1);
    let mut seen = HashSet::new(); // folders only
    assert_eq!(
        name_matches(&re, true, "a/plans/plan.txt", &mut seen),
        ["a/plans"]
    );
    assert!(name_matches(&re, true, "planet.md", &mut seen).is_empty());
}

#[test]
fn sorting_keeps_the_users_selection() {
    let mut app = App::new("q".into(), Mode::Contents);
    for h in [
        hit("b/z.txt", 1, 30),
        hit("a/y.pdf", 5, 10),
        hit("c/x.md", 3, 20),
    ] {
        app.add(h);
    }
    let order = |app: &App| {
        app.results
            .rows()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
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
    assert_eq!(app.results.files().len(), 3);
}

#[test]
fn switching_modes_back_restores_finished_results() {
    let _serial = serial(); // the name searches it starts run `rg --files`
    let mut app = App::new("zzqq-no-such-name".into(), Mode::Contents);
    (app.searched, app.key) = (app.query.text.clone(), app.search_key());
    for h in [hit("a.txt", 2, 1), hit("b.txt", 1, 1)] {
        app.add(h);
    }
    app.sort_files();
    app.move_selection(true);
    app.set_mode(Mode::Names); // caches the finished contents search, starts a name search
    assert!(app.results.files().is_empty());
    app.set_mode(Mode::Contents);
    assert_eq!(app.results.files().len(), 2);
    assert_eq!(app.selected().unwrap().path, "b.txt");
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)); // typing, then Tab
    assert!(app.search_due.is_some()); // within the debounce: one search, not two
    app.set_mode(Mode::Names);
    assert!(app.search_due.is_none());
    // The cache is keyed by the settings too: a toggle turned on and off again restores it.
    app.query = Input::new("zzqq-no-such-name".into());
    app.set_mode(Mode::Contents);
    assert_eq!(app.results.files().len(), 2);
    app.toggle_match(Button::Case);
    app.set_mode(Mode::Names); // not cached: the search with case on is still running
    app.toggle_match(Button::Case);
    app.set_mode(Mode::Contents);
    assert_eq!(app.results.files().len(), 2);
}

#[test]
fn old_results_stay_until_new_ones_arrive() {
    let _serial = serial();
    let mut app = App::new("zzqq-no-such-name".into(), Mode::Names);
    for h in [hit("a.txt", 0, 1), hit("b.txt", 0, 1)] {
        app.add(h);
    }
    app.sort_files();
    app.start_search();
    assert!(app.stale && app.results.files().len() == 2 && app.selected().is_some()); // not blank meanwhile
    let start = Instant::now();
    while app.pending > 0 && start.elapsed() < Duration::from_secs(10) {
        app.receive();
    }
    app.receive();
    assert!(!app.stale && app.results.files().is_empty()); // found nothing: now the list says so
    app.query = Input::new(String::new());
    app.start_search();
    assert!(!app.stale && app.results.files().is_empty()); // nothing to search: cleared at once
}

#[test]
fn old_results_keep_their_query_and_survive_a_mode_switch() {
    let _serial = serial();
    let mut app = App::new("zzqq-no-such-name".into(), Mode::Contents);
    (app.searched, app.searched_args) = ("zzqq-no-such-name".into(), vec!["--ignore-case"]);
    for h in [hit("a.txt", 2, 1), hit("b.txt", 1, 1)] {
        app.add(h);
    }
    app.sort_files();
    // A new query: the old results stay, and their preview searches for the old query.
    app.query = Input::new("zzqq-other".into());
    app.case = true;
    app.start_search();
    assert!(
        app.stale && app.searched == "zzqq-no-such-name" && app.searched_args == ["--ignore-case"]
    );
    app.stop_search(); // nothing new came: the list is now the new query's
    assert_eq!(
        (app.searched.as_str(), app.searched_args.as_slice()),
        ("zzqq-other", &["--case-sensitive"][..])
    );
    // Sorting or filtering right after a mode switch, before any result arrives, used to index
    // into the files just cached.
    app.case = false;
    (app.searched, app.key, app.stopped) = ("zzqq-other".into(), app.search_key(), false);
    for h in [hit("a.txt", 2, 1), hit("b.txt", 1, 1)] {
        app.add(h);
    }
    app.set_mode(Mode::Names);
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    app.focus = Focus::Filter;
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(app.results.rows().len() == 0);
}

#[test]
fn a_walk_cut_short_by_new_file_patterns_isnt_reused() {
    let _serial = serial();
    let mut app = App::new("rs".into(), Mode::Names);
    app.start_search(); // walks the folder without patterns
    app.focus = Focus::Globs;
    for c in ".toml".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let start = Instant::now();
    while app.pending > 0 && start.elapsed() < Duration::from_secs(10) {
        app.receive(); // the walk ends before the debounced search starts
    }
    app.receive();
    assert!(app.listing.is_none());
}

#[test]
fn enter_prints_when_piped_and_ctrl_v_edits_at_the_hit() {
    let mut app = App::new("q".into(), Mode::Contents);
    app.add(hit("a.txt", 2, 1));
    app.sort_files();
    app.print = true;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.chosen.as_deref(), Some("a.txt"));
    // Ctrl-V: the hit line the preview's border counts as current.
    app.preview = (1..=30)
        .map(|n| PreviewLine {
            number: Some(n),
            text: "x".into(),
            hits: if n % 15 == 10 { vec![(0, 1)] } else { vec![] },
        })
        .collect();
    app.preview_area = Rect::new(0, 0, 42, 10);
    app.preview_path = Some("a.txt".into());
    let ctrl_v = |app: &mut App| {
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
        app.editing.take()
    };
    assert_eq!(ctrl_v(&mut app), Some(("a.txt".into(), Some(10))));
    app.jump_to_hit(true); // to line 10, 3 rows below the top
    app.jump_to_hit(true);
    assert_eq!(ctrl_v(&mut app), Some(("a.txt".into(), Some(25))));
    app.preview_due = Some(Instant::now()); // its preview hasn't started: no line
    assert_eq!(ctrl_v(&mut app), Some(("a.txt".into(), None)));
    // How each editor takes the line.
    assert_eq!(editor_args("vim", "a.txt", Some(7)), ["+7", "a.txt"]);
    assert_eq!(
        editor_args("/opt/homebrew/bin/fresh", "-a.txt", Some(7)),
        ["./-a.txt:7"]
    );
    assert_eq!(editor_args("code -w", "a.txt", Some(7)), ["-g", "a.txt:7"]);
    assert_eq!(editor_args("fresh", "a.txt", None), ["a.txt"]);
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
        let Msg::Found(hit) = found(dir.to_str().unwrap().into(), 0, true) else {
            unreachable!()
        };
        app.add(hit);
        app.list.select(Some(0));
        app.start_preview();
        let start = Instant::now();
        while app.preview_loading && start.elapsed() < Duration::from_secs(10) {
            app.receive();
        }
        (app.preview.len(), app.info)
    };
    assert_eq!(
        preview(PREVIEW_MAX_FILES),
        (PREVIEW_MAX_FILES, "1000 files".into())
    );
    assert_eq!(
        preview(PREVIEW_MAX_FILES + 1),
        (PREVIEW_MAX_FILES, "1000+ files".into())
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn preview_scrolls_no_further_than_its_end() {
    let mut app = App::new("q".into(), Mode::Contents);
    app.preview = (1..=10)
        .map(|n| PreviewLine {
            number: Some(n),
            text: "x".into(),
            hits: vec![],
        })
        .collect();
    app.preview_scroll = 100;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 8)).unwrap();
    terminal
        .draw(|f| app.draw_preview(f, Rect::new(0, 0, 40, 8)))
        .unwrap();
    assert_eq!(app.preview_scroll, 4); // 10 lines, 6 rows inside the borders
}

#[test]
fn preview_border_counts_hits() {
    let mut app = App::new("q".into(), Mode::Contents);
    let Msg::Found(f) = found("a.txt".into(), 12, false) else {
        unreachable!()
    };
    app.add(f);
    app.list.select(Some(0));
    let hit = |n| PreviewLine {
        number: Some(n),
        text: "x".into(),
        hits: if n % 5 == 0 { vec![(0, 1)] } else { vec![] },
    };
    app.preview = (1..=30).map(hit).collect(); // hit lines 5, 10, …, 30
    let top = |app: &mut App, width| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 8)).unwrap();
        terminal
            .draw(|f| app.draw_preview(f, Rect::new(0, 0, width, 8)))
            .unwrap();
        (0..width)
            .map(|x| terminal.backend().buffer()[(x, 0)].symbol().to_string())
            .collect::<String>()
    };
    assert!(
        top(&mut app, 40).ends_with("─ 12 hits · 1/6 ╮"),
        "{}",
        top(&mut app, 40)
    );
    app.preview[1].hits = vec![(0, 1)]; // a second hit line within the top margin
    app.preview_id += 1; // as a new preview would (the wrapped rows are kept per preview)
    assert!(top(&mut app, 40).ends_with(" 12 hits · 1/7 ╮"));
    app.preview[1].hits.clear();
    app.preview_id += 1;
    app.preview_area = Rect::new(0, 0, 40, 8);
    app.jump_to_hit(true); // to hit line 5, already counted: it was on screen from the start
    app.jump_to_hit(true);
    assert!(top(&mut app, 40).ends_with(" 12 hits · 2/6 ╮"));
    assert!(top(&mut app, 22).ends_with(" 12 hits ╮")); // narrow: the count alone
    app.preview = (1..=PREVIEW_MAX_MATCHES as u64)
        .map(|n| PreviewLine {
            number: Some(n),
            text: "x".into(),
            hits: vec![(0, 1)],
        })
        .collect();
    app.preview_id += 1;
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
    assert_eq!(
        read_errors(missing_tool.as_bytes()).0.unwrap(),
        "couldn't read x.pdf: Could not find executable \"pdftotext\"."
    );
    let broken = "rg: a.pdf: preprocessor command failed: '\"rga-preproc\" \"a.pdf\"': \n\
        Syntax Error: Couldn't read xref table\nError: copying adapter output to stdout\n\nCaused by:\n    \
        0: adapting /a/a.pdf.txt via postprocpagebreaks failed\n    \
        1: subprocess: Command { std: \"pdftotext\" \"-\" \"-\", kill_on_drop: false }\n    \
        2: ExitStatus(unix_wait_status(256))\n\
        rg: b.pdf: preprocessor command failed: '\"rga-preproc\" \"b.pdf\"': \n";
    assert_eq!(
        read_errors(broken.as_bytes()).0.unwrap(),
        "couldn't read a.pdf and 1 more file"
    );
    let regex = "regex parse error:\n    (?:a{2,1})\n        ^^^^^\nerror: invalid repetition count range\n";
    assert_eq!(
        read_errors(regex.as_bytes()).0.unwrap(),
        "error: invalid repetition count range"
    );
    assert_eq!(read_errors(&b""[..]), (None, vec![]));
    // Each unread file with what its tool said, else the innermost cause.
    let unread = |s: &str| read_errors(s.as_bytes()).1;
    assert_eq!(
        unread(missing_tool),
        [(
            "x.pdf".into(),
            "Could not find executable \"pdftotext\".".into()
        )]
    );
    assert_eq!(
        unread(broken),
        [
            (
                "a.pdf".into(),
                "Syntax Error: Couldn't read xref table".into()
            ),
            ("b.pdf".into(), "no reason given".into())
        ]
    );
    let denied = "rg: ./secret.txt: Permission denied (os error 13)\n";
    assert_eq!(
        unread(denied),
        [(
            "./secret.txt".into(),
            "Permission denied (os error 13)".into()
        )]
    );
}

#[test]
fn errors_show_when_nothing_was_found_and_notes_expire() {
    let mut app = App::new("q".into(), Mode::Contents);
    (app.search_id, app.pending) = (7, 1);
    app.tx.send((7, Msg::Done)).unwrap();
    assert!(app.receive());
    assert!(!app.receive()); // nothing new: no redraw
    app.tx
        .send((7, Msg::Error("rga: Could not find executable".into())))
        .unwrap(); // after Done
    assert!(app.receive());
    assert_eq!(
        app.message.as_ref().unwrap().0,
        "rga: Could not find executable"
    );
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
    for (width, short, query) in [
        (120, false, 44),
        (80, false, 15),
        (66, true, 17),
        (60, true, 11),
        (40, true, 33),
    ] {
        for all in [false, true] {
            let mut app = App::new("x".repeat(60), Mode::Names);
            app.all = all;
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 12)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            let buf = terminal.backend().buffer();
            let text = |r: Rect| {
                (r.x..r.right())
                    .map(|x| buf[(x, r.y)].symbol())
                    .collect::<String>()
            };
            let row = text(Rect::new(0, 1, width, 1));
            assert_eq!(row.matches('x').count(), query, "{width}: {row}");
            let label = |b| {
                app.buttons
                    .iter()
                    .find(|&&(_, x)| x == b)
                    .map(|&(r, _)| text(r))
            };
            if width == 40 {
                assert!(app.buttons.is_empty()); // no room for the menu
                continue;
            }
            let what = if short { "all" } else { "all files" };
            assert_eq!(
                label(Button::All).unwrap(),
                format!(" {} {what} ", if all { '✓' } else { '○' })
            );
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
fn ctrl_o_picks_a_toggle() {
    let _serial = serial(); // toggles search again
    use KeyModifiers as M;
    let press = |app: &mut App, code, mods| app.handle_key(KeyEvent::new(code, mods));
    let mut app = App::new("ab".into(), Mode::Contents);
    let toggles = |a: &App| (a.case, a.word, a.fixed, a.all);
    for (letter, on) in [
        ('c', (true, false, false, false)),
        ('w', (true, true, false, false)),
        ('r', (true, true, true, false)),
        ('a', (true, true, true, true)),
    ] {
        press(&mut app, KeyCode::Char('o'), M::CONTROL);
        assert!(app.choosing);
        press(&mut app, KeyCode::Char(letter), M::NONE);
        assert!(
            toggles(&app) == on && !app.choosing && app.query.text == "ab",
            "{letter}"
        );
    }
    // Any other key closes the menu and does what it always does.
    press(&mut app, KeyCode::Char('o'), M::CONTROL);
    press(&mut app, KeyCode::Char('x'), M::NONE);
    assert!(!app.choosing && app.query.text == "abx");
    // In a narrow window the toggles and their letters replace the modes while it's open.
    app.choosing = true;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let row: String = (0..60)
        .map(|x| terminal.backend().buffer()[(x, 1)].symbol())
        .collect();
    assert!(
        row.contains("Aa  c   ab  w   .*  r") && !row.contains("Names"),
        "{row}"
    );
    // Ctrl-D deletes forward, and quits on an empty query; Ctrl-L asks for a full repaint.
    app.choosing = false;
    press(&mut app, KeyCode::Home, M::NONE);
    assert!(!press(&mut app, KeyCode::Char('d'), M::CONTROL));
    assert_eq!(app.query.text, "bx");
    press(&mut app, KeyCode::Char('l'), M::CONTROL);
    assert!(app.redraw);
    app.query = Input::default();
    assert!(press(&mut app, KeyCode::Char('d'), M::CONTROL));
}

#[test]
fn long_filters_scroll_to_the_cursor() {
    let mut app = App::new("q".into(), Mode::Contents);
    app.add(hit("a.txt", 1, 1));
    app.sort_files();
    (app.focus, app.filter) = (
        Focus::Filter,
        Input::new("abcdefghijklmnopqrstuvwxyz".into()),
    );
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 6)).unwrap();
    terminal
        .draw(|f| app.draw_list(f, Rect::new(0, 0, 30, 6)))
        .unwrap();
    let buf = terminal.backend().buffer();
    let bottom: String = (0..30).map(|x| buf[(x, 5)].symbol()).collect();
    assert!(
        bottom.starts_with("╰ filter ❯ ") && bottom.contains("xyz ─╯"),
        "{bottom}"
    );
    terminal.backend_mut().assert_cursor_position((28 - 1, 5)); // after "z", before " ─╯"
}

#[test]
fn remembering_a_setting_keeps_the_others() {
    assert_eq!(updated_words("", &["case"], Some("case")), "case");
    assert_eq!(
        updated_words("names all case", &["case"], None),
        "names all"
    );
    assert_eq!(
        updated_words("names all", &MODE_WORDS, Some("both")),
        "all both"
    );
    assert_eq!(updated_words("case case", &["case"], Some("case")), "case"); // no duplicates
}

#[test]
fn fields_say_how_to_leave_them() {
    let mut app = App::new("q".into(), Mode::Contents);
    let bottom = |app: &mut App, width| {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 12)).unwrap();
        terminal
            .draw(|f| app.draw_search(f, Rect::new(0, 0, width, 3)))
            .unwrap();
        (0..width)
            .map(|x| terminal.backend().buffer()[(x, 2)].symbol().to_string())
            .collect::<String>()
    };
    assert!(
        bottom(&mut app, 80).starts_with("╰ ^g files ─") && !bottom(&mut app, 80).contains("back")
    );
    app.focus = Focus::Globs;
    let row = bottom(&mut app, 80);
    assert!(
        row.starts_with("╰ files ❯ e.g. *.pdf !old/  ^g back to query · esc clear ─"),
        "{row}"
    );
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
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 2,
            row: 2,
            modifiers: M::NONE,
        })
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
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: 1,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(click); // a.txt
    app.reverse = true;
    app.sort_files(); // a re-sort moves b.txt into that row
    app.handle_mouse(click);
    assert!(app.message.is_none()); // not opened
    assert_eq!(app.last_click.as_ref().unwrap().1, "b.txt");
    let Msg::Found(dir) = found(std::env::temp_dir().to_str().unwrap().into(), 0, true) else {
        unreachable!()
    };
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
    assert_eq!(
        app.command("rg").get_args().collect::<Vec<_>>(),
        ["--iglob=*.pdf", "--iglob=!old/"]
    );
    // Editing them (Ctrl-G) drops the listing name search reuses; Esc clears them.
    app.listing = Some((Instant::now(), Arc::new(Vec::new())));
    press(&mut app, KeyCode::Char('g'), M::CONTROL);
    press(&mut app, KeyCode::Char('['), M::NONE);
    assert_eq!(
        (app.globs.text.as_str(), app.query.text.as_str()),
        ("*.pdf  !old/[", "q")
    );
    assert!(app.listing.is_none() && app.search_due.is_some());
    // rg's complaint (here from `rg --files`, whose other errors are dropped) shows as such.
    app.start_search();
    let start = Instant::now();
    // The error comes from the stderr thread, so it may arrive after Done.
    while (app.pending > 0 || app.glob_error.is_none()) && start.elapsed() < Duration::from_secs(10)
    {
        app.receive();
    }
    assert_eq!(
        app.glob_error.as_deref(),
        Some("unclosed character class; missing ']'")
    );
    assert!(app.search_error.is_none());
    press(&mut app, KeyCode::Esc, M::NONE);
    assert_eq!((app.globs.text.as_str(), app.focus), ("", Focus::Query));
}

#[test]
fn file_patterns_alone_list_files() {
    let _serial = serial();
    assert_eq!(glob_arg(".rs"), "--iglob=*.rs"); // a bare extension: every file with it
    assert_eq!(glob_arg("!.LOG"), "--iglob=!*.LOG");
    assert_eq!(glob_arg("*.pdf"), "--iglob=*.pdf");
    assert_eq!(glob_arg(".obsidian/"), "--iglob=.obsidian/");
    let mut app = App::new(String::new(), Mode::Contents);
    app.start_search();
    assert_eq!(app.pending, 0); // no query, no patterns: nothing to list
    app.globs = Input::new(".rs".into());
    app.start_search();
    assert_eq!(app.searches.len(), 1); // `rg --files`, no rga
    let start = Instant::now();
    while app.pending > 0 && start.elapsed() < Duration::from_secs(10) {
        app.receive();
    }
    assert!(app.results.files().iter().any(|f| f.path == "src/main.rs"));
    assert!(
        app.results
            .files()
            .iter()
            .all(|f| f.path.ends_with(".rs") && !f.dir && f.hits == 0)
    );
}

#[test]
fn ctrl_c_stops_a_search_and_ctrl_x_lists_unread_files() {
    let _serial = serial(); // switching modes searches
    use KeyModifiers as M;
    let press = |app: &mut App, code, mods| app.handle_key(KeyEvent::new(code, mods));
    let mut app = App::new("q".into(), Mode::Contents);
    (app.search_id, app.pending, app.searched) = (7, 1, "q".into());
    app.add(hit("a.txt", 1, 1));
    app.tx
        .send((
            7,
            Msg::Unread(vec![
                ("b.pdf".into(), "broken".into()),
                ("a.pdf".into(), "broken".into()),
            ]),
        ))
        .unwrap();
    app.receive();
    assert!(!press(&mut app, KeyCode::Char('c'), M::CONTROL)); // stops, doesn't quit
    assert!(app.stopped && app.pending == 0 && app.results.files().len() == 1);
    app.tx.send((7, Msg::Found(hit("late.txt", 1, 1)))).unwrap(); // from the stopped search
    app.receive();
    assert_eq!(app.results.files().len(), 1);
    app.set_mode(Mode::Names);
    assert!(app.cache[Mode::Contents as usize].is_none()); // incomplete: not kept
    // The list of unread files, sorted; arrows scroll it, other keys close it and still work.
    app.unread = vec![
        ("a.pdf".into(), "broken".into()),
        ("b.pdf".into(), "broken".into()),
    ];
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
    for h in [
        hit("plans/ROADMAP.md", 3, 1),
        hit("src/main.rs", 2, 1),
        hit("README.md", 1, 1),
    ] {
        app.add(h);
    }
    app.sort_files();
    let rows = |app: &App| {
        app.results
            .rows()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
    press(&mut app, KeyCode::Char('f'), M::CONTROL);
    for c in "rmd".chars() {
        press(&mut app, KeyCode::Char(c), M::NONE);
    }
    assert_eq!(
        (app.query.text.as_str(), app.filter.text.as_str()),
        ("q", "rmd")
    );
    assert!(app.search_due.is_none()); // typing went to the filter
    assert_eq!(rows(&app), "plans/ROADMAP.md README.md");
    press(&mut app, KeyCode::Down, M::NONE);
    assert_eq!(app.selected().unwrap().path, "README.md");
    app.add(hit("docs/rmd.txt", 1, 1)); // streaming in: shown if it passes
    app.add(hit("src/lib.rs", 1, 1));
    assert_eq!(rows(&app), "plans/ROADMAP.md README.md docs/rmd.txt");
    assert!(!press(&mut app, KeyCode::Esc, M::NONE)); // clears the filter, doesn't quit
    assert_eq!((app.focus, app.results.rows().len()), (Focus::Query, 5));
    assert_eq!(app.selected().unwrap().path, "README.md"); // still on it
    assert!(press(&mut app, KeyCode::Esc, M::NONE)); // now Esc quits
}

#[test]
fn shift_arrows_jump_between_hits() {
    let mut app = App::new("q".into(), Mode::Contents);
    app.preview = (1..=30)
        .map(|n| PreviewLine {
            number: Some(n),
            text: "x".into(),
            hits: if n % 15 == 10 { vec![(0, 1)] } else { vec![] },
        })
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
        wrap(&Line::from(text.to_string()), width, 7)
            .iter()
            .map(|l| l.to_string())
            .collect()
    };
    assert_eq!(
        rows("   12  one two three four", 18),
        ["   12  one two ", "       three four"]
    );
    assert_eq!(
        rows("   12  abcdefghijklmnopq", 18),
        ["   12  abcdefghijk", "       lmnopq"]
    ); // no space: hard break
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
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        ["--ignore-case", "--fixed-strings"]
    );
    cmd = app.command("rg"); // rg --files has no pattern
    assert_eq!(cmd.get_args().count(), 0);
    // A file found only by name still previews its start (`-e ^` isn't taken literally).
    let f = std::env::temp_dir().join(format!("grepvine-fixed-{}.txt", std::process::id()));
    fs::write(&f, "first\nsecond\n").unwrap();
    app.searches.clear();
    app.add(FileHit {
        path: f.to_str().unwrap().into(),
        ..hit("", 0, 0)
    });
    app.list.select(Some(0));
    app.start_preview();
    let start = Instant::now();
    while app.preview_loading && start.elapsed() < Duration::from_secs(10) {
        app.receive();
    }
    fs::remove_file(&f).unwrap();
    assert_eq!(
        app.preview
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
}

#[test]
fn dates_like_ls() {
    let old = short_date(UNIX_EPOCH + Duration::from_secs(1_000_000_000)); // 2001-09-09 UTC
    assert!(
        old.starts_with("Sep ") && old.ends_with("  2001") && old.len() == 12,
        "{old}"
    );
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
    assert_eq!(
        (app.query.text.as_str(), app.query.cursor),
        ("one  three", 4)
    );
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
    assert_eq!(
        (app.query.text.as_str(), app.mode),
        ("x@a b", Mode::Contents)
    );
}

#[test]
fn obsidian_urls_only_for_notes_in_vaults() {
    let root = std::env::temp_dir().join(format!("grepvine-test-{}", std::process::id()));
    fs::create_dir_all(root.join("vault/.obsidian")).unwrap();
    fs::create_dir_all(root.join("vault/sub dir")).unwrap();
    for f in [
        "vault/sub dir/nöte.md",
        "vault/Upper.MD",
        "vault/doc.pdf",
        "plain.md",
    ] {
        fs::write(root.join(f), "x").unwrap();
    }
    let url = obsidian_url(&root.join("vault/sub dir/nöte.md")).unwrap();
    assert!(
        url.starts_with("obsidian://open?path=%2F") && url.ends_with("sub%20dir%2Fn%C3%B6te.md")
    );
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
        length(f.to_str().unwrap(), text.len() as u64, &|| false)
    };
    assert_eq!(lines(b"a\nb\nc").as_deref(), Some("3 lines"));
    assert_eq!(lines(b"a\nb\n").as_deref(), Some("2 lines"));
    assert_eq!(lines(b"").as_deref(), Some("0 lines"));
    assert_eq!(
        lines(&b"x\n".repeat(100_000)).as_deref(),
        Some("100000 lines")
    ); // several chunks
    assert_eq!(lines(b"PK\x03\x04\0\0"), None); // binary
    assert_eq!(length(f.to_str().unwrap(), 6, &|| true), None); // the preview moved on
    fs::remove_file(&f).unwrap();
}
