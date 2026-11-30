//! # Rust TUI Journal
//! Install: `cargo install rust-script --locked`
//! Run with rust-script (recommended): `rust-script journal.rs [JOURNAL_DIR]`
//! Or cargo-script: `cargo script journal.rs -- [JOURNAL_DIR]`
//! The default directory is `~/journal`.
//! m switches Diary / Calendar. Each mode has its own / search.
//! Diaries: JOURNAL_DIR/YYYY-MM-DD.md. Calendar tasks: JOURNAL_DIR/calendar/YYYY-MM-DD.md.
//! n adds calendar tasks; Space toggles tasks. e edits the current mode's file.
//!
//! ```cargo
//! [package]
//! edition = "2021"
//!
//! [dependencies]
//! chrono = "0.4.39"
//! crossterm = "0.28.1"
//! dirs = "5.0.1"
//! ratatui = "=0.29.0"
//! tui-markdown = { version = "=0.3.0", default-features = false }
//! shell-words = "=1.1.0"
//! pulldown-cmark = "=0.12.2"
//! tempfile = "3.14"
//! ```

use std::{
    collections::HashSet,
    env, fs,
    io::{self, stdout, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, BorderType, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap},
    Terminal,
};

type Tui = Terminal<CrosstermBackend<io::Stdout>>;

#[derive(Clone)]
struct Entry {
    date: NaiveDate,
    title: String,
    body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus { Calendar, Entries, Tasks, Reader }

enum Input { Normal, Search(String), Date(String), Task(String), Help }

#[derive(Debug)]
struct DailyTask { marker: usize, done: bool, text: String }

fn daily_tasks(body: &str) -> Vec<DailyTask> {
    use pulldown_cmark::{Event, Options, Parser};
    Parser::new_ext(body, Options::ENABLE_TASKLISTS).into_offset_iter()
        .filter_map(|(event, range)| {
            let Event::TaskListMarker(done) = event else { return None; };
            let start = body[..range.start].rfind('\n').map_or(0, |p| p + 1);
            let end = body[range.start..].find('\n').map_or(body.len(), |p| range.start + p);
            let line = &body[start..end];
            let offset = line.find(if done { "[x]" } else { "[ ]" })
                .or_else(|| if done { line.find("[X]") } else { None })?;
            Some(DailyTask { marker: start + offset + 1, done,
                text: line[offset + 3..].trim().to_owned() })
        }).collect()
}

struct App {
    dir: PathBuf,
    today: NaiveDate,
    selected: NaiveDate,
    month: NaiveDate,
    entries: Vec<Entry>,
    agenda: Vec<Entry>,
    calendar_mode: bool,
    shown: Vec<usize>,
    list: ListState,
    task_list: ListState,
    focus: Focus,
    input: Input,
    scroll: u16,
    full: bool,
    status: String,
}

impl App {
    fn new(dir: PathBuf) -> Self {
        let today = Local::now().date_naive();
        let mut app = Self {
            dir, today, selected: today,
            month: today.with_day(1).expect("day one is valid"),
            entries: Vec::new(), agenda: Vec::new(), calendar_mode: false,
            shown: Vec::new(), list: ListState::default(), task_list: ListState::default(),
            focus: Focus::Entries, input: Input::Normal, scroll: 0, full: false,
            status: String::new(),
        };
        app.refresh();
        app
    }

    fn path_for(&self, date: NaiveDate) -> PathBuf { self.dir.join(format!("{date}.md")) }
    fn calendar_path(&self, date: NaiveDate) -> PathBuf { self.dir.join("calendar").join(format!("{date}.md")) }
    fn active_entries(&self) -> &[Entry] { if self.calendar_mode { &self.agenda } else { &self.entries } }
    fn switch_mode(&mut self) {
        self.calendar_mode = !self.calendar_mode;
        self.focus = if self.calendar_mode { Focus::Calendar } else { Focus::Entries };
        self.full = false; self.scroll = 0; self.input = Input::Normal;
        self.list.select(None); self.task_list.select(None);
        self.apply_filter(); self.select_date_in_list();
        self.status = if self.calendar_mode { "Calendar mode: / searches calendar tasks" } else { "Diary mode: / searches diary titles and content" }.into();
    }

