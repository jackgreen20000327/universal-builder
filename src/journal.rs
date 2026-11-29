//! # Rust TUI Journal
//! Run with rust-script (recommended): `rust-script journal.rs [JOURNAL_DIR]`
//! Or cargo-script: `cargo script journal.rs -- [JOURNAL_DIR]`
//! The default directory is `~/journal`.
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
//! ```

use std::{
    collections::HashSet,
    env, fs,
    io::{self, stdout},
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
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Terminal,
};

type Tui = Terminal<CrosstermBackend<io::Stdout>>;

#[derive(Clone)]
struct Entry {
    date: NaiveDate,
    title: String,
    body: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus { Calendar, Entries, Reader }

enum Input { Normal, Search(String), Date(String), Help }

struct App {
    dir: PathBuf,
    today: NaiveDate,
    selected: NaiveDate,
    month: NaiveDate,
    entries: Vec<Entry>,
    shown: Vec<usize>,
    list: ListState,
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
            entries: Vec::new(), shown: Vec::new(), list: ListState::default(),
            focus: Focus::Calendar, input: Input::Normal, scroll: 0, full: false,
            status: String::new(),
        };
        app.refresh();
        app
    }

    fn path_for(&self, date: NaiveDate) -> PathBuf { self.dir.join(format!("{date}.md")) }

    fn refresh(&mut self) {
        self.entries.clear();
        match fs::read_dir(&self.dir) {
            Ok(files) => for file in files.flatten() {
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
        self.apply_filter();
        self.select_date_in_list();
    }

    fn apply_filter(&mut self) {
        let query = match &self.input { Input::Search(q) => q.to_lowercase(), _ => String::new() };
        self.shown = self.entries.iter().enumerate().filter_map(|(i, e)| {
            (query.is_empty() || format!("{}\n{}", e.title, e.body).to_lowercase().contains(&query)).then_some(i)
        }).collect();
        let selected = self.list.selected().unwrap_or(0).min(self.shown.len().saturating_sub(1));
        self.list.select((!self.shown.is_empty()).then_some(selected));
    }

    fn current_entry(&self) -> Option<&Entry> { self.entries.iter().find(|e| e.date == self.selected) }

    fn select_date_in_list(&mut self) {
        if let Some(position) = self.shown.iter().position(|&i| self.entries[i].date == self.selected) {
            self.list.select(Some(position));
        }
    }

    fn select_list(&mut self, delta: isize) {
        if self.shown.is_empty() { return; }
        let now = self.list.selected().unwrap_or(0) as isize;
        let next = (now + delta).clamp(0, self.shown.len() as isize - 1) as usize;
        self.list.select(Some(next));
        self.selected = self.entries[self.shown[next]].date;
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
        if self.entries.is_empty() { return; }
        let current = self.entries.iter().position(|e| e.date == self.selected).unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, self.entries.len() as isize - 1) as usize;
        self.selected = self.entries[next].date;
        self.month = self.selected.with_day(1).expect("day one is valid");
        self.select_date_in_list(); self.scroll = 0;
    }

    fn edit(&mut self, tui: &mut Tui) -> io::Result<()> {
        let path = self.path_for(self.selected);
        if !path.exists() {
            fs::create_dir_all(&self.dir)?;
            fs::write(&path, format!("# {}\n", self.selected))?;
        }
        let editor = env::var("VISUAL").or_else(|_| env::var("EDITOR"))
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "VISUAL and EDITOR are not set"))?;
        suspend(tui)?;
        let result = Command::new(&editor).arg(&path).status();
        resume(tui)?;
        match result {
            Ok(status) if status.success() => { self.status = format!("Saved {}", path.display()); self.refresh(); }
            Ok(status) => self.status = format!("Editor exited with {status}"),
            Err(e) => self.status = format!("Cannot start editor '{editor}': {e}"),
        }
        Ok(())
    }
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
        enable_raw_mode()?;
        let mut tui = Terminal::new(CrosstermBackend::new(stdout()))?;
        execute!(tui.backend_mut(), EnterAlternateScreen)?;
        tui.hide_cursor()?;
        Ok(Self { tui })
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
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
    let next = if month == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1).unwrap() }
        else { NaiveDate::from_ymd_opt(year, month + 1, 1).unwrap() };
    (next - first).num_days() as u32
}

fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    let area = frame.area();
    if app.full { draw_reader(frame, area, app, true); return; }
    let outer = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)]).split(area);
    let columns = Layout::default().direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(35), Constraint::Percentage(65)]).split(outer[0]);
    let left = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(10), Constraint::Min(4)]).split(columns[0]);
    let dated: HashSet<_> = app.entries.iter().map(|e| e.date).collect();
    let cal_title = format!(" Calendar  {} ", app.month.format("%B %Y"));
    frame.render_widget(
        Paragraph::new(calendar_lines(app, &dated))
            .block(block(&cal_title, app.focus == Focus::Calendar))
            .style(Style::default().fg(Color::Gray)),
        left[0],
    );
    let items: Vec<_> = app.shown.iter().map(|&i| {
        let e = &app.entries[i];
        ListItem::new(Line::from(vec![
            Span::styled(e.date.to_string(), Style::default().fg(Color::DarkGray)),
            Span::raw("  "),
            Span::raw(&e.title),
        ]))
    }).collect();
    let entries_title = format!(" Entries  {} ", app.entries.len());
    let entries = if items.is_empty() {
        vec![ListItem::new(Span::styled("No matching entries", Style::default().fg(Color::DarkGray)))]
    } else { items };
    frame.render_stateful_widget(
        List::new(entries)
            .block(block(&entries_title, app.focus == Focus::Entries))
            .highlight_symbol("› ")
            .highlight_style(Style::default().bg(Color::DarkGray).fg(Color::White).add_modifier(Modifier::BOLD)),
        left[1], &mut app.list,
    );
    draw_reader(frame, columns[1], app, false);
    let hint = match &app.input {
        Input::Search(q) => format!(" Search: {q}_  Enter open  Esc cancel"),
        Input::Date(s) => format!(" Go to date (YYYY-MM-DD): {s}_  Enter jump  Esc cancel"),
        _ => {
            let state = if app.status.is_empty() { "h/l date  j/k scroll  ? help" } else { &app.status };
            format!(" TAB focus   e edit   / search   t today   q quit    {state}")
        }
    };
    frame.render_widget(Paragraph::new(hint).style(Style::default().fg(Color::DarkGray).add_modifier(Modifier::DIM)), outer[1]);
    if matches!(app.input, Input::Help) { help(frame, area); }
}

fn block(title: &str, focused: bool) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .title(Span::styled(title, if focused {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else { Style::default().fg(Color::Gray) }))
        .border_style(if focused { Style::default().fg(Color::Cyan) } else { Style::default().fg(Color::DarkGray) })
}

fn draw_reader(frame: &mut ratatui::Frame, area: Rect, app: &App, full: bool) {
    let title = format!(" Journal  {} · {} ", app.selected, app.selected.format("%A"));
    let body = app.current_entry().map(|e| e.body.as_str()).unwrap_or("_No journal entry for this date. Press e to create one._");
    // tui-markdown may borrow from `body`; keep both within this render call.
    let markdown = tui_markdown::from_str(body);
    let mut p = Paragraph::new(markdown)
        .block(block(&title, app.focus == Focus::Reader || full))
        .wrap(Wrap { trim: false })
        .scroll((app.scroll, 0));
    if full { p = p.block(block(" Journal (Esc to return) ", true)); }
    frame.render_widget(p, area);
}

