use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::manifest::{self, Entry, Param, load_all, tilde};
use crate::ops::{self, Status, Value};
use crate::source::Repo;

const ORANGE: Color = Color::Rgb(255, 132, 52);
const AMBER: Color = Color::Rgb(255, 176, 64);
const TEXT: Color = Color::Rgb(236, 196, 150);
const MUTED: Color = Color::Rgb(170, 110, 65);
const DIM: Color = Color::Rgb(115, 70, 40);
const RED: Color = Color::Rgb(255, 84, 56);
const INK: Color = Color::Rgb(20, 12, 6);

fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

fn state_style(state: &str) -> Style {
    match state {
        "installed" | "ok" => fg(AMBER),
        "drift" | "partial" | "differs" | "missing" => fg(RED).add_modifier(Modifier::BOLD),
        "run-only" => fg(TEXT),
        "other-platform" => fg(DIM).add_modifier(Modifier::ITALIC),
        _ => fg(DIM),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Install,
    Uninstall,
    Run,
    Diff,
    Logs,
}

impl Act {
    fn key(self) -> (&'static str, &'static str) {
        match self {
            Act::Install => ("i", "install"),
            Act::Uninstall => ("u", "uninstall"),
            Act::Run => ("r", "run"),
            Act::Diff => ("d", "diff"),
            Act::Logs => ("l", "logs"),
        }
    }
}

fn available(entry: &Entry, st: Option<&Status>) -> Vec<Act> {
    let Some(state) = st.map(|s| s.state) else { return vec![] };
    if ops::HIDDEN.contains(&state) {
        return vec![];
    }
    let mut acts = Vec::new();
    if entry.installable() && state != "installed" {
        acts.push(Act::Install);
    }
    if entry.uninstallable() && matches!(state, "installed" | "partial" | "drift") {
        acts.push(Act::Uninstall);
    }
    if !entry.commands.is_empty() {
        acts.push(Act::Run);
    }
    if state == "drift" {
        acts.push(Act::Diff);
    }
    if !entry.units().is_empty() && matches!(state, "installed" | "partial" | "drift") {
        acts.push(Act::Logs);
    }
    acts
}

#[derive(Clone)]
enum Job {
    Install(usize),
    Uninstall(usize),
    Run(usize, usize, HashMap<String, Value>),
    Diff(usize),
    Logs(usize),
}

struct Field {
    param: Param,
    text: String,
    on: bool,
}

struct Form {
    entry: usize,
    cmd: usize,
    fields: Vec<Field>,
    focus: usize,
    error: String,
    hint: String,
}

enum Modal {
    Confirm { title: String, body: Vec<String>, job: Job },
    Pick { entry: usize, state: ListState },
    Params(Form),
}

#[derive(PartialEq)]
enum Tab {
    Details,
    Readme,
}

struct App {
    repo: Repo,
    entries: Vec<Entry>,
    statuses: HashMap<String, Status>,
    rx: Option<Receiver<(String, Status)>>,
    filter: String,
    editing: bool,
    visible: Vec<usize>,
    table: TableState,
    tab: Tab,
    scroll: u16,
    modal: Option<Modal>,
    pending: Option<Job>,
    message: Option<(String, Instant)>,
    quit: bool,
}

pub fn run(repo: Repo) -> Result<()> {
    let mut app = App { repo, entries: vec![], statuses: HashMap::new(), rx: None, filter: String::new(), editing: false,
                        visible: vec![], table: TableState::default(), tab: Tab::Details, scroll: 0, modal: None,
                        pending: None, message: None, quit: false };
    app.reload();
    let mut terminal = ratatui::init();
    let result = app.event_loop(&mut terminal);
    ratatui::restore();
    result
}

fn suspend(terminal: &mut DefaultTerminal, job: impl FnOnce()) -> Result<()> {
    disable_raw_mode()?;
    execute!(io::stdout(), LeaveAlternateScreen, Show)?;
    job();
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, Clear(ClearType::All))?;
    terminal.swap_buffers();
    terminal.swap_buffers();
    Ok(())
}

fn ansi(codes: &str, text: &str) -> String {
    format!("\x1b[{codes}m{text}\x1b[0m")
}

fn wait_enter() {
    print!("\n{} ", ansi("1;38;2;20;12;6;48;2;255;132;52", " Press Enter to return to sloppy "));
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
}

fn colored_diff(text: &str) -> String {
    text.lines().map(|line| {
        let code = if line.starts_with("+++") || line.starts_with("---") {
            None
        } else {
            match line.chars().next() {
                Some('+') => Some("255;176;64"),
                Some('-') => Some("255;84;56"),
                Some('@') => Some("170;110;65"),
                _ => None,
            }
        };
        match code {
            Some(c) => format!("\x1b[38;2;{c}m{line}\x1b[0m\n"),
            None => format!("{line}\n"),
        }
    }).collect()
}

fn plan(entry: &Entry, removing: bool) -> Vec<String> {
    if let Some(cmd) = &entry.install_cmd {
        let cmd = if removing { entry.uninstall_cmd.clone().unwrap_or_default() } else { cmd.clone() };
        return vec![format!("Runs: {cmd}")];
    }
    let mut lines: Vec<String> = entry.files.iter()
        .map(|f| format!("{} {}", if removing { "Removes" } else { "Installs" }, tilde(&f.dest)))
        .collect();
    for (unit, user) in entry.units() {
        lines.push(format!("{} {unit}{}", if removing { "Disables" } else { "Enables" }, if user { "" } else { " (system)" }));
    }
    let hooks = if removing { [entry.pre_uninstall.clone(), entry.post_uninstall.clone()].concat() } else { entry.post_install.clone() };
    lines.extend(hooks.iter().map(|h| format!("Runs: {h}")));
    if entry.files.iter().any(|f| f.system()) || !entry.enable_system.is_empty() {
        lines.push("Asks for sudo.".into());
    }
    lines
}

