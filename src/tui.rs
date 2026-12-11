use std::io::{self, Stdout};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use ratatui::{Frame, Terminal};

use crate::error::{Result, TimeLoopError};
use crate::model::{Step, StepKind};
use crate::snapshot::FileDiff;
use crate::store::TimeLoopStore;

struct TerminalGuard {
    terminal: Option<Terminal<CrosstermBackend<Stdout>>>,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut guard = Self { terminal: None };
        execute!(io::stdout(), EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        terminal.clear()?;
        guard.terminal = Some(terminal);
        Ok(guard)
    }

    fn terminal_mut(&mut self) -> Result<&mut Terminal<CrosstermBackend<Stdout>>> {
        self.terminal
            .as_mut()
            .ok_or_else(|| TimeLoopError::Other("terminal not initialized".to_string()))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        if let Some(ref mut terminal) = self.terminal {
            let _ = terminal.show_cursor();
            let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
        } else {
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    Output,
    Diff,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Search,
    BranchModal { selected: usize },
    RewindConfirm { target_id: u64 },
}

#[derive(Debug, Clone)]
pub struct TuiApp {
    pub active_branch: String,
    pub head_step: Option<u64>,
    pub steps: Vec<Step>,
    pub selected_index: usize,
    pub active_tab: DetailTab,
    pub detail_scroll: u16,
    pub detail_line_count: usize,
    pub detail_viewport_height: u16,
    pub show_all: bool,
    pub search_query: String,
    pub mode: InputMode,
    pub branches: Vec<(String, Option<u64>, bool)>,
    pub cached_diff_step_id: Option<u64>,
    pub cached_diff: Vec<FileDiff>,
    pub cached_diff_error: Option<String>,
    pub status_message: Option<String>,
    pub should_quit: bool,
}

impl TuiApp {
    pub fn new(store: &TimeLoopStore) -> Result<Self> {
        let mut app = Self {
            active_branch: String::new(),
            head_step: None,
            steps: Vec::new(),
            selected_index: 0,
            active_tab: DetailTab::Output,
            detail_scroll: 0,
            detail_line_count: 0,
            detail_viewport_height: 0,
            show_all: false,
            search_query: String::new(),
            mode: InputMode::Normal,
            branches: Vec::new(),
            cached_diff_step_id: None,
            cached_diff: Vec::new(),
            cached_diff_error: None,
            status_message: None,
            should_quit: false,
        };
        app.reload(store)?;
        Ok(app)
    }

    pub fn reload(&mut self, store: &TimeLoopStore) -> Result<()> {
        let state = store.state()?;
        self.active_branch = state.active_branch.clone();
        self.head_step = state.branches.get(&state.active_branch).copied().flatten();
        self.branches = store.list_branches()?;
        self.reload_steps(store)?;
        Ok(())
    }

    pub fn reload_steps(&mut self, store: &TimeLoopStore) -> Result<()> {
        let prev_selected_id = self.selected_step().map(|s| s.id);
        let grep = if self.search_query.is_empty() {
            None
        } else {
            Some(self.search_query.as_str())
        };
        self.steps = store.log(None, self.show_all, None, grep)?;

        if self.steps.is_empty() {
            self.selected_index = 0;
        } else if let Some(prev_id) = prev_selected_id {
            if let Some(idx) = self.steps.iter().position(|s| s.id == prev_id) {
                self.selected_index = idx;
            } else {
                self.selected_index = 0;
            }
        } else {
            self.selected_index = 0;
        }

        let new_selected_id = self.selected_step().map(|s| s.id);
        if new_selected_id != prev_selected_id {
            self.detail_scroll = 0;
        }
        self.cached_diff_step_id = None;
        self.ensure_diff_loaded(store);
        Ok(())
    }

    pub fn selected_step(&self) -> Option<&Step> {
        self.steps.get(self.selected_index)
    }

    pub fn select_next(&mut self, store: &TimeLoopStore) {
        if self.selected_index + 1 < self.steps.len() {
            self.selected_index += 1;
            self.detail_scroll = 0;
            self.ensure_diff_loaded(store);
        }
    }

    pub fn select_prev(&mut self, store: &TimeLoopStore) {
        if self.selected_index > 0 {
            self.selected_index -= 1;
            self.detail_scroll = 0;
            self.ensure_diff_loaded(store);
        }
    }

    pub fn set_tab(&mut self, tab: DetailTab, store: &TimeLoopStore) {
        if self.active_tab != tab {
            self.active_tab = tab;
            self.detail_scroll = 0;
            self.ensure_diff_loaded(store);
        }
    }

    pub fn toggle_tab(&mut self, store: &TimeLoopStore) {
        let next = match self.active_tab {
            DetailTab::Output => DetailTab::Diff,
            DetailTab::Diff => DetailTab::Output,
        };
        self.set_tab(next, store);
    }

    pub fn scroll_down(&mut self, lines: u16) {
        let max_scroll = self.max_detail_scroll();
        self.detail_scroll = self.detail_scroll.saturating_add(lines).min(max_scroll);
    }

    pub fn scroll_up(&mut self, lines: u16) {
        self.detail_scroll = self.detail_scroll.saturating_sub(lines);
    }

    fn max_detail_scroll(&self) -> u16 {
        let total = if self.detail_line_count > 0 {
            self.detail_line_count
        } else {
            self.build_detail_lines().len()
        };
        if self.detail_viewport_height > 0 {
            total.saturating_sub(self.detail_viewport_height as usize) as u16
        } else {
            total.saturating_sub(1) as u16
        }
    }

    fn half_page_lines(&self) -> u16 {
        (self.detail_viewport_height / 2).max(5)
    }

    pub fn ensure_diff_loaded(&mut self, store: &TimeLoopStore) {
        let Some(step_id) = self.selected_step().map(|s| s.id) else {
            self.cached_diff_step_id = None;
            self.cached_diff.clear();
            self.cached_diff_error = None;
            return;
        };

        if self.cached_diff_step_id == Some(step_id) {
            return;
        }

        match store.unified_diff_for_step(step_id, None) {
            Ok(diffs) => {
                self.cached_diff = diffs;
                self.cached_diff_error = None;
            }
            Err(err) => {
                self.cached_diff.clear();
                self.cached_diff_error = Some(err.to_string());
            }
        }
        self.cached_diff_step_id = Some(step_id);
    }

    pub fn handle_key_event(&mut self, key: KeyEvent, store: &mut TimeLoopStore) -> Result<()> {
        if key.kind == KeyEventKind::Release {
            return Ok(());
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return Ok(());
        }

        match self.mode.clone() {
            InputMode::Normal => self.handle_normal_key(key, store),
            InputMode::Search => self.handle_search_key(key, store),
            InputMode::BranchModal { selected } => {
                self.handle_branch_modal_key(key, selected, store)
            }
            InputMode::RewindConfirm { target_id } => {
                self.handle_rewind_confirm_key(key, target_id, store)
            }
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent, store: &mut TimeLoopStore) -> Result<()> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if ctrl && key.code == KeyCode::Char('d') {
            self.scroll_down(self.half_page_lines());
            return Ok(());
        }
        if ctrl && key.code == KeyCode::Char('u') {
            self.scroll_up(self.half_page_lines());
            return Ok(());
        }
        if ctrl || alt {
            return Ok(());
        }

        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.select_next(store);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.select_prev(store);
            }
            KeyCode::Char('J') => {
                self.scroll_down(1);
            }
            KeyCode::Char('K') => {
                self.scroll_up(1);
            }
            KeyCode::PageDown => {
                self.scroll_down(self.half_page_lines());
            }
            KeyCode::PageUp => {
                self.scroll_up(self.half_page_lines());
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.toggle_tab(store);
            }
            KeyCode::Char('1') => {
                self.set_tab(DetailTab::Output, store);
            }
            KeyCode::Char('2') => {
                self.set_tab(DetailTab::Diff, store);
            }
            KeyCode::Char('a') => {
                self.show_all = !self.show_all;
                self.reload_steps(store)?;
                self.status_message = Some(if self.show_all {
                    "Showing all branches".to_string()
                } else {
                    format!("Showing branch '{}'", self.active_branch)
                });
            }
            KeyCode::Char('/') => {
                self.mode = InputMode::Search;
            }
            KeyCode::Esc => {
                if !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.reload_steps(store)?;
                    self.status_message = Some("Cleared search filter".to_string());
                }
            }
            KeyCode::Char('b') => {
                self.branches = store.list_branches()?;
                let selected = self
                    .branches
                    .iter()
                    .position(|(_, _, active)| *active)
                    .unwrap_or(0);
                self.mode = InputMode::BranchModal { selected };
            }
            KeyCode::Char('r') => {
                if let Some(step) = self.selected_step() {
                    self.mode = InputMode::RewindConfirm { target_id: step.id };
                } else {
                    self.status_message = Some("No step selected to rewind".to_string());
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_search_key(&mut self, key: KeyEvent, store: &mut TimeLoopStore) -> Result<()> {
        match key.code {
            KeyCode::Esc => {
                self.search_query.clear();
                self.mode = InputMode::Normal;
                self.reload_steps(store)?;
                self.status_message = Some("Search cleared".to_string());
            }
            KeyCode::Enter => {
                self.mode = InputMode::Normal;
                if self.search_query.is_empty() {
                    self.status_message = None;
                } else {
                    self.status_message = Some(format!(
                        "Filter '{}' ({} matching)",
                        self.search_query,
                        self.steps.len()
                    ));
                }
            }
            KeyCode::Backspace => {
                self.search_query.pop();
                self.reload_steps(store)?;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.search_query.push(c);
                self.reload_steps(store)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_branch_modal_key(
        &mut self,
        key: KeyEvent,
        selected: usize,
        store: &mut TimeLoopStore,
    ) -> Result<()> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.mode = InputMode::Normal;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !self.branches.is_empty() {
                    let next = (selected + 1).min(self.branches.len() - 1);
                    self.mode = InputMode::BranchModal { selected: next };
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let prev = selected.saturating_sub(1);
                self.mode = InputMode::BranchModal { selected: prev };
            }
            KeyCode::Enter => {
                if let Some((branch_name, _, _)) = self.branches.get(selected).cloned() {
                    match store.checkout(&branch_name, false, false) {
                        Ok(outcome) => {
                            self.mode = InputMode::Normal;
                            self.reload(store)?;
                            let msg = match outcome.safety_checkpoint_id {
                                Some(cp_id) => format!(
                                    "Checked out '{branch_name}' at #{} (safety checkpoint #{cp_id})",
                                    outcome.target_step_id
                                ),
                                None => format!(
                                    "Checked out '{branch_name}' at #{}",
                                    outcome.target_step_id
                                ),
                            };
                            self.status_message = Some(msg);
                        }
                        Err(err) => {
                            self.mode = InputMode::Normal;
                            self.status_message =
                                Some(format!("Checkout '{branch_name}' failed: {err}"));
                        }
                    }
                } else {
                    self.mode = InputMode::Normal;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_rewind_confirm_key(
        &mut self,
        key: KeyEvent,
        target_id: u64,
        store: &mut TimeLoopStore,
    ) -> Result<()> {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                match store.rewind(&format!("#{target_id}"), false, false, false) {
                    Ok(outcome) => {
                        self.mode = InputMode::Normal;
                        self.reload(store)?;
                        let msg = match outcome.safety_checkpoint_id {
                            Some(cp_id) => format!(
                                "Rewound workspace to #{target_id} (safety checkpoint #{cp_id})"
                            ),
                            None => format!("Rewound workspace to #{target_id}"),
                        };
                        self.status_message = Some(msg);
                    }
                    Err(err) => {
                        self.mode = InputMode::Normal;
                        self.status_message = Some(format!("Rewind to #{target_id} failed: {err}"));
                    }
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.mode = InputMode::Normal;
                self.status_message = Some("Rewind cancelled".to_string());
            }
            _ => {}
        }
        Ok(())
    }

    pub fn render(&mut self, frame: &mut Frame) {
        let outer = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(6),
                Constraint::Length(2),
            ])
            .split(frame.area());

        self.render_header(frame, outer[0]);

        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
            .split(outer[1]);

        self.render_step_list(frame, panes[0]);
        self.render_detail_pane(frame, panes[1]);
        self.render_footer(frame, outer[2]);

        match self.mode.clone() {
            InputMode::BranchModal { selected } => {
                self.render_branch_modal(frame, selected);
            }
            InputMode::RewindConfirm { target_id } => {
                self.render_rewind_modal(frame, target_id);
            }
            InputMode::Normal | InputMode::Search => {}
        }
    }

    fn render_header(&self, frame: &mut Frame, area: Rect) {
        let head_str = match self.head_step {
            Some(id) => format!("#{id}"),
            None => "none".to_string(),
        };
        let scope = if self.show_all { "all" } else { "branch" };

        let mut spans = vec![
            Span::raw(" Branch: "),
            Span::styled(
                self.active_branch.as_str(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  |  HEAD: "),
            Span::styled(
                head_str,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  |  Steps: "),
            Span::styled(
                format!("{} ({scope})", self.steps.len()),
                Style::default().fg(Color::White),
            ),
        ];

        if !self.search_query.is_empty() || self.mode == InputMode::Search {
            spans.push(Span::raw("  |  Search: "));
            spans.push(Span::styled(
                format!("\"{}\"", self.search_query),
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ));
        }

        let header = Paragraph::new(Line::from(spans)).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" TimeLoop Terminal "),
        );
        frame.render_widget(header, area);
    }

    fn render_step_list(&self, frame: &mut Frame, area: Rect) {
        let title = if self.show_all {
            format!(" Steps ({}) [all] ", self.steps.len())
        } else {
            format!(" Steps ({}) [{}] ", self.steps.len(), self.active_branch)
        };

        if self.steps.is_empty() {
            let empty_msg = if self.search_query.is_empty() {
                "No steps recorded."
            } else {
                "No steps match search query."
            };
            let empty = Paragraph::new(empty_msg)
                .style(Style::default().fg(Color::DarkGray))
                .block(Block::default().borders(Borders::ALL).title(title));
            frame.render_widget(empty, area);
            return;
        }

        let inner_width = area.width.saturating_sub(4) as usize;
        let items: Vec<ListItem> = self
            .steps
            .iter()
            .map(|step| {
                let (badge_text, badge_color) = step_badge(step);
                let is_head = self.head_step == Some(step.id);

                let mut line1_spans = vec![
                    Span::styled(
                        format!("#{}", step.id),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                    Span::styled(
                        badge_text,
                        Style::default()
                            .fg(badge_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                ];

                if is_head {
                    line1_spans.push(Span::styled(
                        " *HEAD",
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ));
                }

                if let Some(ref tag) = step.tag {
                    line1_spans.push(Span::styled(
                        format!(" [{tag}]"),
                        Style::default().fg(Color::Magenta),
                    ));
                }

                line1_spans.push(Span::styled(
                    format!(" {}", format_duration(step.duration_ms)),
                    Style::default().fg(Color::DarkGray),
                ));

                line1_spans.push(Span::raw(" "));
                line1_spans.push(Span::styled(
                    format!("+{}", step.diff.added),
                    Style::default().fg(Color::Green),
                ));
                line1_spans.push(Span::raw(" "));
                line1_spans.push(Span::styled(
                    format!("~{}", step.diff.modified),
                    Style::default().fg(Color::Yellow),
                ));
                line1_spans.push(Span::raw(" "));
                line1_spans.push(Span::styled(
                    format!("-{}", step.diff.deleted),
                    Style::default().fg(Color::Red),
                ));

                let label = step_label(step);
                let truncated = truncate_str(&label, inner_width.saturating_sub(2).max(16));
                let line2 = Line::from(vec![Span::styled(
                    format!("  {truncated}"),
                    Style::default().fg(Color::Gray),
                )]);

                ListItem::new(vec![Line::from(line1_spans), line2])
            })
            .collect();

        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title(title))
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("> ");

        let mut list_state = ListState::default();
        list_state.select(Some(self.selected_index));
        frame.render_stateful_widget(list, area, &mut list_state);
    }

    fn render_detail_pane(&mut self, frame: &mut Frame, area: Rect) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(3)])
            .split(area);

        let selected_tab = match self.active_tab {
            DetailTab::Output => 0,
            DetailTab::Diff => 1,
        };
        let tabs = Tabs::new(vec!["[1] Output", "[2] Diff"])
            .block(Block::default().borders(Borders::ALL).title(" Detail "))
            .select(selected_tab)
            .highlight_style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            );
        frame.render_widget(tabs, chunks[0]);

        let lines = self.build_detail_lines();
        let block_title = match self.active_tab {
            DetailTab::Output => " Output & Metadata ",
            DetailTab::Diff => " Unified Diff ",
        };
        let content_block = Block::default().borders(Borders::ALL).title(block_title);
        let inner = content_block.inner(chunks[1]);
        self.detail_viewport_height = inner.height;

        let wrapped_count = wrapped_line_count(&lines, inner.width);
        self.detail_line_count = wrapped_count;

        let paragraph = Paragraph::new(lines)
            .block(content_block)
            .wrap(Wrap { trim: false });

        let max_scroll = wrapped_count.saturating_sub(inner.height as usize) as u16;
        if self.detail_scroll > max_scroll {
            self.detail_scroll = max_scroll;
        }

        let paragraph = paragraph.scroll((self.detail_scroll, 0));
        frame.render_widget(paragraph, chunks[1]);
    }

    fn build_detail_lines(&self) -> Vec<Line<'static>> {
        let Some(step) = self.selected_step() else {
            return vec![Line::from(Span::styled(
                "No step selected.",
                Style::default().fg(Color::DarkGray),
            ))];
        };

        match self.active_tab {
            DetailTab::Output => build_output_lines(step),
            DetailTab::Diff => {
                build_diff_lines(&self.cached_diff, self.cached_diff_error.as_deref())
            }
        }
    }

    fn render_footer(&self, frame: &mut Frame, area: Rect) {
        let line1 = match &self.mode {
            InputMode::Search => Line::from(vec![
                Span::styled(
                    "/",
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(self.search_query.clone()),
                Span::styled("_", Style::default().fg(Color::Yellow)),
                Span::styled(
                    "   (type to filter, Enter: accept, Esc: clear)",
                    Style::default().fg(Color::DarkGray),
                ),
            ]),
            _ => match &self.status_message {
                Some(msg) => Line::from(Span::styled(
                    msg.clone(),
                    Style::default().fg(Color::Yellow),
                )),
                None => Line::from(Span::styled("Ready", Style::default().fg(Color::DarkGray))),
            },
        };

        let line2 = Line::from(vec![Span::styled(
            "j/k: step  Ctrl-d/u,PgDn/Up,J/K: scroll  Tab/1/2: tab  a: all  /: search  b: branch  r: rewind  q: quit",
            Style::default().fg(Color::Gray),
        )]);

        let footer = Paragraph::new(vec![line1, line2]);
        frame.render_widget(footer, area);
    }

    fn render_branch_modal(&self, frame: &mut Frame, selected: usize) {
        let height = (self.branches.len() as u16 + 4).clamp(6, 18);
        let area = centered_rect(54, height, frame.area());
        frame.render_widget(Clear, area);

        let items: Vec<ListItem> = self
            .branches
            .iter()
            .map(|(name, head, is_active)| {
                let marker = if *is_active { "* " } else { "  " };
                let head_text = match head {
                    Some(id) => format!("#{id}"),
                    None => "empty".to_string(),
                };
                let style = if *is_active {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{marker}{name}"), style),
                    Span::styled(
                        format!("  ({head_text})"),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]))
            })
            .collect();

        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Switch Branch (j/k, Enter: checkout, Esc: close) "),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("> ");

        let mut state = ListState::default();
        if !self.branches.is_empty() {
            state.select(Some(selected.min(self.branches.len() - 1)));
        }
        frame.render_stateful_widget(list, area, &mut state);
    }

    fn render_rewind_modal(&self, frame: &mut Frame, target_id: u64) {
        let area = centered_rect(56, 6, frame.area());
        frame.render_widget(Clear, area);

        let text = vec![
            Line::from(""),
            Line::from(vec![Span::styled(
                format!("Rewind workspace to #{target_id}? [y/N]"),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]),
            Line::from(Span::styled(
                "Dirty changes are preserved in a safety checkpoint.",
                Style::default().fg(Color::DarkGray),
            )),
        ];

        let modal = Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Confirm Rewind "),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(modal, area);
    }
}

pub fn run_tui(store: &mut TimeLoopStore) -> Result<()> {
    let mut app = TuiApp::new(store)?;
    let mut guard = TerminalGuard::enter()?;

    while !app.should_quit {
        {
            let terminal = guard.terminal_mut()?;
            terminal.draw(|frame| app.render(frame))?;
        }

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                app.handle_key_event(key, store)?;
            }
        }
    }

    Ok(())
}

fn step_badge(step: &Step) -> (String, Color) {
    match step.kind {
        StepKind::Init => ("INIT".to_string(), Color::Blue),
        StepKind::Checkpoint => ("CHK".to_string(), Color::Cyan),
        StepKind::SafetyCheckpoint => ("SAFE".to_string(), Color::Yellow),
        StepKind::Run => match step.exit_code {
            Some(0) => ("OK".to_string(), Color::Green),
            Some(code) => (format!("ERR {code}"), Color::Red),
            None => ("RUN".to_string(), Color::Gray),
        },
    }
}

fn step_label(step: &Step) -> String {
    if let Some(ref cmd) = step.command {
        if !cmd.is_empty() {
            return cmd.clone();
        }
    }
    if let Some(ref note) = step.note {
        if !note.is_empty() {
            return note.clone();
        }
    }
    step.kind.to_string()
}

fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.2}s", ms as f64 / 1000.0)
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else if max_chars <= 3 {
        chars.into_iter().take(max_chars).collect()
    } else {
        let mut out: String = chars.into_iter().take(max_chars - 3).collect();
        out.push_str("...");
        out
    }
}