fn help(frame: &mut ratatui::Frame, area: Rect) {
    let text = "Keys\n\nTab focus panel · h/l day · H/L month · j/k list or scroll\n[/] previous/next entry · Enter open selected · e/i edit\nt today · g jump date · / search · f fullscreen · r refresh\nEsc close · q quit\n\nPress Esc or ? to close.";
    let popup = centered(area, 70, 55);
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
        KeyCode::Tab => app.focus = match app.focus { Focus::Calendar => Focus::Entries, Focus::Entries => Focus::Reader, Focus::Reader => Focus::Calendar },
        KeyCode::Char('?') => app.input = Input::Help,
        KeyCode::Char('f') => app.full = true,
        KeyCode::Char('t') => { app.selected = app.today; app.month = app.today.with_day(1).unwrap(); app.scroll = 0; app.select_date_in_list(); },
        KeyCode::Char('r') => app.refresh(),
        KeyCode::Char('g') => app.input = Input::Date(String::new()),
        KeyCode::Char('/') => { app.input = Input::Search(String::new()); app.apply_filter(); },
        KeyCode::Char('e') | KeyCode::Char('i') => if let Err(e) = app.edit(tui) { app.status = format!("Edit failed: {e}"); },
        KeyCode::Char('h') | KeyCode::Left => app.change_date(-1),
        KeyCode::Char('l') | KeyCode::Right => app.change_date(1),
        KeyCode::Char('H') => app.change_month(-1), KeyCode::Char('L') => app.change_month(1),
        KeyCode::Char('[') => app.jump_entry(1), KeyCode::Char(']') => app.jump_entry(-1),
        KeyCode::Char('j') | KeyCode::Down => if app.focus == Focus::Entries { app.select_list(1) } else { app.scroll = app.scroll.saturating_add(1) },
        KeyCode::Char('k') | KeyCode::Up => if app.focus == Focus::Entries { app.select_list(-1) } else { app.scroll = app.scroll.saturating_sub(1) },
        KeyCode::Enter => {
            if app.focus == Focus::Entries { app.select_list(0); }
            app.focus = Focus::Reader;
        }
        _ => {}
    }
    Ok(false)
}

fn input_key(app: &mut App, key: KeyEvent) -> bool {
    if key.code == KeyCode::Esc { app.input = Input::Normal; app.apply_filter(); return false; }
    if matches!(app.input, Input::Help) { app.input = Input::Normal; return false; }
    if key.code == KeyCode::Enter {
        match &app.input {
            Input::Search(_) => { if let Some(i) = app.list.selected() { app.selected = app.entries[app.shown[i]].date; app.month = app.selected.with_day(1).unwrap(); app.focus = Focus::Reader; app.scroll = 0; } },
            Input::Date(s) => match NaiveDate::parse_from_str(s, "%Y-%m-%d") { Ok(date) => { app.selected = date; app.month = date.with_day(1).unwrap(); app.scroll = 0; app.select_date_in_list(); }, Err(_) => app.status = "Invalid date; use YYYY-MM-DD".into() },
            _ => {}
        }
        app.input = Input::Normal; app.apply_filter(); return false;
    }
    if key.code == KeyCode::Backspace { match &mut app.input { Input::Search(s) | Input::Date(s) => { s.pop(); }, _ => {} } }
    else if let KeyCode::Char(c) = key.code { match &mut app.input { Input::Search(s) | Input::Date(s) => s.push(c), _ => {} } }
    if matches!(app.input, Input::Search(_)) { app.apply_filter(); }
    false
}

fn main() -> io::Result<()> {
    let dir = env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| Path::new(".").to_path_buf()).join("journal"));
    let mut terminal = TerminalGuard::start()?;
    let mut app = App::new(dir);
    loop {
        terminal.tui.draw(|f| draw(f, &mut app))?;
        if !event::poll(Duration::from_millis(200))? { continue; }
        if let Event::Key(key) = event::read()? {
            if key.kind != event::KeyEventKind::Press || key.modifiers.contains(KeyModifiers::CONTROL) { continue; }
            if app.full && key.code == KeyCode::Esc { app.full = false; continue; }
            let quit = if matches!(app.input, Input::Normal) { normal_key(&mut app, key, &mut terminal.tui)? } else { input_key(&mut app, key) };
            if quit { break; }
        }
    }
    Ok(())
}
