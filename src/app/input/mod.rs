//! Input handling — translates crossterm key/mouse events into state mutations.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::app::PaneClickState;
use crate::input::TerminalKey;
use ratatui::layout::Direction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollbarClickTarget {
    Thumb { grab_row_offset: u16 },
    Track { offset_from_bottom: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(test)]
enum WheelRouting {
    HostScroll,
    MouseReport,
    AlternateScroll,
}

const WORKSPACE_DRAG_THRESHOLD: u16 = 1;
const TAB_DRAG_THRESHOLD: u16 = 1;

mod copy_mode;
mod modal;
mod mouse;
mod navigate;
mod overlays;
mod selection;
mod settings;
mod sidebar;
mod terminal;

pub(crate) use self::{
    modal::{
        handle_confirm_close_key, handle_context_menu_key, handle_global_menu_key,
        handle_keybind_help_key, handle_navigator_key, handle_rename_key, handle_resize_key,
    },
    navigate::terminal_direct_navigation_action,
    settings::open_settings_at,
};
use self::{
    modal::{
        modal_action_from_key, ModalAction, ONBOARDING_WELCOME_ACTIONS, RELEASE_NOTES_ACTIONS,
    },
    settings::SettingsAction,
};
use super::state::{AppState, Mode};
use super::App;

// ---------------------------------------------------------------------------
// Key handling
// ---------------------------------------------------------------------------

impl App {
    pub(super) async fn handle_key(&mut self, key: TerminalKey) {
        match self.state.mode {
            Mode::Terminal => self.handle_terminal_key(key).await,
            Mode::Prefix => self.handle_prefix_key(key),
            Mode::Navigate => self.handle_navigate_key(key),
            Mode::Copy => self.handle_copy_mode_key(key),
            _ => {
                let key_event = key.as_key_event();
                match self.state.mode {
                    Mode::Onboarding => self.handle_onboarding_key(key_event),
                    Mode::ReleaseNotes => self.handle_release_notes_key(key_event),
                    Mode::ProductAnnouncement => self.handle_product_announcement_key(key_event),
                    Mode::Prefix | Mode::Navigate | Mode::Copy => unreachable!(),
                    Mode::RenameWorkspace | Mode::RenameTab | Mode::RenamePane => {
                        handle_rename_key(&mut self.state, key_event)
                    }
                    Mode::NewLinkedWorktree => self.handle_worktree_create_key(key_event),
                    Mode::OpenExistingWorktree => self.handle_worktree_open_key(key_event),
                    Mode::ConfirmRemoveWorktree => self.handle_worktree_remove_key(key_event),
                    Mode::Resize => handle_resize_key(&mut self.state, key),
                    Mode::ConfirmClose => handle_confirm_close_key(&mut self.state, key_event),
                    Mode::ContextMenu => {
                        handle_context_menu_key(
                            &mut self.state,
                            &mut self.terminal_runtimes,
                            key_event,
                        );
                    }
                    Mode::Settings => self.handle_settings_key(key_event),
                    Mode::GlobalMenu => handle_global_menu_key(&mut self.state, key_event),
                    Mode::KeybindHelp => handle_keybind_help_key(&mut self.state, key_event),
                    Mode::Navigator => {
                        handle_navigator_key(&mut self.state, &self.terminal_runtimes, key_event)
                    }
                    Mode::Terminal => unreachable!(),
                }
            }
        }
    }

    pub(super) async fn handle_paste(&mut self, text: String) {
        if self.state.mode != Mode::Terminal {
            return;
        }
        if let Some(ws_idx) = self.state.active {
            if let Some((_pane_id, rt)) = self
                .state
                .terminal_input_runtime_in_workspace(&self.terminal_runtimes, ws_idx)
            {
                let _ = rt.send_paste(text).await;
            }
        }
    }

    pub(crate) fn handle_onboarding_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => self.open_settings_from_onboarding(),
            _ => {
                if let Some(ModalAction::Continue) =
                    modal_action_from_key(&key, ONBOARDING_WELCOME_ACTIONS)
                {
                    self.open_settings_from_onboarding();
                }
            }
        }
    }

    pub(crate) fn handle_release_notes_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll_release_notes(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_release_notes(1),
            KeyCode::PageUp => self.scroll_release_notes(-8),
            KeyCode::PageDown => self.scroll_release_notes(8),
            KeyCode::Home => {
                if let Some(notes) = &mut self.state.release_notes {
                    notes.scroll = 0;
                }
            }
            KeyCode::End => {
                let max_scroll = self.state.release_notes_max_scroll();
                if let Some(notes) = &mut self.state.release_notes {
                    notes.scroll = max_scroll;
                }
            }
            _ => {
                if let Some(ModalAction::Close) = modal_action_from_key(&key, RELEASE_NOTES_ACTIONS)
                {
                    self.dismiss_release_notes();
                }
            }
        }
    }

    pub(crate) fn handle_product_announcement_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll_product_announcement(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_product_announcement(1),
            KeyCode::PageUp => self.scroll_product_announcement(-8),
            KeyCode::PageDown => self.scroll_product_announcement(8),
            KeyCode::Home => {
                if let Some(announcement) = &mut self.state.product_announcement {
                    announcement.scroll = 0;
                }
            }
            KeyCode::End => {
                let max_scroll = self.state.product_announcement_max_scroll();
                if let Some(announcement) = &mut self.state.product_announcement {
                    announcement.scroll = max_scroll;
                }
            }
            _ => {
                if let Some(ModalAction::Close) = modal_action_from_key(&key, RELEASE_NOTES_ACTIONS)
                {
                    self.dismiss_product_announcement();
                }
            }
        }
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.handle_overlay_mouse(mouse) {
            return;
        }

        if self
            .state
            .handle_floating_terminal_mouse_capture(&self.terminal_runtimes, mouse)
        {
            self.last_pane_click = None;
            return;
        }

        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && self.state.on_sidebar_divider(mouse.column, mouse.row)
        {
            let now = std::time::Instant::now();
            let is_double_click = self
                .last_sidebar_divider_click
                .is_some_and(|last| now.duration_since(last) <= super::SIDEBAR_DOUBLE_CLICK_WINDOW);
            self.last_sidebar_divider_click = Some(now);

            if is_double_click {
                self.state.sidebar_width = self.state.default_sidebar_width;
                self.state.sidebar_width_source =
                    crate::app::state::SidebarWidthSource::ConfigDefault;
                self.state.sidebar_width_auto = false;
                self.state.mark_session_dirty();
                self.state.drag = None;
                return;
            }
        }

        if self.handle_modified_url_click(mouse) {
            return;
        }

        let handled_pane_double_click = self.handle_pane_double_click(mouse);

        let previous_agent_panel_scope = self.state.agent_panel_scope;
        let previous_settings_section = self.state.settings.section;
        if !handled_pane_double_click {
            if let Some(action) = self.state.handle_mouse(&mut self.terminal_runtimes, mouse) {
                match action {
                    SettingsAction::SaveTheme(name) => self.save_theme(&name),
                    SettingsAction::SaveSound(enabled) => self.save_sound(enabled),
                    SettingsAction::SaveToastDelivery(delivery) => {
                        self.save_toast_delivery(delivery)
                    }
                    SettingsAction::SaveAgentBorderLabels(enabled) => {
                        self.save_agent_border_labels(enabled)
                    }
                    SettingsAction::SavePaneHistory(enabled) => {
                        self.save_pane_history_persistence(enabled)
                    }
                    SettingsAction::SaveSwitchAsciiInputSourceInPrefix(enabled) => {
                        self.save_switch_ascii_input_source_in_prefix(enabled)
                    }
                    SettingsAction::InstallRecommendedIntegrations => {
                        self.install_recommended_integrations()
                    }
                }
            }
        }
        if previous_settings_section != crate::app::state::SettingsSection::Integrations
            && self.state.settings.section == crate::app::state::SettingsSection::Integrations
        {
            self.refresh_integration_recommendations();
        }
        if self.state.agent_panel_scope != previous_agent_panel_scope {
            self.save_agent_panel_scope(self.state.agent_panel_scope);
        }

        if let Some(content) = self.state.request_clipboard_write.take() {
            if self
                .event_tx
                .try_send(crate::events::AppEvent::ClipboardWrite { content })
                .is_err()
            {
                tracing::warn!("failed to queue clipboard write event");
            }
        }

        // Sync autoscroll deadline with state (mouse handler may have
        // set or cleared selection_autoscroll during handle_mouse).
        if self.state.selection_autoscroll.is_none() {
            self.selection_autoscroll_deadline = None;
        } else if self.selection_autoscroll_deadline.is_none() {
            self.selection_autoscroll_deadline =
                Some(std::time::Instant::now() + super::SELECTION_AUTOSCROLL_INTERVAL);
        }
    }

    fn handle_modified_url_click(&mut self, mouse: MouseEvent) -> bool {
        if self.state.mode != Mode::Terminal
            || !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            || !mouse.modifiers.contains(KeyModifiers::CONTROL)
        {
            return false;
        }

        let Some(info) = self.state.pane_at(mouse.column, mouse.row).cloned() else {
            return false;
        };
        let viewport_row = mouse.row.saturating_sub(info.inner_rect.y);
        let col = mouse.column.saturating_sub(info.inner_rect.x);
        let Some(url) =
            self.state
                .url_at_pane_cell(&self.terminal_runtimes, info.id, viewport_row, col)
        else {
            return false;
        };

        self.last_pane_click = None;
        if let Err(err) = crate::platform::open_url(&url) {
            tracing::warn!(err = %err, url = %url, "failed to open pane URL");
        }
        true
    }

    fn handle_pane_double_click(&mut self, mouse: MouseEvent) -> bool {
        // A pane press stops being a double-click candidate once it becomes
        // a drag or completes as a real text selection.
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                self.last_pane_click = None;
                return false;
            }
            MouseEventKind::Up(MouseButton::Left)
                if self
                    .state
                    .selection
                    .as_ref()
                    .is_some_and(|selection| selection.is_visible()) =>
            {
                self.last_pane_click = None;
                return false;
            }
            _ => {}
        }

        // Only terminal-pane left-clicks can start this gesture; other clicks
        // should keep their existing mouse behavior and clear stale candidates.
        let Some(click) = self.pane_click_candidate(mouse) else {
            return false;
        };

        // Require the second click to land near the first click in the same pane
        // and within the double-click window so adjacent interactions do not copy.
        if !self.take_pane_double_click(click) {
            return false;
        }

        // Preserve a short highlight after copying so the user gets visible
        // confirmation without leaving a persistent selection behind.
        self.copy_double_clicked_word(click)
    }

    fn pane_click_candidate(&mut self, mouse: MouseEvent) -> Option<PaneClickState> {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return None;
        }

        if !mouse.modifiers.is_empty() {
            self.last_pane_click = None;
            return None;
        }

        if self.state.mode != Mode::Terminal {
            self.last_pane_click = None;
            return None;
        }

        let Some(info) = self.state.pane_at(mouse.column, mouse.row).cloned() else {
            self.last_pane_click = None;
            return None;
        };

        Some(PaneClickState {
            pane_id: info.id,
            viewport_row: mouse.row - info.inner_rect.y,
            col: mouse.column - info.inner_rect.x,
            at: std::time::Instant::now(),
        })
    }

    fn take_pane_double_click(&mut self, click: PaneClickState) -> bool {
        if !self
            .last_pane_click
            .is_some_and(|last| last.is_double_click_for(click))
        {
            self.last_pane_click = Some(click);
            return false;
        }

        self.last_pane_click = None;
        true
    }

    fn copy_double_clicked_word(&mut self, click: PaneClickState) -> bool {
        let copied = self.state.copy_word_at_pane_cell(
            &self.terminal_runtimes,
            click.pane_id,
            click.viewport_row,
            click.col,
        );
        if copied {
            self.selection_highlight_clear_deadline =
                Some(std::time::Instant::now() + super::PANE_COPY_HIGHLIGHT_DURATION);
        }
        copied
    }
}