    fn refresh(&mut self) {
        self.entries.clear();
        match fs::read_dir(&self.dir) {
            Ok(files) => for result in files {
                let file = match result {
                    Ok(file) => file,
                    Err(e) => { self.status = format!("Cannot scan entry: {e}"); continue; }
                };
                let path = file.path();
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                let Ok(date) = NaiveDate::parse_from_str(stem, "%Y-%m-%d") else { continue };
                if path.extension().and_then(|s| s.to_str()) != Some("md") { continue; }
                match fs::read_to_string(&path) {
                    Ok(body) => self.entries.push(Entry { title: title_of(&body, date), date, body }),
                    Err(e) => self.status = format!("Cannot read {stem}: {e}"),
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.status = format!("Journal directory will be created when you edit: {}", self.dir.display());
            }
            Err(e) => self.status = format!("Cannot scan journal directory: {e}"),
        }
        self.entries.sort_by(|a, b| b.date.cmp(&a.date));
        self.agenda.clear();
        match fs::read_dir(self.dir.join("calendar")) {
            Ok(files) => for result in files {
                let result = result.and_then(|entry| {
                    let path = entry.path();
                    if path.extension().and_then(|s| s.to_str()) != Some("md") { return Ok(None); }
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { return Ok(None); };
                    let Ok(date) = NaiveDate::parse_from_str(stem, "%Y-%m-%d") else { return Ok(None); };
                    let body = fs::read_to_string(&path)?;
                    Ok(Some(Entry { date, title: title_of(&body, date), body }))
                });
                match result {
                    Ok(Some(entry)) => self.agenda.push(entry),
                    Ok(None) => {},
                    Err(e) => self.status = format!("Cannot read calendar: {e}"),
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => self.status = format!("Cannot scan calendar: {e}"),
        }
        self.agenda.sort_by(|a,b| b.date.cmp(&a.date));
        self.apply_filter();
        self.select_date_in_list();
    }

    fn apply_filter(&mut self) {
        let query = match &self.input { Input::Search(q) => q.to_lowercase(), _ => String::new() };
        self.shown = self.active_entries().iter().enumerate().filter_map(|(i, e)| {
            (query.is_empty() || format!("{}\n{}\n{}", e.date, e.title, e.body).to_lowercase().contains(&query)).then_some(i)
        }).collect();
        let selected = self.list.selected().unwrap_or(0).min(self.shown.len().saturating_sub(1));
        self.list.select((!self.shown.is_empty()).then_some(selected));
    }

    fn current_entry(&self) -> Option<&Entry> { self.active_entries().iter().find(|e| e.date == self.selected) }
    fn task_body(&self) -> &str { self.agenda.iter().find(|e| e.date == self.selected).map_or("", |e| e.body.as_str()) }

    fn current_tasks(&self) -> Vec<DailyTask> {
        daily_tasks(self.task_body())
    }

    fn move_task(&mut self, delta: isize) {
        let count = self.current_tasks().len();
        if count == 0 { self.task_list.select(None); return; }
        self.task_list.select(Some((self.task_list.selected().unwrap_or(0) as isize + delta)
            .clamp(0, count as isize - 1) as usize));
    }

    fn save_tasks(&mut self, expected: &str, next: &str) -> io::Result<()> {
        let path = self.calendar_path(self.selected);
        let read_current = || match fs::read_to_string(&path) {
            Ok(s) => Ok(s),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e),
        };
        if read_current()? != expected {
            return Err(io::Error::new(io::ErrorKind::Other, "Journal changed externally. Press r before editing tasks."));
        }
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(io::Error::new(io::ErrorKind::Other, "Task writes to symlinks are disabled; use e to edit."));
        }
        let parent = self.dir.join("calendar");
        fs::create_dir_all(&parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(&parent)?;
        if let Ok(meta) = fs::metadata(&path) { temp.as_file().set_permissions(meta.permissions())?; }
        temp.write_all(next.as_bytes())?;
        temp.as_file().sync_all()?;
        if read_current()? != expected {
            return Err(io::Error::new(io::ErrorKind::Other, "Journal changed during save. Press r to reload."));
        }
        temp.persist(&path).map_err(|e| e.error)?;
        self.refresh();
        self.status = "Daily TODO saved".into();
        Ok(())
    }

    fn add_task(&mut self, text: &str) -> io::Result<()> {
        let text = text.trim();
        if text.is_empty() || text.contains(['\r', '\n']) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Enter a nonempty, single-line task."));
        }
        let expected = self.task_body().to_owned();
        let end = if expected.contains("\r\n") { "\r\n" } else { "\n" };
        let mut next = expected.clone();
        if next.is_empty() { next = format!("# {}{end}", self.selected); }
        // Insert a new task section before the document, so an unfinished code
        // fence or HTML block at the end cannot swallow the newly added task.
        let heading_end = if next.starts_with("# ") { next.find('\n').map_or(next.len(), |i| i + 1) } else { 0 };
        if heading_end == next.len() && !next.ends_with('\n') { next.push_str(end); }
        if let Some(task) = daily_tasks(&next).first() {
            let insertion = next[..task.marker].rfind('\n').map_or(0, |i| i + 1);
            next.insert_str(insertion, &format!("- [ ] {text}{end}"));
        } else {
            let insertion = if heading_end > 0 { next.find('\n').map_or(next.len(), |i| i + 1) } else { 0 };
            next.insert_str(insertion, &format!("{end}## TODO{end}{end}- [ ] {text}{end}{end}"));
        }
        self.save_tasks(&expected, &next)?;
        self.task_list.select(Some(0));
        Ok(())
    }

    fn toggle_task(&mut self) -> io::Result<()> {
        let tasks = self.current_tasks();
        let Some(task) = self.task_list.selected().and_then(|i| tasks.get(i)) else { return Ok(()); };
        let expected = self.task_body().to_owned();
        let mut next = expected.clone();
        next.replace_range(task.marker..task.marker + 1, if task.done { " " } else { "x" });
        self.save_tasks(&expected, &next)
    }

    fn select_date_in_list(&mut self) {
        let position = self.shown.iter().position(|&i| self.active_entries()[i].date == self.selected);
        self.list.select(position);
    }

    fn select_list(&mut self, delta: isize) {
        if self.shown.is_empty() { return; }
        let next = match self.list.selected() {
            Some(now) => (now as isize + delta).clamp(0, self.shown.len() as isize - 1) as usize,
            None => 0,
        };
        self.list.select(Some(next));
        self.selected = self.active_entries()[self.shown[next]].date;
        self.month = self.selected.with_day(1).expect("day one is valid");
        self.scroll = 0;
    }

    fn change_date(&mut self, delta: i64) {
        if let Some(date) = self.selected.checked_add_signed(ChronoDuration::days(delta)) {
            self.selected = date;
            self.month = date.with_day(1).expect("day one is valid");
            self.scroll = 0;
            self.select_date_in_list();
        }
    }

    fn change_month(&mut self, delta: i32) {
        let total = self.month.year() * 12 + self.month.month0() as i32 + delta;
        let year = total.div_euclid(12);
        let month = total.rem_euclid(12) as u32 + 1;
        if let Some(date) = NaiveDate::from_ymd_opt(year, month, 1) {
            self.month = date;
            let day = self.selected.day().min(days_in_month(year, month));
            self.selected = NaiveDate::from_ymd_opt(year, month, day).expect("clamped date is valid");
            self.scroll = 0;
            self.select_date_in_list();
        }
    }

    fn jump_entry(&mut self, delta: isize) {
        if self.active_entries().is_empty() { return; }
        let next = if delta > 0 {
            self.active_entries().iter().position(|e| e.date < self.selected)
        } else {
            self.active_entries().iter().rposition(|e| e.date > self.selected)
        };
        let Some(next) = next else { return; };
        self.selected = self.active_entries()[next].date;
        self.month = self.selected.with_day(1).expect("day one is valid");
        self.select_date_in_list(); self.scroll = 0;
    }

    fn edit(&mut self, tui: &mut Tui) -> io::Result<()> {
        // Validate the executable before creating a journal file.
        let editor = env::var("VISUAL").ok().filter(|s| !s.trim().is_empty())
            .or_else(|| env::var("EDITOR").ok().filter(|s| !s.trim().is_empty()))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Set VISUAL or EDITOR (e.g. nvim)"))?;
        // An unquoted executable path containing spaces is accepted if it exists.
        let words = if Path::new(&editor).is_file() { vec![editor.clone()] } else {
            shell_words::split(&editor).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
        };
        let program = words.first().and_then(|s| find_editor(s))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("Editor not found: {editor}")))?;
        let path = if self.calendar_mode { self.calendar_path(self.selected) } else { self.path_for(self.selected) };
            if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => writeln!(file, "# {}", self.selected)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
            Err(e) => return Err(e),
        }
        if let Err(error) = suspend(tui) {
            let _ = resume(tui);
            return Err(error);
        }
        let result = Command::new(program).args(&words[1..]).arg(&path).status();
        resume(tui)?;
        // Editors can save changes even when they exit with a nonzero status.
        self.refresh();
        match result {
            Ok(status) if status.success() => self.status = "Editor closed; journal refreshed".into(),
            Ok(status) => self.status = format!("Editor exited with {status}"),
            Err(e) => self.status = format!("Cannot start editor '{editor}': {e}"),
        }
        Ok(())
    }
}