impl App {
    fn reload(&mut self) {
        match load_all(&self.repo.root) {
            Ok((entries, errors)) => {
                self.entries = entries;
                if let Some(e) = errors.first() {
                    self.notify(e.clone());
                }
            }
            Err(e) => self.notify(e.to_string()),
        }
        self.statuses.clear();
        let (tx, rx) = mpsc::channel();
        let entries = self.entries.clone();
        thread::spawn(move || {
            for entry in entries {
                if tx.send((entry.name.clone(), ops::status(&entry))).is_err() {
                    return;
                }
            }
        });
        self.rx = Some(rx);
        self.refilter();
    }

    fn notify(&mut self, text: String) {
        self.message = Some((text, Instant::now()));
    }

    fn drain(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.rx {
            while let Ok((name, st)) = rx.try_recv() {
                self.statuses.insert(name, st);
                changed = true;
            }
        }
        changed
    }

    fn matches(&self, entry: &Entry) -> bool {
        let filter = self.filter.to_lowercase();
        let state = self.statuses.get(&entry.name).map(|s| s.state);
        let show_all = filter.split_whitespace().any(|t| t == "all" || t.starts_with("state:"));
        let hidden = match state {
            Some(s) => ops::HIDDEN.contains(&s),
            None => ops::probably_hidden(entry),
        };
        if hidden && !show_all {
            return false;
        }
        filter.split_whitespace().all(|token| {
            match token.split_once(':') {
                _ if token == "all" => true,
                Some(("kind", v)) if !v.is_empty() => entry.kind == v,
                Some(("tag", v)) if !v.is_empty() => entry.tags.iter().any(|t| t == v),
                Some(("state", v)) if !v.is_empty() => state == Some(v),
                Some(("platform", v)) if !v.is_empty() => entry.platforms.iter().any(|p| p == v),
                _ => format!("{} {} {}", entry.name, entry.summary, entry.tags.join(" ")).to_lowercase().contains(token),
            }
        })
    }

    fn refilter(&mut self) {
        let keep = self.selected().map(|i| self.entries[i].name.clone());
        self.visible = (0..self.entries.len()).filter(|i| self.matches(&self.entries[*i])).collect();
        let pos = keep.and_then(|name| self.visible.iter().position(|i| self.entries[*i].name == name));
        self.table.select(if self.visible.is_empty() { None } else { Some(pos.unwrap_or(0)) });
    }

    fn selected(&self) -> Option<usize> {
        self.table.selected().and_then(|row| self.visible.get(row).copied())
    }