// ---------------------------------------------------------------------------
// Mouse handling
// ---------------------------------------------------------------------------

// Note: split_pane needs runtime (event_tx for PTY spawn), so it lives on App
impl AppState {
    // Floating-terminal toggle is bound to input in a later implementation task.
    #[allow(dead_code)]
    pub(crate) fn toggle_floating_terminal(
        &mut self,
        terminal_runtimes: &mut crate::terminal::TerminalRuntimeRegistry,
    ) {
        self.selection = None;
        self.selection_autoscroll = None;
        self.mode = Mode::Terminal;

        let Some(ws_idx) = self.active else {
            return;
        };

        let (rows, cols) = self.estimate_pane_size();
        let rows = rows.max(4);
        let cols = cols.max(10);
        let cwd = self
            .workspaces
            .get(ws_idx)
            .and_then(|ws| ws.resolved_identity_cwd_from(&self.terminals, terminal_runtimes))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| "/".into()));

        let Some(ws) = self.workspaces.get_mut(ws_idx) else {
            return;
        };
        if let Some(floating) = ws.floating_terminal_mut() {
            let visible = !floating.visible();
            floating.set_visible(visible);
            if visible {
                tracing::info!(workspace_id = %ws.id, "showed floating terminal");
            } else {
                tracing::info!(workspace_id = %ws.id, "hid floating terminal");
            }
            return;
        }

        match ws.create_floating_terminal(
            rows,
            cols,
            cwd,
            self.pane_scrollback_limit_bytes,
            self.host_terminal_theme,
            crate::pane::PaneShellConfig::new(&self.default_shell, self.shell_mode),
        ) {
            Ok((terminal, runtime)) => {
                let terminal_id = terminal.id.clone();
                terminal_runtimes.insert(terminal_id.clone(), runtime);
                self.terminals.insert(terminal_id, terminal);
                tracing::info!(workspace_id = %ws.id, "created floating terminal");
                tracing::info!(workspace_id = %ws.id, "showed floating terminal");
            }
            Err(err) => {
                self.toast = Some(crate::app::state::ToastNotification {
                    kind: crate::app::state::ToastKind::NeedsAttention,
                    title: "floating terminal failed".to_string(),
                    context: err.to_string(),
                    target: None,
                });
            }
        }
    }

    pub(crate) fn split_pane(
        &mut self,
        terminal_runtimes: &mut crate::terminal::TerminalRuntimeRegistry,
        direction: Direction,
    ) {
        // Actual PTY spawning happens in Workspace::split_focused
        // which needs events channel — this is called from navigate_key
        // where we don't have async context, so the workspace handles it
        let (rows, cols) = self.estimate_pane_size();
        let new_rows = (rows / 2).max(4);
        let new_cols = (cols / 2).max(10);

        let follow_cwd = self
            .active
            .and_then(|i| self.workspaces.get(i))
            .and_then(|ws| {
                let tab = ws.active_tab()?;
                tab.cwd_for_pane(tab.layout.focused(), &self.terminals, terminal_runtimes)
            });
        let cwd = Some(super::creation::resolve_new_terminal_cwd(
            &self.new_terminal_cwd,
            follow_cwd,
        ));

        let previous_focus = self.current_pane_focus_target();
        if let Some(ws_idx) = self.active {
            let Some(ws) = self.workspaces.get_mut(ws_idx) else {
                return;
            };
            if let Ok(new_pane) = ws.split_focused(
                direction,
                new_rows,
                new_cols,
                cwd,
                self.pane_scrollback_limit_bytes,
                self.host_terminal_theme,
                crate::pane::PaneShellConfig::new(&self.default_shell, self.shell_mode),
            ) {
                let new_id = new_pane.pane_id;
                terminal_runtimes.insert(new_pane.terminal.id.clone(), new_pane.runtime);
                self.remove_alias_shadowed_by_new_pane(new_id);
                self.terminals
                    .insert(new_pane.terminal.id.clone(), new_pane.terminal);
                self.record_pane_focus_change(previous_focus, ws_idx, new_id);
                self.mark_session_dirty();
                self.mode = Mode::Terminal;
            }
        }
    }
}