fn find_editor(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    let candidates = if path.components().count() > 1 || path.is_absolute() {
        vec![path.to_path_buf()]
    } else {
        env::split_paths(&env::var_os("PATH").unwrap_or_default()).map(|p| p.join(name)).collect()
    };
    for candidate in candidates {
        let mut variants = vec![candidate.clone()];
        if cfg!(windows) && candidate.extension().is_none() {
            // Command launches native executables; shell batch scripts are not supported.
            variants.push(candidate.with_extension("exe"));
            variants.push(candidate.with_extension("com"));
        }
        for file in variants {
            if !file.is_file() { continue; }
            #[cfg(unix)] {
                use std::os::unix::fs::PermissionsExt;
                if file.metadata().ok()?.permissions().mode() & 0o111 == 0 { continue; }
            }
            return Some(file);
        }
    }
    None
}

fn title_of(body: &str, date: NaiveDate) -> String {
    body.lines().find_map(|line| line.strip_prefix("# ").map(str::trim).filter(|s| !s.is_empty()).map(String::from))
        .unwrap_or_else(|| date.to_string())
}

fn suspend(tui: &mut Tui) -> io::Result<()> {
    disable_raw_mode()?;
    execute!(tui.backend_mut(), LeaveAlternateScreen)?;
    tui.show_cursor()
}

fn resume(tui: &mut Tui) -> io::Result<()> {
    execute!(tui.backend_mut(), EnterAlternateScreen)?;
    enable_raw_mode()?;
    tui.hide_cursor()?;
    tui.clear()
}

