//! # Rust TUI Journal
//! Install: `cargo install rust-script --locked`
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
//! shell-words = "=1.1.0"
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
        self.list.select(self.shown.iter().position(|&i| self.entries[i].date == self.selected));
    }

    fn select_list(&mut self, delta: isize) {
        if self.shown.is_empty() { return; }
        let next = match self.list.selected() {
            Some(now) => (now as isize + delta).clamp(0, self.shown.len() as isize - 1) as usize,
            None => 0,
        };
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
        let next = if delta > 0 {
            self.entries.iter().position(|e| e.date < self.selected)
        } else {
            self.entries.iter().rposition(|e| e.date > self.selected)
        };
        let Some(next) = next else { return; };
        self.selected = self.entries[next].date;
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
        let path = self.path_for(self.selected);
        fs::create_dir_all(&self.dir)?;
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
        .constraints([Constraint::Length(10), Constraint::Min(4)]).split(columns[0]);
    let dated: HashSet<_> = app.entries.iter().map(|e| e.date).collect();
    let cal_title = format!(" Calendar  {} ", app.month.format("%B %Y"));
    frame.render_widget(
        Paragraph::new(calendar_lines(app, &dated))
            .alignment(ratatui::layout::Alignment::Center)
            .block(block(&cal_title, app.focus == Focus::Calendar))
            .style(Style::default().fg(Color::Gray)),
        left[0],
    );
    let title_width = left[1].width.saturating_sub(4) as usize;
    let items: Vec<_> = app.shown.iter().enumerate().map(|(position, &i)| {
        let e = &app.entries[i];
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
        format!(" Results  {}/{} ", app.shown.len(), app.entries.len())
    } else { format!(" Entries  {} ", app.entries.len()) };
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
    draw_reader(frame, columns[1], app, false);
    }
    let hint = match &app.input {
        Input::Search(q) => format!(" / {q}_\n Up/Down choose   Enter open   Esc cancel"),
        Input::Date(s) => format!(" Date: {s}_\n YYYY-MM-DD   Enter jump   Esc cancel"),
        _ => {
            let state = if app.status.is_empty() { "h/l day  H/L month  j/k move  t today" } else { &app.status };
            format!(" Tab focus  e edit  / search  f full  ? help  q quit\n {state}")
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
    let title = format!(" Journal  {} · {} ", app.selected, app.selected.format("%A"));
    let body = app.current_entry().map(|e| e.body.as_str()).unwrap_or("_No journal entry for this date. Press e to create one._");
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
        KeyCode::Tab => {
            app.full = false;
            app.focus = match app.focus { Focus::Calendar => Focus::Entries, Focus::Entries => Focus::Reader, Focus::Reader => Focus::Calendar };
        },
        KeyCode::Char('?') => app.input = Input::Help,
        KeyCode::Char('f') => { app.full = !app.full; app.focus = Focus::Reader; },
        KeyCode::Char('t') => { app.selected = app.today; app.month = app.today.with_day(1).unwrap(); app.scroll = 0; app.select_date_in_list(); },
        KeyCode::Char('r') => app.refresh(),
        KeyCode::Char('g') => app.input = Input::Date(String::new()),
        KeyCode::Char('/') => { app.input = Input::Search(String::new()); app.apply_filter(); },
        KeyCode::Char('e') | KeyCode::Char('i') => if let Err(e) = app.edit(tui) { app.status = format!("Edit failed: {e}"); },
        KeyCode::Char('h') | KeyCode::Left => app.change_date(-1),
        KeyCode::Char('l') | KeyCode::Right => app.change_date(1),
        KeyCode::Char('H') => app.change_month(-1), KeyCode::Char('L') => app.change_month(1),
        KeyCode::Char('[') => app.jump_entry(1), KeyCode::Char(']') => app.jump_entry(-1),
        KeyCode::Char('j') | KeyCode::Down => match app.focus {
            Focus::Calendar => app.change_date(7),
            Focus::Entries => app.select_list(1),
            Focus::Reader => app.scroll = app.scroll.saturating_add(1),
        },
        KeyCode::Char('k') | KeyCode::Up => match app.focus {
            Focus::Calendar => app.change_date(-7),
            Focus::Entries => app.select_list(-1),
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
        match &app.input {
            Input::Search(_) => { if let Some(i) = app.list.selected() { app.selected = app.entries[app.shown[i]].date; app.month = app.selected.with_day(1).unwrap(); app.focus = Focus::Reader; app.scroll = 0; } },
            Input::Date(s) => match NaiveDate::parse_from_str(s, "%Y-%m-%d") { Ok(date) => { app.selected = date; app.month = date.with_day(1).unwrap(); app.scroll = 0; app.select_date_in_list(); }, Err(_) => app.status = "Invalid date; use YYYY-MM-DD".into() },
            _ => {}
        }
        app.input = Input::Normal; app.apply_filter(); app.select_date_in_list(); return false;
    }
    if key.code == KeyCode::Backspace { match &mut app.input { Input::Search(s) | Input::Date(s) => { s.pop(); }, _ => {} } }
    else if let KeyCode::Char(c) = key.code { match &mut app.input { Input::Search(s) | Input::Date(s) => s.push(c), _ => {} } }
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
        assert!(screen(&mut app(),80,24).contains("Mo  Tu  We  Th  Fr  Sa  Su"));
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
    fn no_matches_and_small_windows_are_safe() {
        let mut a=app(); a.input=Input::Search("notfound".into()); a.apply_filter();
        input_key(&mut a,key(KeyCode::Down)); input_key(&mut a,key(KeyCode::Enter));
        assert_eq!(a.selected,date("2026-11-29"));
        assert!(screen(&mut a,20,8).contains("Window too small"));
    }
}