#[cfg(test)]
fn state_with_workspaces(names: &[&str]) -> AppState {
    let mut state = AppState::test_new();
    state.workspaces = names
        .iter()
        .map(|name| crate::workspace::Workspace::test_new(name))
        .collect();
    if !state.workspaces.is_empty() {
        state.active = Some(0);
        state.selected = 0;
        state.mode = Mode::Navigate;
    }
    state
}

#[cfg(test)]
fn app_for_mouse_test() -> App {
    let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(
        &crate::config::Config::default(),
        true,
        None,
        api_rx,
        crate::api::EventHub::default(),
    );
    app.state.mode = Mode::Terminal;
    app.state.update_available = None;
    app.state.latest_release_notes_available = false;
    app.state.view.sidebar_rect = ratatui::layout::Rect::new(0, 0, 26, 20);
    app.state.view.terminal_area = ratatui::layout::Rect::new(26, 0, 80, 20);
    app
}

#[cfg(test)]
fn mouse(
    kind: crossterm::event::MouseEventKind,
    col: u16,
    row: u16,
) -> crossterm::event::MouseEvent {
    crossterm::event::MouseEvent {
        kind,
        column: col,
        row,
        modifiers: crossterm::event::KeyModifiers::empty(),
    }
}

#[cfg(test)]
fn numbered_lines_bytes(count: usize) -> Vec<u8> {
    (0..count)
        .map(|i| format!("{i:06}\r\n"))
        .collect::<String>()
        .into_bytes()
}