struct TerminalGuard { tui: Tui }
impl TerminalGuard {
    fn start() -> io::Result<Self> {
        let tui = Terminal::new(CrosstermBackend::new(stdout()))?;
        let mut guard = Self { tui };
        enable_raw_mode()?;
        execute!(guard.tui.backend_mut(), EnterAlternateScreen)?;
        guard.tui.hide_cursor()?;
        Ok(guard)
    }
}
impl Drop for TerminalGuard {
    fn drop(&mut self) { let _ = suspend(&mut self.tui); }
}

fn calendar_lines(app: &App, dated: &HashSet<NaiveDate>) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(" Mo  Tu  We  Th  Fr  Sa  Su")];
    let pad = app.month.weekday().num_days_from_monday() as usize;
    let days = days_in_month(app.month.year(), app.month.month());
    for week in 0..6 {
        let mut cells = Vec::new();
        for col in 0..7 {
            let n = week * 7 + col;
            if n < pad || n >= pad + days as usize { cells.push(Span::raw("    ")); continue; }
            let day = (n - pad + 1) as u32;
            let date = NaiveDate::from_ymd_opt(app.month.year(), app.month.month(), day).unwrap();
            let marker = if dated.contains(&date) { "•" } else { " " };
            let style = if date == app.selected { Style::default().bg(Color::Cyan).fg(Color::Black).add_modifier(Modifier::BOLD) }
                else if date == app.today { Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD) }
                else if dated.contains(&date) { Style::default().fg(Color::Green) } else { Style::default() };
            cells.push(Span::styled(format!("{:>2}{marker} ", day), style));
        }
        lines.push(Line::from(cells));
    }
    lines
}

fn days_in_month(year: i32, month: u32) -> u32 {
    (28..=31).rev().find(|&day| NaiveDate::from_ymd_opt(year, month, day).is_some()).unwrap_or(28)
}

fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    let area = frame.area();
    if area.width < 32 || area.height < 14 {
        frame.render_widget(Paragraph::new("Window too small.\nResize to at least 32 x 14.\nq: quit"), area);
        return;
    }
    let outer = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(2)]).split(area);
    // Fullscreen keeps the footer and modal overlays. Search reveals the results list.
    let reader_only = (app.full && !matches!(app.input, Input::Search(_)))
        || (area.width < 64 && app.focus == Focus::Reader && !matches!(app.input, Input::Search(_)));
    if reader_only {
        draw_reader(frame, outer[0], app, app.full);
    } else {
    let sidebar = if area.width >= 64 { 32 } else { area.width };
    let columns = Layout::default().direction(Direction::Horizontal)
        .constraints([Constraint::Length(sidebar), Constraint::Min(0)]).split(outer[0]);
    let left = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(if app.calendar_mode { 10 } else { 0 }), Constraint::Min(4)]).split(columns[0]);
    let dated: HashSet<_> = app.agenda.iter().map(|e| e.date).collect();
    let cal_title = format!(" Calendar  {} ", app.month.format("%B %Y"));
    if app.calendar_mode { frame.render_widget(
        Paragraph::new(calendar_lines(app, &dated))
            .alignment(ratatui::layout::Alignment::Center)
            .block(block(&cal_title, app.focus == Focus::Calendar))
            .style(Style::default().fg(Color::Gray)),
        left[0],
    ); }
    if app.calendar_mode && !matches!(app.input, Input::Search(_)) {
        let tasks = app.current_tasks();
        let done = tasks.iter().filter(|t| t.done).count();
        let selected = app.task_list.selected().unwrap_or(0).min(tasks.len().saturating_sub(1));
        app.task_list.select((!tasks.is_empty()).then_some(selected));
        let title = format!(" TODO  {}/{} done ", done, tasks.len());
        let items: Vec<_> = tasks.iter().map(|task| ListItem::new(format!("[{}] {}",
            if task.done { "x" } else { " " }, fit_title(&task.text, left[1].width.saturating_sub(8) as usize)))).collect();
        if items.is_empty() {
            frame.render_widget(Paragraph::new("\n No tasks for this date.\n n: add task\n e: edit calendar file").block(block(&title, app.focus == Focus::Tasks)), left[1]);
        } else {
            frame.render_stateful_widget(List::new(items).block(block(&title, app.focus == Focus::Tasks)).highlight_symbol("› ")
                .highlight_style(Style::default().fg(Color::Black).bg(Color::Cyan)), left[1], &mut app.task_list);
        }
    } else {
    let title_width = left[1].width.saturating_sub(4) as usize;
    let items: Vec<_> = app.shown.iter().enumerate().map(|(position, &i)| {
        let e = &app.active_entries()[i];
        let selected = app.list.selected() == Some(position);
        let fg = if selected { Color::Black } else { Color::Reset };
        ListItem::new(vec![
            Line::from(Span::styled(e.date.to_string(), Style::default().fg(
                if selected { Color::Black } else { Color::Cyan }
            ))),
            Line::from(Span::styled(fit_title(&e.title, title_width), Style::default().fg(fg))),
        ])
    }).collect();
    let entries_title = if matches!(app.input, Input::Search(_)) {
        format!(" {} search  {}/{} ", if app.calendar_mode { "Calendar" } else { "Diary" }, app.shown.len(), app.active_entries().len())
    } else { format!(" Diary  {} ", app.entries.len()) };
    let entries = if items.is_empty() {
        vec![ListItem::new(Span::styled("No matching entries", Style::default().fg(Color::DarkGray)))]
    } else { items };
    frame.render_stateful_widget(
        List::new(entries)
            .block(block(&entries_title, app.focus == Focus::Entries || matches!(app.input, Input::Search(_))))
            .highlight_symbol("› ")
            .highlight_style(Style::default().bg(Color::Cyan).fg(Color::Black).add_modifier(Modifier::BOLD)),
        left[1], &mut app.list,
    );
    }
    draw_reader(frame, columns[1], app, false);
    }
    let hint = match &app.input {
        Input::Search(q) => format!(" / {q}_\n Up/Down choose   Enter open   Esc cancel"),
        Input::Date(s) => format!(" Date: {s}_\n YYYY-MM-DD   Enter jump   Esc cancel"),
        Input::Task(s) => format!(" New task: {}_\n Enter save   Esc cancel   {}", fit_title(s, area.width.saturating_sub(12) as usize), app.status),
        _ => {
            let state = if app.status.is_empty() { "h/l day  H/L month  j/k move  t today" } else { &app.status };
            format!(" {} | m switch  Tab focus  / search  e edit  ? help  q quit\n {state}", if app.calendar_mode { "Calendar: n add, Space toggle" } else { "Diary: f fullscreen" })
        }
    };
    frame.render_widget(Paragraph::new(hint).style(Style::default().fg(Color::Gray)), outer[1]);
    if matches!(app.input, Input::Help) { help(frame, area); }
}