    fn move_by(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let current = self.table.selected().unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, self.visible.len() as isize - 1) as usize;
        if Some(next) != self.table.selected() {
            self.table.select(Some(next));
            self.scroll = 0;
        }
    }

    fn event_loop(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            if self.drain() {
                self.refilter();
            }
            terminal.draw(|f| self.draw(f))?;
            if event::poll(Duration::from_millis(100))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        self.key(key);
                    }
                }
            }
            if let Some(job) = self.pending.take() {
                suspend(terminal, || self.execute(job))?;
            }
        }
        Ok(())
    }

    fn execute(&mut self, job: Job) {
        let index = match &job {
            Job::Install(i) | Job::Uninstall(i) | Job::Run(i, _, _) | Job::Diff(i) | Job::Logs(i) => *i,
        };
        let entry = self.entries[index].clone();
        match job {
            Job::Diff(_) => {
                let text = colored_diff(&ops::diff(&entry));
                let pager = std::env::var("PAGER").ok().or_else(|| cfg!(unix).then(|| "less -R".to_string()));
                let Some(pager) = pager else {
                    print!("{text}");
                    wait_enter();
                    return;
                };
                if let Ok(mut child) = crate::sys::shell(&pager).stdin(Stdio::piped()).spawn() {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(text.as_bytes());
                    }
                    let _ = child.wait();
                }
                return;
            }
            Job::Logs(_) => {
                if let Ok(argv) = ops::logs_argv(&entry, false) {
                    let _ = Command::new(&argv[0]).args(&argv[1..]).status();
                }
                return;
            }
            _ => {}
        }
        let (title, result) = match job {
            Job::Install(_) => ("install".to_string(), {
                println!("\n{}\n", ansi("1;38;2;255;132;52", &format!("== {}: install", entry.name)));
                ops::install(&entry, &self.repo, false, true).map(|_| 0)
            }),
            Job::Uninstall(_) => ("uninstall".to_string(), {
                println!("\n{}\n", ansi("1;38;2;255;132;52", &format!("== {}: uninstall", entry.name)));
                ops::uninstall(&entry, false, true).map(|_| 0)
            }),
            Job::Run(_, c, values) => {
                let cmd = entry.commands[c].clone();
                println!("\n{}\n", ansi("1;38;2;255;132;52", &format!("== {}: {}", entry.name, cmd.name)));
                (cmd.name.clone(), ops::run_command(&entry, &cmd, &values))
            }
            _ => unreachable!(),
        };
        match result {
            Ok(0) => {}
            Ok(code) => println!("\n{}", ansi("1;38;2;255;84;56", &format!("exit code {code}"))),
            Err(e) => println!("\n{}", ansi("1;38;2;255;84;56", &format!("sloppy: {e:#}"))),
        }
        wait_enter();
        if let Ok(fresh) = manifest::load_entry(&entry.dir) {
            let st = ops::status(&fresh);
            self.statuses.insert(fresh.name.clone(), st);
            self.entries[index] = fresh;
        }
        self.notify(format!("{}: {title} finished", entry.name));
    }

    fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if let Some(modal) = self.modal.take() {
            self.modal = self.modal_key(modal, key);
            return;
        }
        if self.editing {
            match key.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Down | KeyCode::Tab => self.editing = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char('h') if ctrl => {
                    self.filter.pop();
                }
                KeyCode::Char('u') if ctrl => self.filter.clear(),
                KeyCode::Char(c) if !ctrl => self.filter.push(c),
                _ => {}
            }
            self.refilter();
            return;
        }
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('r') if ctrl => self.reload(),
            KeyCode::Down if shift => self.scroll = self.scroll.saturating_add(3),
            KeyCode::Up if shift => self.scroll = self.scroll.saturating_sub(3),
            KeyCode::Down => self.move_by(1),
            KeyCode::Up => self.move_by(-1),
            KeyCode::PageDown => self.move_by(10),
            KeyCode::PageUp => self.move_by(-10),
            KeyCode::Home => self.move_by(-10_000),
            KeyCode::End => self.move_by(10_000),
            KeyCode::Char('/') => self.editing = true,
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.refilter();
            }
            KeyCode::Tab => {
                self.tab = if self.tab == Tab::Details { Tab::Readme } else { Tab::Details };
                self.scroll = 0;
            }
            KeyCode::Char('i') => self.act(Act::Install),
            KeyCode::Char('u') => self.act(Act::Uninstall),
            KeyCode::Char('r') | KeyCode::Enter => self.act(Act::Run),
            KeyCode::Char('d') => self.act(Act::Diff),
            KeyCode::Char('l') => self.act(Act::Logs),
            _ => {}
        }
    }

    fn current_actions(&self) -> Vec<Act> {
        self.selected().map(|i| available(&self.entries[i], self.statuses.get(&self.entries[i].name))).unwrap_or_default()
    }

    fn act(&mut self, act: Act) {
        if !self.current_actions().contains(&act) {
            return;
        }
        match act {
            Act::Install => self.ask_install(false),
            Act::Uninstall => self.ask_install(true),
            Act::Run => self.ask_run(),
            Act::Diff => self.ask_diff(),
            Act::Logs => self.ask_logs(),
        }
    }

    fn ask_install(&mut self, removing: bool) {
        let Some(i) = self.selected() else { return };
        let entry = &self.entries[i];
        let verb = if removing { "UNINSTALL" } else { "INSTALL" };
        self.modal = Some(Modal::Confirm {
            title: format!("{verb} {}", entry.name),
            body: plan(entry, removing),
            job: if removing { Job::Uninstall(i) } else { Job::Install(i) },
        });
    }

    fn ask_run(&mut self) {
        let Some(i) = self.selected() else { return };
        let entry = &self.entries[i];
        match entry.commands.len() {
            0 => self.notify(format!("{} has no commands", entry.name)),
            1 => self.modal = Some(Modal::Params(self.form(i, 0))),
            _ => {
                let mut state = ListState::default();
                state.select(Some(0));
                self.modal = Some(Modal::Pick { entry: i, state });
            }
        }
    }

    fn ask_diff(&mut self) {
        let Some(i) = self.selected() else { return };
        if ops::diff(&self.entries[i]).is_empty() {
            self.notify("Installed files match the repo".into());
        } else {
            self.pending = Some(Job::Diff(i));
        }
    }

    fn ask_logs(&mut self) {
        let Some(i) = self.selected() else { return };
        match ops::logs_argv(&self.entries[i], false) {
            Ok(_) => self.pending = Some(Job::Logs(i)),
            Err(e) => self.notify(e.to_string()),
        }
    }

    fn form(&self, entry: usize, cmd: usize) -> Form {
        let fields = self.entries[entry].commands[cmd].params.iter().map(|p| Field {
            param: p.clone(),
            text: p.default.clone().unwrap_or_default(),
            on: false,
        }).collect();
        Form { entry, cmd, fields, focus: 0, error: String::new(), hint: String::new() }
    }

    fn modal_key(&mut self, modal: Modal, key: KeyEvent) -> Option<Modal> {
        match modal {
            Modal::Confirm { title, body, job } => match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    self.pending = Some(job);
                    None
                }
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => None,
                _ => Some(Modal::Confirm { title, body, job }),
            },
            Modal::Pick { entry, mut state } => {
                let count = self.entries[entry].commands.len();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => return None,
                    KeyCode::Down => state.select(Some((state.selected().unwrap_or(0) + 1).min(count - 1))),
                    KeyCode::Up => state.select(Some(state.selected().unwrap_or(0).saturating_sub(1))),
                    KeyCode::Enter => return Some(Modal::Params(self.form(entry, state.selected().unwrap_or(0)))),
                    _ => {}
                }
                Some(Modal::Pick { entry, state })
            }
            Modal::Params(mut form) => {
                let count = form.fields.len();
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                form.hint.clear();
                match key.code {
                    KeyCode::Esc => return None,
                    KeyCode::Tab if count > 0 && form.fields[form.focus].param.flag.is_none() => {
                        let field = &mut form.fields[form.focus];
                        match complete(&field.text, field.param.multiple) {
                            Some((text, names)) => {
                                field.text = text;
                                form.hint = names_hint(&names);
                            }
                            None => form.hint = "no match".into(),
                        }
                    }
                    KeyCode::Tab | KeyCode::Down if count > 0 => form.focus = (form.focus + 1) % count,
                    KeyCode::BackTab | KeyCode::Up if count > 0 => form.focus = (form.focus + count - 1) % count,
                    KeyCode::Enter => match collect(&form) {
                        Ok(values) => {
                            self.pending = Some(Job::Run(form.entry, form.cmd, values));
                            return None;
                        }
                        Err(e) => form.error = e,
                    },
                    KeyCode::Backspace if count > 0 => {
                        form.fields[form.focus].text.pop();
                    }
                    KeyCode::Char('h') if ctrl && count > 0 => {
                        form.fields[form.focus].text.pop();
                    }
                    KeyCode::Char('u') if ctrl && count > 0 => {
                        form.fields[form.focus].text.clear();
                    }
                    KeyCode::Char(c) if !ctrl && count > 0 => {
                        let field = &mut form.fields[form.focus];
                        if field.param.flag.is_some() {
                            if c == ' ' {
                                field.on = !field.on;
                            }
                        } else {
                            field.text.push(c);
                        }
                    }
                    _ => {}
                }
                Some(Modal::Params(form))
            }
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [top, filter, main, footer] = Layout::vertical([
            Constraint::Length(1), Constraint::Length(3), Constraint::Fill(1), Constraint::Length(1),
        ]).areas(frame.area());
        self.draw_top(frame, top);
        self.draw_filter(frame, filter);
        let [list, side] = if main.width >= 110 {
            Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(main)
        } else {
            Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(main)
        };
        self.draw_table(frame, list);
        self.draw_side(frame, side);
        self.draw_footer(frame, footer);
        if let Some(modal) = self.modal.take() {
            self.draw_modal(frame, &modal);
            self.modal = Some(modal);
        }
    }

    fn draw_top(&self, frame: &mut Frame, area: Rect) {
        let left = Line::from(vec![
            Span::styled(" SLOPPY ", Style::new().fg(INK).bg(ORANGE).add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {}", self.repo.describe()), fg(MUTED)),
        ]);
        frame.render_widget(Paragraph::new(left), area);
        if self.statuses.len() < self.entries.len() {
            let checking = Span::styled(format!("checking {}/{} ", self.statuses.len(), self.entries.len()), fg(DIM));
            frame.render_widget(Paragraph::new(checking).alignment(Alignment::Right), area);
        }
    }

    fn draw_filter(&self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_style(fg(if self.editing { ORANGE } else { DIM }))
            .title(Span::styled(" FILTER ", fg(if self.editing { ORANGE } else { MUTED })));
        let line = if self.filter.is_empty() && !self.editing {
            Line::from(Span::styled("/ text, kind:, tag:, state:, platform:, all", fg(DIM)))
        } else {
            let mut spans = vec![Span::styled(self.filter.clone(), fg(TEXT))];
            if self.editing {
                spans.push(Span::styled("█", fg(ORANGE)));
            }
            Line::from(spans)
        };
        frame.render_widget(Paragraph::new(line).block(block), area);
    }

    fn draw_table(&mut self, frame: &mut Frame, area: Rect) {
        let state_of = |e: &Entry| self.statuses.get(&e.name).map(|s| s.state).unwrap_or("...");
        let name_w = self.entries.iter().map(|e| e.name.len()).max().unwrap_or(10) as u16;
        let state_w = self.visible.iter().map(|i| state_of(&self.entries[*i]).len()).max().unwrap_or(5).max(5) as u16;
        let fixed = name_w + 7 + state_w + 2 * 2 + 2;
        let tags = area.width >= fixed + 2 + 14;
        let rows: Vec<Row> = self.visible.iter().map(|i| {
            let e = &self.entries[*i];
            let state = state_of(e);
            let mut cells = vec![
                Cell::from(Span::styled(e.name.clone(), fg(TEXT))),
                Cell::from(Span::styled(e.kind.clone(), fg(MUTED))),
                Cell::from(Span::styled(state, state_style(state))),
            ];
            if tags {
                cells.push(Cell::from(Span::styled(e.tags.join(", "), fg(DIM))));
            }
            Row::new(cells)
        }).collect();
        let mut header = vec!["NAME", "KIND", "STATE"];
        let mut widths = vec![Constraint::Length(name_w), Constraint::Length(7), Constraint::Length(state_w)];
        if tags {
            header.push("TAGS");
            widths.push(Constraint::Fill(1));
        }
        let header = Row::new(header).style(fg(MUTED).add_modifier(Modifier::BOLD));
        let title = format!(" ENTRIES {}/{} ", self.visible.len(), self.entries.len());
        let table = Table::new(rows, widths)
            .header(header)
            .column_spacing(2)
            .row_highlight_style(Style::new().fg(INK).bg(ORANGE).add_modifier(Modifier::BOLD))
            .block(Block::bordered().border_style(fg(DIM)).title(Span::styled(title, fg(MUTED))));
        frame.render_stateful_widget(table, area, &mut self.table);
    }

    fn draw_side(&mut self, frame: &mut Frame, area: Rect) {
        let tab = |name: &str, active: bool| Span::styled(
            format!(" {name} "),
            if active { Style::new().fg(INK).bg(ORANGE).add_modifier(Modifier::BOLD) } else { fg(MUTED) },
        );
        let title = Line::from(vec![tab("DETAILS", self.tab == Tab::Details), Span::raw(" "), tab("README", self.tab == Tab::Readme)]);
        let block = Block::bordered().border_style(fg(DIM)).title(title);
        let inner = block.inner(area);
        let lines = match self.selected() {
            None => vec![Line::from(Span::styled("No entry matches the filter", fg(DIM)))],
            Some(i) => {
                let entry = &self.entries[i];
                match self.tab {
                    Tab::Details => details(entry, self.statuses.get(&entry.name)),
                    Tab::Readme => readme(entry, inner.width as usize),
                }
            }
        };
        let max = (lines.len() as u16).saturating_sub(inner.height / 2);
        self.scroll = self.scroll.min(max);
        frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }).scroll((self.scroll, 0)), area);
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        if let Some((text, at)) = &self.message {
            if at.elapsed() < Duration::from_secs(5) {
                frame.render_widget(Paragraph::new(Span::styled(format!(" {text}"), fg(AMBER))), area);
                return;
            }
        }
        let tab_label = if self.tab == Tab::Details { "readme" } else { "details" };
        let keys: Vec<(&str, &str)> = self.current_actions().into_iter().map(Act::key)
            .chain([("/", "filter"), ("tab", tab_label), ("q", "quit"), ("shift+↑↓", "scroll"), ("^r", "reload")])
            .collect();
        let mut spans = vec![Span::raw(" ")];
        let mut used = 1;
        for (k, label) in keys {
            let len = k.chars().count() + label.len() + 3;
            if used + len > area.width as usize {
                break;
            }
            used += len;
            spans.push(Span::styled(k, fg(ORANGE).add_modifier(Modifier::BOLD)));
            spans.push(Span::styled(format!(" {label}  "), fg(MUTED)));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn draw_modal(&self, frame: &mut Frame, modal: &Modal) {
        let (title, lines, list): (String, Vec<Line>, Option<(Vec<ListItem>, ListState)>) = match modal {
            Modal::Confirm { title, body, .. } => {
                let mut lines: Vec<Line> = body.iter().map(|l| Line::from(Span::styled(l.clone(), fg(TEXT)))).collect();
                lines.push(Line::raw(""));
                lines.push(hints(&[("y", "yes"), ("n", "no")]));
                (title.clone(), lines, None)
            }
            Modal::Pick { entry, state } => {
                let e = &self.entries[*entry];
                let items = e.commands.iter().map(|c| ListItem::new(Line::from(vec![
                    Span::styled(format!("{:<18}", c.name), fg(AMBER)),
                    Span::styled(c.summary.clone(), fg(TEXT)),
                ]))).collect();
                (format!("RUN {}", e.name), vec![], Some((items, state.clone())))
            }
            Modal::Params(form) => {
                let e = &self.entries[form.entry];
                let cmd = &e.commands[form.cmd];
                let mut lines = vec![
                    Line::from(Span::styled(cmd.summary.clone(), fg(TEXT))),
                    Line::from(Span::styled(format!("$ {}", cmd.run), fg(DIM))),
                    Line::raw(""),
                ];
                for (n, field) in form.fields.iter().enumerate() {
                    let focused = n == form.focus;
                    let p = &field.param;
                    let marker = Span::styled(if focused { "› " } else { "  " }, fg(ORANGE));
                    let name_style = if focused { fg(AMBER).add_modifier(Modifier::BOLD) } else { fg(TEXT) };
                    if p.flag.is_some() {
                        lines.push(Line::from(vec![
                            marker,
                            Span::styled(if field.on { "[x] " } else { "[ ] " }, fg(ORANGE)),
                            Span::styled(p.name.clone(), name_style),
                            Span::styled(format!("  {}", p.help), fg(MUTED)),
                        ]));
                        continue;
                    }
                    let mut tags = Vec::new();
                    if p.required {
                        tags.push("required");
                    }
                    if p.multiple {
                        tags.push("space-separated, quote values with spaces");
                    }
                    let suffix = if tags.is_empty() { String::new() } else { format!(" ({})", tags.join(", ")) };
                    lines.push(Line::from(vec![
                        marker,
                        Span::styled(p.name.clone(), name_style),
                        Span::styled(suffix, fg(DIM)),
                        Span::styled(format!("  {}", p.help), fg(MUTED)),
                    ]));
                    let mut value = vec![Span::styled("    > ", fg(DIM)), Span::styled(field.text.clone(), fg(TEXT))];
                    if focused {
                        value.push(Span::styled("█", fg(ORANGE)));
                    }
                    lines.push(Line::from(value));
                    if focused && !form.hint.is_empty() {
                        lines.push(Line::from(Span::styled(format!("      {}", form.hint), fg(MUTED))));
                    }
                }
                if form.fields.is_empty() {
                    lines.push(Line::from(Span::styled("No parameters.", fg(MUTED))));
                }
                if !form.error.is_empty() {
                    lines.push(Line::raw(""));
                    lines.push(Line::from(Span::styled(form.error.clone(), fg(RED))));
                }
                lines.push(Line::raw(""));
                lines.push(hints(&[("enter", "run"), ("tab", "complete path"), ("↑↓", "field"), ("space", "toggle"), ("esc", "cancel")]));
                (format!("RUN {} {}", e.name, cmd.name), lines, None)
            }
        };
        let area = frame.area();
        let widest = match &list {
            Some((items, _)) => items.iter().map(|i| i.width()).max().unwrap_or(0),
            None => lines.iter().map(|l| l.width()).max().unwrap_or(0),
        }.max(title.len() + 4);
        let width = (widest as u16 + 6).clamp(60, 110).min(area.width.saturating_sub(4));
        let inner_width = width.saturating_sub(4).max(1) as usize;
        let content: usize = match &list {
            Some((items, _)) => items.len(),
            None => lines.iter().map(|l| l.width().max(1).div_ceil(inner_width)).sum(),
        };
        let height = (content as u16 + 2).min(area.height.saturating_sub(2));
        let rect = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
        let block = Block::bordered().border_style(fg(ORANGE))
            .title(Span::styled(format!(" {title} "), fg(ORANGE).add_modifier(Modifier::BOLD)))
            .padding(ratatui::widgets::Padding::horizontal(1));
        frame.render_widget(ratatui::widgets::Clear, rect);
        match list {
            Some((items, mut state)) => {
                let list = List::new(items).block(block)
                    .highlight_style(Style::new().bg(ORANGE).fg(INK).add_modifier(Modifier::BOLD));
                frame.render_stateful_widget(list, rect, &mut state);
            }
            None => frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), rect),
        }
    }
}