#[cfg(test)]
fn capture_snapshot(state: &AppState) -> crate::persist::SessionSnapshot {
    let terminal_runtimes = crate::terminal::TerminalRuntimeRegistry::new();
    crate::persist::capture(
        &state.workspaces,
        &state.terminals,
        &terminal_runtimes,
        state.active,
        state.selected,
        state.agent_panel_scope,
        state.sidebar_width,
        state.sidebar_section_split,
        state.collapsed_space_keys.clone(),
    )
}

#[cfg(test)]
fn root_layout_ratio(snapshot: &crate::persist::SessionSnapshot) -> Option<f32> {
    match &snapshot.workspaces.first()?.tabs.first()?.layout {
        crate::persist::LayoutSnapshot::Split { ratio, .. } => Some(*ratio),
        crate::persist::LayoutSnapshot::Pane(_) => None,
    }
}

#[cfg(test)]
fn unique_temp_path(name: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("herdr-{name}-{}-{nanos}", std::process::id()))
}

#[cfg(test)]
fn wait_for_file(path: &std::path::Path) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if let Ok(content) = std::fs::read_to_string(path) {
            return content;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("timed out waiting for {}", path.display());
}

#[cfg(test)]
mod floating_terminal_tests {
    use super::*;

    fn shell_path() -> String {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
    }