fn block(title: &str, focused: bool) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(Span::styled(title, if focused {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else { Style::default().fg(Color::Gray) }))
        .border_style(if focused { Style::default().fg(Color::Cyan) } else { Style::default().fg(Color::DarkGray) })
}

// Measure terminal columns, not UTF-8 byte counts. Leave room for an ellipsis.
fn fit_title(title: &str, width: usize) -> String {
    if Line::raw(title).width() <= width { return title.to_string(); }
    if width == 0 { return String::new(); }
    let mut result = String::new();
    let mut used = 0;
    for ch in title.chars() {
        let cells = Span::raw(ch.to_string()).width();
        if used + cells > width - 1 { break; }
        result.push(ch);
        used += cells;
    }
    result.push('…');
    result
}

fn draw_reader(frame: &mut ratatui::Frame, area: Rect, app: &App, full: bool) {
    let title = format!(" {}  {} · {} ", if app.calendar_mode { "Calendar" } else { "Journal" }, app.selected, app.selected.format("%A"));
    let body = app.current_entry().map(|e| e.body.as_str()).unwrap_or(if app.calendar_mode {
        "_No calendar tasks for this date. Press n to add, or e to edit._"
    } else { "_No journal entry for this date. Press e to create one._" });
    // tui-markdown may borrow from `body`; keep both within this render call.
    let mut markdown = tui_markdown::from_str(body);
    // The renderer's H1 palette is too faint on a cyan background.
    // Use the terminal background for Markdown and reserve filled backgrounds
    // for interactive selection, so headings cannot resemble selected text.
    markdown.style.bg = Some(Color::Reset);
    for line in &mut markdown.lines {
        let filled = line.style.bg.is_some()
            || line.spans.iter().any(|span| span.style.bg.is_some());
        line.style.bg = Some(Color::Reset);
        if filled {
            line.style.fg = Some(Color::Cyan);
            for span in &mut line.spans {
                span.style.bg = Some(Color::Reset);
                span.style.fg = Some(Color::Cyan);
            }
        }
    }
    let mut p = Paragraph::new(markdown)
        .block(block(&title, app.focus == Focus::Reader || full).padding(Padding::new(1, 1, 1, 0)))
        .wrap(Wrap { trim: false })
        .scroll((app.scroll, 0));
    if full { p = p.block(block(&title, true).padding(Padding::new(2, 2, 1, 0))); }
    frame.render_widget(p, area);
}

fn help(frame: &mut ratatui::Frame, area: Rect) {
    let text = "Keys\n\nm switch Diary / Calendar (separate files)\nTab cycle panels in current mode\n/ search only current mode · Enter open result\nh/l day · H/L month · j/k move or scroll\nCalendar: n add task · Space toggle (TODO focus)\ne/i edit current mode's Markdown file\n[/] previous/next date with entries\nt today · g date · f fullscreen · r refresh\nEsc close · q quit\n\nPress Esc or ? to close.";
    let popup = centered(area, 90, 85);
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(text).block(Block::default().title(" Help ").borders(Borders::ALL)).wrap(Wrap { trim: false }), popup);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let vertical = Layout::default().direction(Direction::Vertical).constraints([Constraint::Percentage((100-height)/2), Constraint::Percentage(height), Constraint::Percentage((100-height)/2)]).split(area);
    Layout::default().direction(Direction::Horizontal).constraints([Constraint::Percentage((100-width)/2), Constraint::Percentage(width), Constraint::Percentage((100-width)/2)]).split(vertical[1])[1]
}