fn token_start(text: &str) -> usize {
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) if c == '\\' && quote != Some('\'') => escaped = true,
            Some(_) => {}
            None if c == '\\' => escaped = true,
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c.is_whitespace() => start = i + c.len_utf8(),
            None => {}
        }
    }
    start
}

fn unquote(token: &str) -> String {
    ["", "'", "\""].iter()
        .find_map(|close| shlex::split(&format!("{token}{close}")).filter(|words| words.len() <= 1))
        .and_then(|words| words.into_iter().next())
        .unwrap_or_else(|| token.to_string())
}

fn complete(text: &str, multiple: bool) -> Option<(String, Vec<String>)> {
    let start = if multiple { token_start(text) } else { 0 };
    let word = if multiple { unquote(&text[start..]) } else { text.to_string() };
    let (dir, prefix) = match word.rfind('/') {
        Some(i) => (&word[..=i], &word[i + 1..]),
        None => ("", word.as_str()),
    };
    let mut names: Vec<(String, bool)> = if prefix == "." || prefix == ".." {
        vec![(prefix.to_string(), true)]
    } else {
        let lookup = if dir.is_empty() { std::path::PathBuf::from(".") } else { manifest::expand(dir) };
        std::fs::read_dir(lookup).ok()?.filter_map(|e| e.ok()).filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if !name.starts_with(prefix) || (name.starts_with('.') && !prefix.starts_with('.')) {
                return None;
            }
            Some((name, e.path().is_dir()))
        }).collect()
    };
    if names.is_empty() {
        return None;
    }
    names.sort();
    let first: Vec<char> = names[0].0.chars().collect();
    let common = names.iter().skip(1).fold(first.len(), |n, (name, _)| {
        name.chars().zip(&first).take(n).take_while(|(a, b)| a == *b).count()
    });
    let mut done = format!("{dir}{}", first[..common].iter().collect::<String>());
    if names.len() == 1 && names[0].1 {
        done.push('/');
    }
    let text = if multiple {
        let quoted = if done.contains(|c: char| c.is_whitespace() || "'\"\\$`".contains(c)) {
            shlex::try_quote(&done).map(|q| q.into_owned()).unwrap_or(done)
        } else {
            done
        };
        format!("{}{quoted}", &text[..start])
    } else {
        done
    };
    let shown = if names.len() > 1 {
        names.into_iter().map(|(name, is_dir)| if is_dir { format!("{name}/") } else { name }).collect()
    } else {
        vec![]
    };
    Some((text, shown))
}