    fn state_for_floating_test(
        names: &[&str],
    ) -> (AppState, crate::terminal::TerminalRuntimeRegistry) {
        let mut state = state_with_workspaces(names);
        state.default_shell = shell_path();
        state.mode = Mode::Terminal;
        state.session_dirty = false;
        state.view.pane_infos = vec![crate::layout::PaneInfo {
            id: state.workspaces[0].tabs[0].root_pane,
            rect: ratatui::layout::Rect::new(0, 0, 100, 30),
            inner_rect: ratatui::layout::Rect::new(1, 1, 98, 28),
            scrollbar_rect: None,
            is_focused: true,
        }];
        (state, crate::terminal::TerminalRuntimeRegistry::new())
    }

    fn insert_root_terminal(state: &mut AppState, ws_idx: usize, cwd: std::path::PathBuf) {
        let root = state.workspaces[ws_idx].tabs[0].root_pane;
        let terminal_id = state.workspaces[ws_idx].tabs[0]
            .terminal_id(root)
            .expect("root pane has terminal")
            .clone();
        state.terminals.insert(
            terminal_id.clone(),
            crate::terminal::TerminalState::new(terminal_id, cwd),
        );
    }

    #[tokio::test]
    async fn toggle_creates_internal_floating_terminal_without_touching_tiled_layout() {
        let (mut state, mut terminal_runtimes) = state_for_floating_test(&["one"]);
        let ws_idx = state.active.unwrap();
        let active_tab = state.workspaces[ws_idx].active_tab;
        let root_pane = state.workspaces[ws_idx].tabs[active_tab].root_pane;
        let pane_count = state.workspaces[ws_idx].tabs[active_tab]
            .layout
            .pane_count();
        let tab_panes_len = state.workspaces[ws_idx].tabs[active_tab].panes.len();
        let public_numbers_len = state.workspaces[ws_idx].public_pane_numbers.len();

        state.toggle_floating_terminal(&mut terminal_runtimes);

        let ws = &state.workspaces[ws_idx];
        let floating = ws.floating_terminal().expect("floating terminal created");
        assert!(floating.visible());
        assert!(terminal_runtimes.get(floating.terminal_id()).is_some());
        assert!(state.terminals.contains_key(floating.terminal_id()));
        assert_eq!(ws.active_tab, active_tab);
        assert_eq!(ws.tabs[active_tab].root_pane, root_pane);
        assert_eq!(ws.tabs[active_tab].layout.pane_count(), pane_count);
        assert_eq!(ws.tabs[active_tab].panes.len(), tab_panes_len);
        assert!(!ws.tabs[active_tab].panes.contains_key(&floating.pane_id()));
        assert_eq!(ws.public_pane_numbers.len(), public_numbers_len);
        assert_eq!(ws.public_pane_number(floating.pane_id()), None);
        assert!(!state.session_dirty);
    }