fn normal_key(app: &mut App, key: KeyEvent, tui: &mut Tui) -> io::Result<bool> {
    match key.code {
        KeyCode::Char('q') => return Ok(true),
        KeyCode::Tab => {
            app.full = false;
            app.focus = if app.calendar_mode {
                match app.focus { Focus::Calendar => Focus::Tasks, Focus::Tasks => Focus::Reader, _ => Focus::Calendar }
            } else { if app.focus == Focus::Entries { Focus::Reader } else { Focus::Entries } };
        },
        KeyCode::Char('m') => app.switch_mode(),
        KeyCode::Char('?') => app.input = Input::Help,
        KeyCode::Char('f') => { app.full = !app.full; app.focus = Focus::Reader; },
        KeyCode::Char('t') => { app.selected = app.today; app.month = app.today.with_day(1).unwrap(); app.scroll = 0; app.select_date_in_list(); },
        KeyCode::Char('r') => app.refresh(),
        KeyCode::Char('g') => app.input = Input::Date(String::new()),
        KeyCode::Char('n') if app.calendar_mode => { app.full = false; app.focus = Focus::Tasks; app.status.clear(); app.input = Input::Task(String::new()); },
        KeyCode::Char(' ') if app.focus == Focus::Tasks => {
            if let Err(e) = app.toggle_task() { app.status = e.to_string(); }
        },
        KeyCode::Char('/') => { app.input = Input::Search(String::new()); app.apply_filter(); },
        KeyCode::Char('e') | KeyCode::Char('i') => if let Err(e) = app.edit(tui) { app.status = format!("Edit failed: {e}"); },
        KeyCode::Char('h') | KeyCode::Left => app.change_date(-1),
        KeyCode::Char('l') | KeyCode::Right => app.change_date(1),
        KeyCode::Char('H') => app.change_month(-1), KeyCode::Char('L') => app.change_month(1),
        KeyCode::Char('[') => app.jump_entry(1), KeyCode::Char(']') => app.jump_entry(-1),
        KeyCode::Char('j') | KeyCode::Down => match app.focus {
            Focus::Calendar => app.change_date(7),
            Focus::Entries => app.select_list(1),
            Focus::Tasks => app.move_task(1),
            Focus::Reader => app.scroll = app.scroll.saturating_add(1),
        },
        KeyCode::Char('k') | KeyCode::Up => match app.focus {
            Focus::Calendar => app.change_date(-7),
            Focus::Entries => app.select_list(-1),
            Focus::Tasks => app.move_task(-1),
            Focus::Reader => app.scroll = app.scroll.saturating_sub(1),
        },
        KeyCode::Enter => {
            if app.focus == Focus::Entries { app.select_list(0); }
            app.focus = Focus::Reader;
        }
        _ => {}
    }
    Ok(false)
}

fn input_key(app: &mut App, key: KeyEvent) -> bool {
    if key.code == KeyCode::Esc {
        app.input = Input::Normal; app.apply_filter(); app.select_date_in_list(); return false;
    }
    if matches!(app.input, Input::Help) {
        if key.code == KeyCode::Char('?') { app.input = Input::Normal; }
        return false;
    }
    if matches!(app.input, Input::Search(_)) && matches!(key.code, KeyCode::Up | KeyCode::Down) {
        if !app.shown.is_empty() {
            let now = app.list.selected().unwrap_or(0);
            let next = if key.code == KeyCode::Up { now.saturating_sub(1) }
                else { (now + 1).min(app.shown.len() - 1) };
            app.list.select(Some(next));
        }
        return false;
    }
    if key.code == KeyCode::Enter {
        if let Input::Task(text) = &app.input {
            let text = text.clone();
            match app.add_task(&text) {
                Ok(()) => { app.input = Input::Normal; app.focus = Focus::Tasks; },
                Err(e) => app.status = e.to_string(),
            }
            return false;
        }
        match &app.input {
            Input::Search(_) => { if let Some(i) = app.list.selected() { app.selected = app.active_entries()[app.shown[i]].date; app.month = app.selected.with_day(1).unwrap(); app.focus = if app.calendar_mode { Focus::Tasks } else { Focus::Reader }; app.scroll = 0; } },
            Input::Date(s) => match NaiveDate::parse_from_str(s, "%Y-%m-%d") { Ok(date) => { app.selected = date; app.month = date.with_day(1).unwrap(); app.scroll = 0; app.select_date_in_list(); }, Err(_) => app.status = "Invalid date; use YYYY-MM-DD".into() },
            _ => {}
        }
        app.input = Input::Normal; app.apply_filter(); app.select_date_in_list(); return false;
    }
    if key.code == KeyCode::Backspace { match &mut app.input { Input::Search(s) | Input::Date(s) | Input::Task(s) => { s.pop(); }, _ => {} } }
    else if let KeyCode::Char(c) = key.code { match &mut app.input { Input::Search(s) | Input::Date(s) | Input::Task(s) => s.push(c), _ => {} } }
    if matches!(app.input, Input::Search(_)) { app.list.select(None); app.apply_filter(); }
    false
}