fn names_hint(names: &[String]) -> String {
    let mut out = String::new();
    for (n, name) in names.iter().enumerate() {
        if out.len() + name.len() > 240 {
            return format!("{out}  +{} more", names.len() - n);
        }
        if !out.is_empty() {
            out.push_str("  ");
        }
        out.push_str(name);
    }
    out
}

fn collect(form: &Form) -> Result<HashMap<String, Value>, String> {
    let mut values = HashMap::new();
    for field in &form.fields {
        let p = &field.param;
        let value = if p.flag.is_some() {
            Value::Flag(field.on)
        } else if p.multiple {
            Value::Many(shlex::split(field.text.trim()).ok_or_else(|| format!("{}: unbalanced quotes", p.name))?)
        } else {
            Value::One(field.text.trim().to_string())
        };
        values.insert(p.name.clone(), value);
    }
    let missing: Vec<&str> = form.fields.iter().filter(|f| f.param.required && match values.get(&f.param.name) {
        Some(Value::One(s)) => s.is_empty(),
        Some(Value::Many(v)) => v.is_empty(),
        _ => false,
    }).map(|f| f.param.name.as_str()).collect();
    if !missing.is_empty() {
        return Err(format!("Required: {}", missing.join(", ")));
    }
    Ok(values)
}