    #[tokio::test]
    async fn repeated_toggles_reuse_same_terminal_runtime() {
        let (mut state, mut terminal_runtimes) = state_for_floating_test(&["one"]);

        state.toggle_floating_terminal(&mut terminal_runtimes);
        let first_terminal_id = state.workspaces[0]
            .floating_terminal_id()
            .expect("floating terminal id")
            .clone();
        let first_pane_id = state.workspaces[0]
            .floating_terminal_pane_id()
            .expect("floating pane id");
        assert_eq!(terminal_runtimes.len(), 1);

        state.toggle_floating_terminal(&mut terminal_runtimes);
        assert!(!state.workspaces[0].floating_terminal().unwrap().visible());
        assert_eq!(
            state.workspaces[0].floating_terminal_id(),
            Some(&first_terminal_id)
        );
        assert_eq!(
            state.workspaces[0].floating_terminal_pane_id(),
            Some(first_pane_id)
        );
        assert_eq!(terminal_runtimes.len(), 1);

        state.toggle_floating_terminal(&mut terminal_runtimes);
        assert!(state.workspaces[0].floating_terminal().unwrap().visible());
        assert_eq!(
            state.workspaces[0].floating_terminal_id(),
            Some(&first_terminal_id)
        );
        assert_eq!(
            state.workspaces[0].floating_terminal_pane_id(),
            Some(first_pane_id)
        );
        assert_eq!(terminal_runtimes.len(), 1);
        assert!(!state.session_dirty);
    }

    #[tokio::test]
    async fn toggle_show_and_hide_clear_selection_and_keep_active_layout() {
        let (mut state, mut terminal_runtimes) = state_for_floating_test(&["one"]);
        let ws_idx = state.active.unwrap();
        let active_tab = state.workspaces[ws_idx].active_tab;
        let focused = state.workspaces[ws_idx].tabs[active_tab].layout.focused();
        let pane_count = state.workspaces[ws_idx].tabs[active_tab]
            .layout
            .pane_count();

        state.mode = Mode::Navigate;
        state.selection = Some(crate::selection::Selection::anchor(focused, 0, 0, None));
        state.selection_autoscroll = Some(crate::app::state::SelectionAutoscroll {
            direction: crate::app::state::SelectionAutoscrollDirection::Down,
            last_mouse_screen_col: 1,
            last_mouse_screen_row: 1,
            inner_rect: ratatui::layout::Rect::new(0, 0, 10, 10),
        });
        state.toggle_floating_terminal(&mut terminal_runtimes);
        assert_eq!(state.mode, Mode::Terminal);
        assert!(state.selection.is_none());
        assert!(state.selection_autoscroll.is_none());

        state.selection = Some(crate::selection::Selection::anchor(focused, 0, 0, None));
        state.selection_autoscroll = Some(crate::app::state::SelectionAutoscroll {
            direction: crate::app::state::SelectionAutoscrollDirection::Up,
            last_mouse_screen_col: 1,
            last_mouse_screen_row: 1,
            inner_rect: ratatui::layout::Rect::new(0, 0, 10, 10),
        });
        state.toggle_floating_terminal(&mut terminal_runtimes);

        let ws = &state.workspaces[ws_idx];
        assert_eq!(state.mode, Mode::Terminal);
        assert!(state.selection.is_none());
        assert!(state.selection_autoscroll.is_none());
        assert_eq!(ws.active_tab, active_tab);
        assert_eq!(ws.tabs[active_tab].layout.focused(), focused);
        assert_eq!(ws.tabs[active_tab].layout.pane_count(), pane_count);
    }