fn main() -> io::Result<()> {
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
        previous_hook(info);
    }));
    let dir = env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| Path::new(".").to_path_buf()).join("journal"));
    let mut terminal = TerminalGuard::start()?;
    let mut app = App::new(dir);
    loop {
        terminal.tui.draw(|f| draw(f, &mut app))?;
        if !event::poll(Duration::from_millis(200))? { continue; }
        if let Event::Key(key) = event::read()? {
            if key.kind != event::KeyEventKind::Press { continue; }
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                if key.code == KeyCode::Char('c') { break; }
                continue;
            }
            if matches!(app.input, Input::Normal) && app.full && key.code == KeyCode::Esc { app.full = false; continue; }
            let quit = if matches!(app.input, Input::Normal) { normal_key(&mut app, key, &mut terminal.tui)? } else { input_key(&mut app, key) };
            if quit { break; }
        }
    }
    Ok(())
}

// Run with: rust-script --test journal.rs
#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn date(s: &str) -> NaiveDate { NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("test date") }
    fn app() -> App {
        let mut a = App::new(env::temp_dir().join("journal-nonexistent-test-input"));
        a.selected = date("2026-11-29");
        a.month = a.selected.with_day(1).expect("first day");
        a.entries = [
            ("2026-11-29", "今日记录", "蓝鲸 one"),
            ("2026-11-28", "学习笔记", "蓝鲸 two"),
            ("2026-10-18", "随笔", "other"),
        ].into_iter().map(|(d,t,b)| Entry { date: date(d), title: t.into(), body: b.into() }).collect();
        a.status.clear();
        a.apply_filter(); a.select_date_in_list(); a
    }
    fn key(code: KeyCode) -> KeyEvent { KeyEvent::new(code, KeyModifiers::NONE) }
    fn screen(a: &mut App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w,h)).expect("test terminal");
        terminal.draw(|f| draw(f,a)).expect("draw");
        buffer_text(terminal.backend().buffer())
    }
    fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
        let mut text = String::new();
        for row in buffer.content.chunks(usize::from(buffer.area.width).max(1)) {
            let mut column = 0;
            while column < row.len() {
                let symbol = row[column].symbol();
                text.push_str(symbol);
                // Wide glyphs occupy multiple cells. The following cell is a
                // placeholder, not a visible space between Chinese characters.
                column += Span::raw(symbol).width().max(1);
            }
            text.push('\n');
        }
        text
    }
    #[test]
    fn screen_text_preserves_chinese_and_real_spaces() {
        let mut terminal = Terminal::new(TestBackend::new(24, 2)).expect("test terminal");
        terminal.draw(|f| f.render_widget(Paragraph::new("蓝鲸_ 中 文"), f.area())).expect("draw");
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.starts_with("蓝鲸_ 中 文"), "{text:?}");
    }
    #[test]
    fn search_can_choose_and_resync() {
        let mut a = app();
        a.input = Input::Search("蓝鲸".into()); a.apply_filter();
        input_key(&mut a, key(KeyCode::Down));
        input_key(&mut a, key(KeyCode::Enter));
        assert_eq!(a.selected, date("2026-11-28"));
        assert_eq!(a.list.selected(), Some(1));
    }
    #[test]
    fn missing_date_has_no_misleading_highlight() {
        let mut a = app(); a.change_date(1);
        assert!(a.current_entry().is_none());
        assert_eq!(a.list.selected(), None);
    }
    #[test]
    fn entry_navigation_from_empty_date() {
        let mut a = app(); a.selected = date("2026-11-27");
        a.jump_entry(1); assert_eq!(a.selected,date("2026-10-18"));
        a.jump_entry(-1); assert_eq!(a.selected,date("2026-11-28"));
    }
    #[test]
    fn leap_year_and_month_clamping() {
        assert_eq!(days_in_month(2024,2),29);
        assert_eq!(days_in_month(2100,2),28);
        let mut a=app(); a.selected=date("2024-01-31"); a.month=date("2024-01-01");
        a.change_month(1); assert_eq!(a.selected,date("2024-02-29"));
        a.selected=date("2025-12-31"); a.month=date("2025-12-01");
        a.change_month(1); assert_eq!(a.selected,date("2026-01-31"));
    }
    #[test]
    fn eighty_columns_show_all_weekdays() {
        let mut a = app(); a.switch_mode();
        assert!(screen(&mut a,80,24).contains("Mo  Tu  We  Th  Fr  Sa  Su"));
    }
    #[test]
    fn fullscreen_keeps_search_and_help_visible() {
        let mut a=app(); a.full=true; a.input=Input::Search("蓝鲸".into()); a.apply_filter();
        let search = screen(&mut a,80,24);
        assert!(search.contains("蓝鲸_"), "Search input not visible:\n{search}");
        a.input=Input::Help;
        let help = screen(&mut a,80,24);
        assert!(help.contains("Press Esc or ?"), "Help not visible:\n{help}");
    }
    #[test]
    fn escape_closes_input_before_fullscreen() {
        let mut a=app(); a.full=true; a.input=Input::Search("蓝鲸".into());
        input_key(&mut a,key(KeyCode::Esc));
        assert!(matches!(a.input,Input::Normal)); assert!(a.full);
    }
    #[test]
    fn titles_fit_terminal_columns() {
        assert_eq!(fit_title("Markdown 阅读测试", 11), "Markdown …");
        assert_eq!(fit_title("阅读测试", 5), "阅读…");
        assert_eq!(fit_title("阅读", 4), "阅读");
        assert_eq!(fit_title("阅读", 0), "");
    }
    #[test]
    fn markdown_tasks_ignore_fenced_examples() {
        let body = "# 日记\n\n- [ ] 阅读文档\n- [x] 完成\n\n```md\n- [ ] 只是示例\n```\n";
        let found = daily_tasks(body);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].text, "阅读文档");
        assert!(!found[0].done);
        assert!(found[1].done);
        assert_eq!(&body[found[0].marker..found[0].marker + 1], " ");
    }
    #[test]
    fn daily_task_save_toggle_and_external_conflict() {
        let dir = tempfile::tempdir().expect("temporary journal");
        let mut a = App::new(dir.path().to_owned());
        a.selected = date("2026-11-29");
        a.add_task("阅读 Rust").expect("first task");
        a.add_task("整理笔记").expect("second task");
        let path = a.calendar_path(a.selected);
        let body = fs::read_to_string(&path).expect("read saved journal");
        assert_eq!(body.matches("## TODO").count(), 1);
        assert!(!a.path_for(a.selected).exists(), "Adding calendar tasks must not create a diary");
        assert_eq!(daily_tasks(&body).len(), 2);
        assert_eq!(daily_tasks(&body)[0].text, "整理笔记");
        a.task_list.select(Some(0));
        a.toggle_task().expect("complete");
        assert!(a.current_tasks()[0].done);
        fs::write(&path, "# External edit\n").expect("external edit");
        assert!(a.toggle_task().is_err());
        assert_eq!(fs::read_to_string(&path).expect("read external"), "# External edit\n");
    }
    #[test]
    fn empty_task_does_not_create_journal() {
        let dir = tempfile::tempdir().expect("temporary journal");
        let mut a = App::new(dir.path().to_owned());
        assert!(a.add_task("   ").is_err());
        assert!(!a.path_for(a.selected).exists());
        assert!(!a.calendar_path(a.selected).exists());
        a.switch_mode();
        a.focus = Focus::Tasks;
        assert!(screen(&mut a, 80, 24).contains("No tasks for this date"));
    }
    #[test]
    fn diary_and_calendar_search_are_isolated() {
        let mut a = app();
        a.agenda = vec![Entry { date: date("2026-12-03"), title: "购物".into(), body: "- [ ] 买牛奶\n".into() }];
        a.input = Input::Search("牛奶".into()); a.apply_filter();
        assert!(a.shown.is_empty(), "Diary search must not include calendar tasks");
        a.switch_mode();
        a.input = Input::Search("牛奶".into()); a.apply_filter();
        assert_eq!(a.shown.len(), 1);
        input_key(&mut a, key(KeyCode::Enter));
        assert_eq!(a.selected, date("2026-12-03"));
        assert_eq!(a.focus, Focus::Tasks);
        assert_eq!(a.current_tasks()[0].text, "买牛奶");
        a.input = Input::Search("蓝鲸".into()); a.apply_filter();
        assert!(a.shown.is_empty(), "Calendar search must not include diary text");
        a.switch_mode();
        a.input = Input::Search("蓝鲸".into()); a.apply_filter();
        assert_eq!(a.shown.len(), 2);
    }
    #[test]
    fn storage_separation_survives_reload() {
        let dir = tempfile::tempdir().expect("temporary journal");
        let mut a = App::new(dir.path().to_owned());
        a.selected = date("2026-11-29");
        fs::write(a.path_for(a.selected), "# 私人日记\n\n今天读书。\n").expect("diary");
        a.refresh();
        a.add_task("买牛奶").expect("calendar task");
        assert_eq!(a.entries.len(), 1);
        assert_eq!(a.agenda.len(), 1);
        assert_eq!(fs::read_to_string(a.path_for(a.selected)).expect("diary"), "# 私人日记\n\n今天读书。\n");
        a.switch_mode();
        assert!(a.current_entry().expect("calendar").body.contains("买牛奶"));
    }
    #[test]
    fn no_matches_and_small_windows_are_safe() {
        let mut a=app(); a.input=Input::Search("notfound".into()); a.apply_filter();
        input_key(&mut a,key(KeyCode::Down)); input_key(&mut a,key(KeyCode::Enter));
        assert_eq!(a.selected,date("2026-11-29"));
        assert!(screen(&mut a,20,8).contains("Window too small"));
    }
}