fn hints(keys: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (k, label) in keys {
        spans.push(Span::styled(k.to_string(), fg(ORANGE).add_modifier(Modifier::BOLD)));
        spans.push(Span::styled(format!(" {label}   "), fg(MUTED)));
    }
    Line::from(spans)
}

fn section(title: &str) -> Vec<Line<'static>> {
    vec![Line::raw(""), Line::from(Span::styled(title.to_string(), fg(ORANGE).add_modifier(Modifier::BOLD)))]
}

fn field(label: &str, value: Vec<Span<'static>>) -> Line<'static> {
    let mut spans = vec![Span::styled(format!("{label:<10}"), fg(MUTED))];
    spans.extend(value);
    Line::from(spans)
}

fn details(entry: &Entry, st: Option<&Status>) -> Vec<Line<'static>> {
    let state = st.map(|s| s.state).unwrap_or("...");
    let mut lines = vec![
        Line::from(Span::styled(entry.name.clone(), fg(AMBER).add_modifier(Modifier::BOLD))),
        Line::from(Span::styled(entry.summary.clone(), fg(TEXT))),
        Line::raw(""),
        field("kind", vec![Span::styled(entry.kind.clone(), fg(TEXT))]),
        field("platform", vec![Span::styled(entry.platforms.join(", "), fg(TEXT))]),
        field("state", vec![Span::styled(state, state_style(state))]),
    ];
    if !entry.tags.is_empty() {
        lines.push(field("tags", vec![Span::styled(entry.tags.join(", "), fg(TEXT))]));
    }
    if !entry.requires.is_empty() {
        let missing = st.map(|s| s.missing.clone()).unwrap_or_default();
        let mut spans = Vec::new();
        for (n, c) in entry.requires.iter().enumerate() {
            if n > 0 {
                spans.push(Span::styled(", ", fg(DIM)));
            }
            if missing.contains(c) {
                spans.push(Span::styled(format!("{c} (missing)"), fg(RED)));
            } else {
                spans.push(Span::styled(c.clone(), fg(TEXT)));
            }
        }
        lines.push(field("requires", spans));
    }
    if !entry.secrets.is_empty() {
        lines.push(field("secrets", vec![Span::styled(entry.secrets.join(", "), fg(TEXT))]));
    }
    if !entry.files.is_empty() {
        lines.extend(section("FILES"));
        for (n, spec) in entry.files.iter().enumerate() {
            let fs = st.and_then(|s| s.files.get(n)).map(|f| f.as_str()).unwrap_or("");
            lines.push(Line::from(vec![
                Span::styled(format!("{fs:<8}"), state_style(fs)),
                Span::styled(spec.rel.clone(), fg(TEXT)),
            ]));
            lines.push(Line::from(vec![
                Span::styled(if spec.link { "      ⇢ " } else { "      → " }, fg(DIM)),
                Span::styled(tilde(&spec.dest), fg(MUTED)),
            ]));
        }
    }
    let units = entry.units();
    if !units.is_empty() {
        lines.extend(section("UNITS"));
        for (unit, user) in units {
            let us = st.and_then(|s| s.units.iter().find(|(u, _, _)| *u == unit)).map(|(_, _, s)| s.clone()).unwrap_or_default();
            let style = if ops::unit_enabled(&us) { fg(AMBER) } else { fg(RED) };
            lines.push(Line::from(vec![
                Span::styled(format!("{us:<8}"), style),
                Span::styled(unit, fg(TEXT)),
                Span::styled(if user { "" } else { " (system)" }, fg(DIM)),
            ]));
        }
    }
    if let Some(cmd) = &entry.install_cmd {
        lines.extend(section("SCRIPTS"));
        lines.push(field("install", vec![Span::styled(cmd.clone(), fg(TEXT))]));
        if let Some(u) = &entry.uninstall_cmd {
            lines.push(field("uninstall", vec![Span::styled(u.clone(), fg(TEXT))]));
        }
    }
    if !entry.commands.is_empty() {
        lines.extend(section("COMMANDS"));
        for cmd in &entry.commands {
            let params: Vec<String> = cmd.params.iter()
                .map(|p| format!("{}{}", p.name, if p.required || p.flag.is_some() { "" } else { "?" }))
                .collect();
            lines.push(Line::from(vec![
                Span::styled(cmd.name.clone(), fg(AMBER)),
                Span::styled(if params.is_empty() { String::new() } else { format!(" ({})", params.join(", ")) }, fg(DIM)),
            ]));
            lines.push(Line::from(Span::styled(format!("  {}", cmd.summary), fg(TEXT))));
        }
    }
    if !entry.note.is_empty() {
        lines.extend(section("NOTE"));
        lines.push(Line::from(Span::styled(entry.note.clone(), fg(MUTED))));
    }
    if state == "manual" {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled("No scripted steps: see the README tab.", fg(MUTED))));
    }
    lines
}