    #[tokio::test]
    async fn floating_terminal_state_is_scoped_per_workspace() {
        let (mut state, mut terminal_runtimes) = state_for_floating_test(&["one", "two"]);

        state.active = Some(0);
        state.toggle_floating_terminal(&mut terminal_runtimes);
        let workspace_a_terminal = state.workspaces[0]
            .floating_terminal_id()
            .expect("workspace a floating terminal")
            .clone();
        assert!(state.workspaces[0].floating_terminal().unwrap().visible());
        assert!(state.workspaces[1].floating_terminal().is_none());

        state.active = Some(1);
        state.toggle_floating_terminal(&mut terminal_runtimes);
        let workspace_b_terminal = state.workspaces[1]
            .floating_terminal_id()
            .expect("workspace b floating terminal")
            .clone();
        assert_ne!(workspace_a_terminal, workspace_b_terminal);
        assert!(state.workspaces[0].floating_terminal().unwrap().visible());
        assert!(state.workspaces[1].floating_terminal().unwrap().visible());
        assert_eq!(terminal_runtimes.len(), 2);
    }

    #[tokio::test]
    async fn floating_terminal_starts_in_workspace_identity_cwd() {
        let (mut state, mut terminal_runtimes) = state_for_floating_test(&["one"]);
        let cwd = unique_temp_path("floating-cwd");
        std::fs::create_dir_all(&cwd).expect("create temp cwd");
        insert_root_terminal(&mut state, 0, cwd.clone());

        state.toggle_floating_terminal(&mut terminal_runtimes);

        let floating_terminal_id = state.workspaces[0]
            .floating_terminal_id()
            .expect("floating terminal id")
            .clone();
        assert_eq!(state.terminals[&floating_terminal_id].cwd, cwd);
    }

    #[tokio::test]
    async fn paste_routes_to_visible_floating_terminal_before_focused_tiled_pane() {
        let mut app = app_for_mouse_test();
        let mut ws = crate::workspace::Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let (tiled_runtime, mut tiled_rx) =
            crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        ws.tabs[0].runtimes.insert(pane_id, tiled_runtime);
        let (floating_pane_id, _floating_terminal_id) = ws.test_set_floating_terminal(true);
        let (floating_runtime, mut floating_rx) =
            crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        ws.test_runtimes.insert(floating_pane_id, floating_runtime);
        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;

        app.handle_paste("hello".to_string()).await;

        assert_eq!(floating_rx.try_recv().unwrap().as_ref(), b"hello");
        assert!(floating_rx.try_recv().is_err());
        assert!(tiled_rx.try_recv().is_err());
    }

    #[test]
    fn floating_terminal_spawn_failure_leaves_no_partial_state_or_dirty_session() {
        let (mut state, mut terminal_runtimes) = state_for_floating_test(&["one"]);
        state.default_shell = unique_temp_path("missing-shell").display().to_string();
        let terminal_count = state.terminals.len();
        let runtime_count = terminal_runtimes.len();

        state.toggle_floating_terminal(&mut terminal_runtimes);

        assert!(state.workspaces[0].floating_terminal().is_none());
        assert_eq!(state.terminals.len(), terminal_count);
        assert_eq!(terminal_runtimes.len(), runtime_count);
        assert!(!state.session_dirty);
        let toast = state.toast.expect("spawn failure toast");
        assert_eq!(toast.kind, crate::app::state::ToastKind::NeedsAttention);
        assert_eq!(toast.title, "floating terminal failed");
        assert!(toast.target.is_none());
    }
}