fn meta_line(label: &str, value: String) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("{label:<11}: "),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(value),
    ])
}

fn build_output_lines(step: &Step) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    lines.push(meta_line("Step", format!("#{}", step.id)));
    lines.push(meta_line("Branch", step.branch.clone()));
    lines.push(meta_line("Kind", step.kind.to_string()));
    if let Some(ref cmd) = step.command {
        lines.push(meta_line("Command", cmd.clone()));
    }
    lines.push(meta_line("Cwd", step.cwd.clone()));
    lines.push(meta_line(
        "Timestamp",
        step.created_at.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
    ));
    lines.push(meta_line(
        "Exit Code",
        step.exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".to_string()),
    ));
    lines.push(meta_line("Duration", format_duration(step.duration_ms)));
    lines.push(meta_line(
        "Tag",
        step.tag.clone().unwrap_or_else(|| "-".to_string()),
    ));
    lines.push(meta_line(
        "Note",
        step.note.clone().unwrap_or_else(|| "-".to_string()),
    ));
    lines.push(meta_line(
        "Changes",
        format!(
            "+{} ~{} -{}",
            step.diff.added, step.diff.modified, step.diff.deleted
        ),
    ));

    lines.push(Line::from(""));
    let stdout_title = if step.stdout_truncated {
        "--- stdout [truncated] ---"
    } else {
        "--- stdout ---"
    };
    lines.push(Line::from(Span::styled(
        stdout_title,
        Style::default()
            .fg(Color::Green)
            .add_modifier(Modifier::BOLD),
    )));
    if step.stdout.is_empty() {
        lines.push(Line::from(Span::styled(
            "(empty)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for l in step.stdout.lines() {
            lines.push(Line::from(l.to_string()));
        }
    }

    lines.push(Line::from(""));
    let stderr_title = if step.stderr_truncated {
        "--- stderr [truncated] ---"
    } else {
        "--- stderr ---"
    };
    lines.push(Line::from(Span::styled(
        stderr_title,
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    )));
    if step.stderr.is_empty() {
        lines.push(Line::from(Span::styled(
            "(empty)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for l in step.stderr.lines() {
            lines.push(Line::from(Span::styled(
                l.to_string(),
                Style::default().fg(Color::Red),
            )));
        }
    }

    lines
}

fn build_diff_lines(diffs: &[FileDiff], diff_error: Option<&str>) -> Vec<Line<'static>> {
    if let Some(err) = diff_error {
        return vec![Line::from(Span::styled(
            format!("Failed to load diff: {err}"),
            Style::default().fg(Color::Red),
        ))];
    }

    if diffs.is_empty() {
        return vec![Line::from(Span::styled(
            "No file changes in this step.",
            Style::default().fg(Color::DarkGray),
        ))];
    }

    let mut lines = Vec::new();
    for (idx, file_diff) in diffs.iter().enumerate() {
        if idx > 0 {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(Span::styled(
            format!("=== [{}] {} ===", file_diff.kind, file_diff.path),
            Style::default().add_modifier(Modifier::BOLD),
        )));

        for raw_line in file_diff.unified.lines() {
            let style = if raw_line.starts_with("--- ")
                || raw_line.starts_with("+++ ")
                || raw_line.starts_with("Binary files ")
            {
                Style::default().add_modifier(Modifier::BOLD)
            } else if raw_line.starts_with("@@") {
                Style::default().fg(Color::Cyan)
            } else if raw_line.starts_with('+') {
                Style::default().fg(Color::Green)
            } else if raw_line.starts_with('-') {
                Style::default().fg(Color::Red)
            } else {
                Style::default()
            };
            lines.push(Line::from(Span::styled(raw_line.to_string(), style)));
        }
    }

    lines
}

fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> usize {
    if width == 0 {
        return lines.len();
    }
    let w = width as usize;
    lines
        .iter()
        .map(|line| {
            let line_w = line.width();
            if line_w == 0 {
                1
            } else {
                line_w.div_ceil(w)
            }
        })
        .sum()
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width.min(area.width.saturating_sub(2)).max(10);
    let h = height.min(area.height.saturating_sub(2)).max(4);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use std::fs;
    use tempfile::TempDir;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    fn setup_test_store() -> (TempDir, TimeLoopStore) {
        let temp = TempDir::new().expect("tempdir");
        fs::write(temp.path().join("app.txt"), "v0\n").expect("write app.txt");
        let (mut store, _) = TimeLoopStore::init(temp.path()).expect("init");

        store
            .run_command(
                vec!["echo v1 > app.txt && echo alpha_out".to_string()],
                true,
                temp.path(),
                Some("tag-one".to_string()),
                false,
            )
            .expect("step 1");

        store
            .run_command(
                vec!["echo v2 > app.txt && echo fail_msg 1>&2 && exit 2".to_string()],
                true,
                temp.path(),
                Some("tag-two".to_string()),
                false,
            )
            .expect("step 2");

        store
            .checkpoint(
                Some("manual checkpoint".to_string()),
                Some("chk-tag".to_string()),
                StepKind::Checkpoint,
            )
            .expect("step 3");

        (temp, store)
    }

    #[test]
    fn navigation_resets_scroll_and_updates_selection() {
        let (_temp, mut store) = setup_test_store();
        let mut app = TuiApp::new(&store).expect("app");

        assert_eq!(app.active_branch, "main");
        assert_eq!(app.head_step, Some(3));
        assert_eq!(app.steps.len(), 4);
        assert_eq!(app.selected_step().unwrap().id, 3);

        // Scroll down on step 3, then move down to step 2 -> scroll resets.
        app.handle_key_event(key(KeyCode::Char('J')), &mut store)
            .unwrap();
        assert_eq!(app.detail_scroll, 1);

        app.handle_key_event(key(KeyCode::Char('j')), &mut store)
            .unwrap();
        assert_eq!(app.selected_step().unwrap().id, 2);
        assert_eq!(app.detail_scroll, 0);

        // Down arrow moves to step 1, Up/k moves back to step 2.
        app.handle_key_event(key(KeyCode::Down), &mut store)
            .unwrap();
        assert_eq!(app.selected_step().unwrap().id, 1);

        app.handle_key_event(key(KeyCode::Up), &mut store).unwrap();
        assert_eq!(app.selected_step().unwrap().id, 2);

        app.handle_key_event(key(KeyCode::Char('k')), &mut store)
            .unwrap();
        assert_eq!(app.selected_step().unwrap().id, 3);
        // Clamp at top
        app.handle_key_event(key(KeyCode::Char('k')), &mut store)
            .unwrap();
        assert_eq!(app.selected_index, 0);
    }

    #[test]
    fn tab_switching_and_detail_scrolling() {
        let (_temp, mut store) = setup_test_store();
        let mut app = TuiApp::new(&store).expect("app");

        // Move to step #1 which has a file diff on app.txt.
        app.handle_key_event(key(KeyCode::Char('j')), &mut store)
            .unwrap();
        app.handle_key_event(key(KeyCode::Char('j')), &mut store)
            .unwrap();
        assert_eq!(app.selected_step().unwrap().id, 1);
        assert_eq!(app.active_tab, DetailTab::Output);

        // Scroll output down/up with Ctrl-d, Ctrl-u, PgDn, PgUp, J, K.
        app.handle_key_event(ctrl_key(KeyCode::Char('d')), &mut store)
            .unwrap();
        assert!(app.detail_scroll > 0);
        let after_ctrl_d = app.detail_scroll;
        app.handle_key_event(key(KeyCode::Char('J')), &mut store)
            .unwrap();
        assert_eq!(app.detail_scroll, after_ctrl_d + 1);
        app.handle_key_event(key(KeyCode::Char('K')), &mut store)
            .unwrap();
        assert_eq!(app.detail_scroll, after_ctrl_d);
        app.handle_key_event(ctrl_key(KeyCode::Char('u')), &mut store)
            .unwrap();
        assert_eq!(app.detail_scroll, 0);

        app.handle_key_event(key(KeyCode::PageDown), &mut store)
            .unwrap();
        assert!(app.detail_scroll > 0);
        app.handle_key_event(key(KeyCode::PageUp), &mut store)
            .unwrap();
        assert_eq!(app.detail_scroll, 0);

        // Switch to Diff via Tab, 1, 2.
        app.handle_key_event(ctrl_key(KeyCode::Char('d')), &mut store)
            .unwrap();
        assert!(app.detail_scroll > 0);
        app.handle_key_event(key(KeyCode::Tab), &mut store).unwrap();
        assert_eq!(app.active_tab, DetailTab::Diff);
        assert_eq!(app.detail_scroll, 0);
        assert!(!app.cached_diff.is_empty());

        app.handle_key_event(key(KeyCode::Char('1')), &mut store)
            .unwrap();
        assert_eq!(app.active_tab, DetailTab::Output);
        app.handle_key_event(key(KeyCode::Char('2')), &mut store)
            .unwrap();
        assert_eq!(app.active_tab, DetailTab::Diff);

        // Diff lines contain expected colorized diff markers.
        let diff_lines = build_diff_lines(&app.cached_diff, None);
        let rendered_text: Vec<String> = diff_lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        assert!(rendered_text.iter().any(|l| l.starts_with("@@")));
        assert!(rendered_text.iter().any(|l| l == "-v0"));
        assert!(rendered_text.iter().any(|l| l == "+v1"));
    }

    #[test]
    fn search_filtering_and_all_branch_toggle() {
        let (temp, mut store) = setup_test_store();
        store
            .create_branch("feature", None, true)
            .expect("create feature");
        store
            .run_command(
                vec!["echo feat > feat.txt".to_string()],
                true,
                temp.path(),
                Some("feat-tag".to_string()),
                false,
            )
            .expect("feature step");
        store.checkout("main", false, false).expect("checkout main");

        let mut app = TuiApp::new(&store).expect("app");
        assert!(!app.show_all);
        assert_eq!(app.steps.len(), 4);
        assert!(!app
            .steps
            .iter()
            .any(|s| s.tag.as_deref() == Some("feat-tag")));

        // Toggle 'a' to show all branches.
        app.handle_key_event(key(KeyCode::Char('a')), &mut store)
            .unwrap();
        assert!(app.show_all);
        assert!(app
            .steps
            .iter()
            .any(|s| s.tag.as_deref() == Some("feat-tag")));

        // Enter search mode with '/', type "feat-tag", accept with Enter.
        app.handle_key_event(key(KeyCode::Char('/')), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::Search);
        for ch in "feat-tag".chars() {
            app.handle_key_event(key(KeyCode::Char(ch)), &mut store)
                .unwrap();
        }
        assert_eq!(app.search_query, "feat-tag");
        assert_eq!(app.steps.len(), 1);
        assert_eq!(app.steps[0].tag.as_deref(), Some("feat-tag"));

        app.handle_key_event(key(KeyCode::Enter), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::Normal);
        assert_eq!(app.steps.len(), 1);

        // Re-enter search and press Esc to clear filter.
        app.handle_key_event(key(KeyCode::Char('/')), &mut store)
            .unwrap();
        app.handle_key_event(key(KeyCode::Esc), &mut store).unwrap();
        assert_eq!(app.mode, InputMode::Normal);
        assert!(app.search_query.is_empty());
        assert_eq!(app.steps.len(), 5);
    }

    #[test]
    fn branch_modal_and_rewind_confirm_state_transitions() {
        let (temp, mut store) = setup_test_store();
        store
            .create_branch("side", None, true)
            .expect("create side");
        store
            .run_command(
                vec!["echo side_val > app.txt".to_string()],
                true,
                temp.path(),
                None,
                false,
            )
            .expect("side step");

        let mut app = TuiApp::new(&store).expect("app");
        assert_eq!(app.active_branch, "side");

        // Open branch modal with 'b', Esc closes without switching.
        app.handle_key_event(key(KeyCode::Char('b')), &mut store)
            .unwrap();
        assert!(matches!(app.mode, InputMode::BranchModal { .. }));
        app.handle_key_event(key(KeyCode::Esc), &mut store).unwrap();
        assert_eq!(app.mode, InputMode::Normal);
        assert_eq!(app.active_branch, "side");

        // Open branch modal, navigate to "main" (index 0 in BTreeMap order), Enter checks out.
        app.handle_key_event(key(KeyCode::Char('b')), &mut store)
            .unwrap();
        // Branches are ["main", "side"] sorted alphabetically.
        assert_eq!(app.mode, InputMode::BranchModal { selected: 1 });
        app.handle_key_event(key(KeyCode::Char('k')), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::BranchModal { selected: 0 });
        app.handle_key_event(key(KeyCode::Enter), &mut store)
            .unwrap();

        assert_eq!(app.mode, InputMode::Normal);
        assert_eq!(app.active_branch, "main");
        assert_eq!(
            fs::read_to_string(temp.path().join("app.txt")).unwrap(),
            "v2\n"
        );

        // Select step #1 and test rewind cancel ('r' -> 'n') then confirm ('r' -> 'y').
        while app.selected_step().unwrap().id != 1 {
            app.handle_key_event(key(KeyCode::Char('j')), &mut store)
                .unwrap();
        }
        app.handle_key_event(key(KeyCode::Char('r')), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::RewindConfirm { target_id: 1 });

        app.handle_key_event(key(KeyCode::Char('n')), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::Normal);
        assert_eq!(app.head_step, Some(3));

        app.handle_key_event(key(KeyCode::Char('r')), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::RewindConfirm { target_id: 1 });
        app.handle_key_event(key(KeyCode::Char('y')), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::Normal);
        assert_eq!(app.head_step, Some(1));
        assert_eq!(
            fs::read_to_string(temp.path().join("app.txt")).unwrap(),
            "v1\n"
        );
        assert!(app
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("Rewound workspace to #1"));

        // Rewind on dirty workspace creates safety checkpoint and reports it in status_message.
        fs::write(temp.path().join("app.txt"), "dirty edit\n").unwrap();
        app.handle_key_event(key(KeyCode::Char('r')), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::RewindConfirm { target_id: 1 });
        app.handle_key_event(key(KeyCode::Char('y')), &mut store)
            .unwrap();
        assert_eq!(app.mode, InputMode::Normal);
        assert_eq!(
            fs::read_to_string(temp.path().join("app.txt")).unwrap(),
            "v1\n"
        );
        assert!(app
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("safety checkpoint #"));

        // Quit with 'q' and Ctrl-c.
        app.handle_key_event(key(KeyCode::Char('q')), &mut store)
            .unwrap();
        assert!(app.should_quit);

        app.should_quit = false;
        app.handle_key_event(ctrl_key(KeyCode::Char('c')), &mut store)
            .unwrap();
        assert!(app.should_quit);
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_cleanly_to_test_backend_across_modes() {
        let (_temp, mut store) = setup_test_store();
        let mut app = TuiApp::new(&store).expect("app");
        let backend = TestBackend::new(110, 32);
        let mut terminal = Terminal::new(backend).expect("terminal");

        terminal.draw(|f| app.render(f)).expect("draw normal");
        let normal_text = buffer_text(&terminal);
        assert!(normal_text.contains("Branch: main"));
        assert!(normal_text.contains("HEAD: #3"));
        assert!(normal_text.contains("CHK"));
        assert!(normal_text.contains("ERR 2"));
        assert!(normal_text.contains("[1] Output"));
        assert!(normal_text.contains("[2] Diff"));

        // Select step #1 and switch to Diff tab
        app.handle_key_event(key(KeyCode::Char('j')), &mut store)
            .unwrap();
        app.handle_key_event(key(KeyCode::Char('j')), &mut store)
            .unwrap();
        app.set_tab(DetailTab::Diff, &store);
        terminal.draw(|f| app.render(f)).expect("draw diff");
        let diff_text = buffer_text(&terminal);
        assert!(diff_text.contains("app.txt"));
        assert!(diff_text.contains("+v1"));

        app.handle_key_event(key(KeyCode::Char('b')), &mut store)
            .unwrap();
        terminal.draw(|f| app.render(f)).expect("draw branch modal");
        let branch_text = buffer_text(&terminal);
        assert!(branch_text.contains("Switch Branch"));
        assert!(branch_text.contains("* main"));

        app.handle_key_event(key(KeyCode::Esc), &mut store).unwrap();
        app.handle_key_event(key(KeyCode::Char('r')), &mut store)
            .unwrap();
        terminal.draw(|f| app.render(f)).expect("draw rewind modal");
        let rewind_text = buffer_text(&terminal);
        assert!(rewind_text.contains("Rewind workspace to #1? [y/N]"));
    }
}