fn readme(entry: &Entry, width: usize) -> Vec<Line<'static>> {
    let Ok(text) = std::fs::read_to_string(entry.dir.join("README.md")) else {
        return vec![Line::from(Span::styled("No README.md", fg(DIM)))];
    };
    markdown(&text, width)
}

fn wrap(spans: Vec<Span<'static>>, width: usize, hang: usize) -> Vec<Vec<Span<'static>>> {
    let width = width.max(hang + 8);
    let mut words: Vec<(bool, Vec<Span<'static>>)> = Vec::new();
    for span in spans {
        let mut rest = span.content.as_ref();
        while !rest.is_empty() {
            let space = rest.starts_with(char::is_whitespace);
            let end = rest.find(|c: char| c.is_whitespace() != space).unwrap_or(rest.len());
            let piece = Span::styled(rest[..end].to_string(), span.style);
            rest = &rest[end..];
            match words.last_mut() {
                Some((was_space, pieces)) if *was_space == space => pieces.push(piece),
                _ => words.push((space, vec![piece])),
            }
        }
    }
    let mut lines = vec![vec![]];
    let mut used = 0;
    let mut fresh = false;
    for (space, pieces) in words {
        let size: usize = pieces.iter().map(Span::width).sum();
        if space {
            if !fresh && used + size <= width {
                lines.last_mut().unwrap().extend(pieces);
                used += size;
            } else if !fresh {
                lines.push(vec![Span::raw(" ".repeat(hang))]);
                used = hang;
                fresh = true;
            }
            continue;
        }
        if used + size > width && used > hang {
            lines.push(vec![Span::raw(" ".repeat(hang))]);
            used = hang;
        }
        fresh = false;
        for piece in pieces {
            let mut text = piece.content.as_ref();
            while used + Span::raw(text).width() > width {
                let fit = text.char_indices().map(|(i, _)| i)
                    .take_while(|&i| used + Span::raw(&text[..i]).width() <= width).last().unwrap_or(0);
                let fit = if fit == 0 { text.chars().next().map_or(text.len(), char::len_utf8) } else { fit };
                lines.last_mut().unwrap().push(Span::styled(text[..fit].to_string(), piece.style));
                lines.push(vec![Span::raw(" ".repeat(hang))]);
                used = hang;
                text = &text[fit..];
            }
            used += Span::raw(text).width();
            lines.last_mut().unwrap().push(Span::styled(text.to_string(), piece.style));
        }
    }
    lines
}

struct Markdown {
    lines: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    styles: Vec<Style>,
    lists: Vec<Option<u64>>,
    quote: usize,
    code: bool,
    table: Option<Vec<Vec<Vec<Span<'static>>>>>,
    cell: Vec<Span<'static>>,
    width: usize,
    hang: usize,
}

impl Markdown {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or(fg(TEXT))
    }

    fn push_style(&mut self, extra: Style) {
        self.styles.push(self.style().patch(extra));
    }

    fn text(&mut self, text: &str, style: Style) {
        let span = Span::styled(text.to_string(), style);
        if self.table.is_some() {
            self.cell.push(span);
        } else {
            self.spans.push(span);
        }
    }

    fn emit(&mut self, mut spans: Vec<Span<'static>>) {
        if self.quote > 0 {
            spans.insert(0, Span::styled("│ ".repeat(self.quote), fg(DIM)));
        }
        self.lines.push(Line::from(spans));
    }

    fn flush(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        for line in wrap(spans, self.width.saturating_sub(self.quote * 2), self.hang) {
            self.emit(line);
        }
    }

    fn blank(&mut self) {
        self.flush();
        if self.lines.last().is_some_and(|l| l.width() > 0) {
            self.lines.push(Line::raw(""));
        }
    }

    fn table(&mut self, rows: Vec<Vec<Vec<Span<'static>>>>) {
        let width = |cell: &Vec<Span>| cell.iter().map(|s| s.width()).sum::<usize>();
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let natural: Vec<usize> = (0..cols)
            .map(|c| rows.iter().filter_map(|r| r.get(c)).map(width).max().unwrap_or(0).max(1))
            .collect();
        let mut budget = self.width.saturating_sub(self.quote * 2 + 3 * (cols - 1)).max(cols * 6);
        let mut order: Vec<usize> = (0..cols).collect();
        order.sort_by_key(|&c| natural[c]);
        let mut widths = vec![0; cols];
        for (left, &c) in order.iter().enumerate().map(|(n, c)| (cols - n, c)) {
            widths[c] = natural[c].min(budget / left).max(6.min(natural[c]));
            budget = budget.saturating_sub(widths[c]);
        }
        for (n, row) in rows.into_iter().enumerate() {
            let cells: Vec<Vec<Vec<Span<'static>>>> = (0..cols).map(|c| {
                let cell = row.get(c).cloned().unwrap_or_default();
                let cell = if n == 0 {
                    cell.into_iter().map(|s| s.patch_style(fg(AMBER).add_modifier(Modifier::BOLD))).collect()
                } else {
                    cell
                };
                wrap(cell, widths[c], 0)
            }).collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or(1);
            for i in 0..height {
                let mut spans = Vec::new();
                for (c, cell) in cells.iter().enumerate() {
                    if c > 0 {
                        spans.push(Span::styled(" │ ", fg(DIM)));
                    }
                    let part = cell.get(i).cloned().unwrap_or_default();
                    let used = width(&part);
                    spans.extend(part);
                    if c + 1 < cols {
                        spans.push(Span::raw(" ".repeat(widths[c].saturating_sub(used))));
                    }
                }
                self.emit(spans);
            }
            if n == 0 {
                let rule = widths.iter().map(|w| "─".repeat(*w)).collect::<Vec<_>>().join("─┼─");
                self.emit(vec![Span::styled(rule, fg(DIM))]);
            }
        }
    }
}

fn markdown(text: &str, width: usize) -> Vec<Line<'static>> {
    use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
    let mut md = Markdown { lines: vec![], spans: vec![], styles: vec![fg(TEXT)], lists: vec![], quote: 0, code: false,
                            table: None, cell: vec![], width, hang: 0 };
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    md.blank();
                    md.styles.push(match level {
                        HeadingLevel::H1 => fg(ORANGE).add_modifier(Modifier::BOLD),
                        HeadingLevel::H2 => fg(AMBER).add_modifier(Modifier::BOLD),
                        _ => fg(AMBER),
                    });
                }
                Tag::Paragraph if md.lists.is_empty() => md.blank(),
                Tag::Paragraph if md.spans.is_empty() => {
                    md.hang = md.lists.len() * 2;
                    md.spans.push(Span::raw(" ".repeat(md.hang)));
                }
                Tag::BlockQuote(_) => {
                    md.blank();
                    md.quote += 1;
                }
                Tag::CodeBlock(_) => {
                    md.blank();
                    md.code = true;
                }
                Tag::List(start) => {
                    if md.lists.is_empty() {
                        md.blank();
                    } else {
                        md.flush();
                    }
                    md.lists.push(start);
                }
                Tag::Item => {
                    md.flush();
                    let depth = md.lists.len().saturating_sub(1);
                    let marker = match md.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}. ", *n - 1)
                        }
                        _ => "• ".to_string(),
                    };
                    md.hang = depth * 2 + marker.chars().count();
                    md.spans.push(Span::raw("  ".repeat(depth)));
                    md.spans.push(Span::styled(marker, fg(ORANGE)));
                }
                Tag::Table(_) => {
                    md.blank();
                    md.table = Some(vec![]);
                }
                Tag::TableHead | Tag::TableRow => {
                    if let Some(rows) = md.table.as_mut() {
                        rows.push(vec![]);
                    }
                }
                Tag::TableCell => md.cell.clear(),
                Tag::Emphasis => md.push_style(Style::new().add_modifier(Modifier::ITALIC)),
                Tag::Strong => md.push_style(Style::new().add_modifier(Modifier::BOLD)),
                Tag::Strikethrough => md.push_style(Style::new().add_modifier(Modifier::CROSSED_OUT)),
                Tag::Link { .. } | Tag::Image { .. } => md.push_style(fg(AMBER).add_modifier(Modifier::UNDERLINED)),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    md.styles.pop();
                    md.blank();
                }
                TagEnd::Paragraph if md.lists.is_empty() => md.blank(),
                TagEnd::Paragraph | TagEnd::Item => md.flush(),
                TagEnd::BlockQuote(_) => {
                    md.flush();
                    md.quote = md.quote.saturating_sub(1);
                    md.blank();
                }
                TagEnd::CodeBlock => {
                    md.code = false;
                    md.blank();
                }
                TagEnd::List(_) => {
                    md.flush();
                    md.lists.pop();
                    md.hang = md.lists.len() * 2;
                    if md.lists.is_empty() {
                        md.blank();
                    }
                }
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut md.cell);
                    if let Some(row) = md.table.as_mut().and_then(|rows| rows.last_mut()) {
                        row.push(cell);
                    }
                }
                TagEnd::Table => {
                    let rows = md.table.take().unwrap_or_default();
                    md.table(rows);
                    md.blank();
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link | TagEnd::Image => {
                    md.styles.pop();
                }
                _ => {}
            },
            Event::Text(text) if md.code => {
                let indent = md.lists.len() * 2 + 2;
                let hang = std::mem::replace(&mut md.hang, indent + 2);
                for line in text.lines() {
                    md.spans.push(Span::styled(format!("{}{line}", " ".repeat(indent)), fg(MUTED)));
                    md.flush();
                }
                md.hang = hang;
            }
            Event::Text(text) => {
                let style = md.style();
                md.text(&text, style);
            }
            Event::Code(text) => md.text(&text, fg(AMBER)),
            Event::SoftBreak => {
                let style = md.style();
                md.text(" ", style);
            }
            Event::HardBreak => md.flush(),
            Event::Rule => {
                md.blank();
                md.lines.push(Line::from(Span::styled("─".repeat(40), fg(DIM))));
                md.blank();
            }
            Event::TaskListMarker(done) => md.text(if done { "[x] " } else { "[ ] " }, fg(ORANGE)),
            _ => {}
        }
    }
    md.flush();
    while md.lines.last().is_some_and(|l| l.width() == 0) {
        md.lines.pop();
    }
    md.lines
}
