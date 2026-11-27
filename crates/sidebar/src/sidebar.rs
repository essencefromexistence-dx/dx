#![allow(dead_code, unused)]
mod coding_activity_bar;
mod thread_switcher;

use acp_thread::ThreadStatus;
use action_log::DiffStats;
use agent::{ThreadStore, ZED_AGENT_ID};
use agent_client_protocol::v2::schema as acp;
use agent_settings::{AgentSettings, THREADS_LIST_MAX_WIDTH, THREADS_LIST_MIN_WIDTH};
use agent_ui::terminal_thread_metadata_store::{
    TerminalThreadMetadata, TerminalThreadMetadataStore, terminal_title_prefix,
};
use agent_ui::thread_metadata_store::{
    ThreadMetadata, ThreadMetadataStore, WorktreePaths, worktree_info_from_thread_paths,
};
use agent_ui::threads_archive_view::{
    ThreadsArchiveView, ThreadsArchiveViewEvent, format_history_entry_timestamp,
    fuzzy_match_positions,
};
use agent_ui::{
    AcpThreadImportOnboarding, Agent, AgentPanel, AgentPanelEvent, AgentThreadSource,
    ArchiveSelectedThread, CrossChannelImportOnboarding, DEFAULT_THREAD_TITLE, NewTerminalThread,
    NewThread, RemoveSelectedThread, RenameSelectedThread, TerminalId, ThreadId, ThreadImportModal,
    ThreadTitleRegenerationResult, channels_with_threads, default_agent_icon,
    default_agent_icon_path, import_threads_from_other_channels,
};
use agent_ui::{MessageEditorEvent, StateChange, thread_worktree_archive};
use audio::{Audio, AudioSettings, DxSoundEvent};
use chrono::{DateTime, Utc};
use editor::Editor;
use feature_flags::{
    AgentThreadWorktreeLabel, AgentThreadWorktreeLabelFlag, FeatureFlag, FeatureFlagAppExt as _,
};
use gpui::{
    Action as _, AnyElement, App, ClickEvent, Context, Decorations, DismissEvent, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, KeyContext, ListState, Modifiers, Pixels, Render,
    SharedString, Task, TaskExt, UpdateGlobal, WeakEntity, Window, WindowBackgroundAppearance,
    WindowHandle, linear_color_stop, linear_gradient, list, prelude::*, px,
};
use itertools::Itertools;
use language_model::LanguageModelRegistry;
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use notifications::status_toast::StatusToast;
use platform_title_bar::{SidebarWindowControls, TitleBarSettings, apply_title_bar_insets};
use project::project_settings::ProjectSettings;
use project::{
    AgentId, AgentRegistryStore, Event as ProjectEvent, Project, ProjectGroupKey, WorktreeId,
};
use recent_projects::sidebar_recent_projects::SidebarRecentProjects;
use remote::RemoteConnectionOptions;
use ui::utils::platform_title_bar_height;

use serde::{Deserialize, Serialize};
use settings::{Settings as _, SettingsStore, update_settings_file};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::mem;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use strum::IntoEnumIterator as _;
use terminal_view::terminal_panel::TerminalPanel;
use theme::{ActiveTheme, CLIENT_SIDE_DECORATION_ROUNDING};
use ui::{
    AgentThreadStatus, ButtonLike, ButtonStyle, CommonAnimationExt, ContextMenu, ContextMenuEntry,
    Divider, GradientFade, HighlightedLabel, IconButtonShape, KeyBinding, PopoverMenu,
    PopoverMenuHandle, ProjectEmptyState, ScrollAxes, Scrollbars, Tab, ThreadItem,
    ThreadItemWorktreeInfo, TintColor, Tooltip, WithScrollbar, prelude::*, render_modifiers,
    right_click_menu,
};
use unicode_segmentation::UnicodeSegmentation as _;
use util::ResultExt as _;
use util::path_list::PathList;
use util::paths::PathExt as _;
use vim_mode_setting::VimModeSetting;
use workspace::{
    AddFolderToProject, CloseWindow, FocusWorkspaceSidebar, MoveProjectDown, MoveProjectUp,
    MultiWorkspace, MultiWorkspaceEvent, NextProject, NextThread, Open, OpenMode, OpenOptions,
    OpenVisible, PreviousProject, PreviousThread, RemovalIntent, SaveIntent,
    Sidebar as WorkspaceSidebar, SidebarSide, Toast, ToggleWorkspaceSidebar, Workspace,
    WorkspaceId, WorkspaceScreenKind, notifications::NotificationId, sidebar_side_context_menu,
};

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use web_preview::web_preview_view::WebPreviewView;

use git_ui_core::worktree_labels::workspace_menu_worktree_labels;
use git_ui_core::worktree_picker::WorktreePicker;
use git_ui_core::worktree_service::{RemoteBranchName, worktree_create_targets};
use zed_actions::editor::{MoveDown, MoveUp};
use zed_actions::{
    AcpRegistry, CreateWorktree, ExtensionCategoryFilter, Extensions, NewWorktreeBranchTarget,
    OpenRecent,
};

use zed_actions::agents_sidebar::{FocusSidebarFilter, ToggleThreadSwitcher};

use crate::thread_switcher::{
    ThreadSwitcher, ThreadSwitcherEntry, ThreadSwitcherEvent, ThreadSwitcherSelection,
    ThreadSwitcherTerminalEntry, ThreadSwitcherThreadEntry,
};

#[cfg(test)]
mod sidebar_tests;

gpui::actions!(
    agents_sidebar,
    [
        /// Creates a new thread in the currently selected or active project group.
        NewThreadInGroup,
        /// Toggles between the thread list and the thread history.
        ToggleThreadHistory,
    ]
);

gpui::actions!(
    dev,
    [
        /// Dumps multi-workspace state (projects, worktrees, active threads) into a new buffer.
        DumpWorkspaceInfo,
    ]
);

const DEFAULT_WIDTH: Pixels = px(300.0);
const MIN_WIDTH: Pixels = px(200.0);
const MAX_WIDTH: Pixels = px(800.0);
const CODING_ACTIVITY_BAR_WIDTH: Pixels = px(48.0);
const SIDEBAR_SPACE_GRID_COLUMNS: usize = 3;
const SIDEBAR_SPACE_GRID_ITEMS: usize = SIDEBAR_SPACE_GRID_COLUMNS * 4;
const MAX_VISIBLE_SPACE_DOTS: usize = 7;
const MAX_SIDEBAR_GRID_SHORTCUTS: usize = 24;
const MAX_SIDEBAR_MANUAL_THREAD_ORDER: usize = 512;
const MAX_COLLAPSED_THREAD_SHORTCUTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpaceCarouselOrientation {
    Horizontal,
    Vertical,
}

#[derive(Clone, Serialize, Deserialize)]
struct SerializedSpaceLabel {
    #[serde(default)]
    workspace_id: Option<i64>,
    name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SerializedSidebarGridScreenKind {
    Editor,
    Browser,
    Terminal,
    LiquidGlass,
    Other,
}

impl From<WorkspaceScreenKind> for SerializedSidebarGridScreenKind {
    fn from(kind: WorkspaceScreenKind) -> Self {
        match kind {
            WorkspaceScreenKind::Agent => Self::Other,
            WorkspaceScreenKind::Automations => Self::Other,
            WorkspaceScreenKind::Connections => Self::Other,
            WorkspaceScreenKind::Tools => Self::Other,
            WorkspaceScreenKind::Editor => Self::Editor,
            WorkspaceScreenKind::Browser => Self::Browser,
            WorkspaceScreenKind::Terminal => Self::Terminal,
            WorkspaceScreenKind::Onboarding => Self::Other,
            WorkspaceScreenKind::Other => Self::Other,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SerializedSidebarGridAction {
    AddFolderToProject,
    OpenFile { path: PathBuf },
    OpenWebsite { url: String },
    OpenTerminalFolder { path: PathBuf },
    OpenThread { thread_id: ThreadId },
}

#[derive(Clone, Serialize, Deserialize)]
struct SerializedSidebarGridShortcut {
    screen_kind: SerializedSidebarGridScreenKind,
    #[serde(default)]
    root_path: Option<PathBuf>,
    id: String,
    icon: IconName,
    label: String,
    #[serde(default)]
    subtitle: Option<String>,
    action: SerializedSidebarGridAction,
}

impl SerializedSidebarGridShortcut {
    fn matches_context(&self, context: &SidebarGridContext) -> bool {
        self.screen_kind == context.screen_kind && self.root_path == context.root_path
    }

    fn to_grid_entry(&self) -> SidebarGridEntry {
        SidebarGridEntry {
            id: SharedString::from(format!("sidebar-grid-pinned-{}", self.id)),
            icon: self.icon,
            label: self.label.clone().into(),
            subtitle: self.subtitle.clone().map(Into::into),
            action: SidebarGridAction::from_serialized(&self.action),
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum SerializedSidebarView {
    #[default]
    ThreadList,
    #[serde(alias = "Archive")]
    History,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SidebarThreadSortMode {
    Manual,
    #[default]
    Latest,
    Oldest,
    TitleAscending,
    TitleDescending,
}

impl SidebarThreadSortMode {
    const ALL: [Self; 5] = [
        Self::Manual,
        Self::Latest,
        Self::Oldest,
        Self::TitleAscending,
        Self::TitleDescending,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Manual => "Custom",
            Self::Latest => "Latest",
            Self::Oldest => "Oldest",
            Self::TitleAscending => "A to Z",
            Self::TitleDescending => "Z to A",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Manual => IconName::ListTodo,
            Self::Latest => IconName::Clock,
            Self::Oldest => IconName::HistoryRerun,
            Self::TitleAscending => IconName::ArrowUp,
            Self::TitleDescending => IconName::ArrowDown,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct SerializedThreadIconOverride {
    thread_id: ThreadId,
    icon: IconName,
}

// Collapsed and expanded project-group state is owned by MultiWorkspace.
#[derive(Default, Clone, Serialize, Deserialize)]
struct SerializedProjectGroupKey;

#[derive(Clone, Copy)]
enum NewEntryTarget {
    LastCreatedKind,
    Terminal,
}

#[derive(Default, Serialize, Deserialize)]
struct SerializedSidebar {
    #[serde(default)]
    width: Option<f32>,
    /// Whether `width` came from the user dragging the divider.
    ///
    /// Legacy state recorded every width without this flag. A width other than
    /// the old default of 300 pixels still identifies a manual resize. Only
    /// that ambiguous default falls back to `agent.threads_sidebar.default_width`.
    #[serde(default)]
    width_set_by_user: bool,
    #[serde(default)]
    collapsed_groups: Vec<SerializedProjectGroupKey>,
    #[serde(default)]
    expanded_groups: Vec<(SerializedProjectGroupKey, usize)>,
    #[serde(default)]
    space_labels: Vec<SerializedSpaceLabel>,
    #[serde(default)]
    space_order: Vec<i64>,
    #[serde(default = "default_next_space_number")]
    next_space_number: usize,
    #[serde(default)]
    active_view: SerializedSidebarView,
    #[serde(default)]
    activity_bar_expanded: bool,
    #[serde(default)]
    grid_shortcuts: Vec<SerializedSidebarGridShortcut>,
    #[serde(default)]
    hidden_grid_entry_ids: Vec<String>,
    #[serde(default)]
    thread_sort_mode: SidebarThreadSortMode,
    #[serde(default)]
    manual_thread_order: Vec<ThreadId>,
    #[serde(default)]
    thread_icon_overrides: Vec<SerializedThreadIconOverride>,
}

fn default_next_space_number() -> usize {
    1
}

#[derive(Debug, Default)]
enum SidebarView {
    #[default]
    ThreadList,
    Archive(Entity<ThreadsArchiveView>),
}

enum ArchiveWorktreeOutcome {
    Success,
    Cancelled,
}

#[derive(Clone, Debug)]
enum ActiveEntry {
    Thread {
        thread_id: agent_ui::ThreadId,
        /// Stable remote identifier, used for matching when thread_id
        /// differs (e.g. after cross-window activation creates a new
        /// local ThreadId).
        session_id: Option<acp::SessionId>,
        workspace: Entity<Workspace>,
    },
    Terminal {
        terminal_id: TerminalId,
        workspace: Entity<Workspace>,
    },
}

impl ActiveEntry {
    fn workspace(&self) -> &Entity<Workspace> {
        match self {
            ActiveEntry::Thread { workspace, .. } | ActiveEntry::Terminal { workspace, .. } => {
                workspace
            }
        }
    }

    fn is_active_thread(&self, thread_id: &agent_ui::ThreadId) -> bool {
        matches!(self, ActiveEntry::Thread { thread_id: active_thread_id, .. } if active_thread_id == thread_id)
    }

    fn is_active_terminal(&self, terminal_id: TerminalId) -> bool {
        matches!(self, ActiveEntry::Terminal { terminal_id: active_terminal_id, .. } if *active_terminal_id == terminal_id)
    }

    fn matches_entry(&self, entry: &ListEntry) -> bool {
        match (self, entry) {
            (
                ActiveEntry::Thread {
                    thread_id,
                    session_id,
                    ..
                },
                ListEntry::Thread(thread),
            ) => {
                *thread_id == thread.metadata.thread_id
                    || session_id
                        .as_ref()
                        .zip(thread.metadata.session_id.as_ref())
                        .is_some_and(|(a, b)| a == b)
            }
            (ActiveEntry::Terminal { terminal_id, .. }, ListEntry::Terminal(terminal)) => {
                *terminal_id == terminal.metadata.terminal_id
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct ActiveThreadInfo {
    session_id: acp::SessionId,
    title: SharedString,
    status: AgentThreadStatus,
    icon: IconName,
    icon_from_external_svg: Option<SharedString>,
    is_background: bool,
    is_title_generating: bool,
    diff_stats: DiffStats,
}

#[derive(Clone)]
enum ThreadEntryWorkspace {
    Open(Entity<Workspace>),
    Closed {
        /// The paths this entry uses (may point to linked worktrees).
        folder_paths: PathList,
        /// The project group this entry belongs to.
        project_group_key: ProjectGroupKey,
    },
}

/// If the title begins with a decorative prefix (such as a leading emoji,
/// spinner glyph, or symbol the agent prefixed the title with), splits that
/// prefix off so a single representative glyph can be displayed in place of the
/// entry's icon.
fn split_leading_icon_char(
    title: &SharedString,
    highlight_positions: &[usize],
) -> Option<(SharedString, SharedString, Vec<usize>)> {
    let prefix = terminal_title_prefix(title)?;
    let icon_char = pick_icon_glyph(prefix)?;

    let stripped_len = prefix.len();
    let trimmed_title = &title[stripped_len..];
    if trimmed_title.is_empty() {
        return None;
    }

    let adjusted_positions = highlight_positions
        .iter()
        .filter(|&&position| position >= stripped_len)
        .map(|&position| position - stripped_len)
        .collect();

    Some((
        icon_char,
        trimmed_title.to_string().into(),
        adjusted_positions,
    ))
}

/// Picks a single glyph to render as the icon from a detected title prefix.
///
/// We only ever show one glyph, so this makes a best effort to choose a
/// meaningful one by glancing at the leading characters of the prefix:
/// runs of `.` are condensed into a single ellipsis, surrounding ASCII brackets
/// are stripped (so `[!]` yields `!`), and a leading run of the same character
/// is collapsed (so `>>>` yields `>`). The result is the first grapheme cluster
/// of whatever remains, keeping multi-codepoint emoji intact.
fn pick_icon_glyph(prefix: &str) -> Option<SharedString> {
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return None;
    }

    // Strip a single pair of surrounding ASCII brackets, e.g. `[!]` -> `!`.
    let unwrapped = match prefix.chars().next() {
        Some('[') => prefix.strip_prefix('[').and_then(|s| s.strip_suffix(']')),
        Some('(') => prefix.strip_prefix('(').and_then(|s| s.strip_suffix(')')),
        Some('{') => prefix.strip_prefix('{').and_then(|s| s.strip_suffix('}')),
        Some('<') => prefix.strip_prefix('<').and_then(|s| s.strip_suffix('>')),
        _ => None,
    };
    let prefix = unwrapped
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(prefix);

    // Condense a leading run of dots (`...`) into a single ellipsis.
    if prefix.starts_with("..") {
        return Some("\u{2026}".into());
    }

    // Take the first grapheme cluster so multi-codepoint emoji stay intact.
    let first_grapheme = prefix.graphemes(true).next()?;
    if first_grapheme.trim().is_empty() {
        return None;
    }

    Some(first_grapheme.to_string().into())
}

fn draft_display_label_for_thread_metadata(
    metadata: &ThreadMetadata,
    workspace: &ThreadEntryWorkspace,
    cx: &App,
) -> Option<(SharedString, DraftKind)> {
    let workspace = match workspace {
        ThreadEntryWorkspace::Open(workspace) => Some(workspace),
        ThreadEntryWorkspace::Closed { .. } => None,
    };

    if let Some(label) =
        agent_ui::draft_prompt_store::display_label_for_draft(workspace, metadata.thread_id, cx)
    {
        return Some((label, DraftKind::WithContent));
    }

    let placeholder = agent_ui::draft_prompt_store::empty_draft_placeholder_label(
        workspace,
        &metadata.agent_id,
        cx,
    );
    Some((placeholder, DraftKind::Empty))
}

fn thread_metadata_would_render_sidebar_row(
    metadata: &ThreadMetadata,
    workspace: &ThreadEntryWorkspace,
    cx: &App,
) -> bool {
    if !metadata.is_draft() {
        return true;
    }

    draft_display_label_for_thread_metadata(metadata, workspace, cx).is_some()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DraftKind {
    WithContent,
    Empty,
}

#[derive(Clone)]
struct ThreadEntry {
    metadata: ThreadMetadata,
    icon: IconName,
    icon_from_external_svg: Option<SharedString>,
    status: AgentThreadStatus,
    workspace: ThreadEntryWorkspace,
    is_live: bool,
    is_background: bool,
    is_title_generating: bool,
    draft: Option<DraftKind>,
    highlight_positions: Vec<usize>,
    worktrees: Vec<ThreadItemWorktreeInfo>,
    diff_stats: DiffStats,
}

#[derive(Clone)]
struct TerminalEntry {
    metadata: TerminalThreadMetadata,
    workspace: ThreadEntryWorkspace,
    worktrees: Vec<ThreadItemWorktreeInfo>,
    has_notification: bool,
    highlight_positions: Vec<usize>,
}

impl ThreadEntry {
    /// Updates this thread entry with active thread information.
    ///
    /// The existing [`ThreadEntry`] was likely deserialized from the database
    /// but if we have a correspond thread already loaded we want to apply the
    /// live information.
    fn apply_active_info(&mut self, info: &ActiveThreadInfo) {
        self.metadata.title = Some(info.title.clone());
        self.status = info.status;
        self.icon = info.icon;
        self.icon_from_external_svg = info.icon_from_external_svg.clone();
        self.is_live = true;
        self.is_background = info.is_background;
        self.is_title_generating = info.is_title_generating;
        self.diff_stats = info.diff_stats;
    }
}

#[derive(Clone)]
enum ListEntry {
    ProjectHeader {
        key: ProjectGroupKey,
        label: SharedString,
        highlight_positions: Vec<usize>,
        has_running_threads: bool,
        waiting_thread_count: usize,
        has_notifications: bool,
        is_active: bool,
        has_threads: bool,
    },
    Thread(Arc<ThreadEntry>),
    Terminal(TerminalEntry),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenameTarget {
    Thread(ThreadId),
    Terminal(TerminalId),
}

impl RenameTarget {
    fn from_entry(entry: &ListEntry) -> Option<(Self, SharedString)> {
        match entry {
            ListEntry::Thread(thread) => Some((
                Self::Thread(thread.metadata.thread_id),
                thread.metadata.display_title(),
            )),
            ListEntry::Terminal(terminal) => Some((
                Self::Terminal(terminal.metadata.terminal_id),
                terminal.metadata.editable_title(),
            )),
            ListEntry::ProjectHeader { .. } => None,
        }
    }
}

#[derive(Clone)]
enum ActivatableEntry {
    Thread {
        metadata: ThreadMetadata,
    },
    Terminal {
        metadata: TerminalThreadMetadata,
        workspace: ThreadEntryWorkspace,
    },
}

impl ActivatableEntry {
    fn from_list_entry(entry: &ListEntry) -> Option<Self> {
        match entry {
            ListEntry::Thread(thread) => Some(Self::Thread {
                metadata: thread.metadata.clone(),
            }),
            ListEntry::Terminal(terminal) => Some(Self::Terminal {
                metadata: terminal.metadata.clone(),
                workspace: terminal.workspace.clone(),
            }),
            ListEntry::ProjectHeader { .. } => None,
        }
    }
}

#[cfg(test)]
impl ListEntry {
    fn session_id(&self) -> Option<&acp::SessionId> {
        match self {
            ListEntry::Thread(thread_entry) => thread_entry.metadata.session_id.as_ref(),
            ListEntry::Terminal(_) | ListEntry::ProjectHeader { .. } => None,
        }
    }

    fn reachable_workspaces<'a>(
        &'a self,
        multi_workspace: &'a workspace::MultiWorkspace,
        cx: &'a App,
    ) -> Vec<Entity<Workspace>> {
        match self {
            ListEntry::Thread(thread) => match &thread.workspace {
                ThreadEntryWorkspace::Open(ws) => vec![ws.clone()],
                ThreadEntryWorkspace::Closed { .. } => Vec::new(),
            },
            ListEntry::Terminal(terminal) => match &terminal.workspace {
                ThreadEntryWorkspace::Open(workspace) => vec![workspace.clone()],
                ThreadEntryWorkspace::Closed { .. } => Vec::new(),
            },
            ListEntry::ProjectHeader { key, .. } => multi_workspace
                .workspaces_for_project_group(key, cx)
                .cloned()
                .collect(),
        }
    }
}

impl From<ThreadEntry> for ListEntry {
    fn from(thread: ThreadEntry) -> Self {
        ListEntry::Thread(Arc::new(thread))
    }
}

impl From<TerminalEntry> for ListEntry {
    fn from(terminal: TerminalEntry) -> Self {
        ListEntry::Terminal(terminal)
    }
}

#[derive(Default)]
struct SidebarContents {
    entries: Vec<ListEntry>,
    notified_threads: HashSet<agent_ui::ThreadId>,
    notified_terminals: HashSet<TerminalId>,
    project_header_indices: Vec<usize>,
    has_open_projects: bool,
}

#[derive(Clone)]
struct SpaceEntry {
    workspace_id: WorkspaceId,
    label: SharedString,
    path_summary: SharedString,
}

#[derive(Clone)]
struct DraggedSidebarSpace {
    workspace_id: WorkspaceId,
}

impl Render for DraggedSidebarSpace {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

#[derive(Clone)]
struct DraggedSidebarThread {
    thread_id: ThreadId,
    icon: IconName,
    label: SharedString,
    subtitle: Option<SharedString>,
}

#[derive(Clone)]
struct DraggedSidebarGridEntry {
    id: SharedString,
    icon: IconName,
    label: SharedString,
    subtitle: Option<SharedString>,
    action: SidebarGridAction,
}

impl Render for DraggedSidebarGridEntry {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("dragged-sidebar-grid-entry")
            .w(px(72.0))
            .h(px(52.0))
            .flex_shrink_0()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .bg(cx.theme().colors().elevated_surface_background)
            .px_1p5()
            .gap_1()
            .items_center()
            .justify_center()
            .shadow_sm()
            .child(
                Icon::new(self.icon)
                    .size(IconSize::Medium)
                    .color(Color::Default),
            )
            .child(
                Label::new(self.label.clone())
                    .size(LabelSize::Small)
                    .color(Color::Default)
                    .truncate(),
            )
    }
}

impl Render for DraggedSidebarThread {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("dragged-sidebar-thread")
            .items_center()
            .gap_2()
            .w(px(236.0))
            .min_h(px(44.0))
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().elevated_surface_background)
            .p_2()
            .shadow_sm()
            .child(
                Icon::new(self.icon)
                    .size(IconSize::Small)
                    .color(Color::Default),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        Label::new(self.label.clone())
                            .size(LabelSize::Small)
                            .color(Color::Default)
                            .truncate(),
                    )
                    .when_some(self.subtitle.clone(), |this, subtitle| {
                        this.child(
                            Label::new(subtitle)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate(),
                        )
                    }),
            )
    }
}

struct ThreadIconPickerMenu {
    sidebar: WeakEntity<Sidebar>,
    thread_id: ThreadId,
    selected_icon: IconName,
    focus_handle: FocusHandle,
}

impl Focusable for ThreadIconPickerMenu {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for ThreadIconPickerMenu {}

impl Render for ThreadIconPickerMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        const THREAD_ICON_PICKER_COLUMNS: u16 = 9;

        let icons = IconName::iter().collect::<Vec<_>>();
        v_flex()
            .id("thread-icon-picker-grid")
            .track_focus(&self.focus_handle)
            .w(px(228.0))
            .max_h_64()
            .overflow_y_scroll()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().elevated_surface_background)
            .p_1p5()
            .child(
                h_flex()
                    .id("thread-icon-picker-header")
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        Label::new("Choose Icons for your Chat")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .child(
                        IconButton::new("thread-icon-picker-close", IconName::Close)
                            .shape(IconButtonShape::Square)
                            .icon_size(IconSize::XSmall)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text("Close Icon Picker"))
                            .on_click(cx.listener(|_, _, _window, cx| {
                                cx.emit(DismissEvent);
                            })),
                    ),
            )
            .child(
                div()
                    .id("thread-icon-picker-grid-icons")
                    .grid()
                    .grid_cols(THREAD_ICON_PICKER_COLUMNS)
                    .gap_1()
                    .children(icons.into_iter().map(|icon_name| {
                        div().flex().items_center().justify_center().child(
                            IconButton::new(
                                format!("thread-icon-picker-grid-icon-{icon_name:?}"),
                                icon_name,
                            )
                            .shape(IconButtonShape::Square)
                            .icon_size(IconSize::Small)
                            .toggle_state(icon_name == self.selected_icon)
                            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                            .on_click(cx.listener(
                                move |this, _, _window, cx| {
                                    this.sidebar
                                        .update(cx, |sidebar, cx| {
                                            sidebar
                                                .thread_icon_overrides
                                                .insert(this.thread_id, icon_name);
                                            for shortcut in &mut sidebar.grid_shortcuts {
                                                if matches!(
                                                    &shortcut.action,
                                                    SerializedSidebarGridAction::OpenThread {
                                                        thread_id
                                                    } if *thread_id == this.thread_id
                                                ) {
                                                    shortcut.icon = icon_name;
                                                }
                                            }
                                            sidebar.grid_entry_cache.borrow_mut().clear();
                                            sidebar.update_entries(cx);
                                            sidebar.serialize(cx);
                                            cx.notify();
                                        })
                                        .ok();
                                    cx.emit(DismissEvent);
                                },
                            )),
                        )
                    })),
            )
    }
}

#[derive(Clone)]
enum SidebarGridAction {
    AddFolderToProject,
    OpenFile(PathBuf),
    OpenWebsite(SharedString),
    OpenTerminalFolder(PathBuf),
    OpenThread(ThreadId),
}

impl SidebarGridAction {
    fn from_serialized(action: &SerializedSidebarGridAction) -> Self {
        match action {
            SerializedSidebarGridAction::AddFolderToProject => Self::AddFolderToProject,
            SerializedSidebarGridAction::OpenFile { path } => Self::OpenFile(path.clone()),
            SerializedSidebarGridAction::OpenWebsite { url } => {
                Self::OpenWebsite(url.clone().into())
            }
            SerializedSidebarGridAction::OpenTerminalFolder { path } => {
                Self::OpenTerminalFolder(path.clone())
            }
            SerializedSidebarGridAction::OpenThread { thread_id } => Self::OpenThread(*thread_id),
        }
    }

    fn to_serialized(&self) -> SerializedSidebarGridAction {
        match self {
            Self::AddFolderToProject => SerializedSidebarGridAction::AddFolderToProject,
            Self::OpenFile(path) => SerializedSidebarGridAction::OpenFile { path: path.clone() },
            Self::OpenWebsite(url) => SerializedSidebarGridAction::OpenWebsite {
                url: url.to_string(),
            },
            Self::OpenTerminalFolder(path) => {
                SerializedSidebarGridAction::OpenTerminalFolder { path: path.clone() }
            }
            Self::OpenThread(thread_id) => SerializedSidebarGridAction::OpenThread {
                thread_id: *thread_id,
            },
        }
    }

    fn dedupe_key(&self) -> String {
        match self {
            Self::AddFolderToProject => "add-folder".to_string(),
            Self::OpenFile(path) => format!("file:{}", path.display()),
            Self::OpenWebsite(url) => format!("web:{}", url.as_ref()),
            Self::OpenTerminalFolder(path) => format!("terminal:{}", path.display()),
            Self::OpenThread(thread_id) => format!("thread:{}", thread_id.to_key_string()),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SidebarGridContext {
    screen_kind: SerializedSidebarGridScreenKind,
    root_path: Option<PathBuf>,
}

#[derive(Clone)]
struct SidebarGridEntry {
    id: SharedString,
    icon: IconName,
    label: SharedString,
    subtitle: Option<SharedString>,
    action: SidebarGridAction,
}

/// Identity-and-layout key for a [`ListEntry`] used to preserve measured list items
/// across rebuilds. Equal shapes must render to the same height; add any new
/// height-affecting state here.
#[derive(Debug, PartialEq, Eq)]
enum EntryShape {
    ProjectHeader {
        key: ProjectGroupKey,
        // Toggles the "No threads yet" empty-state row when not collapsed.
        has_threads: bool,
        // Determines whether the "No threads yet" row is rendered (only shown when
        // `!is_collapsed && !has_threads`).
        is_collapsed: bool,
    },
    Thread(ThreadId),
    Terminal(TerminalId),
}

impl SidebarContents {
    fn is_thread_notified(&self, thread_id: &agent_ui::ThreadId) -> bool {
        self.notified_threads.contains(thread_id)
    }

    fn is_terminal_notified(&self, terminal_id: TerminalId) -> bool {
        self.notified_terminals.contains(&terminal_id)
    }
}

// TODO: The mapping from workspace root paths to git repositories needs a
// unified approach across the codebase: this function, `AgentPanel::classify_worktrees`,
// thread persistence (which PathList is saved to the database), and thread
// querying (which PathList is used to read threads back). All of these need
// to agree on how repos are resolved for a given workspace, especially in
// multi-root and nested-repo configurations.
fn root_repository_snapshots(
    workspace: &Entity<Workspace>,
    cx: &App,
) -> impl Iterator<Item = project::git_store::RepositorySnapshot> {
    let path_list = workspace_path_list(workspace, cx);
    let project = workspace.read(cx).project().read(cx);
    project.repositories(cx).values().filter_map(move |repo| {
        let snapshot = repo.read(cx).snapshot();
        let is_root = path_list
            .paths()
            .iter()
            .any(|p| p.as_path() == snapshot.work_directory_abs_path.as_ref());
        is_root.then_some(snapshot)
    })
}

fn workspace_path_list(workspace: &Entity<Workspace>, cx: &App) -> PathList {
    PathList::new(&workspace.read(cx).root_paths(cx))
}

fn find_workspace_for_thread(
    multi_workspace: &MultiWorkspace,
    thread: &ThreadMetadata,
    cx: &App,
) -> Option<Entity<Workspace>> {
    multi_workspace
        .workspaces()
        .find(|workspace| {
            if workspace_path_list(workspace, cx) != *thread.folder_paths() {
                return false;
            }

            thread.matches_remote_connection(
                workspace
                    .read(cx)
                    .project()
                    .read(cx)
                    .remote_connection_options(cx),
            )
        })
        .cloned()
}

fn linked_worktree_path_lists_for_workspaces(
    workspaces: &[Entity<Workspace>],
    cx: &App,
) -> Vec<PathList> {
    let mut linked_worktree_paths = Vec::new();
    for workspace in workspaces {
        if workspace.read(cx).visible_worktrees(cx).count() != 1 {
            continue;
        }
        for snapshot in root_repository_snapshots(workspace, cx) {
            linked_worktree_paths.extend(
                snapshot.linked_worktrees().iter().map(|linked_worktree| {
                    PathList::new(std::slice::from_ref(&linked_worktree.path))
                }),
            );
        }
    }

    linked_worktree_paths.sort_by(|a, b| a.paths()[0].cmp(&b.paths()[0]));
    linked_worktree_paths
}

fn workspace_has_terminal_metadata_except(
    workspace: &Entity<Workspace>,
    except_terminal_id: Option<TerminalId>,
    cx: &App,
) -> bool {
    let Some(store) = TerminalThreadMetadataStore::try_global(cx) else {
        return false;
    };
    let path_list = workspace_path_list(workspace, cx);
    let remote_connection = workspace
        .read(cx)
        .project()
        .read(cx)
        .remote_connection_options(cx);
    store
        .read(cx)
        .entries_for_path(&path_list, remote_connection)
        .any(|terminal| except_terminal_id != Some(terminal.terminal_id))
}

fn legacy_delta_main_paths(worktree_paths: &WorktreePaths) -> Option<PathList> {
    let legacy_main_path = |main_path: &PathBuf, folder_path: &PathBuf| {
        let clone = worktree_paths.delta_clone(folder_path)?;
        let legacy_main_path =
            project::repo_identity_path(&clone.path, util::paths::PathStyle::local());
        (legacy_main_path != main_path.as_path()).then(|| legacy_main_path.to_path_buf())
    };
    worktree_paths
        .ordered_pairs()
        .any(|(main_path, folder_path)| legacy_main_path(main_path, folder_path).is_some())
        .then(|| {
            PathList::new(
                &worktree_paths
                    .ordered_pairs()
                    .map(|(main_path, folder_path)| {
                        legacy_main_path(main_path, folder_path)
                            .unwrap_or_else(|| main_path.clone())
                    })
                    .collect::<Vec<_>>(),
            )
        })
}

fn regroup_unused_legacy_delta_project_groups(
    multi_workspace: &Entity<MultiWorkspace>,
    cx: &mut App,
) {
    let thread_store = ThreadMetadataStore::global(cx);
    let terminal_store = TerminalThreadMetadataStore::global(cx);
    // Before both stores load, every legacy header looks unused and would be replaced.
    if !thread_store.read(cx).is_loaded() || !terminal_store.read(cx).is_loaded() {
        return;
    }
    let regrouped = {
        let multi_workspace = multi_workspace.read(cx);
        let thread_store = thread_store.read(cx);
        let terminal_store = terminal_store.read(cx);
        let unused_keys = multi_workspace
            .project_group_keys()
            .into_iter()
            .filter(|key| {
                key.host().is_none()
                    && multi_workspace
                        .workspaces_for_project_group(key, cx)
                        .next()
                        .is_none()
                    && thread_store
                        .entries_for_main_worktree_path(key.path_list(), None)
                        .next()
                        .is_none()
                    && terminal_store
                        .entries_for_main_worktree_path(key.path_list(), None)
                        .next()
                        .is_none()
            })
            .collect::<Vec<_>>();
        if unused_keys.is_empty() {
            return;
        }
        let mut group_paths_by_legacy_paths = HashMap::<PathList, Vec<PathList>>::default();
        let saved_paths = thread_store
            .entries()
            .filter(|thread| thread.remote_connection.is_none() && !thread.archived)
            .map(|thread| &thread.worktree_paths)
            .chain(
                terminal_store
                    .entries()
                    .filter(|terminal| terminal.remote_connection.is_none())
                    .map(|terminal| &terminal.worktree_paths),
            )
            .filter_map(|worktree_paths| {
                Some((
                    legacy_delta_main_paths(worktree_paths)?,
                    worktree_paths.main_worktree_path_list().clone(),
                ))
            });
        let open_paths = multi_workspace
            .workspaces()
            .filter(|workspace| workspace.read(cx).project().read(cx).is_local())
            .map(|workspace| {
                (
                    git_project_group_key(workspace, cx).path_list().clone(),
                    workspace.read(cx).project_group_key(cx).path_list().clone(),
                )
            })
            .filter(|(git_paths, group_paths)| git_paths != group_paths);
        for (legacy_paths, group_paths) in saved_paths.chain(open_paths) {
            let group_paths_for_legacy_paths =
                group_paths_by_legacy_paths.entry(legacy_paths).or_default();
            if !group_paths_for_legacy_paths.contains(&group_paths) {
                group_paths_for_legacy_paths.push(group_paths);
            }
        }
        unused_keys
            .into_iter()
            .filter_map(|key| {
                let group_paths = group_paths_by_legacy_paths.get(key.path_list())?;
                let mut group_keys = group_paths
                    .iter()
                    .map(|group_paths| ProjectGroupKey::new(None, group_paths.clone()))
                    .collect::<Vec<_>>();
                group_keys.sort_by(|a, b| a.path_list().paths().cmp(b.path_list().paths()));
                Some((key, group_keys))
            })
            .collect::<Vec<_>>()
    };
    if regrouped.is_empty() {
        return;
    }
    multi_workspace.update(cx, |multi_workspace, cx| {
        for (legacy_key, group_keys) in regrouped {
            multi_workspace.replace_project_group(&legacy_key, group_keys, cx);
        }
    });
}

fn git_project_group_key(workspace: &Entity<Workspace>, cx: &App) -> ProjectGroupKey {
    let project = workspace.read(cx).project().read(cx);
    ProjectGroupKey::from_worktree_paths(
        &project.git_worktree_paths(cx),
        project.remote_connection_options(cx).cloned(),
    )
}

fn worktree_creation_base_workspaces(
    project_group_key: &ProjectGroupKey,
    active_workspace: Option<&Entity<Workspace>>,
    open_workspaces: &[Entity<Workspace>],
    cx: &App,
) -> Vec<(Entity<Workspace>, bool)> {
    let mut git_project_group_keys = Vec::new();
    let mut base_workspaces = Vec::new();
    if let Some(active_workspace) =
        active_workspace.filter(|workspace| open_workspaces.contains(workspace))
    {
        git_project_group_keys.push(git_project_group_key(active_workspace, cx));
        base_workspaces.push(active_workspace.clone());
    } else {
        for workspace in open_workspaces {
            let git_project_group_key = git_project_group_key(workspace, cx);
            if !git_project_group_keys.contains(&git_project_group_key) {
                git_project_group_keys.push(git_project_group_key);
                base_workspaces.push(workspace.clone());
            }
        }
    }
    let names_every_base_workspace = base_workspaces.len() > 1;
    base_workspaces
        .into_iter()
        .zip(git_project_group_keys)
        .map(|(base_workspace, git_project_group_key)| {
            let is_named =
                names_every_base_workspace || git_project_group_key != *project_group_key;
            (base_workspace, is_named)
        })
        .collect()
}

fn root_paths_tooltip(root_paths: impl IntoIterator<Item = impl AsRef<Path>>) -> SharedString {
    root_paths
        .into_iter()
        .map(|root_path| root_path.as_ref().compact().to_string_lossy().into_owned())
        .join("\n")
        .into()
}

// Enter runs an entry's handler while the menu is being updated, so dismissing it directly would panic.
fn defer_menu_dismissal(menu: &WeakEntity<ContextMenu>, window: &mut Window, cx: &mut App) {
    let menu = menu.clone();
    window.defer(cx, move |_, cx| {
        menu.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
    });
}

fn worktree_picker_workspace(
    multi_workspace: &MultiWorkspace,
    project_group_key: &ProjectGroupKey,
    cx: &App,
) -> Option<Entity<Workspace>> {
    if !ProjectSettings::get_global(cx).git.enabled.status {
        return None;
    }
    let has_worktree_picker = |workspace: &Entity<Workspace>| {
        let project = workspace.read(cx).project().read(cx);
        !project.is_via_collab()
            && !project.is_disconnected(cx)
            && project.active_repository(cx).is_some()
    };
    multi_workspace
        .last_active_workspace_for_group(project_group_key, cx)
        .filter(&has_worktree_picker)
        .or_else(|| {
            multi_workspace
                .workspaces_for_project_group(project_group_key, cx)
                .find(|workspace| has_worktree_picker(workspace))
                .cloned()
        })
}

fn open_worktree_picker(
    multi_workspace: &WeakEntity<MultiWorkspace>,
    project_group_key: &ProjectGroupKey,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(multi_workspace) = multi_workspace.upgrade() else {
        return;
    };
    let Some(workspace) =
        worktree_picker_workspace(multi_workspace.read(cx), project_group_key, cx)
    else {
        return;
    };
    multi_workspace.update(cx, |multi_workspace, cx| {
        if multi_workspace.workspace() != &workspace {
            multi_workspace.activate(workspace.clone(), None, window, cx);
        }
    });
    workspace.update(cx, |workspace, cx| {
        if workspace.active_modal::<WorktreePicker>(cx).is_some() {
            workspace.hide_modal(window, cx);
        }
        let project = workspace.project().clone();
        let workspace_handle = workspace.weak_handle();
        let focused_dock = workspace.focused_dock_position(window, cx);
        workspace.toggle_modal(window, cx, |window, cx| {
            WorktreePicker::new_modal(project, workspace_handle, focused_dock, window, cx)
        });
    });
}

fn apply_worktree_label_mode(
    mut worktrees: Vec<ThreadItemWorktreeInfo>,
    mode: AgentThreadWorktreeLabel,
) -> Vec<ThreadItemWorktreeInfo> {
    match mode {
        AgentThreadWorktreeLabel::Both => {}
        AgentThreadWorktreeLabel::Worktree => {
            for wt in &mut worktrees {
                wt.branch_name = None;
            }
        }
        AgentThreadWorktreeLabel::Branch => {
            for wt in &mut worktrees {
                // Fall back to showing the worktree name when no branch is
                // known; an empty chip would be worse than a mismatched icon.
                if wt.branch_name.is_some() {
                    wt.worktree_name = None;
                }
            }
        }
    }
    worktrees
}

/// Shows a [`RemoteConnectionModal`] on the given workspace and establishes
/// an SSH connection. Suitable for passing to
/// [`MultiWorkspace::find_or_create_workspace`] as the `connect_remote`
/// argument.
fn connect_remote(
    modal_workspace: Entity<Workspace>,
    connection_options: RemoteConnectionOptions,
    window: &mut Window,
    cx: &mut Context<MultiWorkspace>,
) -> gpui::Task<anyhow::Result<Option<Entity<remote::RemoteClient>>>> {
    remote_connection::connect_with_modal(&modal_workspace, connection_options, window, cx)
}

// Per-project-group cache of the remote default branch, used to populate the
// "Create New Worktree" submenu without doing git I/O while the menu is open.
enum DefaultBranchCache {
    Pending,
    Resolved(Option<RemoteBranchName>),
}

// Mirrors the behavior of the worktree picker's "Create new worktree" entries.
fn create_worktree_in_workspace(
    workspace: &Entity<Workspace>,
    branch_target: NewWorktreeBranchTarget,
    window: &mut Window,
    cx: &mut App,
) {
    workspace.update(cx, |workspace, cx| {
        let focused_dock = workspace.focused_dock_position(window, cx);
        git_ui_core::worktree_service::handle_create_worktree(
            workspace,
            &CreateWorktree {
                worktree_name: None,
                branch_target,
            },
            window,
            focused_dock,
            cx,
        );
    });
}

/// The sidebar re-derives its entire entry list from scratch on every
/// change via `update_entries` → `rebuild_contents`. Avoid adding
/// incremental or inter-event coordination state — if something can
/// be computed from the current world state, compute it in the rebuild.
pub struct Sidebar {
    multi_workspace: WeakEntity<MultiWorkspace>,
    active_workspace: Option<Entity<Workspace>>,
    width: Pixels,
    /// Whether `width` came from the user rather than from
    /// `agent.threads_sidebar.default_width`. Only a user-chosen width is persisted, so
    /// that changing the setting is not overridden by a width the user never
    /// picked. Serialization runs on many triggers besides resizing.
    width_set_by_user: bool,
    focus_handle: FocusHandle,
    filter_editor: Entity<Editor>,
    thread_rename_editor: Entity<Editor>,
    list_state: ListState,
    contents: SidebarContents,
    /// The index of the list item that currently has the keyboard focus
    ///
    /// Note: This is NOT the same as the active item.
    selection: Option<usize>,
    /// Tracks which sidebar entry is currently active (highlighted).
    active_entry: Option<ActiveEntry>,
    hovered_thread_index: Option<usize>,
    rename_target: Option<RenameTarget>,
    renaming_grid_shortcut_id: Option<String>,
    /// Threads in the database-backed regeneration path need their own loading
    /// state because they do not have a live `agent::Thread` to report it.
    regenerating_titles: HashSet<ThreadId>,
    /// Starting a rename must seed the current title into the title editor,
    /// so this prevents that BufferEdited event from being interpreted as user input.
    suppress_next_rename_edit: bool,

    /// Updated only in response to explicit user actions (clicking a
    /// thread, confirming in the thread switcher, etc.) — never from
    /// background data changes. Used to sort the thread switcher popup.
    thread_last_accessed: HashMap<ThreadId, DateTime<Utc>>,
    terminal_last_accessed: HashMap<TerminalId, DateTime<Utc>>,
    thread_switcher: Option<Entity<ThreadSwitcher>>,
    _thread_switcher_subscriptions: Vec<gpui::Subscription>,
    pending_thread_activation: Option<agent_ui::ThreadId>,
    /// Persists live thread statuses across rebuilds so that Running→Completed
    /// transitions can be detected even when the group is collapsed (and
    /// thread entries are not present in the list).
    live_thread_statuses: HashMap<acp::SessionId, (AgentThreadStatus, ThreadId)>,
    /// Remembers whether each draft last rendered as empty or with content so
    /// that when a draft that was empty gains content again, we refresh
    /// its interaction time.
    draft_kinds: HashMap<ThreadId, DraftKind>,
    view: SidebarView,
    restoring_tasks: HashMap<ThreadId, Task<()>>,
    space_labels: HashMap<WorkspaceId, SharedString>,
    space_order: Vec<WorkspaceId>,
    space_entries: Vec<SpaceEntry>,
    active_space_id: Option<WorkspaceId>,
    next_space_number: usize,
    space_page_start: usize,
    activity_bar_expanded: bool,
    grid_shortcuts: Vec<SerializedSidebarGridShortcut>,
    hidden_grid_entry_ids: Vec<String>,
    thread_sort_mode: SidebarThreadSortMode,
    manual_thread_order: Vec<ThreadId>,
    thread_icon_overrides: HashMap<ThreadId, IconName>,
    thread_icon_picker_handles: RefCell<HashMap<ThreadId, PopoverMenuHandle<ThreadIconPickerMenu>>>,
    thread_more_menu_handles: RefCell<HashMap<ThreadId, PopoverMenuHandle<ContextMenu>>>,
    grid_entry_cache:
        RefCell<HashMap<(WorkspaceScreenKind, Option<PathBuf>), Vec<SidebarGridEntry>>>,
    recent_projects_popover_handle: PopoverMenuHandle<SidebarRecentProjects>,
    project_header_menu_handles: HashMap<usize, PopoverMenuHandle<ContextMenu>>,
    project_header_new_thread_menu_handles: HashMap<usize, PopoverMenuHandle<ContextMenu>>,
    worktree_default_branches: HashMap<ProjectGroupKey, DefaultBranchCache>,
    _subscriptions: Vec<gpui::Subscription>,
    _draft_observation: Option<gpui::Subscription>,
    _draft_editor_observations: Vec<gpui::Subscription>,
    carousel_drag_start: Option<(f32, usize)>,
    carousel_did_drag: bool,
    update_task: Option<Task<()>>,
    /// For the thread import banners, if there is just one we show "Import
    /// Threads" but if we are showing both the external agents and other
    /// channels import banners then we change the text to disambiguate the
    /// buttons. This field tracks whether we were using verbose labels so they
    /// can stay stable after dismissing one of the banners.
    import_banners_use_verbose_labels: Option<bool>,
    /// Display names of other release channels that have threads available to
    /// import.
    cross_channel_import_channels: Vec<SharedString>,
}

impl Sidebar {
    pub fn new(
        multi_workspace: Entity<MultiWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        cx.on_focus_in(&focus_handle, window, Self::focus_in)
            .detach();

        AgentThreadWorktreeLabelFlag::watch(cx);

        let mut previous_default_width =
            AgentSettings::get_global(cx).threads_sidebar.default_width;
        cx.observe_global::<SettingsStore>(move |this, cx| {
            let width = AgentSettings::get_global(cx).threads_sidebar.default_width;
            if previous_default_width != width {
                previous_default_width = width;
                this.set_width(None, cx);
                this.serialize(cx);
            }
        })
        .detach();

        let filter_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_use_modal_editing(true);
            editor.set_placeholder_text("Search threads...", window, cx);
            editor
        });
        let thread_rename_editor = cx.new(|cx| Editor::single_line(window, cx));

        cx.subscribe_in(
            &multi_workspace,
            window,
            |this, _multi_workspace, event: &MultiWorkspaceEvent, window, cx| match event {
                MultiWorkspaceEvent::ActiveWorkspaceChanged {
                    active_workspace, ..
                } => {
                    this.active_workspace = active_workspace.upgrade();
                    this.sync_active_entry_from_active_workspace(cx);
                    this.replace_archived_panel_thread(window, cx);
                    this.schedule_update_entries(false, cx);
                }
                MultiWorkspaceEvent::WorkspaceAdded(workspace) => {
                    this.subscribe_to_workspace(workspace, window, cx);
                    this.schedule_update_entries(false, cx);
                }
                MultiWorkspaceEvent::WorkspaceRemoved { .. }
                | MultiWorkspaceEvent::ProjectGroupsChanged => {
                    this.schedule_update_entries(false, cx);
                }
            },
        )
        .detach();

        cx.subscribe(&filter_editor, |this: &mut Self, _, event, cx| {
            if let editor::EditorEvent::BufferEdited = event {
                let query = this.filter_editor.read(cx).text(cx);
                if !query.is_empty() {
                    this.selection.take();
                }
                this.schedule_update_entries(!query.is_empty(), cx);
            }
        })
        .detach();

        cx.subscribe_in(
            &thread_rename_editor,
            window,
            |this, title_editor, event, window, cx| {
                this.handle_thread_rename_editor_event(title_editor, event, window, cx);
            },
        )
        .detach();

        cx.observe(&ThreadMetadataStore::global(cx), |this, _store, cx| {
            this.schedule_update_entries(false, cx);
        })
        .detach();

        cx.observe(
            &TerminalThreadMetadataStore::global(cx),
            |this, _store, cx| {
                this.schedule_update_entries(false, cx);
            },
        )
        .detach();

        let channels_with_threads = channels_with_threads(cx);
        cx.spawn(async move |this, cx| {
            let channels = channels_with_threads.await;
            this.update(cx, |this, cx| {
                this.cross_channel_import_channels = channels;
                cx.notify();
            })
            .ok();
        })
        .detach();

        let deferred_multi_workspace = multi_workspace.downgrade();
        cx.defer_in(window, move |this, window, cx| {
            if let Some(multi_workspace) = deferred_multi_workspace.upgrade() {
                let workspaces: Vec<_> = multi_workspace.read(cx).workspaces().cloned().collect();
                for workspace in &workspaces {
                    this.subscribe_to_workspace(workspace, window, cx);
                }
            }
            this.schedule_update_entries(false, cx);
        });

        Self {
            multi_workspace: multi_workspace.downgrade(),
            active_workspace: Some(multi_workspace.read(cx).workspace().clone()),
            width: AgentSettings::get_global(cx).threads_sidebar.default_width,
            width_set_by_user: false,
            focus_handle,
            filter_editor,
            thread_rename_editor,
            list_state: ListState::new(0, gpui::ListAlignment::Top, px(1000.)),
            contents: SidebarContents::default(),
            selection: None,
            active_entry: None,
            hovered_thread_index: None,
            rename_target: None,
            renaming_grid_shortcut_id: None,
            regenerating_titles: HashSet::new(),
            suppress_next_rename_edit: false,

            thread_last_accessed: HashMap::new(),
            terminal_last_accessed: HashMap::new(),
            thread_switcher: None,
            _thread_switcher_subscriptions: Vec::new(),
            pending_thread_activation: None,
            live_thread_statuses: HashMap::new(),
            draft_kinds: HashMap::new(),
            view: SidebarView::default(),
            restoring_tasks: HashMap::new(),
            space_labels: HashMap::new(),
            space_order: Vec::new(),
            space_entries: Vec::new(),
            active_space_id: None,
            next_space_number: default_next_space_number(),
            space_page_start: 0,
            activity_bar_expanded: false,
            grid_shortcuts: Vec::new(),
            hidden_grid_entry_ids: Vec::new(),
            thread_sort_mode: SidebarThreadSortMode::default(),
            manual_thread_order: Vec::new(),
            thread_icon_overrides: HashMap::new(),
            thread_icon_picker_handles: RefCell::default(),
            thread_more_menu_handles: RefCell::default(),
            grid_entry_cache: RefCell::default(),
            recent_projects_popover_handle: PopoverMenuHandle::default(),
            project_header_menu_handles: HashMap::new(),
            project_header_new_thread_menu_handles: HashMap::new(),
            worktree_default_branches: HashMap::new(),
            _subscriptions: Vec::new(),
            _draft_observation: None,
            _draft_editor_observations: Vec::new(),
            carousel_drag_start: None,
            carousel_did_drag: false,
            update_task: None,
            import_banners_use_verbose_labels: None,
            cross_channel_import_channels: Vec::new(),
        }
    }

    fn serialize(&mut self, cx: &mut Context<Self>) {
        cx.emit(workspace::SidebarEvent::SerializeNeeded);
    }

    fn default_space_label_for_workspace(workspace: &Entity<Workspace>, cx: &App) -> SharedString {
        let root_paths = workspace.read(cx).root_paths(cx);
        if let Some(root_path) = root_paths.first() {
            return root_path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| root_path.display().to_string())
                .into();
        }

        "Open Project".into()
    }

    fn space_label_for_workspace(&self, workspace: &Entity<Workspace>, cx: &App) -> SharedString {
        workspace
            .read(cx)
            .database_id()
            .and_then(|workspace_id| self.space_labels.get(&workspace_id).cloned())
            .unwrap_or_else(|| Self::default_space_label_for_workspace(workspace, cx))
    }

    fn space_path_summary_for_workspace(workspace: &Entity<Workspace>, cx: &App) -> SharedString {
        let paths = workspace.read(cx).root_paths(cx);
        if paths.is_empty() {
            return "No project opened".into();
        }

        paths
            .iter()
            .map(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string())
            })
            .collect::<Vec<_>>()
            .join(" • ")
            .into()
    }

    fn sync_space_state(&mut self, cx: &mut Context<Self>) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let multi_workspace = multi_workspace.read(cx);
        let workspaces: Vec<_> = multi_workspace.workspaces().cloned().collect();
        let workspace_id_set = workspaces
            .iter()
            .filter_map(|workspace| workspace.read(cx).database_id())
            .collect::<HashSet<_>>();

        let mut changed = false;
        self.space_labels.retain(|workspace_id, _| {
            let keep = workspace_id_set.contains(workspace_id);
            changed |= !keep;
            keep
        });
        self.space_order.retain(|workspace_id| {
            let keep = workspace_id_set.contains(workspace_id);
            changed |= !keep;
            keep
        });

        for workspace in &workspaces {
            let Some(workspace_id) = workspace.read(cx).database_id() else {
                continue;
            };
            if !self.space_order.contains(&workspace_id) {
                self.space_order.push(workspace_id);
                changed = true;
            }
        }

        let order_index = self
            .space_order
            .iter()
            .enumerate()
            .map(|(ix, workspace_id)| (*workspace_id, ix))
            .collect::<HashMap<_, _>>();

        let mut space_entries = workspaces
            .into_iter()
            .filter_map(|workspace| {
                let workspace_id = workspace.read(cx).database_id()?;
                Some(SpaceEntry {
                    workspace_id,
                    label: self.space_label_for_workspace(&workspace, cx),
                    path_summary: Self::space_path_summary_for_workspace(&workspace, cx),
                })
            })
            .collect::<Vec<_>>();
        space_entries.sort_by_key(|space| {
            order_index
                .get(&space.workspace_id)
                .copied()
                .unwrap_or(usize::MAX)
        });

        let active_space_id = multi_workspace.workspace().read(cx).database_id();

        self.active_space_id = active_space_id;
        self.space_entries = space_entries;

        let total_spaces = self.space_entries.len();
        let max_start = total_spaces.saturating_sub(MAX_VISIBLE_SPACE_DOTS);
        if changed {
            self.space_page_start = self
                .clamped_space_page_start(total_spaces, self.active_space_index(cx))
                .min(max_start);
            self.serialize(cx);
        } else if self.space_page_start > max_start {
            self.space_page_start = max_start;
        }
    }

    fn space_entries(&self, _cx: &App) -> Vec<SpaceEntry> {
        self.space_entries.clone()
    }

    fn resolved_active_space_id(&self, cx: &App) -> Option<WorkspaceId> {
        self.active_space_id.or_else(|| {
            self.active_workspace(cx)
                .and_then(|workspace| workspace.read(cx).database_id())
        })
    }

    fn active_space_index(&self, cx: &App) -> Option<usize> {
        let active_space_id = self.resolved_active_space_id(cx)?;
        self.space_entries
            .iter()
            .position(|space| space.workspace_id == active_space_id)
    }

    fn clamped_space_page_start(&self, total_spaces: usize, active_index: Option<usize>) -> usize {
        let max_start = total_spaces.saturating_sub(MAX_VISIBLE_SPACE_DOTS);
        let mut start = self.space_page_start.min(max_start);

        if let Some(active_index) = active_index {
            if active_index < start {
                start = active_index;
            } else if active_index >= start + MAX_VISIBLE_SPACE_DOTS {
                start = active_index + 1 - MAX_VISIBLE_SPACE_DOTS;
            }
        }

        start.min(max_start)
    }

    fn reorder_space(
        &mut self,
        dragged_workspace_id: WorkspaceId,
        target_workspace_id: WorkspaceId,
        cx: &mut Context<Self>,
    ) {
        if dragged_workspace_id == target_workspace_id {
            return;
        }

        let Some(from_ix) = self
            .space_order
            .iter()
            .position(|workspace_id| *workspace_id == dragged_workspace_id)
        else {
            return;
        };
        let Some(target_ix) = self
            .space_order
            .iter()
            .position(|workspace_id| *workspace_id == target_workspace_id)
        else {
            return;
        };
        if from_ix == target_ix {
            return;
        }

        let dragged_workspace_id = self.space_order.remove(from_ix);
        let insert_ix = if from_ix < target_ix {
            target_ix.saturating_sub(1)
        } else {
            target_ix
        };
        self.space_order.insert(insert_ix, dragged_workspace_id);
        self.sync_space_state(cx);
        self.serialize(cx);
        cx.notify();
    }

    fn activate_space(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let spaces = self.space_entries(cx);
        if let Some(index) = spaces
            .iter()
            .position(|space| space.workspace_id == workspace_id)
        {
            self.space_page_start = index.saturating_sub(MAX_VISIBLE_SPACE_DOTS / 2);
        }

        if let Some(workspace) = multi_workspace
            .read(cx)
            .workspace_for_database_id(workspace_id, cx)
        {
            multi_workspace.update(cx, |multi_workspace, cx| {
                multi_workspace.activate(workspace.clone(), None, window, cx);
                multi_workspace.retain_active_workspace(cx);
            });
        }
    }

    fn show_previous_space_page(&mut self, cx: &mut Context<Self>) {
        if self.space_page_start > 0 {
            self.space_page_start -= 1;
            cx.notify();
        }
    }

    fn show_next_space_page(&mut self, cx: &mut Context<Self>) {
        let spaces_len = self.space_entries.len();
        let max_start = spaces_len.saturating_sub(MAX_VISIBLE_SPACE_DOTS);
        if self.space_page_start < max_start {
            self.space_page_start += 1;
            cx.notify();
        }
    }

    fn is_group_collapsed(&self, key: &ProjectGroupKey, cx: &App) -> bool {
        self.multi_workspace
            .upgrade()
            .and_then(|mw| {
                mw.read(cx)
                    .group_state_by_key(key)
                    .map(|state| !state.expanded)
            })
            .unwrap_or(false)
    }

    fn set_group_expanded(&self, key: &ProjectGroupKey, expanded: bool, cx: &mut Context<Self>) {
        if let Some(mw) = self.multi_workspace.upgrade() {
            mw.update(cx, |mw, cx| {
                if let Some(state) = mw.group_state_by_key_mut(key) {
                    state.expanded = expanded;
                }
                mw.serialize(cx);
            });
        }
    }

    fn is_active_workspace(&self, workspace: &Entity<Workspace>, cx: &App) -> bool {
        self.active_workspace(cx).as_ref() == Some(workspace)
    }

    fn forget_cached_workspace(&mut self, workspace_id: EntityId) {
        if self
            .active_workspace
            .as_ref()
            .is_some_and(|workspace| workspace.entity_id() == workspace_id)
        {
            self.active_workspace = None;
        }

        if self
            .active_entry
            .as_ref()
            .is_some_and(|entry| entry.workspace().entity_id() == workspace_id)
        {
            self.active_entry = None;
        }
    }

    fn subscribe_to_workspace(
        &mut self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = workspace.read(cx).project().clone();
        if project.read(cx).is_via_collab() {
            return;
        }

        cx.subscribe_in(
            &project,
            window,
            |this, project, event, _window, cx| match event {
                ProjectEvent::WorktreeAdded(_)
                | ProjectEvent::WorktreeRemoved(_)
                | ProjectEvent::WorktreeOrderChanged => {
                    this.update_entries(cx);
                }
                ProjectEvent::WorktreePathsChanged { old_worktree_paths } => {
                    this.move_entry_paths(project, old_worktree_paths, cx);
                    this.update_entries(cx);
                }
                _ => {}
            },
        )
        .detach();

        let git_store = workspace.read(cx).project().read(cx).git_store().clone();
        cx.subscribe_in(
            &git_store,
            window,
            |this, _, event: &project::git_store::GitStoreEvent, _window, cx| {
                if matches!(
                    event,
                    project::git_store::GitStoreEvent::RepositoryUpdated(
                        _,
                        project::git_store::RepositoryEvent::GitWorktreeListChanged
                            | project::git_store::RepositoryEvent::HeadChanged,
                        _,
                    )
                ) {
                    this.schedule_update_entries(false, cx);
                }
            },
        )
        .detach();

        cx.subscribe_in(
            workspace,
            window,
            move |this, workspace, event: &workspace::Event, window, cx| {
                if let workspace::Event::PanelAdded(view) = event {
                    if let Ok(agent_panel) = view.clone().downcast::<AgentPanel>() {
                        this.subscribe_to_agent_panel(workspace, &agent_panel, window, cx);
                        this.schedule_update_entries(false, cx);
                    }
                }
            },
        )
        .detach();

        self.observe_docks(workspace, cx);

        if let Some(agent_panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
            self.subscribe_to_agent_panel(workspace, &agent_panel, window, cx);
        }
    }

    fn move_entry_paths(
        &mut self,
        project: &Entity<project::Project>,
        old_paths: &WorktreePaths,
        cx: &mut Context<Self>,
    ) {
        if project.read(cx).is_via_collab() {
            return;
        }

        let new_paths = project.read(cx).worktree_paths(cx);
        let old_folder_paths = old_paths.folder_path_list().clone();

        let added_pairs: Vec<_> = new_paths
            .ordered_pairs()
            .filter(|(main, folder)| {
                !old_paths
                    .ordered_pairs()
                    .any(|(old_main, old_folder)| old_main == *main && old_folder == *folder)
                    || old_paths.delta_clone(folder) != new_paths.delta_clone(folder)
            })
            .map(|(main, folder)| {
                (
                    main.clone(),
                    folder.clone(),
                    new_paths.delta_clone(folder).cloned(),
                )
            })
            .collect();

        let new_folder_paths = new_paths.folder_path_list();
        let removed_folder_paths: Vec<PathBuf> = old_folder_paths
            .paths()
            .iter()
            .filter(|p| !new_folder_paths.paths().contains(p))
            .cloned()
            .collect();

        if added_pairs.is_empty() && removed_folder_paths.is_empty() {
            return;
        }

        let remote_connection = project.read(cx).remote_connection_options(cx).cloned();
        let apply_path_changes = |paths: &mut WorktreePaths| {
            for (main_path, folder_path, clone) in &added_pairs {
                paths.add_path(main_path, folder_path);
                paths.set_delta_clone(folder_path, clone.clone());
            }
            for path in &removed_folder_paths {
                paths.remove_folder_path(path);
            }
        };
        ThreadMetadataStore::global(cx).update(cx, |store, store_cx| {
            store.change_worktree_paths(
                &old_folder_paths,
                remote_connection.as_ref(),
                &apply_path_changes,
                store_cx,
            );
        });
        TerminalThreadMetadataStore::global(cx).update(cx, |store, store_cx| {
            store.change_worktree_paths(
                &old_folder_paths,
                remote_connection.as_ref(),
                &apply_path_changes,
                store_cx,
            );
        });
    }

    fn move_saved_entries_of_open_checkouts(
        &mut self,
        multi_workspace: &Entity<MultiWorkspace>,
        cx: &mut Context<Self>,
    ) {
        let projects = multi_workspace
            .read(cx)
            .workspaces()
            .map(|workspace| workspace.read(cx).project().clone())
            .collect::<Vec<_>>();
        for project in projects {
            let git_worktree_paths = project.read(cx).git_worktree_paths(cx);
            if git_worktree_paths != project.read(cx).worktree_paths(cx) {
                self.move_entry_paths(&project, &git_worktree_paths, cx);
            }
        }
    }

    fn subscribe_to_agent_panel(
        &mut self,
        workspace: &Entity<Workspace>,
        agent_panel: &Entity<AgentPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = workspace.downgrade();
        cx.subscribe_in(
            agent_panel,
            window,
            move |this, agent_panel, event: &AgentPanelEvent, window, cx| match event {
                AgentPanelEvent::ActiveViewChanged
                | AgentPanelEvent::ActiveViewFocused
                | AgentPanelEvent::EntryChanged => {
                    this.sync_active_entry_from_panel(agent_panel, cx);
                    this.schedule_update_entries(false, cx);
                }
                AgentPanelEvent::TerminalCloseRequested { metadata } => {
                    if let Some(workspace) = workspace.upgrade() {
                        let workspace = ThreadEntryWorkspace::Open(workspace);
                        this.close_terminal(metadata, &workspace, window, cx);
                    }
                }
                AgentPanelEvent::ThreadInteracted { thread_id } => {
                    this.record_thread_interacted(thread_id, cx);
                    this.schedule_update_entries(false, cx);
                }
            },
        )
        .detach();
    }

    fn sync_active_entry_from_active_workspace(&mut self, cx: &App) {
        let panel = self
            .active_workspace(cx)
            .and_then(|ws| ws.read(cx).panel::<AgentPanel>(cx));
        if let Some(panel) = panel {
            self.sync_active_entry_from_panel(&panel, cx);
        }
    }

    /// When switching workspaces, the active panel may still be showing
    /// a thread that was archived from a different workspace. In that
    /// case, create a fresh draft so the panel has valid content and
    /// `active_entry` can point at it.
    fn replace_archived_panel_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.active_workspace(cx) else {
            return;
        };
        let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) else {
            return;
        };
        let Some(thread_id) = panel.read(cx).active_thread_id(cx) else {
            return;
        };
        let is_archived = ThreadMetadataStore::global(cx)
            .read(cx)
            .entry(thread_id)
            .is_some_and(|m| m.archived);
        if is_archived {
            self.create_new_thread(&workspace, window, cx);
        }
    }

    /// Syncs `active_entry` from the agent panel's current state.
    /// Called from `ActiveViewChanged` — the panel has settled into its
    /// new view, so we can safely read it without race conditions.
    ///
    /// Also resolves `pending_thread_activation` when the panel's
    /// active thread matches the pending activation.
    fn sync_active_entry_from_panel(&mut self, agent_panel: &Entity<AgentPanel>, cx: &App) -> bool {
        let Some(active_workspace) = self.active_workspace(cx) else {
            return false;
        };

        // Only sync when the event comes from the active workspace's panel.
        let is_active_panel = active_workspace
            .read(cx)
            .panel::<AgentPanel>(cx)
            .is_some_and(|p| p == *agent_panel);
        if !is_active_panel {
            return false;
        }

        let panel = agent_panel.read(cx);

        if let Some(pending_thread_id) = self.pending_thread_activation {
            let panel_thread_id = panel
                .active_conversation_view()
                .map(|cv| cv.read(cx).parent_id());

            if panel_thread_id == Some(pending_thread_id) {
                let session_id = panel
                    .active_agent_thread(cx)
                    .map(|thread| thread.read(cx).session_id().clone());
                self.active_entry = Some(ActiveEntry::Thread {
                    thread_id: pending_thread_id,
                    session_id,
                    workspace: active_workspace,
                });
                self.pending_thread_activation = None;
                return true;
            }
            // Pending activation not yet resolved — keep current active_entry.
            return false;
        }

        if let Some(terminal_id) = panel.active_terminal_id() {
            self.active_entry = Some(ActiveEntry::Terminal {
                terminal_id,
                workspace: active_workspace,
            });
        } else if let Some(thread_id) = panel.active_thread_id(cx) {
            let is_archived = ThreadMetadataStore::global(cx)
                .read(cx)
                .entry(thread_id)
                .is_some_and(|m| m.archived);
            if !is_archived {
                let session_id = panel
                    .active_agent_thread(cx)
                    .map(|thread| thread.read(cx).session_id().clone());
                self.active_entry = Some(ActiveEntry::Thread {
                    thread_id,
                    session_id,
                    workspace: active_workspace,
                });
            }
        }

        false
    }

    fn observe_docks(&mut self, workspace: &Entity<Workspace>, cx: &mut Context<Self>) {
        let docks: Vec<_> = workspace
            .read(cx)
            .all_docks()
            .into_iter()
            .cloned()
            .collect();
        let workspace = workspace.downgrade();
        for dock in docks {
            let workspace = workspace.clone();
            cx.observe(&dock, move |this, _dock, cx| {
                let Some(workspace) = workspace.upgrade() else {
                    return;
                };
                if !this.is_active_workspace(&workspace, cx) {
                    return;
                }

                cx.notify();
            })
            .detach();
        }
    }

    /// Opens a new workspace for a group that has no open workspaces.
    fn open_workspace_for_group(
        &mut self,
        project_group_key: &ProjectGroupKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let path_list = project_group_key.path_list().clone();
        let host = project_group_key.host().cloned();
        let provisional_key = Some(project_group_key.clone());
        let active_workspace = multi_workspace.read(cx).workspace().clone();
        let modal_workspace = active_workspace.clone();

        let task = multi_workspace.update(cx, |this, cx| {
            this.find_or_create_workspace(
                path_list,
                host,
                provisional_key,
                |options, window, cx| connect_remote(active_workspace, options, window, cx),
                None,
                OpenMode::Activate,
                None,
                window,
                cx,
            )
        });

        cx.spawn_in(window, async move |_this, cx| {
            let result = task.await;
            remote_connection::dismiss_connection_modal(&modal_workspace, cx);
            result?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn open_workspace_and_create_entry(
        &mut self,
        project_group_key: &ProjectGroupKey,
        target: NewEntryTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let path_list = project_group_key.path_list().clone();
        let host = project_group_key.host().cloned();
        let provisional_key = Some(project_group_key.clone());
        let active_workspace = multi_workspace.read(cx).workspace().clone();

        let task = multi_workspace.update(cx, |this, cx| {
            this.find_or_create_workspace(
                path_list,
                host,
                provisional_key,
                |options, window, cx| connect_remote(active_workspace, options, window, cx),
                None,
                OpenMode::Activate,
                None,
                window,
                cx,
            )
        });

        cx.spawn_in(window, async move |this, cx| {
            let workspace = task.await?;
            this.update_in(cx, |this, window, cx| match target {
                NewEntryTarget::LastCreatedKind => this.create_new_entry(&workspace, window, cx),
                NewEntryTarget::Terminal => this.create_new_terminal(&workspace, window, cx),
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Rebuilds the sidebar contents for the active space from current
    /// workspace and thread state.
    ///
    /// Iterates the active [`MultiWorkspace::project_group_keys`] entry,
    /// then populates thread entries from the metadata store and merges
    /// live thread info from active agent panels.
    ///
    /// Aim for a single forward pass over workspaces and threads plus an
    /// O(T log T) sort. Avoid adding extra scans over the data.
    ///
    /// Properties:
    ///
    /// - Should always show the active space's project group
    /// - Should always show every thread associated with the active space
    /// - After every build_contents, our "active" state should exactly match the current workspace's, current agent panel's current thread.
    fn rebuild_contents(&mut self, cx: &App) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let mw = multi_workspace.read(cx);
        let workspaces: Vec<_> = mw.workspaces().cloned().collect();
        let active_workspace = self.active_workspace(cx);

        let agent_server_store = workspaces
            .first()
            .map(|ws| ws.read(cx).project().read(cx).agent_server_store().clone());

        let query = self.filter_editor.read(cx).text(cx);

        let previous = mem::take(&mut self.contents);

        let old_statuses = &self.live_thread_statuses;

        let mut entries = Vec::new();
        let mut notified_threads = previous.notified_threads;
        let mut notified_terminals: HashSet<TerminalId> = HashSet::new();
        let mut new_live_statuses: HashMap<acp::SessionId, (AgentThreadStatus, ThreadId)> =
            HashMap::new();
        let mut current_session_ids: HashSet<acp::SessionId> = HashSet::new();
        let mut current_thread_ids: HashSet<agent_ui::ThreadId> = HashSet::new();
        let mut current_terminal_ids: HashSet<TerminalId> = HashSet::new();
        let mut project_header_indices: Vec<usize> = Vec::new();
        let mut seen_thread_ids: HashSet<agent_ui::ThreadId> = HashSet::new();
        let mut seen_terminal_ids: HashSet<TerminalId> = HashSet::new();

        let has_open_projects = active_workspace
            .as_ref()
            .is_some_and(|workspace| !workspace_path_list(workspace, cx).paths().is_empty());

        let resolve_agent_icon = |agent_id: &AgentId| -> (IconName, Option<SharedString>) {
            let agent = Agent::from(agent_id.clone());
            let icon = agent.icon().unwrap_or(dx_icon(DxUiIcon::Agent));
            let icon_from_external_svg =
                default_agent_icon_path(agent_id.as_ref(), cx.theme().appearance().is_light())
                    .or_else(|| {
                        if default_agent_icon(agent_id.as_ref()).is_some() {
                            None
                        } else {
                            agent_server_store
                                .as_ref()
                                .and_then(|store| store.read(cx).agent_icon(&agent_id))
                        }
                    });
            (icon, icon_from_external_svg)
        };

        let active_space_id = self.resolved_active_space_id(cx).or_else(|| {
            active_workspace
                .as_ref()
                .and_then(|workspace| workspace.read(cx).database_id())
        });
        let groups: Vec<_> = mw
            .project_groups(cx)
            .into_iter()
            .filter(|group| {
                active_space_id.as_ref().is_none_or(|active_workspace_id| {
                    group.workspaces.iter().any(|workspace| {
                        workspace.read(cx).database_id() == Some(*active_workspace_id)
                    })
                })
            })
            .collect();

        let mut live_notified_terminal_ids: HashSet<TerminalId> = HashSet::new();
        for workspace in &workspaces {
            if let Some(agent_panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
                live_notified_terminal_ids.extend(
                    agent_panel
                        .read(cx)
                        .terminals(cx)
                        .into_iter()
                        .filter_map(|terminal| terminal.has_notification.then_some(terminal.id)),
                );
            }
        }

        let mut all_paths: Vec<PathBuf> = groups
            .iter()
            .flat_map(|group| group.key.path_list().paths().iter().cloned())
            .collect();
        all_paths.sort_unstable();
        all_paths.dedup();
        let path_details =
            util::disambiguate::compute_disambiguation_details(&all_paths, |path, detail| {
                project::path_suffix(path, detail)
            });
        let path_detail_map: HashMap<PathBuf, usize> =
            all_paths.into_iter().zip(path_details).collect();

        let mut branch_by_path: HashMap<PathBuf, SharedString> = HashMap::new();
        for ws in &workspaces {
            let project = ws.read(cx).project().read(cx);
            for repo in project.repositories(cx).values() {
                let snapshot = repo.read(cx).snapshot();
                if let Some(branch) = &snapshot.branch {
                    branch_by_path.insert(
                        snapshot.work_directory_abs_path.to_path_buf(),
                        SharedString::from(Arc::<str>::from(branch.name())),
                    );
                }
                for linked_wt in snapshot.linked_worktrees() {
                    if let Some(branch) = linked_wt.branch_name() {
                        branch_by_path.insert(
                            linked_wt.path.clone(),
                            SharedString::from(Arc::<str>::from(branch)),
                        );
                    }
                }
            }
        }

        for group in &groups {
            let group_key = &group.key;
            let group_workspaces = &group.workspaces;

            let workspace_by_path_list: HashMap<PathList, &Entity<Workspace>> = group_workspaces
                .iter()
                .map(|ws| (workspace_path_list(ws, cx), ws))
                .collect();
            let resolve_workspace = |folder_paths: &PathList| -> ThreadEntryWorkspace {
                workspace_by_path_list
                    .get(folder_paths)
                    .map(|ws| ThreadEntryWorkspace::Open((*ws).clone()))
                    .unwrap_or_else(|| ThreadEntryWorkspace::Closed {
                        folder_paths: folder_paths.clone(),
                        project_group_key: group_key.clone(),
                    })
            };
            let linked_worktree_path_lists =
                linked_worktree_path_lists_for_workspaces(group_workspaces, cx);
            let make_terminal_entry =
                |metadata: TerminalThreadMetadata, workspace: ThreadEntryWorkspace| {
                    let worktrees =
                        worktree_info_from_thread_paths(&metadata.worktree_paths, &branch_by_path);
                    let has_notification =
                        live_notified_terminal_ids.contains(&metadata.terminal_id);
                    TerminalEntry {
                        metadata,
                        workspace,
                        worktrees,
                        has_notification,
                        highlight_positions: Vec::new(),
                    }
                };

            let mut terminals = Vec::new();
            let terminal_store = TerminalThreadMetadataStore::global(cx);
            let group_host = group_key.host();
            let mut push_terminal_metadata =
                |metadata: TerminalThreadMetadata, workspace: ThreadEntryWorkspace| {
                    if !seen_terminal_ids.insert(metadata.terminal_id) {
                        return;
                    }
                    terminals.push(make_terminal_entry(metadata, workspace));
                };
            for row in terminal_store
                .read(cx)
                .entries_for_main_worktree_path(group_key.path_list(), group_host)
                .cloned()
            {
                let workspace = resolve_workspace(row.folder_paths());
                push_terminal_metadata(row, workspace);
            }
            for row in terminal_store
                .read(cx)
                .entries_for_path(group_key.path_list(), group_host)
                .cloned()
            {
                let workspace = resolve_workspace(row.folder_paths());
                push_terminal_metadata(row, workspace);
            }
            for ws in group_workspaces {
                let ws_paths = workspace_path_list(ws, cx);
                if ws_paths.paths().is_empty() {
                    continue;
                }
                for row in terminal_store
                    .read(cx)
                    .entries_for_path(&ws_paths, group_host)
                    .cloned()
                {
                    push_terminal_metadata(row, ThreadEntryWorkspace::Open(ws.clone()));
                }
            }
            for worktree_path_list in &linked_worktree_path_lists {
                for row in terminal_store
                    .read(cx)
                    .entries_for_path(worktree_path_list, group_host)
                    .cloned()
                {
                    push_terminal_metadata(
                        row,
                        ThreadEntryWorkspace::Closed {
                            folder_paths: worktree_path_list.clone(),
                            project_group_key: group_key.clone(),
                        },
                    );
                }
            }
            current_terminal_ids.extend(
                terminals
                    .iter()
                    .map(|terminal| terminal.metadata.terminal_id),
            );
            notified_terminals.extend(terminals.iter().filter_map(|terminal| {
                terminal
                    .has_notification
                    .then_some(terminal.metadata.terminal_id)
            }));
            if group_key.path_list().paths().is_empty() {
                continue;
            }

            let label = group_key.display_name(&path_detail_map);

            let is_collapsed = self.is_group_collapsed(group_key, cx);
            let should_load_threads = !is_collapsed || !query.is_empty();

            let is_active = active_workspace
                .as_ref()
                .is_some_and(|active| group_workspaces.contains(active));

            // Collect live thread infos from all workspaces in this group.
            let live_infos = group_workspaces
                .iter()
                .flat_map(|ws| all_thread_infos_for_workspace(ws, cx));

            let mut threads: Vec<Arc<ThreadEntry>> = Vec::new();
            let mut has_running_threads = false;
            let mut waiting_thread_count: usize = 0;
            let group_host = group_key.host();

            if should_load_threads {
                let thread_store = ThreadMetadataStore::global(cx);

                let make_thread_entry =
                    |row: ThreadMetadata, workspace: ThreadEntryWorkspace| -> Arc<ThreadEntry> {
                        let (icon, icon_from_external_svg) = resolve_agent_icon(&row.agent_id);
                        let worktrees =
                            worktree_info_from_thread_paths(&row.worktree_paths, &branch_by_path);
                        // Start drafts as `WithContent`; the post-processing
                        // pass below downgrades them to `Empty` if no draft
                        // label can be derived.
                        let draft = row.is_draft().then_some(DraftKind::WithContent);
                        Arc::new(ThreadEntry {
                            metadata: row,
                            icon,
                            icon_from_external_svg,
                            status: AgentThreadStatus::default(),
                            workspace,
                            is_live: false,
                            is_background: false,
                            is_title_generating: false,
                            draft,
                            highlight_positions: Vec::new(),
                            worktrees,
                            diff_stats: DiffStats::default(),
                        })
                    };

                // Main code path: one query per group via main_worktree_paths.
                // The main_worktree_paths column is set on all new threads and
                // points to the group's canonical paths regardless of which
                // linked worktree the thread was opened in.
                for row in thread_store
                    .read(cx)
                    .entries_for_main_worktree_path(group_key.path_list(), group_host)
                    .cloned()
                {
                    if !seen_thread_ids.insert(row.thread_id) {
                        continue;
                    }
                    let workspace = resolve_workspace(row.folder_paths());
                    threads.push(make_thread_entry(row, workspace));
                }

                // Legacy threads did not have `main_worktree_paths` populated, so they
                // must be queried by their `folder_paths`.

                // Load any legacy threads for the main worktrees of this project group.
                for row in thread_store
                    .read(cx)
                    .entries_for_path(group_key.path_list(), group_host)
                    .cloned()
                {
                    if !seen_thread_ids.insert(row.thread_id) {
                        continue;
                    }
                    let workspace = resolve_workspace(row.folder_paths());
                    threads.push(make_thread_entry(row, workspace));
                }

                // Also surface any thread whose `folder_paths` equals
                // one of this group's open workspaces' root paths.
                // The three lookups above can all miss when the
                // thread's stored `main_worktree_paths` disagree with
                // the group key (for example, a stale row whose main
                // paths equal its folder paths for a linked-worktree
                // workspace). The thread will be rewritten into the
                // correct shape the next time `handle_conversation_event`
                // fires, but until then the sidebar should still show
                // it under the group whose workspace it actually
                // belongs to.
                for ws in group_workspaces {
                    let ws_paths = workspace_path_list(ws, cx);
                    if ws_paths.paths().is_empty() {
                        continue;
                    }
                    for row in thread_store
                        .read(cx)
                        .entries_for_path(&ws_paths, group_host)
                        .cloned()
                    {
                        if !seen_thread_ids.insert(row.thread_id) {
                            continue;
                        }
                        threads.push(make_thread_entry(
                            row,
                            ThreadEntryWorkspace::Open(ws.clone()),
                        ));
                    }
                }

                // Load any legacy threads for any single linked worktree of this project group.
                for worktree_path_list in &linked_worktree_path_lists {
                    for row in thread_store
                        .read(cx)
                        .entries_for_path(worktree_path_list, group_host)
                        .cloned()
                    {
                        if !seen_thread_ids.insert(row.thread_id) {
                            continue;
                        }
                        threads.push(make_thread_entry(
                            row,
                            ThreadEntryWorkspace::Closed {
                                folder_paths: worktree_path_list.clone(),
                                project_group_key: group_key.clone(),
                            },
                        ));
                    }
                }

                for thread in &mut threads {
                    if thread.draft.is_none() {
                        continue;
                    }
                    if let Some((label, kind)) = draft_display_label_for_thread_metadata(
                        &thread.metadata,
                        &thread.workspace,
                        cx,
                    ) {
                        let thread = Arc::make_mut(thread);
                        thread.metadata.title = Some(label);
                        thread.draft = Some(kind);
                    }
                }
                threads.retain(|thread| thread.draft.is_none() || thread.metadata.title.is_some());

                // Keep empty drafts only while their thread is active; preserve
                // drafts with content because they hold user-typed state.
                let pending_activation = self.pending_thread_activation;
                let active_panel_thread_id = active_workspace
                    .as_ref()
                    .and_then(|ws| ws.read(cx).panel::<AgentPanel>(cx))
                    .and_then(|panel| panel.read(cx).active_thread_id(cx));
                threads.retain(|thread| {
                    if thread.draft != Some(DraftKind::Empty) {
                        return true;
                    }
                    if pending_activation.is_some() {
                        return false;
                    }
                    Some(thread.metadata.thread_id) == active_panel_thread_id
                });

                // Build a lookup from live_infos and compute running/waiting
                // counts in a single pass.
                let mut live_info_by_session: HashMap<acp::SessionId, ActiveThreadInfo> =
                    HashMap::new();
                for info in live_infos {
                    if info.status == AgentThreadStatus::Running {
                        has_running_threads = true;
                    }
                    if info.status == AgentThreadStatus::WaitingForConfirmation {
                        waiting_thread_count += 1;
                    }
                    live_info_by_session.insert(info.session_id.clone(), info);
                }

                // Merge live info into threads and update notification state
                // in a single pass.
                for thread in &mut threads {
                    if let Some(session_id) = thread.metadata.session_id.clone() {
                        if let Some(info) = live_info_by_session.get(&session_id) {
                            let status = info.status;
                            let thread_id = thread.metadata.thread_id;
                            Arc::make_mut(thread).apply_active_info(info);
                            new_live_statuses.insert(session_id, (status, thread_id));
                        }
                    }

                    let session_id = &thread.metadata.session_id;
                    let is_active_thread = self.active_entry.as_ref().is_some_and(|entry| {
                        entry.is_active_thread(&thread.metadata.thread_id)
                            && active_workspace
                                .as_ref()
                                .is_some_and(|active| active == entry.workspace())
                    });

                    if thread.status == AgentThreadStatus::Completed
                        && !is_active_thread
                        && session_id
                            .as_ref()
                            .and_then(|sid| old_statuses.get(sid))
                            .is_some_and(|(s, _)| *s == AgentThreadStatus::Running)
                    {
                        notified_threads.insert(thread.metadata.thread_id);
                    }

                    if is_active_thread && !thread.is_background {
                        notified_threads.remove(&thread.metadata.thread_id);
                    }
                }

                threads.sort_by(|a, b| {
                    let a_time = Self::thread_display_time(&a.metadata);
                    let b_time = Self::thread_display_time(&b.metadata);
                    b_time.cmp(&a_time)
                });
            } else {
                for info in live_infos {
                    if info.status == AgentThreadStatus::Running {
                        has_running_threads = true;
                    }
                    if info.status == AgentThreadStatus::WaitingForConfirmation {
                        waiting_thread_count += 1;
                    }
                    // Resolve the thread_id for this session so we can
                    // track its status and detect transitions even while
                    // the group is collapsed.
                    let thread_id = old_statuses
                        .get(&info.session_id)
                        .map(|(_, tid)| *tid)
                        .or_else(|| {
                            ThreadMetadataStore::global(cx)
                                .read(cx)
                                .entry_by_session(&info.session_id)
                                .map(|m| m.thread_id)
                        });

                    if let Some(thread_id) = thread_id {
                        let old_status = old_statuses.get(&info.session_id).map(|(s, _)| *s);
                        new_live_statuses.insert(info.session_id.clone(), (info.status, thread_id));
                        if info.status == AgentThreadStatus::Completed
                            && old_status == Some(AgentThreadStatus::Running)
                        {
                            notified_threads.insert(thread_id);
                        }
                    }
                }

                if is_active
                    && let Some(ActiveEntry::Thread { thread_id, .. }) = self.active_entry.as_ref()
                {
                    notified_threads.remove(thread_id);
                }
            }

            let has_visible_rows = !threads.is_empty() || !terminals.is_empty();
            let has_stored_thread_rows = !should_load_threads && !has_visible_rows && {
                let store = ThreadMetadataStore::global(cx).read(cx);
                store
                    .entries_for_main_worktree_path(group_key.path_list(), group_host)
                    .any(|metadata| {
                        let workspace = resolve_workspace(metadata.folder_paths());
                        thread_metadata_would_render_sidebar_row(metadata, &workspace, cx)
                    })
                    || store
                        .entries_for_path(group_key.path_list(), group_host)
                        .any(|metadata| {
                            let workspace = resolve_workspace(metadata.folder_paths());
                            thread_metadata_would_render_sidebar_row(metadata, &workspace, cx)
                        })
            };
            let has_threads = has_visible_rows || has_stored_thread_rows;

            if !query.is_empty() {
                let workspace_highlight_positions =
                    fuzzy_match_positions(&query, &label).unwrap_or_default();
                let workspace_matched = !workspace_highlight_positions.is_empty();

                let mut matched_threads: Vec<Arc<ThreadEntry>> = Vec::new();
                for mut thread in threads {
                    let mut worktree_matched = false;
                    {
                        let thread = Arc::make_mut(&mut thread);
                        let title = thread.metadata.display_title();
                        if let Some(positions) = fuzzy_match_positions(&query, title.as_ref()) {
                            thread.highlight_positions = positions;
                        }
                        for worktree in &mut thread.worktrees {
                            let Some(name) = worktree.worktree_name.as_ref() else {
                                continue;
                            };
                            if let Some(positions) = fuzzy_match_positions(&query, name) {
                                worktree.highlight_positions = positions;
                                worktree_matched = true;
                            }
                        }
                    }
                    if workspace_matched
                        || !thread.highlight_positions.is_empty()
                        || worktree_matched
                    {
                        matched_threads.push(thread);
                    }
                }

                let mut matched_terminals: Vec<TerminalEntry> = Vec::new();
                for mut terminal in terminals {
                    let mut terminal_matched = false;
                    let terminal_title = terminal.metadata.display_title();
                    if let Some(positions) = fuzzy_match_positions(&query, terminal_title.as_ref())
                    {
                        terminal.highlight_positions = positions;
                        terminal_matched = true;
                    }
                    let mut worktree_matched = false;
                    for worktree in &mut terminal.worktrees {
                        let Some(name) = worktree.worktree_name.as_ref() else {
                            continue;
                        };
                        if let Some(positions) = fuzzy_match_positions(&query, name) {
                            worktree.highlight_positions = positions;
                            worktree_matched = true;
                        }
                    }
                    if workspace_matched || terminal_matched || worktree_matched {
                        matched_terminals.push(terminal);
                    }
                }

                if matched_threads.is_empty() && matched_terminals.is_empty() && !workspace_matched
                {
                    continue;
                }

                // Check for notifications: threads that completed while not active.
                let has_thread_notifications = matched_threads
                    .iter()
                    .any(|t| notified_threads.contains(&t.metadata.thread_id));
                let has_terminal_notifications = matched_terminals
                    .iter()
                    .any(|t| notified_terminals.contains(&t.metadata.terminal_id));

                project_header_indices.push(entries.len());
                entries.push(ListEntry::ProjectHeader {
                    key: group_key.clone(),
                    label,
                    highlight_positions: workspace_highlight_positions,
                    has_running_threads,
                    waiting_thread_count,
                    has_notifications: has_thread_notifications || has_terminal_notifications,
                    is_active,
                    has_threads,
                });

                self.push_entries_by_display_time(
                    &mut entries,
                    matched_terminals,
                    matched_threads,
                    &mut current_session_ids,
                    &mut current_thread_ids,
                );
            } else {
                let has_terminal_notifications = terminals
                    .iter()
                    .any(|t| notified_terminals.contains(&t.metadata.terminal_id));

                // When collapsed, threads aren't loaded into `threads`, so we
                // query the store for thread IDs to check notifications and
                // to prevent the retain below from purging them.
                let has_thread_notifications = if threads.is_empty() && !notified_threads.is_empty()
                {
                    let thread_store = ThreadMetadataStore::global(cx);
                    let store = thread_store.read(cx);
                    let group_thread_ids = store
                        .entries_for_main_worktree_path(group_key.path_list(), group_host)
                        .chain(store.entries_for_path(group_key.path_list(), group_host))
                        .map(|m| m.thread_id)
                        .collect::<HashSet<_>>();
                    current_thread_ids.extend(group_thread_ids.iter());
                    group_thread_ids
                        .iter()
                        .any(|id| notified_threads.contains(id))
                } else {
                    threads
                        .iter()
                        .any(|t| notified_threads.contains(&t.metadata.thread_id))
                };

                project_header_indices.push(entries.len());
                entries.push(ListEntry::ProjectHeader {
                    key: group_key.clone(),
                    label,
                    highlight_positions: Vec::new(),
                    has_running_threads,
                    waiting_thread_count,
                    has_notifications: has_thread_notifications || has_terminal_notifications,
                    is_active,
                    has_threads,
                });

                if is_collapsed {
                    continue;
                }

                self.push_entries_by_display_time(
                    &mut entries,
                    terminals,
                    threads,
                    &mut current_session_ids,
                    &mut current_thread_ids,
                );
            }
        }

        notified_threads.retain(|id| current_thread_ids.contains(id));

        self.thread_last_accessed
            .retain(|id, _| current_thread_ids.contains(id));
        self.terminal_last_accessed
            .retain(|id, _| current_terminal_ids.contains(id));

        self.live_thread_statuses = new_live_statuses;

        self.contents = SidebarContents {
            entries,
            notified_threads,
            notified_terminals,
            project_header_indices,
            has_open_projects,
        };
    }

    fn schedule_update_entries(&mut self, select_first_after_update: bool, cx: &mut Context<Self>) {
        if self.update_task.is_some() && !select_first_after_update {
            return;
        }

        self.update_task = Some(cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| {
                this.update_task = None;
                this.update_entries(cx);
                if select_first_after_update {
                    this.select_first_entry();
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Rebuilds the sidebar's visible entries from already-cached state.
    fn update_entries(&mut self, cx: &mut Context<Self>) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        if !multi_workspace.read(cx).multi_workspace_enabled(cx) {
            return;
        }

        self.grid_entry_cache.borrow_mut().clear();
        self.sync_space_state(cx);
        self.move_saved_entries_of_open_checkouts(&multi_workspace, cx);
        regroup_unused_legacy_delta_project_groups(&multi_workspace, cx);

        let had_notifications = self.has_notifications(cx);
        let previous_shapes: Vec<EntryShape> =
            self.entry_shapes(multi_workspace.read(cx)).collect();

        self.rebuild_contents(cx);
        self.refresh_refilled_draft_times(cx);
        self.refresh_draft_editor_observations(cx);

        // Preserve measurements for unchanged entries so sticky headers do not flicker.
        self.apply_list_state_diff(&previous_shapes, multi_workspace.read(cx));

        self.prefetch_worktree_default_branches(cx);

        if had_notifications != self.has_notifications(cx) {
            multi_workspace.update(cx, |_, cx| {
                cx.notify();
            });
        }

        cx.notify();
    }

    /// Splices only the changed entry range, leaving unchanged item measurements intact.
    fn apply_list_state_diff(
        &self,
        previous_shapes: &[EntryShape],
        multi_workspace: &MultiWorkspace,
    ) {
        let mut new_iter = self.entry_shapes(multi_workspace);
        let mut prefix_len = 0;
        let leading_new = loop {
            match (previous_shapes.get(prefix_len), new_iter.next()) {
                (Some(prev), Some(next)) if *prev == next => prefix_len += 1,
                (None, None) => return,
                (_, leading) => break leading,
            }
        };

        let new_tail: Vec<EntryShape> = leading_new.into_iter().chain(new_iter).collect();
        let prev_tail = &previous_shapes[prefix_len..];
        let suffix_len = prev_tail
            .iter()
            .rev()
            .zip(new_tail.iter().rev())
            .take_while(|(prev, next)| prev == next)
            .count();

        let old_changed = prefix_len..previous_shapes.len() - suffix_len;
        let new_changed_count = new_tail.len() - suffix_len;
        self.list_state.splice(old_changed, new_changed_count);
    }

    fn entry_shapes<'a>(
        &'a self,
        multi_workspace: &'a MultiWorkspace,
    ) -> impl Iterator<Item = EntryShape> + 'a {
        self.contents.entries.iter().map(move |entry| match entry {
            ListEntry::ProjectHeader {
                key, has_threads, ..
            } => EntryShape::ProjectHeader {
                key: key.clone(),
                has_threads: *has_threads,
                is_collapsed: multi_workspace
                    .group_state_by_key(key)
                    .map(|state| !state.expanded)
                    .unwrap_or(false),
            },
            ListEntry::Thread(thread) => EntryShape::Thread(thread.metadata.thread_id),
            ListEntry::Terminal(terminal) => EntryShape::Terminal(terminal.metadata.terminal_id),
        })
    }

    /// Detects drafts that just went from empty back to having content and
    /// refreshes their interaction time to now, so a re-filled draft sorts to
    /// the top of the list instead of falling back to its original creation time.
    fn refresh_refilled_draft_times(&mut self, cx: &mut Context<Self>) {
        let mut new_kinds: HashMap<ThreadId, DraftKind> = HashMap::new();
        let mut refilled: Vec<ThreadId> = Vec::new();

        for entry in &self.contents.entries {
            let ListEntry::Thread(thread) = entry else {
                continue;
            };
            let Some(kind) = thread.draft else {
                continue;
            };
            let thread_id = thread.metadata.thread_id;

            if kind == DraftKind::WithContent
                && self.draft_kinds.get(&thread_id) == Some(&DraftKind::Empty)
            {
                refilled.push(thread_id);
            }
            new_kinds.insert(thread_id, kind);
        }
        self.draft_kinds = new_kinds;

        if refilled.is_empty() {
            return;
        }

        let now = Utc::now();

        ThreadMetadataStore::global(cx).update(cx, |store, store_cx| {
            for thread_id in refilled {
                store.update_interacted_at(&thread_id, now, store_cx);
            }
        });
    }

    /// Re-establishes subscriptions to each visible draft's message editor
    /// so we rebuild entries (and their displayed titles) as the user types.
    fn refresh_draft_editor_observations(&mut self, cx: &mut Context<Self>) {
        self._draft_editor_observations.clear();
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let draft_conversation_views: Vec<Entity<agent_ui::ConversationView>> = multi_workspace
            .read(cx)
            .workspaces()
            .filter_map(|ws| ws.read(cx).panel::<AgentPanel>(cx))
            .flat_map(|panel| panel.read(cx).conversation_views())
            .collect();

        for cv in draft_conversation_views {
            if let Some(thread_view) = cv.read(cx).active_thread() {
                let editor = thread_view.read(cx).message_editor.clone();
                self._draft_editor_observations.push(cx.subscribe(
                    &editor,
                    |this, _editor, event, cx| match event {
                        MessageEditorEvent::Edited => this.schedule_update_entries(false, cx),
                        _ => (),
                    },
                ));
            }
            // Also subscribe to the ConversationView itself so that editor
            // replacements during lifecycle transitions (Loading →
            // Connected) re-wire the editor observation above.
            self._draft_editor_observations.push(cx.subscribe(
                &cv,
                |this, _cv, _event: &StateChange, cx| {
                    this.schedule_update_entries(false, cx);
                },
            ));
        }
    }

    fn select_first_entry(&mut self) {
        self.selection = self
            .contents
            .entries
            .iter()
            .position(|entry| matches!(entry, ListEntry::Thread(_) | ListEntry::Terminal(_)))
            .or_else(|| {
                if self.contents.entries.is_empty() {
                    None
                } else {
                    Some(0)
                }
            });
    }

    fn render_list_entry(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self.contents.entries.get(ix) else {
            return div().into_any_element();
        };
        let is_focused = self.focus_handle.is_focused(window);
        // is_selected means the keyboard selector is here.
        let is_selected = is_focused && self.selection == Some(ix);

        let is_group_header_after_first =
            ix > 0 && matches!(entry, ListEntry::ProjectHeader { .. });

        let is_active = self
            .active_entry
            .as_ref()
            .is_some_and(|active| active.matches_entry(entry));

        let rendered = match entry {
            ListEntry::ProjectHeader {
                key,
                label,
                highlight_positions,
                has_running_threads,
                waiting_thread_count,
                has_notifications,
                is_active: is_active_group,
                has_threads,
            } => {
                let show_chat_groups =
                    !self.has_filter_query(cx) && !self.is_group_collapsed(key, cx);
                self.project_header_menu_handles.entry(ix).or_default();
                self.project_header_new_thread_menu_handles
                    .entry(ix)
                    .or_default();
                let header = self.render_project_header(
                    ix,
                    false,
                    key,
                    label,
                    highlight_positions,
                    *has_running_threads,
                    *waiting_thread_count,
                    *has_notifications,
                    *is_active_group,
                    is_selected,
                    *has_threads,
                    cx,
                );
                if show_chat_groups {
                    v_flex()
                        .w_full()
                        .child(header)
                        // "Pinned" chat-group label removed; only "All Chats" is shown.
                        .child(self.render_chat_group_label("All Chats", IconName::Chat, cx))
                        .into_any_element()
                } else {
                    header
                }
            }
            ListEntry::Thread(thread) => self.render_thread(ix, thread, is_active, is_selected, cx),
            ListEntry::Terminal(terminal) => {
                self.render_terminal(ix, terminal, is_active, is_selected, cx)
            }
        };

        if is_group_header_after_first {
            v_flex()
                .w_full()
                .border_t_1()
                .border_color(cx.theme().colors().border)
                .child(rendered)
                .into_any_element()
        } else {
            rendered
        }
    }

    fn render_remote_project_icon(
        &self,
        ix: usize,
        host: Option<&RemoteConnectionOptions>,
    ) -> Option<AnyElement> {
        let remote_icon_per_type = match host? {
            RemoteConnectionOptions::Wsl(_) => IconName::Linux,
            RemoteConnectionOptions::Docker(_) => IconName::Box,
            _ => IconName::Server,
        };

        Some(
            div()
                .id(format!("remote-project-icon-{}", ix))
                .child(
                    Icon::new(remote_icon_per_type)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .tooltip(Tooltip::text("Remote Project"))
                .into_any_element(),
        )
    }

    fn render_chat_group_label(
        &self,
        label: &'static str,
        _icon: IconName,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sidebar = cx.weak_entity();
        let current_sort = self.thread_sort_mode;
        let sort_menu = PopoverMenu::new(format!("sidebar-chat-sort-{label}"))
            .trigger_with_tooltip(
                IconButton::new(
                    format!("sidebar-chat-sort-trigger-{label}"),
                    current_sort.icon(),
                )
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
                .selected_style(ButtonStyle::Tinted(TintColor::Accent)),
                Tooltip::text("Sort and filter chats"),
            )
            .menu(move |window, cx| {
                let sidebar = sidebar.clone();
                Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    let mut menu = menu.header("Sort Chats");
                    for mode in SidebarThreadSortMode::ALL {
                        let sidebar = sidebar.clone();
                        let entry = ContextMenuEntry::new(mode.label())
                            .icon(mode.icon())
                            .icon_color(Color::Muted)
                            .toggle(ui::IconPosition::Start, mode == current_sort)
                            .handler(move |_window, cx| {
                                sidebar
                                    .update(cx, |sidebar, cx| {
                                        sidebar.thread_sort_mode = mode;
                                        sidebar.update_entries(cx);
                                        sidebar.serialize(cx);
                                        cx.notify();
                                    })
                                    .ok();
                            });
                        menu = menu.item(entry);
                    }
                    let sidebar = sidebar;
                    menu.separator().item(
                        ContextMenuEntry::new("Filter Threads")
                            .icon(IconName::Filter)
                            .icon_color(Color::Muted)
                            .handler(move |window, cx| {
                                sidebar
                                    .update(cx, |sidebar, cx| {
                                        sidebar.activity_bar_expanded = true;
                                        cx.notify();
                                    })
                                    .ok();
                                window.dispatch_action(Box::new(FocusSidebarFilter), cx);
                            }),
                    )
                }))
            });

        let group = SharedString::from(format!("sidebar-chat-row-{}", label));
        h_flex()
            .group(group.clone())
            .w_full()
            .h(Tab::content_height(cx))
            .px_3()
            .gap_1()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant.opacity(0.5))
            .child(
                h_flex().gap_1().items_center().child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div().visible_on_hover(group.clone()).child(
                            Label::new(current_sort.label())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                    )
                    .child(div().visible_on_hover(group).child(sort_menu)),
            )
            .into_any_element()
    }

    fn render_project_header(
        &self,
        ix: usize,
        is_sticky: bool,
        key: &ProjectGroupKey,
        label: &SharedString,
        highlight_positions: &[usize],
        has_running_threads: bool,
        waiting_thread_count: usize,
        has_notifications: bool,
        is_active: bool,
        is_focused: bool,
        has_threads: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host = key.host();

        let has_filter = self.has_filter_query(cx);

        let id_prefix = if is_sticky { "sticky-" } else { "" };
        let id = SharedString::from(format!("{id_prefix}project-header-{ix}"));
        let group_name = SharedString::from(format!("{id_prefix}header-group-{ix}"));

        let is_collapsed = self.is_group_collapsed(key, cx);
        // Chevron disclosure icon commented out along with the icon render above.
        // let disclosure_icon = if is_collapsed {
        //     IconName::ChevronRight
        // } else {
        //     IconName::ChevronDown
        // };

        let drag_space_id = self.resolved_active_space_id(cx);

        let key_for_toggle = key.clone();
        let key_for_focus = key.clone();

        let color = cx.theme().colors();
        let sidebar_base_bg = if is_sticky {
            color.panel_background_for_overlay()
        } else {
            color.panel_background
        };

        // The fade gradient renders as a visible patch on transparent windows,
        // so truncate the label instead.
        let opaque_window = cx.theme().window_background_appearance()
            == WindowBackgroundAppearance::Opaque
            && sidebar_base_bg.a >= 1.0;

        let label = if highlight_positions.is_empty() {
            Label::new(label.clone())
                .when(!is_active, |this| this.color(Color::Muted))
                .when(!opaque_window, |this| this.truncate())
                .into_any_element()
        } else {
            HighlightedLabel::new(label.clone(), highlight_positions.to_vec())
                .when(!is_active, |this| this.color(Color::Muted))
                .when(!opaque_window, |this| this.truncate())
                .into_any_element()
        };

        let base_bg = color.background.blend(sidebar_base_bg);

        let drop_target_background = color.drop_target_background;
        let drop_target_border = color.drop_target_border;
        let hover_solid = base_bg.blend(color.ghost_element_hover);
        let active_solid = base_bg.blend(color.ghost_element_active);

        let group_name_for_gradient = group_name.clone();
        let gradient_overlay = move || {
            GradientFade::new(base_bg, hover_solid, active_solid)
                .width(px(92.0))
                .right(px(-2.0))
                .gradient_stop(0.7)
                .when(!has_filter, |this| {
                    this.group_name(group_name_for_gradient.clone())
                })
        };

        let header = h_flex()
            .id(id)
            .group(&group_name)
            .when(!has_filter, |this| this.cursor_pointer())
            .relative()
            .h(Tab::content_height(cx))
            .w_full()
            .pl_2()
            .pr_1p5()
            .justify_between()
            .border_1()
            .border_r_2()
            .map(|this| {
                if is_focused {
                    this.border_color(color.panel_focused_border)
                } else {
                    this.border_color(gpui::transparent_black())
                }
            })
            .when(!has_filter, |this| {
                this.hover(|s| s.bg(color.ghost_element_hover))
                    .group_active(&group_name, |s| s.bg(color.ghost_element_active))
            })
            .child(
                h_flex()
                    .relative()
                    .min_w_0()
                    .w_full()
                    .gap_1()
                    .child(label)
                    .when_some(self.render_remote_project_icon(ix, host), |this, icon| {
                        this.child(icon)
                    })
                    .when(is_collapsed, |this| {
                        this.when(has_running_threads, |this| {
                            this.child(
                                dx_loading_icon(IconSize::XSmall, Color::Muted)
                                    .with_rotate_animation(2),
                            )
                        })
                        .when(waiting_thread_count > 0, |this| {
                            let tooltip_text = if waiting_thread_count == 1 {
                                "1 thread is waiting for confirmation".to_string()
                            } else {
                                format!(
                                    "{waiting_thread_count} threads are waiting for confirmation",
                                )
                            };
                            this.child(
                                div()
                                    .id(format!("{id_prefix}waiting-indicator-{ix}"))
                                    .child(
                                        Icon::new(IconName::Warning)
                                            .size(IconSize::XSmall)
                                            .color(Color::Warning),
                                    )
                                    .tooltip(Tooltip::text(tooltip_text)),
                            )
                        })
                        .when(
                            has_notifications && !has_running_threads && waiting_thread_count == 0,
                            |this| {
                                this.child(
                                    Icon::new(IconName::Circle)
                                        .size(IconSize::Small)
                                        .color(Color::Accent),
                                )
                            },
                        )
                    }), // Chevron disclosure icon commented out: the workspace row only
                        // shows its path label now (collapse still works via row click).
                        // .when(!has_filter, |this| {
                        //     this.child(
                        //         div()
                        //             .when(!is_focused, |this| this.visible_on_hover(&group_name))
                        //             .child(
                        //                 Icon::new(disclosure_icon)
                        //                     .size(IconSize::Small)
                        //                     .color(Color::Muted),
                        //             ),
                        //     )
                        // }),
            )
            .children(opaque_window.then(|| gradient_overlay()))
            .child(
                h_flex()
                    .children(opaque_window.then(|| gradient_overlay()))
                    .child(
                        h_flex()
                            .gap_px()
                            .pr_1p5()
                            .child(self.render_new_thread_button(
                                ix,
                                id_prefix,
                                key,
                                &group_name,
                                cx,
                            ))
                            .child(self.render_project_header_ellipsis_menu(
                                ix,
                                id_prefix,
                                key,
                                is_active,
                                has_threads,
                                &group_name,
                                cx,
                            ))
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            }),
                    ),
            )
            .map(|this| {
                if !has_threads && is_active {
                    this
                } else {
                    let key_for_focus = key_for_focus.clone();
                    let key_for_toggle = key_for_toggle.clone();
                    let key = key.clone();
                    this.cursor_pointer()
                        .when(!is_active, |this| this.hover(|s| s.bg(hover_solid)))
                        .tooltip(Tooltip::text("Open Workspace"))
                        .on_click(
                            cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                                if event.modifiers().secondary(cx) {
                                    this.activate_or_open_workspace_for_group(
                                        &key_for_focus,
                                        window,
                                        cx,
                                    );
                                } else if !is_collapsed {
                                    this.toggle_collapse(&key_for_toggle, window, cx);
                                } else if let Some(workspace) =
                                    this.multi_workspace.upgrade().and_then(|mw| {
                                        mw.read(cx).workspace_for_paths(
                                            key.path_list(),
                                            key.host(),
                                            cx,
                                        )
                                    })
                                {
                                    // Activate workspace without setting active_entry (no specific thread)
                                    if let Some(multi_workspace) = this.multi_workspace.upgrade() {
                                        multi_workspace.update(cx, |multi_workspace, cx| {
                                            multi_workspace.activate(
                                                workspace.clone(),
                                                None,
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                    if AgentPanel::is_visible(&workspace, cx) {
                                        workspace.update(cx, |workspace, cx| {
                                            workspace.focus_panel::<AgentPanel>(window, cx);
                                        });
                                    }
                                } else {
                                    this.open_workspace_for_group(&key, window, cx);
                                }
                            }),
                        )
                }
            })
            .when_some(
                drag_space_id.filter(|_| !is_sticky),
                |this, drag_space_id| {
                    this.cursor(gpui::CursorStyle::OpenHand)
                        .on_drag(
                            DraggedSidebarSpace {
                                workspace_id: drag_space_id,
                            },
                            |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                        )
                        .drag_over::<DraggedSidebarSpace>(move |header, dragged, _, _cx| {
                            if dragged.workspace_id == drag_space_id {
                                header
                            } else {
                                header
                                    .bg(drop_target_background)
                                    .border_color(drop_target_border)
                            }
                        })
                        .on_drop(cx.listener(
                            move |this, dragged: &DraggedSidebarSpace, _window, cx| {
                                this.reorder_space(dragged.workspace_id, drag_space_id, cx);
                            },
                        ))
                },
            )
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    if event.modifiers().secondary(cx) {
                        this.activate_or_open_workspace_for_group(&key_for_focus, window, cx);
                    } else if !this.has_filter_query(cx) {
                        this.toggle_collapse(&key_for_toggle, window, cx);
                    }
                }),
            )
            .block_mouse_except_scroll();

        if !is_collapsed && !has_threads {
            v_flex()
                .w_full()
                .child(header)
                .child(
                    h_flex()
                        .px_2()
                        .pt_1()
                        .pb_2()
                        .gap(px(7.))
                        .child(Icon::new(IconName::Circle).size(IconSize::Small).color(
                            Color::Custom(cx.theme().colors().icon_placeholder.opacity(0.1)),
                        ))
                        .child(
                            Label::new("No threads yet")
                                .size(LabelSize::Small)
                                .color(Color::Placeholder),
                        ),
                )
                .into_any_element()
        } else {
            header.into_any_element()
        }
    }

    fn render_new_thread_button(
        &self,
        ix: usize,
        id_prefix: &str,
        key: &ProjectGroupKey,
        group_name: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus_handle = self.focus_handle.clone();

        let menu_handle = self
            .project_header_new_thread_menu_handles
            .get(&ix)
            .cloned()
            .unwrap_or_default();
        let is_menu_open = menu_handle.is_deployed();

        let button = IconButton::new(
            SharedString::from(format!("{id_prefix}project-header-new-thread-{ix}")),
            IconName::Plus,
        )
        .when(!is_menu_open && !self.has_filter_query(cx), |button| {
            let color = cx.theme().colors();
            button
                .hover_background(color.element_background)
                .active_background(color.element_active)
        })
        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
        .icon_size(IconSize::Small)
        .when(!is_menu_open, |this| this.visible_on_hover(group_name));

        let open_workspaces = self
            .multi_workspace
            .upgrade()
            .map(|mw| {
                mw.read(cx)
                    .workspaces_for_project_group(key, cx)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        if open_workspaces.is_empty() {
            let key = key.clone();
            return button
                .tooltip(move |_, cx| {
                    Tooltip::for_action_in("Start New Agent Thread", &NewThread, &focus_handle, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_group_expanded(&key, true, cx);
                    this.selection = None;
                    if let Some(workspace) = this.workspace_for_group(&key, cx) {
                        this.create_new_entry(&workspace, window, cx);
                    } else {
                        this.open_workspace_and_create_entry(
                            &key,
                            NewEntryTarget::LastCreatedKind,
                            window,
                            cx,
                        );
                    }
                }))
                .into_any_element();
        }

        let this = cx.weak_entity();
        let key = key.clone();

        PopoverMenu::new(SharedString::from(format!(
            "{id_prefix}project-header-new-thread-menu-{ix}"
        )))
        .with_handle(menu_handle)
        .trigger_with_tooltip(button, move |_, cx| {
            Tooltip::for_action_in("Start New Agent Thread", &NewThread, &focus_handle, cx)
        })
        .anchor(gpui::Anchor::TopLeft)
        .on_open(Rc::new({
            let this = this.clone();
            move |_window, cx| {
                this.update(cx, |_sidebar, cx| cx.notify()).ok();
            }
        }))
        .menu(move |window, cx| {
            let this = this.clone();
            let key = key.clone();
            let open_workspaces = open_workspaces.clone();
            let active_workspace = this
                .read_with(cx, |sidebar, cx| {
                    sidebar
                        .multi_workspace
                        .upgrade()
                        .map(|mw| mw.read(cx).workspace().clone())
                })
                .ok()
                .flatten();
            let workspace_labels: Vec<_> = open_workspaces
                .iter()
                .map(|workspace| workspace_menu_worktree_labels(workspace, cx))
                .collect();

            Some(ContextMenu::build(
                window,
                cx,
                move |mut menu, _window, cx| {
                    menu = menu.header("New Thread In…");

                    for (workspace_index, (workspace, labels)) in open_workspaces
                        .iter()
                        .cloned()
                        .zip(workspace_labels.iter().cloned())
                        .enumerate()
                    {
                        let is_active_workspace = active_workspace.as_ref() == Some(&workspace);
                        let tooltip = root_paths_tooltip(&workspace.read(cx).root_paths(cx));
                        menu = menu.custom_entry(
                            move |_window, _cx| {
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .justify_between()
                                    .child(
                                        h_flex()
                                            .id(("new-thread-worktree", workspace_index))
                                            .min_w_0()
                                            .gap_1()
                                            .children(labels.iter().enumerate().map(
                                                |(label_ix, label)| {
                                                    h_flex()
                                                        .gap_1()
                                                        .when(label_ix > 0, |this| {
                                                            this.child(Label::new("•").alpha(0.25))
                                                        })
                                                        .child(label.render())
                                                        .into_any_element()
                                                },
                                            ))
                                            .tooltip(Tooltip::text(tooltip.clone())),
                                    )
                                    .when(is_active_workspace, |this| {
                                        this.child(
                                            Icon::new(IconName::Check)
                                                .size(IconSize::Small)
                                                .color(Color::Accent),
                                        )
                                    })
                                    .into_any_element()
                            },
                            {
                                let this = this.clone();
                                let key = key.clone();
                                move |window, cx| {
                                    this.update(cx, |sidebar, cx| {
                                        sidebar.set_group_expanded(&key, true, cx);
                                        sidebar.selection = None;
                                        sidebar.create_new_entry(&workspace, window, cx);
                                    })
                                    .ok();
                                }
                            },
                        );
                    }

                    let base_workspaces = worktree_creation_base_workspaces(
                        &key,
                        active_workspace.as_ref(),
                        &open_workspaces,
                        cx,
                    );
                    let mut has_creation_submenu = false;
                    for (base_workspace, is_named) in base_workspaces {
                        // Only offer worktree creation when the base project can
                        // actually create one; otherwise the submenu would expand to
                        // nothing. Mirrors the picker's `creation_blocked_reason`.
                        let creation_blocked = {
                            let project = base_workspace.read(cx).project().read(cx);
                            project.is_via_collab() || project.repositories(cx).is_empty()
                        };
                        if creation_blocked {
                            continue;
                        }
                        let submenu_label = open_workspaces
                            .iter()
                            .position(|workspace| *workspace == base_workspace)
                            .and_then(|workspace_index| workspace_labels.get(workspace_index))
                            .filter(|_| is_named)
                            .map_or_else(
                                || "Create New Worktree…".to_string(),
                                |labels| {
                                    format!(
                                        "Create New Worktree in {}…",
                                        labels.iter().map(|label| label.text()).join(" • ")
                                    )
                                },
                            );
                        if !has_creation_submenu {
                            menu = menu.separator();
                            has_creation_submenu = true;
                        }
                        let this = this.clone();
                        menu = menu.submenu(submenu_label, {
                            move |mut submenu, _window, submenu_cx| {
                                let project = base_workspace.read(submenu_cx).project().clone();
                                let project_ref = project.read(submenu_cx);
                                let has_multiple_repositories =
                                    project_ref.repositories(submenu_cx).len() > 1;
                                let current_branch =
                                    project_ref.active_repository(submenu_cx).and_then(|repo| {
                                        repo.read(submenu_cx)
                                            .branch
                                            .as_ref()
                                            .map(|branch| branch.name().to_string())
                                    });
                                let default_branch = this
                                    .read_with(submenu_cx, |sidebar, cx| {
                                        sidebar.worktree_default_branch(&base_workspace, cx)
                                    })
                                    .ok()
                                    .flatten();

                                let targets = worktree_create_targets(
                                    has_multiple_repositories,
                                    default_branch,
                                    current_branch.as_deref(),
                                );
                                for target in targets {
                                    let label = format!(
                                        "Based on {}",
                                        target.branch_label(
                                            has_multiple_repositories,
                                            current_branch.as_deref(),
                                        )
                                    );
                                    let branch_target = target.branch_target();
                                    let workspace = base_workspace.clone();
                                    submenu = submenu.entry(label, None, move |window, cx| {
                                        create_worktree_in_workspace(
                                            &workspace,
                                            branch_target.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }

                                submenu
                            }
                        });
                    }

                    menu
                },
            ))
        })
        .anchor(gpui::Anchor::TopRight)
        .offset(gpui::Point {
            x: px(0.),
            y: px(1.),
        })
        .into_any_element()
    }

    // Warms `worktree_default_branches` for every open workspace, so the submenu can read the result synchronously when it opens.
    // The cache is keyed by Git identity, not by project group: the Delta checkouts of one group are separate clones with their own refs.
    fn prefetch_worktree_default_branches(&mut self, cx: &mut Context<Self>) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let workspaces = multi_workspace
            .read(cx)
            .workspaces()
            .cloned()
            .collect::<Vec<_>>();
        let mut default_branch_keys = HashSet::new();
        for workspace in workspaces {
            let default_branch_key = git_project_group_key(&workspace, cx);
            self.prefetch_worktree_default_branch(&default_branch_key, &workspace, cx);
            default_branch_keys.insert(default_branch_key);
        }
        self.worktree_default_branches
            .retain(|default_branch_key, _| default_branch_keys.contains(default_branch_key));
    }

    fn worktree_default_branch(
        &self,
        workspace: &Entity<Workspace>,
        cx: &App,
    ) -> Option<RemoteBranchName> {
        match self
            .worktree_default_branches
            .get(&git_project_group_key(workspace, cx))
        {
            Some(DefaultBranchCache::Resolved(branch)) => branch.clone(),
            _ => None,
        }
    }

    fn prefetch_worktree_default_branch(
        &mut self,
        key: &ProjectGroupKey,
        workspace: &Entity<Workspace>,
        cx: &mut Context<Self>,
    ) {
        // Presence of the key means the group is already pending or resolved. The
        // no-repository case is deliberately not inserted so it retries on a
        // later rebuild once the repository has finished loading.
        if self.worktree_default_branches.contains_key(key) {
            return;
        }
        let Some(repository) = workspace.read(cx).project().read(cx).active_repository(cx) else {
            return;
        };
        let request = repository.update(cx, |repository, _| repository.default_branch(true));
        self.worktree_default_branches
            .insert(key.clone(), DefaultBranchCache::Pending);
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let default_branch = request.await.ok().and_then(Result::ok).flatten();
            let parsed = default_branch.as_deref().and_then(RemoteBranchName::parse);
            this.update(cx, |sidebar, cx| {
                sidebar
                    .worktree_default_branches
                    .insert(key, DefaultBranchCache::Resolved(parsed));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_project_header_ellipsis_menu(
        &self,
        ix: usize,
        id_prefix: &str,
        project_group_key: &ProjectGroupKey,
        is_active: bool,
        has_threads: bool,
        group_name: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let multi_workspace = self.multi_workspace.clone();
        let project_group_key = project_group_key.clone();

        let show_multi_project_entries = multi_workspace
            .read_with(cx, |mw, _| {
                project_group_key.host().is_none() && mw.project_group_keys().len() >= 2
            })
            .unwrap_or(false);

        let this = cx.weak_entity();

        let trigger_id = SharedString::from(format!("{id_prefix}-ellipsis-menu-{ix}"));
        let menu_handle = self
            .project_header_menu_handles
            .get(&ix)
            .cloned()
            .unwrap_or_default();
        let is_menu_open = menu_handle.is_deployed();

        PopoverMenu::new(format!("{id_prefix}project-header-menu-{ix}"))
            .with_handle(menu_handle)
            .trigger(
                IconButton::new(trigger_id, IconName::Ellipsis)
                    .when(!is_menu_open && !self.has_filter_query(cx), |button| {
                        let color = cx.theme().colors();
                        button
                            .hover_background(color.element_background)
                            .active_background(color.element_active)
                    })
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .icon_size(IconSize::Small)
                    .when(!is_menu_open, |el| el.visible_on_hover(group_name)),
            )
            .on_open(Rc::new({
                let this = this.clone();
                move |_window, cx| {
                    this.update(cx, |_, cx| cx.notify()).ok();
                }
            }))
            .menu(move |window, cx| {
                let multi_workspace = multi_workspace.clone();
                let project_group_key = project_group_key.clone();
                let this_for_menu = this.clone();

                let open_workspaces = multi_workspace
                    .read_with(cx, |multi_workspace, cx| {
                        multi_workspace
                            .workspaces_for_project_group(&project_group_key, cx)
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();

                // Compute reorder state at menu-open time so it reflects the
                // most recent group ordering.
                let (group_index, total_groups) = multi_workspace
                    .read_with(cx, |mw, _| {
                        let keys = mw.project_group_keys();
                        let index = keys.iter().position(|k| k == &project_group_key);
                        (index, keys.len())
                    })
                    .unwrap_or((None, 0));
                let show_reorder_entries = total_groups >= 2;
                let can_move_up = group_index.is_some_and(|i| i > 0);
                let can_move_down = group_index.is_some_and(|i| i + 1 < total_groups);

                let active_workspace = this_for_menu
                    .read_with(cx, |sidebar, cx| sidebar.active_workspace(cx))
                    .ok()
                    .flatten();
                let workspace_labels: Vec<_> = open_workspaces
                    .iter()
                    .map(|workspace| workspace_menu_worktree_labels(workspace, cx))
                    .collect();
                let workspace_is_active: Vec<_> = open_workspaces
                    .iter()
                    .map(|workspace| active_workspace.as_ref() == Some(workspace))
                    .collect();

                let menu =
                    ContextMenu::build_persistent(window, cx, move |menu, _window, menu_cx| {
                        let menu = menu.end_slot_action(Box::new(menu::SecondaryConfirm));
                        let weak_menu = menu_cx.weak_entity();

                        let menu = menu.when(show_multi_project_entries, |this| {
                            this.entry(
                                "Open Project in New Window",
                                Some(Box::new(workspace::MoveProjectToNewWindow)),
                                {
                                    let project_group_key = project_group_key.clone();
                                    let multi_workspace = multi_workspace.clone();
                                    move |window, cx| {
                                        multi_workspace
                                            .update(cx, |multi_workspace, cx| {
                                                multi_workspace
                                                    .open_project_group_in_new_window(
                                                        &project_group_key,
                                                        window,
                                                        cx,
                                                    )
                                                    .detach_and_log_err(cx);
                                            })
                                            .ok();
                                    }
                                },
                            )
                        });

                        let menu = menu
                            .custom_entry(
                                {
                                    move |_window, cx| {
                                        let action = h_flex()
                                            .opacity(0.6)
                                            .children(render_modifiers(
                                                &Modifiers::secondary_key(cx),
                                                PlatformStyle::platform(),
                                                None,
                                                Some(TextSize::Default.rems(cx).into()),
                                                false,
                                            ))
                                            .child(Label::new("-click").color(Color::Muted));

                                        let label = if has_threads {
                                            "Focus Last Project"
                                        } else {
                                            "Focus Project"
                                        };

                                        h_flex()
                                            .w_full()
                                            .justify_between()
                                            .gap_4()
                                            .child(
                                                Label::new(label)
                                                    .when(is_active, |s| s.color(Color::Disabled)),
                                            )
                                            .child(action)
                                            .into_any_element()
                                    }
                                },
                                {
                                    let project_group_key = project_group_key.clone();
                                    let this = this_for_menu.clone();
                                    move |window, cx| {
                                        if is_active {
                                            return;
                                        }
                                        this.update(cx, |sidebar, cx| {
                                            sidebar.activate_or_open_workspace_for_group(
                                                &project_group_key,
                                                window,
                                                cx,
                                            );
                                        })
                                        .ok();
                                    }
                                },
                            )
                            .selectable(!is_active);

                        let menu = if open_workspaces.is_empty() {
                            menu
                        } else {
                            let mut menu = menu.separator().header("Open Worktrees");

                            for (
                                workspace_index,
                                ((workspace, workspace_label), is_active_workspace),
                            ) in open_workspaces
                                .iter()
                                .cloned()
                                .zip(workspace_labels.iter().cloned())
                                .zip(workspace_is_active.iter().copied())
                                .enumerate()
                            {
                                let activate_multi_workspace = multi_workspace.clone();
                                let close_multi_workspace = multi_workspace.clone();
                                let activate_weak_menu = weak_menu.clone();
                                let close_weak_menu = weak_menu.clone();
                                let activate_workspace = workspace.clone();
                                let tooltip = root_paths_tooltip(
                                    &workspace.read(menu_cx).root_paths(menu_cx),
                                );

                                menu = menu.custom_entry(
                                    move |_window, _cx| {
                                        let close_multi_workspace = close_multi_workspace.clone();
                                        let close_weak_menu = close_weak_menu.clone();
                                        let close_workspace = workspace.clone();
                                        let row_group_name = SharedString::from(format!(
                                            "workspace-menu-row-{workspace_index}"
                                        ));

                                        h_flex()
                                            .w_full()
                                            .group(&row_group_name)
                                            .justify_between()
                                            .child(
                                                h_flex()
                                                    .id(("open-worktree", workspace_index))
                                                    .min_w_0()
                                                    .gap_1()
                                                    .children(
                                                        workspace_label.iter().enumerate().map(
                                                            |(label_ix, label)| {
                                                                h_flex()
                                                                    .gap_1()
                                                                    .when(label_ix > 0, |this| {
                                                                        this.child(
                                                                            Label::new("•")
                                                                                .alpha(0.25),
                                                                        )
                                                                    })
                                                                    .child(label.render())
                                                                    .into_any_element()
                                                            },
                                                        ),
                                                    )
                                                    .tooltip(Tooltip::text(tooltip.clone())),
                                            )
                                            .when(is_active_workspace, |this| {
                                                this.pr_1().child(
                                                    Icon::new(IconName::Check)
                                                        .size(IconSize::Small)
                                                        .color(Color::Accent),
                                                )
                                            })
                                            .when(!is_active_workspace, |this| {
                                                let close_multi_workspace =
                                                    close_multi_workspace.clone();
                                                let close_weak_menu = close_weak_menu.clone();
                                                let close_workspace = close_workspace.clone();

                                                this.child(
                                                    IconButton::new(
                                                        ("close-workspace", workspace_index),
                                                        IconName::Close,
                                                    )
                                                    .icon_size(IconSize::Small)
                                                    .shape(ui::IconButtonShape::Square)
                                                    .style(ButtonStyle::Subtle)
                                                    .visible_on_hover(&row_group_name)
                                                    .tooltip(Tooltip::text("Close Workspace"))
                                                    .on_click(move |_, window, cx| {
                                                        cx.stop_propagation();
                                                        window.prevent_default();
                                                        close_multi_workspace
                                                            .update(cx, |multi_workspace, cx| {
                                                                multi_workspace
                                                                    .remove(
                                                                        [close_workspace.clone()],
                                                                        RemovalIntent::CloseProject,
                                                                        window,
                                                                        cx,
                                                                    )
                                                                    .detach_and_log_err(cx);
                                                            })
                                                            .ok();
                                                        close_weak_menu
                                                            .update(cx, |_, cx| {
                                                                cx.emit(DismissEvent)
                                                            })
                                                            .ok();
                                                    }),
                                                )
                                            })
                                            .into_any_element()
                                    },
                                    move |window, cx| {
                                        activate_multi_workspace
                                            .update(cx, |multi_workspace, cx| {
                                                multi_workspace.activate(
                                                    activate_workspace.clone(),
                                                    None,
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .ok();
                                        defer_menu_dismissal(&activate_weak_menu, window, cx);
                                    },
                                );
                            }

                            let shows_worktree_picker = multi_workspace
                                .read_with(menu_cx, |multi_workspace, cx| {
                                    worktree_picker_workspace(
                                        multi_workspace,
                                        &project_group_key,
                                        cx,
                                    )
                                    .is_some()
                                })
                                .unwrap_or(false);
                            if shows_worktree_picker {
                                let multi_workspace = multi_workspace.clone();
                                let project_group_key = project_group_key.clone();
                                let weak_menu = weak_menu.clone();
                                menu = menu.separator();
                                menu = menu.entry("Switch Worktree…", None, move |window, cx| {
                                    let multi_workspace = multi_workspace.clone();
                                    let project_group_key = project_group_key.clone();
                                    let weak_menu = weak_menu.clone();
                                    window.defer(cx, move |window, cx| {
                                        weak_menu.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
                                        window.defer(cx, move |window, cx| {
                                            open_worktree_picker(
                                                &multi_workspace,
                                                &project_group_key,
                                                window,
                                                cx,
                                            );
                                        });
                                    });
                                });
                            }

                            menu
                        };

                        let menu = menu.when(show_reorder_entries, |this| {
                            let move_up_multi_workspace = multi_workspace.clone();
                            let move_up_key = project_group_key.clone();
                            let move_up_weak_menu = weak_menu.clone();
                            let move_down_multi_workspace = multi_workspace.clone();
                            let move_down_key = project_group_key.clone();
                            let move_down_weak_menu = weak_menu.clone();

                            this.separator()
                                .item(
                                    ContextMenuEntry::new("Move Up")
                                        .action(Box::new(MoveProjectUp))
                                        .disabled(!can_move_up)
                                        .handler(move |window, cx| {
                                            move_up_multi_workspace
                                                .update(cx, |mw, cx| {
                                                    mw.move_project_group_up(&move_up_key, cx);
                                                })
                                                .ok();
                                            defer_menu_dismissal(&move_up_weak_menu, window, cx);
                                        }),
                                )
                                .item(
                                    ContextMenuEntry::new("Move Down")
                                        .action(Box::new(MoveProjectDown))
                                        .disabled(!can_move_down)
                                        .handler(move |window, cx| {
                                            move_down_multi_workspace
                                                .update(cx, |mw, cx| {
                                                    mw.move_project_group_down(&move_down_key, cx);
                                                })
                                                .ok();
                                            defer_menu_dismissal(&move_down_weak_menu, window, cx);
                                        }),
                                )
                        });

                        let project_group_key = project_group_key.clone();
                        let remove_multi_workspace = multi_workspace.clone();
                        menu.separator().entry("Remove", None, move |window, cx| {
                            remove_multi_workspace
                                .update(cx, |multi_workspace, cx| {
                                    multi_workspace
                                        .remove_project_group(&project_group_key, window, cx)
                                        .detach_and_log_err(cx);
                                })
                                .ok();
                            defer_menu_dismissal(&weak_menu, window, cx);
                        })
                    });

                let this = this.clone();

                window
                    .subscribe(&menu, cx, move |_, _: &gpui::DismissEvent, _window, cx| {
                        this.update(cx, |_, cx| cx.notify()).ok();
                    })
                    .detach();

                Some(menu)
            })
            .anchor(gpui::Anchor::TopRight)
            .offset(gpui::Point {
                x: px(0.),
                y: px(1.),
            })
            .into_any_element()
    }

    fn render_sticky_header(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scroll_top = self.list_state.logical_scroll_top();

        let &header_idx = self
            .contents
            .project_header_indices
            .iter()
            .rev()
            .find(|&&idx| idx <= scroll_top.item_ix)?;

        let needs_sticky = header_idx < scroll_top.item_ix
            || (header_idx == scroll_top.item_ix && scroll_top.offset_in_item > px(0.));

        if !needs_sticky {
            return None;
        }

        let ListEntry::ProjectHeader {
            key,
            label,
            highlight_positions,
            has_running_threads,
            waiting_thread_count,
            has_notifications,
            is_active,
            has_threads,
        } = self.contents.entries.get(header_idx)?
        else {
            return None;
        };

        let is_focused = self.focus_handle.is_focused(window);
        let is_selected = is_focused && self.selection == Some(header_idx);

        let header_element = self.render_project_header(
            header_idx,
            true,
            key,
            &label,
            &highlight_positions,
            *has_running_threads,
            *waiting_thread_count,
            *has_notifications,
            *is_active,
            is_selected,
            *has_threads,
            cx,
        );

        let top_offset = self
            .contents
            .project_header_indices
            .iter()
            .find(|&&idx| idx > header_idx)
            .and_then(|&next_idx| {
                let bounds = self.list_state.bounds_for_item(next_idx)?;
                let viewport = self.list_state.viewport_bounds();
                let y_in_viewport = bounds.origin.y - viewport.origin.y;
                let header_height = bounds.size.height;
                (y_in_viewport < header_height).then_some(y_in_viewport - header_height)
            })
            .unwrap_or(px(0.));

        let color = cx.theme().colors();
        let background = color.panel_background_for_overlay();

        let element = v_flex()
            .absolute()
            .top(top_offset)
            .left_0()
            .w_full()
            .bg(background)
            .border_b_1()
            .border_color(color.border.opacity(0.5))
            .child(header_element)
            .shadow_sm()
            .into_any_element();

        Some(element)
    }

    fn toggle_collapse(
        &mut self,
        project_group_key: &ProjectGroupKey,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_collapsed = self.is_group_collapsed(project_group_key, cx);
        self.set_group_expanded(project_group_key, is_collapsed, cx);
        self.update_entries(cx);
    }

    fn dispatch_context(&self, window: &Window, cx: &Context<Self>) -> KeyContext {
        let mut dispatch_context = KeyContext::new_with_defaults(cx.platform_info().os);
        dispatch_context.add("ThreadsSidebar");
        dispatch_context.add("menu");

        let is_archived_search_focused = matches!(&self.view, SidebarView::Archive(archive) if archive.read(cx).is_filter_editor_focused(window, cx));

        let is_renaming = self
            .thread_rename_editor
            .focus_handle(cx)
            .is_focused(window);

        let identifier = if self.filter_editor.focus_handle(cx).is_focused(window)
            || is_archived_search_focused
        {
            "searching"
        } else if is_renaming {
            "editing"
        } else {
            "not_searching"
        };

        dispatch_context.add(identifier);
        dispatch_context
    }

    fn focus_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.is_focused(window) {
            return;
        }

        if let SidebarView::Archive(archive) = &self.view {
            let has_selection = archive.read(cx).has_selection();
            if !has_selection {
                archive.update(cx, |view, cx| view.focus_filter_editor(window, cx));
            }
        } else if self.selection.is_none() {
            self.filter_editor.focus_handle(cx).focus(window, cx);
        }
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_target.is_some() {
            self.finish_entry_rename(window, cx);
            return;
        }

        if self.filter_editor.read(cx).is_focused(window) {
            if self.reset_filter_editor_text(window, cx) {
                self.selection = None;
                self.update_entries(cx);
                return;
            }

            if self.selection.is_none() {
                self.select_first_entry();
            }
            if self.selection.is_some() {
                self.focus_handle.focus(window, cx);
                cx.notify();
            }
            return;
        }

        if self.reset_filter_editor_text(window, cx) {
            self.update_entries(cx);
        } else {
            self.selection = None;
            self.filter_editor.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    fn focus_sidebar_filter(
        &mut self,
        _: &FocusSidebarFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.activity_bar_expanded {
            self.activity_bar_expanded = true;
            self.serialize(cx);
        }
        self.selection = None;
        if let SidebarView::Archive(archive) = &self.view {
            archive.update(cx, |view, cx| {
                view.clear_selection();
                view.focus_filter_editor(window, cx);
            });
        } else {
            self.filter_editor.focus_handle(cx).focus(window, cx);
        }

        // When vim mode is active, the editor defaults to normal mode which
        // blocks text input. Switch to insert mode so the user can type
        // immediately.
        if VimModeSetting::get_global(cx).0 {
            if let Ok(action) = cx.build_action("vim::SwitchToInsertMode", None) {
                window.dispatch_action(action, cx);
            }
        }

        cx.notify();
    }

    fn reset_filter_editor_text(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.filter_editor.update(cx, |editor, cx| {
            if editor.buffer().read(cx).len(cx).0 > 0 {
                editor.set_text("", window, cx);
                true
            } else {
                false
            }
        })
    }

    fn has_filter_query(&self, cx: &App) -> bool {
        !self.filter_editor.read(cx).text(cx).is_empty()
    }

    fn start_renaming_entry(
        &mut self,
        ix: usize,
        target: RenameTarget,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rename_target == Some(target) {
            self.thread_rename_editor.update(cx, |editor, cx| {
                editor.select_all(&editor::actions::SelectAll, window, cx);
                editor.focus_handle(cx).focus(window, cx);
            });
            return;
        }
        if self.rename_target.is_some() {
            self.finish_entry_rename(window, cx);
        }

        self.selection = Some(ix);
        self.rename_target = Some(target);
        self.suppress_next_rename_edit = true;
        self.list_state.scroll_to_reveal_item(ix);
        self.thread_rename_editor.update(cx, |editor, cx| {
            editor.set_text(title, window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    fn handle_thread_rename_editor_event(
        &mut self,
        title_editor: &Entity<Editor>,
        event: &editor::EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            editor::EditorEvent::BufferEdited => {
                if self.suppress_next_rename_edit {
                    self.suppress_next_rename_edit = false;
                    return;
                }
                if !title_editor.read(cx).is_focused(window) {
                    return;
                }
                let new_title = title_editor.read(cx).text(cx);
                if new_title.is_empty() {
                    return;
                }
                if let Some(shortcut_id) = &self.renaming_grid_shortcut_id {
                    let shortcut_id = shortcut_id.clone();
                    self.apply_grid_shortcut_rename(&shortcut_id, new_title, cx);
                    return;
                }
                let Some(target) = self.rename_target else {
                    return;
                };
                if matches!(target, RenameTarget::Thread(_)) && new_title.is_empty() {
                    return;
                }
                let new_title = SharedString::from(new_title);
                match target {
                    RenameTarget::Thread(thread_id) => {
                        self.apply_thread_rename(thread_id, new_title, window, cx);
                    }
                    RenameTarget::Terminal(terminal_id) => {
                        self.apply_terminal_rename(terminal_id, new_title, cx);
                    }
                }
            }
            editor::EditorEvent::Blurred => {
                if self.renaming_grid_shortcut_id.is_some() {
                    self.finish_grid_shortcut_rename(window, cx);
                } else {
                    self.finish_entry_rename(window, cx);
                }
            }
            _ => {}
        }
    }

    fn apply_grid_shortcut_rename(
        &mut self,
        shortcut_id: &str,
        new_title: String,
        cx: &mut Context<Self>,
    ) {
        let shortcut_id = shortcut_id.trim_start_matches("sidebar-grid-pinned-");
        if let Some(shortcut) = self.grid_shortcuts.iter_mut().find(|s| s.id == shortcut_id) {
            shortcut.label = new_title;
            self.serialize(cx);
            self.grid_entry_cache.borrow_mut().clear();
            cx.notify();
        }
    }

    fn finish_grid_shortcut_rename(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.renaming_grid_shortcut_id = None;
        cx.notify();
    }

    fn start_renaming_grid_shortcut(
        &mut self,
        shortcut_id: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_entry_rename(window, cx);
        self.suppress_next_rename_edit = true;
        self.thread_rename_editor.update(cx, |editor, cx| {
            editor.set_text(title, window, cx);
            editor.select_all(&Default::default(), window, cx);
        });
        self.renaming_grid_shortcut_id = Some(shortcut_id);
        self.thread_rename_editor.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn apply_thread_rename(
        &mut self,
        thread_id: ThreadId,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut found = false;
        if let Some(multi_workspace) = self.multi_workspace.upgrade() {
            let workspaces: Vec<_> = multi_workspace.read(cx).workspaces().cloned().collect();
            for workspace in workspaces {
                if let Some(agent_panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
                    if let Some(view) = agent_panel
                        .read(cx)
                        .conversation_view_for_id(&thread_id, cx)
                        && let Some(thread_view) = view.read(cx).root_thread_view()
                    {
                        thread_view.update(cx, |thread_view, cx| {
                            thread_view.rename(title.clone(), window, cx);
                        });
                        found = true;
                    }
                }
            }
        }

        if !found {
            ThreadMetadataStore::global(cx).update(cx, |store, cx| {
                store.set_title_override(thread_id, title, cx);
            });
        }
    }

    fn apply_terminal_rename(
        &mut self,
        terminal_id: TerminalId,
        title: SharedString,
        cx: &mut Context<Self>,
    ) {
        let mut found = false;
        if let Some(multi_workspace) = self.multi_workspace.upgrade() {
            let workspaces: Vec<_> = multi_workspace.read(cx).workspaces().cloned().collect();
            for workspace in workspaces {
                if let Some(agent_panel) = workspace.read(cx).panel::<AgentPanel>(cx)
                    && agent_panel.update(cx, |agent_panel, cx| {
                        agent_panel.rename_terminal(terminal_id, title.clone(), cx)
                    })
                {
                    found = true;
                }
            }
        }

        if !found {
            TerminalThreadMetadataStore::global(cx).update(cx, |store, cx| {
                store.rename_terminal(terminal_id, title, cx);
            });
        }
    }

    fn finish_entry_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.rename_target.take().is_none() {
            return false;
        }
        self.focus_handle.focus(window, cx);
        self.update_entries(cx);
        true
    }

    fn editor_move_down(&mut self, _: &MoveDown, window: &mut Window, cx: &mut Context<Self>) {
        self.select_next(&SelectNext, window, cx);
        if self.selection.is_some() {
            self.focus_handle.focus(window, cx);
        }
    }

    fn editor_move_up(&mut self, _: &MoveUp, window: &mut Window, cx: &mut Context<Self>) {
        self.select_previous(&SelectPrevious, window, cx);
        if self.selection.is_some() {
            self.focus_handle.focus(window, cx);
        }
    }

    fn editor_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_none() {
            self.select_next(&SelectNext, window, cx);
        }
        if self.selection.is_some() {
            self.focus_handle.focus(window, cx);
        }
    }

    fn select_next(&mut self, _: &SelectNext, _window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.selection {
            Some(ix) if ix + 1 < self.contents.entries.len() => ix + 1,
            Some(_) if !self.contents.entries.is_empty() => 0,
            None if !self.contents.entries.is_empty() => 0,
            _ => return,
        };
        self.selection = Some(next);
        self.list_state.scroll_to_reveal_item(next);
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        match self.selection {
            Some(0) => {
                self.selection = None;
                self.filter_editor.focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            Some(ix) => {
                self.selection = Some(ix - 1);
                self.list_state.scroll_to_reveal_item(ix - 1);
                cx.notify();
            }
            None if !self.contents.entries.is_empty() => {
                let last = self.contents.entries.len() - 1;
                self.selection = Some(last);
                self.list_state.scroll_to_reveal_item(last);
                cx.notify();
            }
            None => {}
        }
    }

    fn select_first(&mut self, _: &SelectFirst, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.contents.entries.is_empty() {
            self.selection = Some(0);
            self.list_state.scroll_to_reveal_item(0);
            cx.notify();
        }
    }

    fn select_last(&mut self, _: &SelectLast, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(last) = self.contents.entries.len().checked_sub(1) {
            self.selection = Some(last);
            self.list_state.scroll_to_reveal_item(last);
            cx.notify();
        }
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.finish_entry_rename(window, cx) {
            return;
        }

        let Some(ix) = self.selection else { return };
        let Some(entry) = self.contents.entries.get(ix) else {
            return;
        };

        match entry {
            ListEntry::ProjectHeader { key, .. } => {
                let key = key.clone();
                self.toggle_collapse(&key, window, cx);
            }
            ListEntry::Thread(thread) => {
                let metadata = thread.metadata.clone();
                match &thread.workspace {
                    ThreadEntryWorkspace::Open(workspace) => {
                        let workspace = workspace.clone();
                        self.activate_thread(metadata, &workspace, false, window, cx);
                    }
                    ThreadEntryWorkspace::Closed {
                        folder_paths,
                        project_group_key,
                    } => {
                        let folder_paths = folder_paths.clone();
                        let project_group_key = project_group_key.clone();
                        self.open_workspace_and_activate_thread(
                            metadata,
                            folder_paths,
                            &project_group_key,
                            window,
                            cx,
                        );
                    }
                }
            }
            ListEntry::Terminal(terminal) => {
                let metadata = terminal.metadata.clone();
                let workspace = terminal.workspace.clone();
                self.activate_terminal_entry(metadata, workspace, false, window, cx);
            }
        }
    }

    fn load_agent_thread_in_workspace(
        workspace: &Entity<Workspace>,
        metadata: &ThreadMetadata,
        focus: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let load_thread = |agent_panel: Entity<AgentPanel>,
                           metadata: &ThreadMetadata,
                           focus: bool,
                           window: &mut Window,
                           cx: &mut App| {
            agent_panel.update(cx, |panel, cx| {
                panel.load_agent_thread(
                    Agent::from(metadata.agent_id.clone()),
                    metadata.thread_id,
                    Some(metadata.folder_paths().clone()),
                    metadata.title.clone(),
                    focus,
                    AgentThreadSource::Sidebar,
                    window,
                    cx,
                );
            });
        };

        let mut existing_panel = None;
        workspace.update(cx, |workspace, cx| {
            if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                existing_panel = Some(panel);
            }
        });

        if let Some(agent_panel) = existing_panel {
            load_thread(agent_panel, metadata, focus, window, cx);
            workspace.update(cx, |workspace, cx| {
                if focus {
                    workspace.focus_panel::<AgentPanel>(window, cx);
                } else {
                    workspace.reveal_panel::<AgentPanel>(window, cx);
                }
            });
            return;
        }

        let workspace = workspace.downgrade();
        let metadata = metadata.clone();
        let mut async_window_cx = window.to_async(cx);
        cx.spawn(async move |_cx| {
            let panel = AgentPanel::load(workspace.clone(), async_window_cx.clone()).await?;

            workspace.update_in(&mut async_window_cx, |workspace, window, cx| {
                let panel = workspace.panel::<AgentPanel>(cx).unwrap_or_else(|| {
                    workspace.add_panel(panel.clone(), window, cx);
                    panel.clone()
                });
                load_thread(panel, &metadata, focus, window, cx);
                if focus {
                    workspace.focus_panel::<AgentPanel>(window, cx);
                } else {
                    workspace.reveal_panel::<AgentPanel>(window, cx);
                }
            })?;

            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn open_closed_native_thread_as_markdown(
        session_id: &acp::SessionId,
        title: Option<SharedString>,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let thread_store = ThreadStore::global(cx);
        let load_task =
            thread_store.update(cx, |store, cx| store.load_thread(session_id.clone(), cx));

        let thread_title = title
            .map(|t| t.to_string())
            .unwrap_or_else(|| DEFAULT_THREAD_TITLE.to_string());

        let workspace = workspace.clone();

        window
            .spawn(cx, async move |cx| {
                let db_thread = load_task.await?;
                let Some(db_thread) = db_thread else {
                    anyhow::bail!("Thread not found in database");
                };

                let markdown = db_thread.to_markdown();

                cx.update(|window, cx| {
                    agent_ui::open_markdown_in_workspace(
                        thread_title,
                        markdown,
                        workspace,
                        window,
                        cx,
                    )
                })?
                .await
            })
            .detach_and_log_err(cx);
    }

    fn show_thread_title_toast(workspace: Entity<Workspace>, message: &'static str, cx: &mut App) {
        workspace.update(cx, |workspace, cx| {
            let toast = StatusToast::new(message, cx, |this, _cx| {
                this.icon(
                    Icon::new(IconName::Warning)
                        .size(IconSize::Small)
                        .color(Color::Warning),
                )
                .dismiss_button(true)
            });
            workspace.toggle_status_toast(toast, cx);
        });
    }

    fn show_no_thread_summary_model_toast(workspace: Entity<Workspace>, cx: &mut App) {
        Self::show_thread_title_toast(
            workspace,
            "No model is configured for summarizing thread titles.",
            cx,
        );
    }

    fn regenerate_thread_title(
        &mut self,
        session_id: &acp::SessionId,
        thread_id: ThreadId,
        folder_paths: PathList,
        thread_workspace: Option<Entity<Workspace>>,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = thread_workspace
            .as_ref()
            .and_then(|w| w.read(cx).panel::<AgentPanel>(cx))
        {
            match panel.update(cx, |panel, cx| panel.regenerate_thread_title(thread_id, cx)) {
                ThreadTitleRegenerationResult::Started
                | ThreadTitleRegenerationResult::AlreadyGenerating => return,
                ThreadTitleRegenerationResult::NoModel => {
                    if let Some(workspace) = self.active_workspace(cx) {
                        Self::show_no_thread_summary_model_toast(workspace, cx);
                    }
                    return;
                }
                ThreadTitleRegenerationResult::NotOpen => {}
            }
        }

        let Some(model) = LanguageModelRegistry::read_global(cx).thread_summary_model(cx) else {
            if let Some(workspace) = self.active_workspace(cx) {
                Self::show_no_thread_summary_model_toast(workspace, cx);
            }
            return;
        };

        if !self.regenerating_titles.insert(thread_id) {
            return;
        }

        let temperature = AgentSettings::temperature_for_model(&model, cx);

        let thread_store = ThreadStore::global(cx);
        let load_task =
            thread_store.update(cx, |store, cx| store.load_thread(session_id.clone(), cx));
        let session_id = session_id.clone();

        cx.notify();

        cx.spawn(async move |this, cx| {
            let result: anyhow::Result<SharedString> = async {
                let Some(db_thread) = load_task.await? else {
                    anyhow::bail!("Thread not found in database");
                };

                let request = agent::build_thread_title_request(
                    &session_id,
                    &db_thread.messages,
                    temperature,
                );
                let title =
                    SharedString::from(agent::stream_thread_title(model, request, cx).await?);

                let Some(mut db_thread) = thread_store
                    .update(cx, |store, cx| store.load_thread(session_id.clone(), cx))
                    .await?
                else {
                    anyhow::bail!("Thread not found in database");
                };
                db_thread.title = title.clone();

                thread_store
                    .update(cx, |store, cx| {
                        store.save_thread(session_id, db_thread, folder_paths, cx)
                    })
                    .await?;

                anyhow::Ok(title)
            }
            .await;

            this.update(cx, |this, cx| {
                this.regenerating_titles.remove(&thread_id);
                match &result {
                    Ok(title) => {
                        ThreadMetadataStore::global(cx).update(cx, |store, cx| {
                            store.set_generated_title(thread_id, title.clone(), cx);
                        });
                    }
                    Err(_) => {
                        if let Some(workspace) = this.active_workspace(cx) {
                            Self::show_thread_title_toast(
                                workspace,
                                "Failed to regenerate thread title.",
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            })
            .ok();

            result.map(|_| ())
        })
        .detach_and_log_err(cx);
    }

    fn is_thread_active_in_workspace(
        &self,
        thread_id: &ThreadId,
        workspace: &Entity<Workspace>,
        cx: &App,
    ) -> bool {
        self.active_workspace(cx).as_ref() == Some(workspace)
            && self.active_entry.as_ref().is_some_and(|entry| {
                entry.is_active_thread(thread_id) && entry.workspace() == workspace
            })
    }

    fn activate_thread_locally(
        &mut self,
        metadata: &ThreadMetadata,
        workspace: &Entity<Workspace>,
        retain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        if self.is_thread_active_in_workspace(&metadata.thread_id, workspace, cx) {
            workspace.update(cx, |workspace, cx| {
                workspace.focus_panel::<AgentPanel>(window, cx);
            });
            return;
        }

        // Set active_entry eagerly so the sidebar highlight updates
        // immediately, rather than waiting for a deferred AgentPanel
        // event which can race with ActiveWorkspaceChanged clearing it.
        self.active_entry = Some(ActiveEntry::Thread {
            thread_id: metadata.thread_id,
            session_id: metadata.session_id.clone(),
            workspace: workspace.clone(),
        });
        self.record_thread_access(&metadata.thread_id);
        self.pending_thread_activation = Some(metadata.thread_id);

        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.activate(workspace.clone(), None, window, cx);
            if retain {
                multi_workspace.retain_active_workspace(cx);
            }
        });

        Self::load_agent_thread_in_workspace(workspace, metadata, true, window, cx);

        self.update_entries(cx);
    }

    fn activate_thread_in_other_window(
        &self,
        metadata: ThreadMetadata,
        workspace: Entity<Workspace>,
        target_window: WindowHandle<MultiWorkspace>,
        cx: &mut Context<Self>,
    ) {
        let target_session_id = metadata.session_id.clone();
        let metadata_thread_id = metadata.thread_id;

        let activated = target_window
            .update(cx, |multi_workspace, window, cx| {
                window.activate_window();
                multi_workspace.activate(workspace.clone(), None, window, cx);
                Self::load_agent_thread_in_workspace(&workspace, &metadata, true, window, cx);
            })
            .log_err()
            .is_some();

        if activated {
            if let Some(target_sidebar) = target_window
                .read(cx)
                .ok()
                .and_then(|multi_workspace| {
                    multi_workspace.sidebar().map(|sidebar| sidebar.to_any())
                })
                .and_then(|sidebar| sidebar.downcast::<Self>().ok())
            {
                target_sidebar.update(cx, |sidebar, cx| {
                    sidebar.pending_thread_activation = Some(metadata_thread_id);
                    sidebar.active_entry = Some(ActiveEntry::Thread {
                        thread_id: metadata_thread_id,
                        session_id: target_session_id,
                        workspace,
                    });
                    sidebar.record_thread_access(&metadata_thread_id);
                    sidebar.update_entries(cx);
                });
            }
        }
    }

    fn activate_thread(
        &mut self,
        metadata: ThreadMetadata,
        workspace: &Entity<Workspace>,
        retain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .multi_workspace
            .upgrade()
            .is_some_and(|multi_workspace| {
                multi_workspace
                    .read(cx)
                    .workspaces()
                    .any(|candidate| candidate == workspace)
            })
        {
            self.activate_thread_locally(&metadata, &workspace, retain, window, cx);
            return;
        }

        let Some(target_window) = cx
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>())
            .find(|window| {
                window.read(cx).is_ok_and(|multi_workspace| {
                    multi_workspace
                        .workspaces()
                        .any(|candidate| candidate == workspace)
                })
            })
        else {
            return;
        };

        self.activate_thread_in_other_window(metadata, workspace.clone(), target_window, cx);
    }

    fn open_workspace_and_activate_thread(
        &mut self,
        metadata: ThreadMetadata,
        folder_paths: PathList,
        project_group_key: &ProjectGroupKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let pending_thread_id = metadata.thread_id;
        // Mark the pending thread activation so rebuild_contents
        // preserves the Thread active_entry during loading and
        // reconciliation cannot synthesize an empty fallback draft.
        self.pending_thread_activation = Some(pending_thread_id);

        let host = project_group_key.host().cloned();
        let provisional_key = Some(project_group_key.clone());
        let active_workspace = multi_workspace.read(cx).workspace().clone();
        let modal_workspace = active_workspace.clone();

        let open_task = multi_workspace.update(cx, |this, cx| {
            this.find_or_create_workspace(
                folder_paths,
                host,
                provisional_key,
                |options, window, cx| connect_remote(active_workspace, options, window, cx),
                None,
                OpenMode::Activate,
                None,
                window,
                cx,
            )
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = open_task.await;
            // Dismiss the modal as soon as the open attempt completes so
            // failures or cancellations do not leave a stale connection modal behind.
            remote_connection::dismiss_connection_modal(&modal_workspace, cx);

            if result.is_err() {
                this.update(cx, |this, _cx| {
                    if this.pending_thread_activation == Some(pending_thread_id) {
                        this.pending_thread_activation = None;
                    }
                })
                .ok();
            }

            let workspace = result?;
            this.update_in(cx, |this, window, cx| {
                this.activate_thread(metadata, &workspace, false, window, cx);
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn find_open_workspace_for_thread(
        &self,
        thread: &ThreadMetadata,
        cx: &App,
    ) -> Option<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>())
            .find_map(|window| {
                let workspace = find_workspace_for_thread(window.read(cx).ok()?, thread, cx)?;

                Some((window, workspace))
            })
    }

    fn open_thread_from_archive(
        &mut self,
        metadata: ThreadMetadata,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread_id = metadata.thread_id;
        let weak_archive_view = match &self.view {
            SidebarView::Archive(view) => Some(view.downgrade()),
            _ => None,
        };

        if metadata.folder_paths().paths().is_empty() {
            ThreadMetadataStore::global(cx).update(cx, |store, cx| store.unarchive(thread_id, cx));

            let active_workspace = self
                .multi_workspace
                .upgrade()
                .map(|w| w.read(cx).workspace().clone());

            if let Some(workspace) = active_workspace {
                self.activate_thread_locally(&metadata, &workspace, false, window, cx);
            } else {
                let path_list = metadata.folder_paths().clone();
                if let Some((target_window, workspace)) =
                    self.find_open_workspace_for_thread(&metadata, cx)
                {
                    self.activate_thread_in_other_window(metadata, workspace, target_window, cx);
                } else {
                    let key = ProjectGroupKey::from_worktree_paths(
                        &metadata.worktree_paths,
                        metadata.remote_connection.clone(),
                    );
                    self.open_workspace_and_activate_thread(metadata, path_list, &key, window, cx);
                }
            }
            self.show_thread_list(window, cx);
            return;
        }

        let store = ThreadMetadataStore::global(cx);
        let task = if metadata.archived {
            store
                .read(cx)
                .get_archived_worktrees_for_thread(thread_id, cx)
        } else {
            Task::ready(Ok(Vec::new()))
        };
        let path_list = metadata.folder_paths().clone();

        let restore_task = cx.spawn_in(window, async move |this, cx| {
            let result: anyhow::Result<()> = async {
                let archived_worktrees = task.await?;

                if archived_worktrees.is_empty() {
                    this.update_in(cx, |this, window, cx| {
                        this.restoring_tasks.remove(&thread_id);
                        if metadata.archived {
                            ThreadMetadataStore::global(cx)
                                .update(cx, |store, cx| store.unarchive(thread_id, cx));
                        }

                        let current_workspace =
                            this.multi_workspace.upgrade().and_then(|multi_workspace| {
                                find_workspace_for_thread(multi_workspace.read(cx), &metadata, cx)
                            });

                        if let Some(workspace) = current_workspace {
                            this.activate_thread_locally(&metadata, &workspace, false, window, cx);
                        } else if let Some((target_window, workspace)) =
                            this.find_open_workspace_for_thread(&metadata, cx)
                        {
                            this.activate_thread_in_other_window(
                                metadata,
                                workspace,
                                target_window,
                                cx,
                            );
                        } else {
                            let key = ProjectGroupKey::from_worktree_paths(
                                &metadata.worktree_paths,
                                metadata.remote_connection.clone(),
                            );
                            this.open_workspace_and_activate_thread(
                                metadata, path_list, &key, window, cx,
                            );
                        }
                        this.show_thread_list(window, cx);
                    })?;
                    return anyhow::Ok(());
                }

                let mut path_replacements: Vec<(PathBuf, PathBuf)> = Vec::new();
                for row in &archived_worktrees {
                    match thread_worktree_archive::restore_worktree_via_git(
                        row,
                        metadata.remote_connection.as_ref(),
                        &mut *cx,
                    )
                    .await
                    {
                        Ok(restored_path) => {
                            thread_worktree_archive::cleanup_archived_worktree_record(
                                row,
                                metadata.remote_connection.as_ref(),
                                &mut *cx,
                            )
                            .await;
                            path_replacements.push((row.worktree_path.clone(), restored_path));
                        }
                        Err(error) => {
                            log::error!("Failed to restore worktree: {error:#}");
                            this.update_in(cx, |this, _window, cx| {
                                this.restoring_tasks.remove(&thread_id);
                                if let Some(weak_archive_view) = &weak_archive_view {
                                    weak_archive_view
                                        .update(cx, |view, cx| {
                                            view.clear_restoring(&thread_id, cx);
                                        })
                                        .ok();
                                }

                                if let Some(workspace) = this.active_workspace(cx) {
                                    workspace.update(cx, |workspace, cx| {
                                        struct RestoreWorktreeErrorToast;
                                        workspace.show_toast(
                                            Toast::new(
                                                NotificationId::unique::<RestoreWorktreeErrorToast>(
                                                ),
                                                format!("Failed to restore worktree: {error:#}"),
                                            )
                                            .autohide(),
                                            cx,
                                        );
                                    });
                                }
                            })
                            .ok();
                            return anyhow::Ok(());
                        }
                    }
                }

                if !path_replacements.is_empty() {
                    cx.update(|_window, cx| {
                        store.update(cx, |store, cx| {
                            store.update_restored_worktree_paths(thread_id, &path_replacements, cx);
                        });
                    })?;

                    let updated_metadata =
                        cx.update(|_window, cx| store.read(cx).entry(thread_id).cloned())?;

                    if let Some(updated_metadata) = updated_metadata {
                        let new_paths = updated_metadata.folder_paths().clone();
                        let key = ProjectGroupKey::from_worktree_paths(
                            &updated_metadata.worktree_paths,
                            updated_metadata.remote_connection.clone(),
                        );

                        cx.update(|_window, cx| {
                            store.update(cx, |store, cx| {
                                store.unarchive(updated_metadata.thread_id, cx);
                            });
                        })?;

                        this.update_in(cx, |this, window, cx| {
                            this.restoring_tasks.remove(&thread_id);
                            this.open_workspace_and_activate_thread(
                                updated_metadata,
                                new_paths,
                                &key,
                                window,
                                cx,
                            );
                            this.show_thread_list(window, cx);
                        })?;
                    }
                }

                anyhow::Ok(())
            }
            .await;
            if let Err(error) = result {
                log::error!("{error:#}");
            }
        });
        self.restoring_tasks.insert(thread_id, restore_task);
    }

    fn expand_selected_entry(
        &mut self,
        _: &SelectChild,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.selection else { return };

        match self.contents.entries.get(ix) {
            Some(ListEntry::ProjectHeader { key, .. }) => {
                let key = key.clone();
                if self.is_group_collapsed(&key, cx) {
                    self.set_group_expanded(&key, true, cx);
                    self.update_entries(cx);
                } else if ix + 1 < self.contents.entries.len() {
                    self.selection = Some(ix + 1);
                    self.list_state.scroll_to_reveal_item(ix + 1);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn collapse_selected_entry(
        &mut self,
        _: &SelectParent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.selection else { return };

        match self.contents.entries.get(ix) {
            Some(ListEntry::ProjectHeader { key, .. }) => {
                let key = key.clone();
                if !self.is_group_collapsed(&key, cx) {
                    self.set_group_expanded(&key, false, cx);
                    self.update_entries(cx);
                }
            }
            Some(ListEntry::Thread(_) | ListEntry::Terminal(_)) => {
                for i in (0..ix).rev() {
                    if let Some(ListEntry::ProjectHeader { key, .. }) = self.contents.entries.get(i)
                    {
                        let key = key.clone();
                        self.selection = Some(i);
                        self.set_group_expanded(&key, false, cx);
                        self.update_entries(cx);
                        break;
                    }
                }
            }
            None => {}
        }
    }

    fn toggle_selected_fold(
        &mut self,
        _: &editor::actions::ToggleFold,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.selection else { return };

        // Find the group header for the current selection.
        let header_ix = match self.contents.entries.get(ix) {
            Some(ListEntry::ProjectHeader { .. }) => Some(ix),
            Some(ListEntry::Thread(_) | ListEntry::Terminal(_)) => (0..ix).rev().find(|&i| {
                matches!(
                    self.contents.entries.get(i),
                    Some(ListEntry::ProjectHeader { .. })
                )
            }),
            None => None,
        };

        if let Some(header_ix) = header_ix {
            if let Some(ListEntry::ProjectHeader { key, .. }) = self.contents.entries.get(header_ix)
            {
                let key = key.clone();
                if self.is_group_collapsed(&key, cx) {
                    self.set_group_expanded(&key, true, cx);
                } else {
                    self.selection = Some(header_ix);
                    self.set_group_expanded(&key, false, cx);
                }
                self.update_entries(cx);
            }
        }
    }

    fn fold_all(
        &mut self,
        _: &editor::actions::FoldAll,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mw) = self.multi_workspace.upgrade() {
            mw.update(cx, |mw, _cx| {
                mw.set_all_groups_expanded(false);
            });
        }
        self.update_entries(cx);
    }

    fn unfold_all(
        &mut self,
        _: &editor::actions::UnfoldAll,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mw) = self.multi_workspace.upgrade() {
            mw.update(cx, |mw, _cx| {
                mw.set_all_groups_expanded(true);
            });
        }
        self.update_entries(cx);
    }

    fn stop_thread(&mut self, thread_id: &agent_ui::ThreadId, cx: &mut Context<Self>) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let workspaces: Vec<_> = multi_workspace.read(cx).workspaces().cloned().collect();
        for workspace in workspaces {
            if let Some(agent_panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
                let cancelled =
                    agent_panel.update(cx, |panel, cx| panel.cancel_thread(thread_id, cx));
                if cancelled {
                    return;
                }
            }
        }
    }

    /// Find the entry to select after the entry at `current_position` is
    /// removed: the nearest activatable entry in the same project section,
    /// below first, then above. Only when that section has no other
    /// activatable entry, the nearest one in the whole list.
    fn neighboring_activatable_entry(&self, current_position: usize) -> Option<ActivatableEntry> {
        let entries = &self.contents.entries;
        let is_header = |entry: &ListEntry| matches!(entry, ListEntry::ProjectHeader { .. });

        let section_start = entries
            .get(..current_position)?
            .iter()
            .rposition(is_header)
            .map_or(0, |header| header + 1);
        let section_end = entries
            .get(current_position + 1..)?
            .iter()
            .position(is_header)
            .map_or(entries.len(), |offset| current_position + 1 + offset);

        for (start, end) in [(section_start, section_end), (0, entries.len())] {
            let Some(before) = entries.get(start..current_position) else {
                continue;
            };
            let Some(after) = entries.get(current_position + 1..end) else {
                continue;
            };

            let Some(entry) = after
                .iter()
                .chain(before.iter().rev())
                .find_map(ActivatableEntry::from_list_entry)
            else {
                continue;
            };
            return Some(entry);
        }
        None
    }

    fn activate_entry(
        &mut self,
        entry: &ActivatableEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match entry {
            ActivatableEntry::Thread { metadata, .. } => {
                let Some(workspace) = self.multi_workspace.upgrade().and_then(|multi_workspace| {
                    multi_workspace
                        .read(cx)
                        .workspace_for_paths(metadata.folder_paths(), None, cx)
                }) else {
                    return false;
                };

                self.active_entry = Some(ActiveEntry::Thread {
                    thread_id: metadata.thread_id,
                    session_id: metadata.session_id.clone(),
                    workspace: workspace.clone(),
                });
                self.activate_workspace(&workspace, window, cx);
                Self::load_agent_thread_in_workspace(&workspace, metadata, true, window, cx);
                true
            }
            ActivatableEntry::Terminal {
                metadata,
                workspace,
            } => {
                self.activate_terminal_entry(
                    metadata.clone(),
                    workspace.clone(),
                    false,
                    window,
                    cx,
                );
                true
            }
        }
    }

    fn activate_terminal_entry(
        &mut self,
        metadata: TerminalThreadMetadata,
        workspace: ThreadEntryWorkspace,
        retain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match workspace {
            ThreadEntryWorkspace::Open(workspace) => {
                self.activate_terminal_in_workspace(&workspace, metadata, retain, window, cx);
            }
            ThreadEntryWorkspace::Closed {
                folder_paths,
                project_group_key,
            } => {
                self.open_workspace_and_activate_terminal(
                    metadata,
                    folder_paths,
                    &project_group_key,
                    window,
                    cx,
                );
            }
        }
    }

    fn load_agent_terminal_in_workspace(
        workspace: &Entity<Workspace>,
        metadata: &TerminalThreadMetadata,
        focus: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let restore_terminal = |agent_panel: Entity<AgentPanel>,
                                metadata: &TerminalThreadMetadata,
                                focus: bool,
                                workspace: Option<&Workspace>,
                                window: &mut Window,
                                cx: &mut App| {
            agent_panel.update(cx, |panel, cx| {
                panel.restore_terminal(
                    metadata.clone(),
                    focus,
                    AgentThreadSource::Sidebar,
                    workspace,
                    window,
                    cx,
                );
            });
        };

        let mut existing_panel = None;
        workspace.update(cx, |workspace, cx| {
            if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                existing_panel = Some(panel);
            }
        });

        if let Some(agent_panel) = existing_panel {
            restore_terminal(agent_panel, metadata, focus, None, window, cx);
            workspace.update(cx, |workspace, cx| {
                if focus {
                    workspace.focus_panel::<AgentPanel>(window, cx);
                } else {
                    workspace.reveal_panel::<AgentPanel>(window, cx);
                }
            });
            return;
        }

        let workspace = workspace.downgrade();
        let metadata = metadata.clone();
        let mut async_window_cx = window.to_async(cx);
        cx.spawn(async move |_cx| {
            let panel = AgentPanel::load(workspace.clone(), async_window_cx.clone()).await?;

            workspace.update_in(&mut async_window_cx, |workspace, window, cx| {
                let panel = workspace.panel::<AgentPanel>(cx).unwrap_or_else(|| {
                    workspace.add_panel(panel.clone(), window, cx);
                    panel.clone()
                });
                restore_terminal(panel, &metadata, focus, Some(workspace), window, cx);
                if focus {
                    workspace.focus_panel::<AgentPanel>(window, cx);
                } else {
                    workspace.reveal_panel::<AgentPanel>(window, cx);
                }
            })?;

            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn activate_terminal_in_workspace(
        &mut self,
        workspace: &Entity<Workspace>,
        metadata: TerminalThreadMetadata,
        retain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let terminal_id = metadata.terminal_id;
        self.record_terminal_access(terminal_id);
        self.active_entry = Some(ActiveEntry::Terminal {
            terminal_id,
            workspace: workspace.clone(),
        });

        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.activate(workspace.clone(), None, window, cx);
            if retain {
                multi_workspace.retain_active_workspace(cx);
            }
        });

        Self::load_agent_terminal_in_workspace(workspace, &metadata, true, window, cx);

        self.update_entries(cx);
    }

    fn open_workspace_and_activate_terminal(
        &mut self,
        metadata: TerminalThreadMetadata,
        folder_paths: PathList,
        project_group_key: &ProjectGroupKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let host = project_group_key.host().cloned();
        let provisional_key = Some(project_group_key.clone());
        let active_workspace = multi_workspace.read(cx).workspace().clone();
        let modal_workspace = active_workspace.clone();

        let open_task = multi_workspace.update(cx, |this, cx| {
            this.find_or_create_workspace(
                folder_paths,
                host,
                provisional_key,
                |options, window, cx| connect_remote(active_workspace, options, window, cx),
                None,
                OpenMode::Activate,
                None,
                window,
                cx,
            )
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = open_task.await;
            remote_connection::dismiss_connection_modal(&modal_workspace, cx);
            let workspace = result?;
            this.update_in(cx, |this, window, cx| {
                this.activate_terminal_in_workspace(&workspace, metadata, false, window, cx);
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn should_load_closed_workspace_for_archive(
        &self,
        folder_paths: &PathList,
        project_group_key: &ProjectGroupKey,
        remote_connection: Option<&RemoteConnectionOptions>,
        except_thread_id: Option<ThreadId>,
        except_terminal_id: Option<TerminalId>,
        cx: &App,
    ) -> bool {
        if folder_paths.is_empty() || folder_paths == project_group_key.path_list() {
            return false;
        }

        let archive_workspaces = self.archive_workspaces(cx);
        let thread_store = ThreadMetadataStore::global(cx);
        let thread_store = thread_store.read(cx);
        if folder_paths.ordered_paths().any(|path| {
            Self::path_is_referenced_by_unarchived_threads_for_archive(
                &thread_store,
                except_thread_id,
                path,
                remote_connection,
                &archive_workspaces,
                cx,
            )
        }) {
            return false;
        }

        TerminalThreadMetadataStore::try_global(cx).is_none_or(|terminal_store| {
            let terminal_store = terminal_store.read(cx);
            !folder_paths.ordered_paths().any(|path| {
                terminal_store.path_is_referenced_by_terminal(
                    except_terminal_id,
                    path,
                    remote_connection,
                )
            })
        })
    }

    fn path_is_referenced_by_unarchived_threads_for_archive(
        thread_store: &ThreadMetadataStore,
        except_thread_id: Option<ThreadId>,
        path: &Path,
        remote_connection: Option<&RemoteConnectionOptions>,
        archive_workspaces: &[Entity<Workspace>],
        cx: &App,
    ) -> bool {
        thread_store.path_is_referenced_by_unarchived_threads_matching(
            except_thread_id,
            path,
            remote_connection,
            |thread| Self::thread_blocks_worktree_archive(thread, archive_workspaces, cx),
        )
    }

    fn archive_workspaces(&self, cx: &App) -> Vec<Entity<Workspace>> {
        let multi_workspace = self.multi_workspace.upgrade();
        thread_worktree_archive::workspaces_for_archive(multi_workspace.as_ref(), cx)
    }

    fn count_threads_blocking_worktree_archive(
        &self,
        path_list: &PathList,
        remote_connection: Option<&RemoteConnectionOptions>,
        except_thread_id: Option<ThreadId>,
        cx: &App,
    ) -> usize {
        let archive_workspaces = self.archive_workspaces(cx);
        ThreadMetadataStore::global(cx)
            .read(cx)
            .entries_for_path(path_list, remote_connection)
            .filter(|thread| Some(thread.thread_id) != except_thread_id)
            .filter(|thread| Self::thread_blocks_worktree_archive(thread, &archive_workspaces, cx))
            .count()
    }

    fn roots_to_archive_for_paths(
        &self,
        folder_paths: &PathList,
        remote_connection: Option<&RemoteConnectionOptions>,
        except_thread_id: Option<ThreadId>,
        except_terminal_id: Option<TerminalId>,
        cx: &App,
    ) -> Vec<thread_worktree_archive::RootPlan> {
        let workspaces = self.archive_workspaces(cx);
        folder_paths
            .ordered_paths()
            .filter_map(|path| {
                thread_worktree_archive::build_root_plan(path, remote_connection, &workspaces, cx)
            })
            .filter(|plan| {
                let store = ThreadMetadataStore::global(cx);
                let store = store.read(cx);
                !Self::path_is_referenced_by_unarchived_threads_for_archive(
                    &store,
                    except_thread_id,
                    plan.root_path.as_path(),
                    remote_connection,
                    &workspaces,
                    cx,
                )
            })
            .filter(|root| {
                TerminalThreadMetadataStore::try_global(cx).is_none_or(|terminal_store| {
                    !terminal_store.read(cx).path_is_referenced_by_terminal(
                        except_terminal_id,
                        root.root_path.as_path(),
                        remote_connection,
                    )
                })
            })
            .collect()
    }

    fn linked_worktree_workspace_to_remove(
        &self,
        folder_paths: &PathList,
        remote_connection: Option<&RemoteConnectionOptions>,
        except_thread_id: Option<ThreadId>,
        except_terminal_id: Option<TerminalId>,
        roots_to_archive: &[thread_worktree_archive::RootPlan],
        cx: &App,
    ) -> Option<Entity<Workspace>> {
        if folder_paths.is_empty() {
            return None;
        }

        let remaining = self.count_threads_blocking_worktree_archive(
            folder_paths,
            remote_connection,
            except_thread_id,
            cx,
        );

        if remaining > 0 {
            return None;
        }

        let multi_workspace = self.multi_workspace.upgrade()?;
        let workspace =
            multi_workspace
                .read(cx)
                .workspace_for_paths(folder_paths, remote_connection, cx)?;

        if workspace_has_terminal_metadata_except(&workspace, except_terminal_id, cx) {
            return None;
        }

        if !roots_to_archive.is_empty() {
            let archive_paths: HashSet<&Path> = roots_to_archive
                .iter()
                .map(|root| root.root_path.as_path())
                .collect();
            let project = workspace.read(cx).project().clone();
            let visible_worktree_paths = project
                .read(cx)
                .visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).abs_path())
                .collect::<Vec<_>>();
            return (!visible_worktree_paths.is_empty()
                && visible_worktree_paths
                    .iter()
                    .all(|path| archive_paths.contains(path.as_ref())))
            .then_some(workspace);
        }

        let group_key = workspace.read(cx).project_group_key(cx);
        (group_key.path_list() != folder_paths).then_some(workspace)
    }

    fn delete_empty_drafts_for_archive_roots(
        &self,
        roots: &[thread_worktree_archive::RootPlan],
        cx: &mut Context<Self>,
    ) {
        self.delete_empty_drafts_for_archive_targets(
            roots
                .iter()
                .map(|root| (root.root_path.as_path(), root.remote_connection.as_ref())),
            cx,
        );
    }

    fn delete_empty_drafts_for_archive_paths(
        &self,
        paths: &PathList,
        remote_connection: Option<&RemoteConnectionOptions>,
        cx: &mut Context<Self>,
    ) {
        self.delete_empty_drafts_for_archive_targets(
            paths
                .ordered_paths()
                .map(|path| (path.as_path(), remote_connection)),
            cx,
        );
    }

    fn delete_empty_drafts_for_archive_targets<'a>(
        &self,
        targets: impl IntoIterator<Item = (&'a Path, Option<&'a RemoteConnectionOptions>)>,
        cx: &mut Context<Self>,
    ) {
        let targets = targets.into_iter().collect::<Vec<_>>();
        if targets.is_empty() {
            return;
        }

        let archive_workspaces = self.archive_workspaces(cx);
        let draft_thread_ids = ThreadMetadataStore::global(cx)
            .read(cx)
            .unarchived_draft_ids_matching(|thread| {
                targets.iter().any(|(path, remote_connection)| {
                    thread.matches_remote_connection(*remote_connection)
                        && thread.references_folder_path(path)
                }) && !Self::thread_blocks_worktree_archive(thread, &archive_workspaces, cx)
            });
        if draft_thread_ids.is_empty() {
            return;
        }

        ThreadMetadataStore::global(cx).update(cx, |store, cx| {
            store.delete_all(draft_thread_ids, cx);
        });
    }

    fn thread_blocks_worktree_archive(
        thread: &ThreadMetadata,
        archive_workspaces: &[Entity<Workspace>],
        cx: &App,
    ) -> bool {
        if !thread.is_draft() {
            return true;
        }

        agent_ui::draft_prompt_store::draft_has_user_content(
            thread.thread_id,
            archive_workspaces,
            cx,
        )
    }

    async fn wait_for_archive_workspace_metadata(
        workspace: &Entity<Workspace>,
        cx: &mut gpui::AsyncApp,
    ) {
        let scans_complete =
            workspace.read_with(cx, |workspace, cx| workspace.worktree_scans_complete(cx));
        scans_complete.await;

        let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
        let barriers = project.update(cx, |project, cx| {
            let repositories = project
                .repositories(cx)
                .values()
                .cloned()
                .collect::<Vec<_>>();
            repositories
                .into_iter()
                .map(|repository| repository.update(cx, |repository, _| repository.barrier()))
                .collect::<Vec<_>>()
        });
        for barrier in barriers {
            let result: anyhow::Result<()> = barrier.await.map_err(|_| {
                anyhow::anyhow!("git repository barrier canceled while archiving worktree")
            });
            result.log_err();
        }
    }

    /// Closed linked-worktree entries need an open workspace so archive root
    /// planning can inspect repositories before deleting the worktree.
    fn open_workspace_for_archive(
        &mut self,
        folder_paths: PathList,
        project_group_key: ProjectGroupKey,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Entity<Workspace>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let host = project_group_key.host().cloned();
        let active_workspace = multi_workspace.read(cx).workspace().clone();
        let modal_workspace = active_workspace.clone();

        let open_task = multi_workspace.update(cx, |this, cx| {
            this.find_or_create_workspace(
                folder_paths,
                host,
                Some(project_group_key),
                |options, window, cx| connect_remote(active_workspace, options, window, cx),
                None,
                OpenMode::Add,
                None,
                window,
                cx,
            )
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = open_task.await;
            remote_connection::dismiss_connection_modal(&modal_workspace, cx);
            let workspace = result?;
            Self::wait_for_archive_workspace_metadata(&workspace, cx).await;

            this.update_in(cx, |this, window, cx| then(this, workspace, window, cx))?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn close_terminal(
        &mut self,
        metadata: &TerminalThreadMetadata,
        workspace: &ThreadEntryWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let ThreadEntryWorkspace::Closed {
            folder_paths,
            project_group_key,
        } = workspace
            && self.should_load_closed_workspace_for_archive(
                folder_paths,
                project_group_key,
                metadata.remote_connection.as_ref(),
                None,
                Some(metadata.terminal_id),
                cx,
            )
        {
            let metadata = metadata.clone();
            self.open_workspace_for_archive(
                folder_paths.clone(),
                project_group_key.clone(),
                window,
                cx,
                move |this, workspace, window, cx| {
                    this.close_terminal(
                        &metadata,
                        &ThreadEntryWorkspace::Open(workspace),
                        window,
                        cx,
                    );
                },
            );
            return;
        }

        let terminal_id = metadata.terminal_id;
        let is_active = self
            .active_entry
            .as_ref()
            .is_some_and(|entry| entry.is_active_terminal(terminal_id));
        let neighbor = self
            .contents
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    ListEntry::Terminal(terminal)
                        if terminal.metadata.terminal_id == terminal_id
                )
            })
            .and_then(|position| self.neighboring_activatable_entry(position));

        let terminal_folder_paths = metadata.folder_paths().clone();
        let roots_to_archive = self.roots_to_archive_for_paths(
            metadata.folder_paths(),
            metadata.remote_connection.as_ref(),
            None,
            Some(terminal_id),
            cx,
        );

        let workspace_to_remove = self.linked_worktree_workspace_to_remove(
            &terminal_folder_paths,
            metadata.remote_connection.as_ref(),
            None,
            Some(terminal_id),
            &roots_to_archive,
            cx,
        );

        let mut workspaces_to_remove: Vec<Entity<Workspace>> =
            workspace_to_remove.into_iter().collect();
        let close_item_tasks = self.close_items_for_archived_worktrees(
            &roots_to_archive,
            &mut workspaces_to_remove,
            window,
            cx,
        );

        let terminal_workspace_removed = matches!(
            workspace,
            ThreadEntryWorkspace::Open(workspace) if workspaces_to_remove.contains(workspace)
        );
        let metadata = metadata.clone();
        let workspace = workspace.clone();

        self.remove_workspaces_then(
            workspaces_to_remove,
            close_item_tasks,
            window,
            cx,
            move |this, window, cx| {
                if terminal_workspace_removed {
                    this.delete_empty_drafts_for_archive_paths(
                        metadata.folder_paths(),
                        metadata.remote_connection.as_ref(),
                        cx,
                    );
                }
                // If the terminal's workspace has already been removed, don't
                // synthesize a fallback draft in the detached AgentPanel.
                this.close_terminal_entry(
                    &metadata,
                    &workspace,
                    is_active,
                    neighbor.as_ref(),
                    !terminal_workspace_removed,
                    roots_to_archive,
                    window,
                    cx,
                );
            },
        );
    }

    fn close_terminal_entry(
        &mut self,
        metadata: &TerminalThreadMetadata,
        workspace: &ThreadEntryWorkspace,
        is_active: bool,
        neighbor: Option<&ActivatableEntry>,
        activate_panel_draft: bool,
        roots_to_archive: Vec<thread_worktree_archive::RootPlan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let terminal_id = metadata.terminal_id;
        let defer_draft_activation = activate_panel_draft && is_active && neighbor.is_some();

        // Closing from the sidebar must not steal focus, since the row's
        // workspace may not be the active workspace.
        if let ThreadEntryWorkspace::Open(workspace) = workspace {
            workspace.update(cx, |workspace, cx| {
                if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        if defer_draft_activation || !activate_panel_draft {
                            panel.close_terminal_without_activating_draft(terminal_id, window, cx);
                        } else {
                            panel.close_terminal(terminal_id, window, cx);
                        }
                    });
                }
            });
        }
        if let Some(store) = TerminalThreadMetadataStore::try_global(cx) {
            store.update(cx, |store, cx| {
                store.delete(terminal_id, cx);
            });
        }

        self.start_detached_archive_worktree_task(roots_to_archive, cx);

        if is_active {
            self.active_entry = None;
            if neighbor
                .as_ref()
                .is_some_and(|neighbor| self.activate_entry(neighbor, window, cx))
            {
                return;
            }
            if defer_draft_activation && let ThreadEntryWorkspace::Open(workspace) = workspace {
                workspace.update(cx, |workspace, cx| {
                    if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                        panel.update(cx, |panel, cx| {
                            panel.activate_draft(false, AgentThreadSource::AgentPanel, window, cx);
                        });
                    }
                });
            }
            self.sync_active_entry_from_active_workspace(cx);
        }
        self.update_entries(cx);
    }

    fn remove_workspaces_then(
        &mut self,
        workspaces_to_remove: Vec<Entity<Workspace>>,
        close_item_tasks: Vec<Task<anyhow::Result<()>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
        finish: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if workspaces_to_remove.is_empty() && close_item_tasks.is_empty() {
            finish(self, window, cx);
            return;
        }

        let remove_task = if workspaces_to_remove.is_empty() {
            None
        } else {
            let Some(multi_workspace) = self.multi_workspace.upgrade() else {
                return;
            };
            Some(multi_workspace.update(cx, |multi_workspace, cx| {
                multi_workspace.remove(workspaces_to_remove, RemovalIntent::KeepProject, window, cx)
            }))
        };

        cx.spawn_in(window, async move |this, cx| {
            if let Some(remove_task) = remove_task
                && !remove_task.await?
            {
                return anyhow::Ok(());
            }

            for task in close_item_tasks {
                let result: anyhow::Result<()> = task.await;
                result.log_err();
            }

            this.update_in(cx, |this, window, cx| finish(this, window, cx))?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn close_items_for_archived_worktrees(
        &self,
        roots_to_archive: &[thread_worktree_archive::RootPlan],
        workspaces_to_remove: &mut Vec<Entity<Workspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Task<anyhow::Result<()>>> {
        if roots_to_archive.is_empty() {
            return Vec::new();
        }

        let archive_paths: HashSet<&Path> = roots_to_archive
            .iter()
            .map(|root| root.root_path.as_path())
            .collect();

        let mut mixed_workspaces: Vec<(Entity<Workspace>, Vec<WorktreeId>)> = Vec::new();

        if let Some(multi_workspace) = self.multi_workspace.upgrade() {
            let all_workspaces: Vec<_> = multi_workspace.read(cx).workspaces().cloned().collect();

            for workspace in all_workspaces {
                if workspaces_to_remove.contains(&workspace) {
                    continue;
                }

                let project = workspace.read(cx).project().read(cx);
                let visible_worktrees: Vec<_> = project
                    .visible_worktrees(cx)
                    .map(|worktree| (worktree.read(cx).id(), worktree.read(cx).abs_path()))
                    .collect();

                let archived_worktree_ids: Vec<WorktreeId> = visible_worktrees
                    .iter()
                    .filter(|(_, path)| archive_paths.contains(path.as_ref()))
                    .map(|(id, _)| *id)
                    .collect();

                if archived_worktree_ids.is_empty() {
                    continue;
                }

                if visible_worktrees.len() == archived_worktree_ids.len() {
                    workspaces_to_remove.push(workspace);
                } else {
                    mixed_workspaces.push((workspace, archived_worktree_ids));
                }
            }
        }

        let mut close_item_tasks = Vec::new();
        for (workspace, archived_worktree_ids) in &mixed_workspaces {
            let panes: Vec<_> = workspace.read(cx).panes().to_vec();
            for pane in panes {
                let items_to_close: Vec<EntityId> = pane
                    .read(cx)
                    .items()
                    .filter(|item| {
                        item.project_path(cx)
                            .is_some_and(|pp| archived_worktree_ids.contains(&pp.worktree_id))
                    })
                    .map(|item| item.item_id())
                    .collect();

                if !items_to_close.is_empty() {
                    let task = pane.update(cx, |pane, cx| {
                        pane.close_items(window, cx, SaveIntent::Close, &|item_id| {
                            items_to_close.contains(&item_id)
                        })
                    });
                    close_item_tasks.push(task);
                }
            }
        }

        close_item_tasks
    }

    fn archive_thread(
        &mut self,
        session_id: &acp::SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (metadata, thread_entry) = self.thread_to_archive(session_id, cx);

        if let (
            Some(metadata),
            Some(ThreadEntryWorkspace::Closed {
                folder_paths,
                project_group_key,
            }),
        ) = (
            metadata.as_ref(),
            thread_entry.as_ref().map(|thread| &thread.workspace),
        ) && self.should_load_closed_workspace_for_archive(
            folder_paths,
            project_group_key,
            metadata.remote_connection.as_ref(),
            Some(metadata.thread_id),
            None,
            cx,
        ) {
            let session_id = session_id.clone();
            self.open_workspace_for_archive(
                folder_paths.clone(),
                project_group_key.clone(),
                window,
                cx,
                move |this, _workspace, window, cx| {
                    this.update_entries(cx);
                    let (metadata, thread_entry) = this.thread_to_archive(&session_id, cx);
                    this.archive_thread_in_loaded_workspace(
                        &session_id,
                        metadata,
                        thread_entry,
                        window,
                        cx,
                    );
                },
            );
            return;
        }

        self.archive_thread_in_loaded_workspace(session_id, metadata, thread_entry, window, cx);
    }

    fn thread_to_archive(
        &self,
        session_id: &acp::SessionId,
        cx: &App,
    ) -> (Option<ThreadMetadata>, Option<Arc<ThreadEntry>>) {
        let metadata = ThreadMetadataStore::global(cx)
            .read(cx)
            .entry_by_session(session_id)
            .cloned();
        let metadata_thread_id = metadata.as_ref().map(|metadata| metadata.thread_id);
        let thread_entry = self.contents.entries.iter().find_map(|entry| match entry {
            ListEntry::Thread(thread) => metadata_thread_id
                .map_or_else(
                    || thread.metadata.session_id.as_ref() == Some(session_id),
                    |thread_id| thread.metadata.thread_id == thread_id,
                )
                .then(|| thread.clone()),
            _ => None,
        });
        (metadata, thread_entry)
    }

    fn archive_thread_in_loaded_workspace(
        &mut self,
        session_id: &acp::SessionId,
        metadata: Option<ThreadMetadata>,
        thread_entry: Option<Arc<ThreadEntry>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let metadata_thread_id = metadata.as_ref().map(|metadata| metadata.thread_id);
        let thread_id = metadata_thread_id.or_else(|| {
            thread_entry
                .as_ref()
                .map(|thread| thread.metadata.thread_id)
        });
        let active_workspace = thread_id.and_then(|thread_id| {
            self.active_entry.as_ref().and_then(|entry| {
                if entry.is_active_thread(&thread_id) {
                    Some(entry.workspace().clone())
                } else {
                    None
                }
            })
        });
        let thread_folder_paths = metadata
            .as_ref()
            .map(|metadata| metadata.folder_paths().clone())
            .or_else(|| {
                thread_entry
                    .as_ref()
                    .map(|thread| thread.metadata.folder_paths().clone())
            })
            .or_else(|| {
                active_workspace
                    .as_ref()
                    .map(|workspace| PathList::new(&workspace.read(cx).root_paths(cx)))
            });

        // Compute which linked worktree roots should be archived from disk if
        // this thread is archived. This must happen before we remove any
        // workspace from the MultiWorkspace, because `build_root_plan` needs
        // the currently open workspaces in order to find the affected projects
        // and repository handles for each linked worktree.
        let roots_to_archive = metadata
            .as_ref()
            .map(|metadata| {
                self.roots_to_archive_for_paths(
                    metadata.folder_paths(),
                    metadata.remote_connection.as_ref(),
                    thread_id,
                    None,
                    cx,
                )
            })
            .unwrap_or_default();

        let current_pos = self.contents.entries.iter().position(|entry| match entry {
            ListEntry::Thread(thread) => thread_id.map_or_else(
                || thread.metadata.session_id.as_ref() == Some(session_id),
                |tid| thread.metadata.thread_id == tid,
            ),
            _ => false,
        });
        let neighbor =
            current_pos.and_then(|position| self.neighboring_activatable_entry(position));

        // Check if archiving this thread would leave its worktree workspace
        // with no threads, requiring workspace removal.
        let workspace_to_remove = thread_folder_paths.as_ref().and_then(|folder_paths| {
            let thread_remote_connection =
                metadata.as_ref().and_then(|m| m.remote_connection.as_ref());
            self.linked_worktree_workspace_to_remove(
                folder_paths,
                thread_remote_connection,
                thread_id,
                None,
                &roots_to_archive,
                cx,
            )
        });

        // Also find workspaces for root plans that aren't covered by
        // workspace_to_remove. For workspaces that exclusively contain
        // worktrees being archived, remove the whole workspace. For
        // "mixed" workspaces (containing both archived and non-archived
        // worktrees), close only the editor items referencing the
        // archived worktrees so their Entity<Worktree> handles are
        // dropped without destroying the user's workspace layout.
        let mut workspaces_to_remove: Vec<Entity<Workspace>> =
            workspace_to_remove.into_iter().collect();
        let close_item_tasks = self.close_items_for_archived_worktrees(
            &roots_to_archive,
            &mut workspaces_to_remove,
            window,
            cx,
        );

        let removed_workspace = !workspaces_to_remove.is_empty();
        let session_id = session_id.clone();
        let thread_remote_connection = metadata
            .as_ref()
            .and_then(|metadata| metadata.remote_connection.clone());

        self.remove_workspaces_then(
            workspaces_to_remove,
            close_item_tasks,
            window,
            cx,
            move |this, window, cx| {
                if removed_workspace && let Some(thread_folder_paths) = thread_folder_paths.as_ref()
                {
                    this.delete_empty_drafts_for_archive_paths(
                        thread_folder_paths,
                        thread_remote_connection.as_ref(),
                        cx,
                    );
                }
                let in_flight = thread_id
                    .and_then(|tid| this.start_archive_worktree_task(tid, roots_to_archive, cx));
                this.archive_and_activate(
                    &session_id,
                    thread_id,
                    neighbor.as_ref(),
                    thread_folder_paths.as_ref(),
                    thread_remote_connection.as_ref(),
                    in_flight,
                    window,
                    cx,
                );
            },
        );
    }

    /// Archive a thread and activate the nearest neighbor or a draft.
    ///
    /// IMPORTANT: when activating a neighbor or creating a fallback draft,
    /// this method also activates the target workspace in the MultiWorkspace.
    /// This is critical because `rebuild_contents` derives the active
    /// workspace from `mw.workspace()`. If the linked worktree workspace is
    /// still active after archiving its last thread, `rebuild_contents` sees
    /// the threadless linked worktree as active and emits a spurious
    /// "+ New Thread" entry with the worktree chip — keeping the worktree
    /// alive and preventing disk cleanup.
    ///
    /// When `in_flight_archive` is present, it is the background task that
    /// persists the linked worktree's git state and deletes it from disk.
    /// We attach it to the metadata store at the same time we mark the thread
    /// archived so failures can automatically unarchive the thread and user-
    /// initiated unarchive can cancel the task.
    fn archive_and_activate(
        &mut self,
        _session_id: &acp::SessionId,
        thread_id: Option<agent_ui::ThreadId>,
        neighbor: Option<&ActivatableEntry>,
        thread_folder_paths: Option<&PathList>,
        thread_remote_connection: Option<&RemoteConnectionOptions>,
        in_flight_archive: Option<(Task<()>, async_channel::Sender<()>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(thread_id) = thread_id {
            ThreadMetadataStore::global(cx).update(cx, |store, cx| {
                store.archive(thread_id, in_flight_archive, cx);
            });
        }

        let is_active = self
            .active_entry
            .as_ref()
            .is_some_and(|entry| thread_id.is_some_and(|tid| entry.is_active_thread(&tid)));

        if is_active {
            self.active_entry = None;
        }

        if !is_active {
            // The user is looking at a different thread/draft. Clear the
            // archived thread from its workspace's panel so that switching
            // to that workspace later doesn't show a stale thread.
            if let Some(folder_paths) = thread_folder_paths {
                if let Some(workspace) = self.multi_workspace.upgrade().and_then(|mw| {
                    mw.read(cx)
                        .workspace_for_paths(folder_paths, thread_remote_connection, cx)
                }) {
                    if let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
                        let panel_shows_archived = panel
                            .read(cx)
                            .active_conversation_view()
                            .map(|cv| cv.read(cx).parent_id())
                            .is_some_and(|live_thread_id| {
                                thread_id.is_some_and(|id| id == live_thread_id)
                            });
                        if panel_shows_archived {
                            panel.update(cx, |panel, cx| {
                                panel.clear_base_view(window, cx);
                            });
                        }
                    }
                }
            }
            return;
        }

        if neighbor.is_some_and(|neighbor| self.activate_entry(neighbor, window, cx)) {
            return;
        }

        // No neighbor or its workspace isn't open — just clear the
        // panel so the group is left empty.
        if let Some(folder_paths) = thread_folder_paths {
            let workspace = self.multi_workspace.upgrade().and_then(|mw| {
                mw.read(cx)
                    .workspace_for_paths(folder_paths, thread_remote_connection, cx)
            });
            if let Some(workspace) = workspace {
                if let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel.clear_base_view(window, cx);
                    });
                }
            }
        }
    }

    fn start_archive_worktree_task(
        &self,
        thread_id: ThreadId,
        roots: Vec<thread_worktree_archive::RootPlan>,
        cx: &mut Context<Self>,
    ) -> Option<(Task<()>, async_channel::Sender<()>)> {
        if roots.is_empty() {
            return None;
        }

        self.delete_empty_drafts_for_archive_roots(&roots, cx);

        let (cancel_tx, cancel_rx) = async_channel::bounded::<()>(1);
        let task = cx.spawn(async move |_this, cx| {
            match Self::archive_worktree_roots(roots, cancel_rx, cx).await {
                Ok(ArchiveWorktreeOutcome::Success) => {
                    cx.update(|cx| {
                        ThreadMetadataStore::global(cx).update(cx, |store, _cx| {
                            store.cleanup_completed_archive(thread_id);
                        });
                    });
                }
                Ok(ArchiveWorktreeOutcome::Cancelled) => {}
                Err(error) => {
                    log::error!("Failed to archive worktree: {error:#}");
                    cx.update(|cx| {
                        ThreadMetadataStore::global(cx).update(cx, |store, cx| {
                            store.unarchive(thread_id, cx);
                        });
                    });
                }
            }
        });

        Some((task, cancel_tx))
    }

    fn start_detached_archive_worktree_task(
        &self,
        roots: Vec<thread_worktree_archive::RootPlan>,
        cx: &mut Context<Self>,
    ) {
        if roots.is_empty() {
            return;
        }

        self.delete_empty_drafts_for_archive_roots(&roots, cx);

        let (cancel_tx, cancel_rx) = async_channel::bounded::<()>(1);
        cx.spawn(async move |_this, cx| {
            let outcome = Self::archive_worktree_roots(roots, cancel_rx, cx).await;
            drop(cancel_tx);
            match outcome {
                Ok(ArchiveWorktreeOutcome::Success | ArchiveWorktreeOutcome::Cancelled) => {}
                Err(error) => {
                    log::error!("Failed to archive worktree after closing sidebar item: {error:#}");
                }
            }
        })
        .detach();
    }

    async fn archive_worktree_roots(
        roots: Vec<thread_worktree_archive::RootPlan>,
        cancel_rx: async_channel::Receiver<()>,
        cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<ArchiveWorktreeOutcome> {
        let mut completed_persists: Vec<(i64, thread_worktree_archive::RootPlan)> = Vec::new();

        for root in &roots {
            if cancel_rx.is_closed() {
                for &(id, ref completed_root) in completed_persists.iter().rev() {
                    thread_worktree_archive::rollback_persist(id, completed_root, cx).await;
                }
                return Ok(ArchiveWorktreeOutcome::Cancelled);
            }

            match thread_worktree_archive::persist_worktree_state(root, cx).await {
                Ok(id) => {
                    completed_persists.push((id, root.clone()));
                }
                Err(error) => {
                    for &(id, ref completed_root) in completed_persists.iter().rev() {
                        thread_worktree_archive::rollback_persist(id, completed_root, cx).await;
                    }
                    return Err(error);
                }
            }

            if cancel_rx.is_closed() {
                for &(id, ref completed_root) in completed_persists.iter().rev() {
                    thread_worktree_archive::rollback_persist(id, completed_root, cx).await;
                }
                return Ok(ArchiveWorktreeOutcome::Cancelled);
            }

            if let Err(error) = thread_worktree_archive::remove_root(root.clone(), cx).await {
                if let Some(&(id, ref completed_root)) = completed_persists.last() {
                    if completed_root.root_path == root.root_path {
                        thread_worktree_archive::rollback_persist(id, completed_root, cx).await;
                        completed_persists.pop();
                    }
                }
                for &(id, ref completed_root) in completed_persists.iter().rev() {
                    thread_worktree_archive::rollback_persist(id, completed_root, cx).await;
                }
                return Err(error);
            }
        }

        Ok(ArchiveWorktreeOutcome::Success)
    }

    fn activate_workspace(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(multi_workspace) = self.multi_workspace.upgrade() {
            multi_workspace.update(cx, |mw, cx| {
                mw.activate(workspace.clone(), None, window, cx);
            });
        }
    }

    fn remove_selected_thread(
        &mut self,
        _: &RemoveSelectedThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remove_selected_thread_entry(window, cx);
    }

    fn archive_selected_thread(
        &mut self,
        _: &ArchiveSelectedThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remove_selected_thread_entry(window, cx);
    }

    fn remove_selected_thread_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.selection else {
            return;
        };
        match self.contents.entries.get(ix) {
            Some(ListEntry::Thread(thread)) => {
                match thread.status {
                    AgentThreadStatus::Running
                    | AgentThreadStatus::WaitingForConfirmation
                    | AgentThreadStatus::Unconfirmed => {
                        return;
                    }
                    AgentThreadStatus::Completed | AgentThreadStatus::Error => {}
                }
                if thread.draft.is_some() {
                    let workspace = thread.workspace.clone();
                    let draft_id = thread.metadata.thread_id;
                    self.remove_draft(draft_id, &workspace, window, cx);
                    Audio::play_dx_sound(DxSoundEvent::DeleteSoft, cx);
                } else if let Some(session_id) = thread.metadata.session_id.clone() {
                    self.archive_thread(&session_id, window, cx);
                    Audio::play_dx_sound(DxSoundEvent::DeleteSoft, cx);
                }
            }
            Some(ListEntry::Terminal(terminal)) => {
                let metadata = terminal.metadata.clone();
                let workspace = terminal.workspace.clone();
                self.close_terminal(&metadata, &workspace, window, cx);
            }
            _ => {}
        }
    }

    fn rename_selected_thread(
        &mut self,
        _: &RenameSelectedThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.selection else {
            return;
        };
        let Some((target, title)) = self
            .contents
            .entries
            .get(ix)
            .and_then(RenameTarget::from_entry)
        else {
            return;
        };
        self.start_renaming_entry(ix, target, title, window, cx);
    }

    fn record_thread_access(&mut self, id: &ThreadId) {
        self.thread_last_accessed.insert(*id, Utc::now());
    }

    fn record_terminal_access(&mut self, id: TerminalId) {
        self.terminal_last_accessed.insert(id, Utc::now());
    }

    fn record_thread_interacted(&mut self, thread_id: &agent_ui::ThreadId, cx: &mut App) {
        let store = ThreadMetadataStore::global(cx);
        store.update(cx, |store, cx| {
            store.update_interacted_at(thread_id, Utc::now(), cx);
        })
    }

    fn thread_display_time(metadata: &ThreadMetadata) -> DateTime<Utc> {
        metadata.interacted_at.unwrap_or(metadata.updated_at)
    }

    fn render_thread_context_menu(
        sidebar: WeakEntity<Self>,
        ix: usize,
        thread_id: ThreadId,
        session_id: Option<acp::SessionId>,
        title: SharedString,
        dragged_thread: DraggedSidebarThread,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ContextMenu> {
        ContextMenu::build(window, cx, move |menu, _window, _cx| {
            let sidebar_for_open = sidebar.clone();
            let sidebar_for_rename = sidebar.clone();
            let sidebar_for_pin = sidebar.clone();
            let sidebar_for_archive = sidebar;
            let title_for_rename = title.clone();
            let pin_context = dragged_thread.clone();

            let menu = menu
                .item(
                    ContextMenuEntry::new("Open Chat")
                        .icon(IconName::Chat)
                        .icon_color(Color::Muted)
                        .handler(move |window, cx| {
                            sidebar_for_open
                                .update(cx, |sidebar, cx| {
                                    sidebar.open_thread_grid_shortcut(thread_id, window, cx);
                                })
                                .ok();
                        }),
                )
                .item(
                    ContextMenuEntry::new("Rename Chat")
                        .icon(IconName::Pencil)
                        .icon_color(Color::Muted)
                        .handler(move |window, cx| {
                            sidebar_for_rename
                                .update(cx, |sidebar, cx| {
                                    sidebar.activity_bar_expanded = true;
                                    sidebar.start_renaming_entry(
                                        ix,
                                        RenameTarget::Thread(thread_id),
                                        title_for_rename.clone(),
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                )
                .item(
                    ContextMenuEntry::new("Pin to Top Grid")
                        .icon(IconName::Pin)
                        .icon_color(Color::Muted)
                        .handler(move |_window, cx| {
                            sidebar_for_pin
                                .update(cx, |sidebar, cx| {
                                    sidebar.pin_thread_grid_shortcut(&pin_context, cx);
                                })
                                .ok();
                        }),
                );

            if let Some(session_id) = session_id {
                menu.separator().item(
                    ContextMenuEntry::new("Archive Chat")
                        .icon(IconName::Archive)
                        .icon_color(Color::Muted)
                        .handler(move |window, cx| {
                            sidebar_for_archive
                                .update(cx, |sidebar, cx| {
                                    sidebar.archive_thread(&session_id, window, cx);
                                })
                                .ok();
                        }),
                )
            } else {
                menu
            }
        })
    }

    fn reorder_thread_around(
        &mut self,
        dragged_thread_id: ThreadId,
        target_thread_id: ThreadId,
        cx: &mut Context<Self>,
    ) {
        if dragged_thread_id == target_thread_id || self.has_filter_query(cx) {
            return;
        }

        let visible_thread_ids = self
            .contents
            .entries
            .iter()
            .filter_map(|entry| match entry {
                ListEntry::Thread(thread) if thread.draft != Some(DraftKind::Empty) => {
                    Some(thread.metadata.thread_id)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        let Some(dragged_ix) = visible_thread_ids
            .iter()
            .position(|thread_id| *thread_id == dragged_thread_id)
        else {
            return;
        };
        let Some(target_ix) = visible_thread_ids
            .iter()
            .position(|thread_id| *thread_id == target_thread_id)
        else {
            return;
        };
        let insert_after_target = dragged_ix < target_ix;

        let mut ordered_thread_ids = Vec::with_capacity(self.manual_thread_order.len() + 1);
        let mut seen_thread_ids: HashSet<agent_ui::ThreadId> = HashSet::new();
        for thread_id in self.manual_thread_order.iter().copied() {
            if seen_thread_ids.insert(thread_id) {
                ordered_thread_ids.push(thread_id);
            }
        }
        for thread_id in visible_thread_ids {
            if seen_thread_ids.insert(thread_id) {
                ordered_thread_ids.push(thread_id);
            }
        }

        if !ordered_thread_ids.contains(&dragged_thread_id)
            || !ordered_thread_ids.contains(&target_thread_id)
        {
            return;
        }

        ordered_thread_ids.retain(|thread_id| *thread_id != dragged_thread_id);
        let mut insertion_ix = ordered_thread_ids
            .iter()
            .position(|thread_id| *thread_id == target_thread_id)
            .unwrap_or(ordered_thread_ids.len());
        if insert_after_target {
            insertion_ix += 1;
        }
        ordered_thread_ids.insert(
            insertion_ix.min(ordered_thread_ids.len()),
            dragged_thread_id,
        );
        ordered_thread_ids.truncate(MAX_SIDEBAR_MANUAL_THREAD_ORDER);

        self.manual_thread_order = ordered_thread_ids;
        self.thread_sort_mode = SidebarThreadSortMode::Manual;
        self.update_entries(cx);
        Audio::play_dx_sound(DxSoundEvent::MagicHeal, cx);
        self.serialize(cx);
        cx.notify();
    }

    fn push_entries_by_display_time(
        &self,
        entries: &mut Vec<ListEntry>,
        terminals: Vec<TerminalEntry>,
        threads: Vec<Arc<ThreadEntry>>,
        current_session_ids: &mut HashSet<acp::SessionId>,
        current_thread_ids: &mut HashSet<agent_ui::ThreadId>,
    ) {
        fn display_time(entry: &ListEntry) -> DateTime<Utc> {
            match entry {
                ListEntry::Thread(thread) if thread.draft == Some(DraftKind::Empty) => {
                    DateTime::<Utc>::MAX_UTC
                }
                ListEntry::Thread(thread) => Sidebar::thread_display_time(&thread.metadata),
                ListEntry::Terminal(terminal) => terminal.metadata.created_at,
                ListEntry::ProjectHeader { .. } => unreachable!(),
            }
        }

        fn title(entry: &ListEntry) -> SharedString {
            match entry {
                ListEntry::Thread(thread) => thread.metadata.display_title(),
                ListEntry::Terminal(terminal) => terminal.metadata.display_title(),
                ListEntry::ProjectHeader { .. } => unreachable!(),
            }
        }

        let mut row_entries = terminals
            .into_iter()
            .map(ListEntry::Terminal)
            .chain(threads.into_iter().map(ListEntry::Thread))
            .collect::<Vec<_>>();

        let manual_thread_ranks = self
            .manual_thread_order
            .iter()
            .enumerate()
            .map(|(ix, thread_id)| (*thread_id, ix))
            .collect::<HashMap<_, _>>();
        let manual_thread_rank = |entry: &ListEntry| match entry {
            ListEntry::Thread(thread) if thread.draft != Some(DraftKind::Empty) => {
                manual_thread_ranks.get(&thread.metadata.thread_id).copied()
            }
            _ => None,
        };

        row_entries.sort_by(|left, right| match self.thread_sort_mode {
            SidebarThreadSortMode::Manual => {
                let left_rank = manual_thread_rank(left);
                let right_rank = manual_thread_rank(right);

                match (left_rank, right_rank) {
                    (Some(left_rank), Some(right_rank)) => left_rank
                        .cmp(&right_rank)
                        .then_with(|| display_time(right).cmp(&display_time(left))),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => display_time(right).cmp(&display_time(left)).then_with(|| {
                        title(left)
                            .as_ref()
                            .to_lowercase()
                            .cmp(&title(right).as_ref().to_lowercase())
                    }),
                }
            }
            SidebarThreadSortMode::Latest => {
                display_time(right).cmp(&display_time(left)).then_with(|| {
                    title(left)
                        .as_ref()
                        .to_lowercase()
                        .cmp(&title(right).as_ref().to_lowercase())
                })
            }
            SidebarThreadSortMode::Oldest => {
                display_time(left).cmp(&display_time(right)).then_with(|| {
                    title(left)
                        .as_ref()
                        .to_lowercase()
                        .cmp(&title(right).as_ref().to_lowercase())
                })
            }
            SidebarThreadSortMode::TitleAscending => title(left)
                .as_ref()
                .to_lowercase()
                .cmp(&title(right).as_ref().to_lowercase())
                .then_with(|| display_time(right).cmp(&display_time(left))),
            SidebarThreadSortMode::TitleDescending => title(right)
                .as_ref()
                .to_lowercase()
                .cmp(&title(left).as_ref().to_lowercase())
                .then_with(|| display_time(right).cmp(&display_time(left))),
        });

        for entry in row_entries {
            if let ListEntry::Thread(thread) = &entry {
                if let Some(session_id) = &thread.metadata.session_id {
                    current_session_ids.insert(session_id.clone());
                }
                current_thread_ids.insert(thread.metadata.thread_id);
            }
            entries.push(entry);
        }
    }

    /// The sort order used by the ctrl-tab switcher
    fn switcher_entry_cmp(
        &self,
        left: &ThreadSwitcherEntry,
        right: &ThreadSwitcherEntry,
    ) -> Ordering {
        let sort_time = |entry: &ThreadSwitcherEntry| match entry {
            ThreadSwitcherEntry::Thread(entry) => self
                .thread_last_accessed
                .get(&entry.metadata.thread_id)
                .copied()
                .or(entry.metadata.interacted_at)
                .unwrap_or(entry.metadata.updated_at),
            ThreadSwitcherEntry::Terminal(entry) => self
                .terminal_last_accessed
                .get(&entry.metadata.terminal_id)
                .copied()
                .unwrap_or(entry.metadata.created_at),
        };

        // .reverse() = most recent first
        sort_time(left).cmp(&sort_time(right)).reverse()
    }

    fn mru_entries_for_switcher(&self, cx: &App) -> Vec<ThreadSwitcherEntry> {
        let mut current_header_label: Option<SharedString> = None;
        let mut current_header_key: Option<ProjectGroupKey> = None;
        let mut entries: Vec<ThreadSwitcherEntry> = self
            .contents
            .entries
            .iter()
            .filter_map(|entry| match entry {
                ListEntry::ProjectHeader { label, key, .. } => {
                    current_header_label = Some(label.clone());
                    current_header_key = Some(key.clone());
                    None
                }
                ListEntry::Thread(thread) => {
                    if thread.draft == Some(DraftKind::Empty) {
                        return None;
                    }
                    if let ThreadEntryWorkspace::Closed { .. } = &thread.workspace {
                        let key = current_header_key.as_ref()?;
                        let multi_workspace = self.multi_workspace.upgrade()?;
                        multi_workspace
                            .read(cx)
                            .workspaces_for_project_group(key, cx)
                            .next()?;
                    }
                    let workspace = thread.workspace.clone();
                    let notified = self.contents.is_thread_notified(&thread.metadata.thread_id);
                    let timestamp: SharedString =
                        format_history_entry_timestamp(Self::thread_display_time(&thread.metadata))
                            .into();
                    Some(ThreadSwitcherEntry::Thread(ThreadSwitcherThreadEntry {
                        title: thread.metadata.display_title(),
                        icon: thread.icon,
                        icon_from_external_svg: thread.icon_from_external_svg.clone(),
                        status: thread.status,
                        metadata: thread.metadata.clone(),
                        workspace,
                        project_name: current_header_label.clone(),
                        worktrees: thread
                            .worktrees
                            .iter()
                            .cloned()
                            .map(|mut wt| {
                                wt.highlight_positions = Vec::new();
                                wt
                            })
                            .collect(),
                        diff_stats: thread.diff_stats,
                        is_draft: thread.draft.is_some(),
                        is_title_generating: thread.is_title_generating,
                        notified,
                        timestamp,
                    }))
                }
                ListEntry::Terminal(terminal) => {
                    let timestamp: SharedString =
                        format_history_entry_timestamp(terminal.metadata.created_at).into();
                    Some(ThreadSwitcherEntry::Terminal(ThreadSwitcherTerminalEntry {
                        metadata: terminal.metadata.clone(),
                        workspace: terminal.workspace.clone(),
                        project_name: current_header_label.clone(),
                        worktrees: terminal
                            .worktrees
                            .iter()
                            .cloned()
                            .map(|mut wt| {
                                wt.highlight_positions = Vec::new();
                                wt
                            })
                            .collect(),
                        notified: self
                            .contents
                            .is_terminal_notified(terminal.metadata.terminal_id),
                        timestamp,
                    }))
                }
            })
            .collect();

        entries.sort_by(|a, b| self.switcher_entry_cmp(a, b));

        entries
    }

    fn dismiss_thread_switcher(&mut self, cx: &mut Context<Self>) {
        self.thread_switcher = None;
        self._thread_switcher_subscriptions.clear();
        if let Some(mw) = self.multi_workspace.upgrade() {
            mw.update(cx, |mw, cx| {
                mw.set_sidebar_overlay(None, cx);
            });
        }
    }

    fn on_toggle_thread_switcher(
        &mut self,
        action: &ToggleThreadSwitcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_thread_switcher_impl(action.select_last, window, cx);
    }

    fn preview_switcher_selection(
        &mut self,
        selection: &ThreadSwitcherSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match selection {
            ThreadSwitcherSelection::Thread {
                metadata,
                workspace,
            } => {
                if let ThreadEntryWorkspace::Open(workspace) = workspace {
                    if let Some(multi_workspace) = self.multi_workspace.upgrade() {
                        multi_workspace.update(cx, |multi_workspace, cx| {
                            multi_workspace.activate(workspace.clone(), None, window, cx);
                        });
                    }
                    self.active_entry = Some(ActiveEntry::Thread {
                        thread_id: metadata.thread_id,
                        session_id: metadata.session_id.clone(),
                        workspace: workspace.clone(),
                    });
                    self.update_entries(cx);
                    Self::load_agent_thread_in_workspace(workspace, metadata, false, window, cx);
                }
            }
            ThreadSwitcherSelection::Terminal {
                metadata,
                workspace,
            } => {
                if let ThreadEntryWorkspace::Open(workspace) = workspace {
                    if let Some(multi_workspace) = self.multi_workspace.upgrade() {
                        multi_workspace.update(cx, |multi_workspace, cx| {
                            multi_workspace.activate(workspace.clone(), None, window, cx);
                        });
                    }
                    self.active_entry = Some(ActiveEntry::Terminal {
                        terminal_id: metadata.terminal_id,
                        workspace: workspace.clone(),
                    });
                    self.update_entries(cx);
                    Self::load_agent_terminal_in_workspace(workspace, metadata, false, window, cx);
                }
            }
        }
    }

    fn confirm_switcher_selection(
        &mut self,
        selection: &ThreadSwitcherSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match selection {
            ThreadSwitcherSelection::Thread {
                metadata,
                workspace: ThreadEntryWorkspace::Open(workspace),
            } => {
                if let Some(multi_workspace) = self.multi_workspace.upgrade() {
                    multi_workspace.update(cx, |multi_workspace, cx| {
                        multi_workspace.activate(workspace.clone(), None, window, cx);
                        multi_workspace.retain_active_workspace(cx);
                    });
                }
                self.record_thread_access(&metadata.thread_id);
                self.active_entry = Some(ActiveEntry::Thread {
                    thread_id: metadata.thread_id,
                    session_id: metadata.session_id.clone(),
                    workspace: workspace.clone(),
                });
                self.update_entries(cx);
                self.dismiss_thread_switcher(cx);
                Self::load_agent_thread_in_workspace(workspace, metadata, true, window, cx);
            }
            ThreadSwitcherSelection::Thread {
                metadata,
                workspace:
                    ThreadEntryWorkspace::Closed {
                        folder_paths,
                        project_group_key,
                    },
            } => {
                self.record_thread_access(&metadata.thread_id);
                self.dismiss_thread_switcher(cx);
                self.open_workspace_and_activate_thread(
                    metadata.clone(),
                    folder_paths.clone(),
                    project_group_key,
                    window,
                    cx,
                );
            }
            ThreadSwitcherSelection::Terminal {
                metadata,
                workspace,
            } => {
                self.dismiss_thread_switcher(cx);
                self.activate_terminal_entry(metadata.clone(), workspace.clone(), true, window, cx);
            }
        }
    }

    fn toggle_thread_switcher_impl(
        &mut self,
        select_last: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(thread_switcher) = &self.thread_switcher {
            thread_switcher.update(cx, |switcher, cx| {
                if select_last {
                    switcher.select_previous(&SelectPrevious, window, cx);
                } else {
                    switcher.select_next(&SelectNext, window, cx);
                }
            });
            return;
        }

        let entries = self.mru_entries_for_switcher(cx);
        if entries.len() < 2 {
            return;
        }

        let weak_multi_workspace = self.multi_workspace.clone();

        // Snapshot the active entry (thread or terminal) so dismissal can
        // restore it.
        let original_active_entry = self.active_entry.clone();
        let original_metadata = match &original_active_entry {
            Some(ActiveEntry::Thread { thread_id, .. }) => {
                entries.iter().find_map(|entry| match entry {
                    ThreadSwitcherEntry::Thread(entry)
                        if *thread_id == entry.metadata.thread_id =>
                    {
                        Some(entry.metadata.clone())
                    }
                    _ => None,
                })
            }
            _ => None,
        };
        let original_workspace = self.active_workspace(cx);

        let thread_switcher = cx.new(|cx| ThreadSwitcher::new(entries, select_last, window, cx));

        let mut subscriptions = Vec::new();

        subscriptions.push(cx.subscribe_in(&thread_switcher, window, {
            let thread_switcher = thread_switcher.clone();
            move |this, _emitter, event: &ThreadSwitcherEvent, window, cx| match event {
                ThreadSwitcherEvent::Preview(selection) => {
                    this.preview_switcher_selection(selection, window, cx);
                    let focus = thread_switcher.focus_handle(cx);
                    window.focus(&focus, cx);
                }
                ThreadSwitcherEvent::Confirmed(selection) => {
                    this.confirm_switcher_selection(selection, window, cx);
                }
                ThreadSwitcherEvent::Dismissed => {
                    if let Some(mw) = weak_multi_workspace.upgrade() {
                        if let Some(original_ws) = &original_workspace {
                            mw.update(cx, |mw, cx| {
                                mw.activate(original_ws.clone(), None, window, cx);
                            });
                        }
                    }
                    match &original_active_entry {
                        Some(ActiveEntry::Thread { .. }) => {
                            if let (Some(metadata), Some(original_ws)) =
                                (&original_metadata, &original_workspace)
                            {
                                this.active_entry = Some(ActiveEntry::Thread {
                                    thread_id: metadata.thread_id,
                                    session_id: metadata.session_id.clone(),
                                    workspace: original_ws.clone(),
                                });
                                this.update_entries(cx);
                                Self::load_agent_thread_in_workspace(
                                    original_ws,
                                    metadata,
                                    false,
                                    window,
                                    cx,
                                );
                            }
                        }
                        Some(ActiveEntry::Terminal {
                            terminal_id,
                            workspace,
                        }) => {
                            let terminal_id = *terminal_id;
                            let workspace = workspace.clone();
                            this.active_entry = Some(ActiveEntry::Terminal {
                                terminal_id,
                                workspace: workspace.clone(),
                            });
                            this.update_entries(cx);
                            workspace.update(cx, |workspace, cx| {
                                if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                                    panel.update(cx, |panel, cx| {
                                        panel.activate_terminal(terminal_id, false, window, cx);
                                    });
                                }
                            });
                        }
                        None => {}
                    }
                    this.dismiss_thread_switcher(cx);
                }
            }
        }));

        subscriptions.push(cx.subscribe_in(
            &thread_switcher,
            window,
            |this, _emitter, _event: &gpui::DismissEvent, _window, cx| {
                this.dismiss_thread_switcher(cx);
            },
        ));

        let focus = thread_switcher.focus_handle(cx);
        let overlay_view = gpui::AnyView::from(thread_switcher.clone());

        // Replay the initial preview that was emitted during construction
        // before subscriptions were wired up.
        let initial_preview = thread_switcher
            .read(cx)
            .selected_entry()
            .map(ThreadSwitcherEntry::selection);

        self.thread_switcher = Some(thread_switcher);
        self._thread_switcher_subscriptions = subscriptions;
        if let Some(mw) = self.multi_workspace.upgrade() {
            mw.update(cx, |mw, cx| {
                mw.set_sidebar_overlay(Some(overlay_view), cx);
            });
        }

        if let Some(selection) = initial_preview {
            self.preview_switcher_selection(&selection, window, cx);
        }

        window.focus(&focus, cx);
    }

    fn render_rename_title_editor(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .h_full()
            .min_w_0()
            .flex_1()
            .capture_action(
                cx.listener(|this, _: &editor::actions::Newline, window, cx| {
                    this.finish_entry_rename(window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                this.finish_entry_rename(window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &editor::actions::Cancel, window, cx| {
                    this.finish_entry_rename(window, cx);
                }),
            )
            .child(self.thread_rename_editor.clone())
            .into_any_element()
    }

    fn render_thread(
        &self,
        ix: usize,
        thread: &ThreadEntry,
        is_active: bool,
        is_focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_notification = self.contents.is_thread_notified(&thread.metadata.thread_id);

        let title: SharedString = thread.metadata.display_title();
        let metadata = thread.metadata.clone();
        let thread_workspace = thread.workspace.clone();

        let is_hovered = self.hovered_thread_index == Some(ix);
        let is_selected = is_active;
        let is_draft = thread.draft.is_some();
        let is_empty_draft = thread.draft == Some(DraftKind::Empty);
        let can_reorder_thread = !is_empty_draft && !self.has_filter_query(cx);
        let is_running = matches!(
            thread.status,
            AgentThreadStatus::Running
                | AgentThreadStatus::WaitingForConfirmation
                | AgentThreadStatus::Unconfirmed
        );
        let is_renaming =
            self.rename_target == Some(RenameTarget::Thread(thread.metadata.thread_id));

        let thread_id_for_actions = thread.metadata.thread_id;
        let session_id_for_delete = thread.metadata.session_id.clone();
        let focus_handle = self.focus_handle.clone();
        let rename_title_editor = is_renaming.then(|| self.render_rename_title_editor(cx));

        let id = SharedString::from(format!("thread-entry-{}", ix));

        let color = cx.theme().colors();
        // panel_background, not surface_background: surface_background is
        // semi-transparent in themes such as VSCode Dark Modern, which made the
        // sidebar background render transparent (#65343).
        let sidebar_bg = color.panel_background;
        let button_hover_bg = color.element_background;
        let button_active_bg = color.element_active;
        let drop_target_background = color.element_hover;
        let drop_target_border = color.text_accent;

        let timestamp: SharedString = if is_empty_draft {
            SharedString::default()
        } else {
            format_history_entry_timestamp(Self::thread_display_time(&thread.metadata)).into()
        };

        let worktrees = apply_worktree_label_mode(
            thread.worktrees.clone(),
            cx.flag_value::<AgentThreadWorktreeLabelFlag>(),
        );

        let used_icons = self.thread_display_icons_before(ix);
        let overridden_icon = self
            .thread_icon_overrides
            .get(&thread.metadata.thread_id)
            .copied();
        // Prefer the thread's own agent brand icon (claude/codex/copilot/cursor/
        // opencode/zai) so the sidebar matches the icons shown in the chat.
        // The dedup palette only applies to the native agent and unknown custom
        // agents, whose resolved icon falls back to generic Sparkle.
        let is_branded =
            thread.icon != IconName::Sparkle || thread.icon_from_external_svg.is_some();
        let (icon, icon_svg): (IconName, Option<SharedString>) = if is_draft {
            (IconName::Circle, None)
        } else if let Some(icon) = overridden_icon {
            (icon, None)
        } else if is_branded {
            (thread.icon, thread.icon_from_external_svg.clone())
        } else {
            let fallback_icon = self.thread_display_icon(thread, &used_icons);
            (fallback_icon, None)
        };
        let icon_picker_handle = self
            .thread_icon_picker_handles
            .borrow_mut()
            .entry(thread.metadata.thread_id)
            .or_default()
            .clone();
        let is_icon_picker_open = icon_picker_handle.is_deployed();
        let dragged_thread = DraggedSidebarThread {
            thread_id: thread.metadata.thread_id,
            icon,
            label: title.clone(),
            subtitle: (!timestamp.is_empty()).then_some(timestamp.clone()),
        };
        let thread_menu_sidebar = cx.weak_entity();
        let thread_more_dragged = dragged_thread.clone();
        let thread_context_dragged = dragged_thread.clone();
        let thread_menu_title = title.clone();
        let thread_menu_session_id = session_id_for_delete.clone();
        let thread_more_menu_handle = self
            .thread_more_menu_handles
            .borrow_mut()
            .entry(thread.metadata.thread_id)
            .or_default()
            .clone();
        let is_thread_more_menu_open = thread_more_menu_handle.is_deployed();
        let thread_more_menu = PopoverMenu::new(format!("thread-more-menu-{ix}"))
            .anchor(gpui::Anchor::TopRight)
            .with_handle(thread_more_menu_handle.clone())
            .trigger_with_tooltip(
                IconButton::new(("thread-more", ix), IconName::Ellipsis)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent)),
                Tooltip::text("Chat actions"),
            )
            .menu(move |window, cx| {
                Some(Self::render_thread_context_menu(
                    thread_menu_sidebar.clone(),
                    ix,
                    thread_id_for_actions,
                    thread_menu_session_id.clone(),
                    thread_menu_title.clone(),
                    thread_more_dragged.clone(),
                    window,
                    cx,
                ))
            });

        let title_generating = thread.is_title_generating
            || self
                .regenerating_titles
                .contains(&thread.metadata.thread_id);
        let thread_item = ThreadItem::new(id, title.clone())
            .base_bg(sidebar_bg)
            .icon(icon)
            .when(is_draft, |this| {
                this.icon_color(Color::Custom(cx.theme().colors().icon_muted.opacity(0.2)))
            })
            .status(thread.status)
            .when_some(icon_svg, |this, svg| {
                this.custom_icon_from_external_svg(svg)
            })
            .worktrees(worktrees)
            .timestamp(timestamp)
            .highlight_positions(thread.highlight_positions.to_vec())
            .title_generating(title_generating)
            .notified(has_notification)
            .when(thread.diff_stats.lines_added > 0, |this| {
                this.added(thread.diff_stats.lines_added as usize)
            })
            .when(thread.diff_stats.lines_removed > 0, |this| {
                this.removed(thread.diff_stats.lines_removed as usize)
            })
            .selected(is_selected)
            .focused(is_focused)
            .hovered(is_hovered || is_icon_picker_open || is_thread_more_menu_open)
            .on_hover(cx.listener({
                let more_menu_handle = thread_more_menu_handle;
                move |this, is_hovered: &bool, _window, cx| {
                    if *is_hovered {
                        this.hovered_thread_index = Some(ix);
                    } else if this.hovered_thread_index == Some(ix)
                        && !more_menu_handle.is_deployed()
                    {
                        // Only clear hover (which may hide more icon) if the more menu is not open.
                        // This prevents the dropdown from closing just by moving mouse off the icon;
                        // it will stay until click on empty space or menu item.
                        this.hovered_thread_index = None;
                    }
                    cx.notify();
                }
            }))
            .when_some(rename_title_editor, |this, title_editor| {
                this.is_truncated(false).title_slot(title_editor)
            })
            .when(
                (is_hovered || is_icon_picker_open || is_thread_more_menu_open || is_focused)
                    && !is_renaming,
                |this| {
                    let rename_button = IconButton::new(("rename-thread", ix), IconName::Pencil)
                        .hover_background(button_hover_bg)
                        .active_background(button_active_bg)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip({
                            let focus_handle = focus_handle.clone();
                            move |_window, cx| {
                                Tooltip::for_action_in(
                                    "Rename Thread",
                                    &RenameSelectedThread,
                                    &focus_handle,
                                    cx,
                                )
                            }
                        })
                        .on_click({
                            let title = title.clone();
                            cx.listener(move |this, _, window, cx| {
                                this.start_renaming_entry(
                                    ix,
                                    RenameTarget::Thread(thread_id_for_actions),
                                    title.clone(),
                                    window,
                                    cx,
                                );
                            })
                        });

                    let icon_picker = (!is_draft).then(|| {
                        let sidebar = cx.weak_entity();
                        let icon_picker_handle = icon_picker_handle.clone();
                        PopoverMenu::new(format!("thread-icon-picker-menu-{ix}"))
                            .with_handle(icon_picker_handle)
                            .anchor(gpui::Anchor::TopRight)
                            .trigger_with_tooltip(
                                IconButton::new(("thread-icon-picker", ix), IconName::Sparkle)
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .selected_style(ButtonStyle::Tinted(TintColor::Accent)),
                                Tooltip::text("Change Thread Icon"),
                            )
                            .menu(move |_window, cx| {
                                Some(cx.new(|cx| ThreadIconPickerMenu {
                                    sidebar: sidebar.clone(),
                                    thread_id: thread_id_for_actions,
                                    selected_icon: icon,
                                    focus_handle: cx.focus_handle(),
                                }))
                            })
                    });

                    let contextual_action: Option<AnyElement> = if is_running {
                        Some(
                            IconButton::new("stop-thread", IconName::Stop)
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Error)
                                .style(ButtonStyle::Tinted(TintColor::Error))
                                .tooltip(Tooltip::text(
                                    if thread.status == AgentThreadStatus::Unconfirmed {
                                        "Request Stop (Activity Unconfirmed)"
                                    } else {
                                        "Stop Generation"
                                    },
                                ))
                                .on_click(cx.listener(move |this, _, _window, cx| {
                                    this.stop_thread(&thread_id_for_actions, cx);
                                }))
                                .into_any_element(),
                        )
                    } else {
                        match thread.draft {
                            Some(DraftKind::Empty) => None,
                            Some(DraftKind::WithContent) => Some(
                                IconButton::new("discard_thread", IconName::Close)
                                    .hover_background(button_hover_bg)
                                    .active_background(button_active_bg)
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .tooltip(Tooltip::text("Discard Draft"))
                                    .on_click({
                                        let thread_workspace = thread_workspace.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            this.remove_draft(
                                                thread_id_for_actions,
                                                &thread_workspace,
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                                    .into_any_element(),
                            ),
                            None => Some(
                                IconButton::new("archive-thread", IconName::Archive)
                                    .hover_background(button_hover_bg)
                                    .active_background(button_active_bg)
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .tooltip({
                                        let focus_handle = focus_handle.clone();
                                        move |_window, cx| {
                                            Tooltip::for_action_in(
                                                "Archive Thread",
                                                &ArchiveSelectedThread,
                                                &focus_handle,
                                                cx,
                                            )
                                        }
                                    })
                                    .on_click({
                                        let session_id = session_id_for_delete.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            if let Some(ref session_id) = session_id {
                                                this.archive_thread(session_id, window, cx);
                                            }
                                        })
                                    })
                                    .into_any_element(),
                            ),
                        }
                    };

                    this.action_slot(
                        h_flex()
                            .gap_0p5()
                            .when_some(contextual_action, |this, action| this.child(action))
                            .child(thread_more_menu),
                    )
                },
            )
            .on_click({
                let thread_workspace = thread_workspace;
                cx.listener(move |this, _, window, cx| {
                    this.selection = None;
                    match &thread_workspace {
                        ThreadEntryWorkspace::Open(workspace) => {
                            this.activate_thread(metadata.clone(), workspace, false, window, cx);
                        }
                        ThreadEntryWorkspace::Closed {
                            folder_paths,
                            project_group_key,
                        } => {
                            this.open_workspace_and_activate_thread(
                                metadata.clone(),
                                folder_paths.clone(),
                                project_group_key,
                                window,
                                cx,
                            );
                        }
                    }
                })
            });

        if is_draft || thread.metadata.session_id.is_none() {
            return thread_item.into_any_element();
        }

        let row = div()
            .id(("thread-drag-source", ix))
            .when(can_reorder_thread, |this| {
                let target_thread_id = thread.metadata.thread_id;
                this.drag_over::<DraggedSidebarThread>(move |row, dragged, _, _cx| {
                    if dragged.thread_id == target_thread_id {
                        row
                    } else {
                        row.bg(drop_target_background)
                            .border_l_2()
                            .border_color(drop_target_border)
                    }
                })
                .on_drop(cx.listener(
                    move |this, dragged: &DraggedSidebarThread, _window, cx| {
                        this.reorder_thread_around(dragged.thread_id, target_thread_id, cx);
                    },
                ))
            })
            .on_drag(dragged_thread, |dragged, _, _, cx| {
                Audio::play_dx_sound(DxSoundEvent::DragWatchTick, cx);
                cx.new(|_| dragged.clone())
            })
            .child(thread_item)
            .into_any_element();

        right_click_menu::<ContextMenu>(format!("thread-row-menu-{ix}"))
            .trigger(move |_, _, _| row)
            .menu({
                let sidebar = cx.weak_entity();
                let title = title;
                let dragged_thread = thread_context_dragged;
                let session_id = session_id_for_delete;
                move |window, cx| {
                    Self::render_thread_context_menu(
                        sidebar.clone(),
                        ix,
                        thread_id_for_actions,
                        session_id.clone(),
                        title.clone(),
                        dragged_thread.clone(),
                        window,
                        cx,
                    )
                }
            })
            .into_any_element()
    }

    fn render_terminal(
        &self,
        ix: usize,
        terminal: &TerminalEntry,
        is_active: bool,
        is_focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = ElementId::from(format!("terminal-{}", terminal.metadata.terminal_id));
        let timestamp = format_history_entry_timestamp(terminal.metadata.created_at);
        let is_hovered = self.hovered_thread_index == Some(ix);
        let color = cx.theme().colors();
        let sidebar_bg = color.panel_background;
        let button_hover_bg = color.element_background;
        let button_active_bg = color.element_active;
        let metadata = terminal.metadata.clone();
        let workspace = terminal.workspace.clone();
        let focus_handle = self.focus_handle.clone();
        let worktrees = apply_worktree_label_mode(
            terminal.worktrees.clone(),
            cx.flag_value::<AgentThreadWorktreeLabelFlag>(),
        );
        let is_renaming =
            self.rename_target == Some(RenameTarget::Terminal(terminal.metadata.terminal_id));
        let rename_title_editor = is_renaming.then(|| self.render_rename_title_editor(cx));

        let display_title = terminal.metadata.display_title();
        let (icon_char, title, highlight_positions) =
            match split_leading_icon_char(&display_title, &terminal.highlight_positions) {
                Some((icon_char, title, positions)) => (Some(icon_char), title, positions),
                None => (None, display_title, terminal.highlight_positions.clone()),
            };

        let terminal_item = ThreadItem::new(id, title)
            .base_bg(sidebar_bg)
            .icon(IconName::Terminal)
            .when_some(icon_char, |this, icon_char| this.icon_char(icon_char))
            .worktrees(worktrees)
            .timestamp(timestamp)
            .notified(terminal.has_notification)
            .highlight_positions(highlight_positions)
            .selected(is_active)
            .focused(is_focused)
            .hovered(is_hovered)
            .on_hover(cx.listener(move |this, is_hovered: &bool, _window, cx| {
                if *is_hovered {
                    this.hovered_thread_index = Some(ix);
                } else if this.hovered_thread_index == Some(ix) {
                    this.hovered_thread_index = None;
                }
                cx.notify();
            }))
            .when_some(rename_title_editor, |this, title_editor| {
                this.is_truncated(false).title_slot(title_editor)
            })
            .when(is_hovered && !is_renaming, |this| {
                this.action_slot(
                    IconButton::new("close-terminal", IconName::Close)
                        .hover_background(button_hover_bg)
                        .active_background(button_active_bg)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip({
                            let focus_handle = focus_handle.clone();
                            move |_window, cx| {
                                Tooltip::for_action_in(
                                    "Close Terminal",
                                    &ArchiveSelectedThread,
                                    &focus_handle,
                                    cx,
                                )
                            }
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_terminal(&metadata, &workspace, window, cx);
                        })),
                )
            })
            .on_click(cx.listener({
                let metadata = terminal.metadata.clone();
                let workspace = terminal.workspace.clone();
                move |this, _, window, cx| {
                    this.selection = None;
                    this.activate_terminal_entry(
                        metadata.clone(),
                        workspace.clone(),
                        false,
                        window,
                        cx,
                    );
                }
            }));

        let context_menu_id = SharedString::from(format!("terminal-context-menu-{ix}"));
        let terminal_id = terminal.metadata.terminal_id;
        let rename_title = terminal.metadata.editable_title();
        let sidebar = cx.weak_entity();

        right_click_menu(context_menu_id)
            .trigger(move |_, _, _| terminal_item)
            .menu(move |window, cx| {
                let sidebar = sidebar.clone();
                let rename_title = rename_title.clone();
                ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    menu.entry("Rename Title", None, move |window, cx| {
                        sidebar
                            .update(cx, |sidebar, cx| {
                                sidebar.start_renaming_entry(
                                    ix,
                                    RenameTarget::Terminal(terminal_id),
                                    rename_title.clone(),
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    })
                })
            })
            .into_any_element()
    }

    fn render_filter_input(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .min_w_0()
            .flex_1()
            .capture_action(
                cx.listener(|this, _: &editor::actions::Newline, window, cx| {
                    this.editor_confirm(window, cx);
                }),
            )
            .child(self.filter_editor.clone())
    }

    fn render_recent_projects_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let multi_workspace = self.multi_workspace.upgrade();

        let workspace = self
            .active_workspace(cx)
            .map(|workspace| workspace.downgrade());

        let focus_handle = workspace
            .as_ref()
            .and_then(|ws| ws.upgrade())
            .map(|w| w.read(cx).focus_handle(cx))
            .unwrap_or_else(|| cx.focus_handle());

        let window_project_groups: Vec<ProjectGroupKey> = multi_workspace
            .as_ref()
            .map(|mw| mw.read(cx).project_group_keys())
            .unwrap_or_default();

        let popover_handle = self.recent_projects_popover_handle.clone();
        let multi_workspace_for_popover = multi_workspace.as_ref().map(|mw| mw.downgrade());

        PopoverMenu::new("sidebar-recent-projects-menu")
            .with_handle(popover_handle)
            .menu(move |window, cx| {
                workspace.as_ref().map(|ws| {
                    SidebarRecentProjects::popover(
                        ws.clone(),
                        window_project_groups.clone(),
                        focus_handle.clone(),
                        multi_workspace_for_popover.clone(),
                        window,
                        cx,
                    )
                })
            })
            .trigger_with_tooltip(
                IconButton::new("create-space", dx_icon(DxUiIcon::CreateSpace))
                    .icon_size(IconSize::Small)
                    .shape(IconButtonShape::Square)
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent)),
                Tooltip::text("Create Space"),
            )
            .offset(gpui::Point {
                x: px(-2.0),
                y: px(-2.0),
            })
            .anchor(gpui::Anchor::BottomRight)
    }

    fn new_thread_in_group(
        &mut self,
        _: &NewThreadInGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(key) = self.selected_group_key() {
            self.set_group_expanded(&key, true, cx);
            self.selection = None;
            if let Some(workspace) = self.workspace_for_group(&key, cx) {
                self.create_new_entry(&workspace, window, cx);
            } else {
                self.open_workspace_and_create_entry(
                    &key,
                    NewEntryTarget::LastCreatedKind,
                    window,
                    cx,
                );
            }
        } else if let Some(workspace) = self.active_workspace(cx) {
            self.create_new_entry(&workspace, window, cx);
        }
    }

    fn new_terminal_thread(
        &mut self,
        _: &NewTerminalThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();

        if let Some(key) = self.selected_group_key() {
            self.set_group_expanded(&key, true, cx);
            self.selection = None;
            if let Some(workspace) = self.workspace_for_group(&key, cx) {
                self.create_new_terminal(&workspace, window, cx);
            } else {
                self.open_workspace_and_create_entry(&key, NewEntryTarget::Terminal, window, cx);
            }
        } else if let Some(workspace) = self.active_workspace(cx) {
            self.create_new_terminal(&workspace, window, cx);
        }
    }

    fn remove_draft(
        &mut self,
        draft_id: ThreadId,
        workspace: &ThreadEntryWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let metadata = ThreadMetadataStore::global(cx)
            .read(cx)
            .entry(draft_id)
            .cloned();

        if let ThreadEntryWorkspace::Closed {
            folder_paths,
            project_group_key,
        } = workspace
            && self.should_load_closed_workspace_for_archive(
                folder_paths,
                project_group_key,
                metadata
                    .as_ref()
                    .and_then(|metadata| metadata.remote_connection.as_ref()),
                Some(draft_id),
                None,
                cx,
            )
        {
            self.open_workspace_for_archive(
                folder_paths.clone(),
                project_group_key.clone(),
                window,
                cx,
                move |this, workspace, window, cx| {
                    this.remove_draft(draft_id, &ThreadEntryWorkspace::Open(workspace), window, cx);
                },
            );
            return;
        }

        let draft_folder_paths = metadata
            .as_ref()
            .map(|metadata| metadata.folder_paths().clone())
            .or_else(|| match workspace {
                ThreadEntryWorkspace::Open(workspace) => {
                    Some(PathList::new(&workspace.read(cx).root_paths(cx)))
                }
                ThreadEntryWorkspace::Closed { folder_paths, .. } => Some(folder_paths.clone()),
            });
        let draft_remote_connection = metadata
            .as_ref()
            .and_then(|metadata| metadata.remote_connection.clone());
        let roots_to_archive = metadata
            .as_ref()
            .map(|metadata| {
                self.roots_to_archive_for_paths(
                    metadata.folder_paths(),
                    metadata.remote_connection.as_ref(),
                    Some(draft_id),
                    None,
                    cx,
                )
            })
            .unwrap_or_default();

        let was_active = self
            .active_entry
            .as_ref()
            .is_some_and(|entry| entry.is_active_thread(&draft_id));
        let neighbor = self
            .contents
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    ListEntry::Thread(thread) if thread.metadata.thread_id == draft_id
                )
            })
            .and_then(|position| self.neighboring_activatable_entry(position));

        let workspace_to_remove = draft_folder_paths.as_ref().and_then(|folder_paths| {
            self.linked_worktree_workspace_to_remove(
                folder_paths,
                draft_remote_connection.as_ref(),
                Some(draft_id),
                None,
                &roots_to_archive,
                cx,
            )
        });
        let mut workspaces_to_remove: Vec<Entity<Workspace>> =
            workspace_to_remove.into_iter().collect();
        let close_item_tasks = self.close_items_for_archived_worktrees(
            &roots_to_archive,
            &mut workspaces_to_remove,
            window,
            cx,
        );

        let draft_workspace_removed = matches!(
            workspace,
            ThreadEntryWorkspace::Open(workspace) if workspaces_to_remove.contains(workspace)
        );
        let workspace = workspace.clone();

        self.remove_workspaces_then(
            workspaces_to_remove,
            close_item_tasks,
            window,
            cx,
            move |this, window, cx| {
                if draft_workspace_removed
                    && let Some(draft_folder_paths) = draft_folder_paths.as_ref()
                {
                    this.delete_empty_drafts_for_archive_paths(
                        draft_folder_paths,
                        draft_remote_connection.as_ref(),
                        cx,
                    );
                }
                this.remove_draft_entry(
                    draft_id,
                    &workspace,
                    was_active,
                    neighbor.as_ref(),
                    !draft_workspace_removed,
                    roots_to_archive,
                    window,
                    cx,
                );
            },
        );
    }

    fn remove_draft_entry(
        &mut self,
        draft_id: ThreadId,
        workspace: &ThreadEntryWorkspace,
        was_active: bool,
        neighbor: Option<&ActivatableEntry>,
        activate_panel_draft: bool,
        roots_to_archive: Vec<thread_worktree_archive::RootPlan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Fallback to a neighbor thread when the discarded
        // draft was the active entry.
        let activate_panel_draft = activate_panel_draft && !(was_active && neighbor.is_some());

        let removed_from_panel = if let ThreadEntryWorkspace::Open(workspace) = workspace {
            workspace.update(cx, |workspace, cx| {
                if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        if activate_panel_draft {
                            panel.remove_thread(draft_id, window, cx);
                        } else {
                            panel.remove_thread_without_activating_draft(draft_id, window, cx);
                        }
                    });
                    true
                } else {
                    false
                }
            })
        } else {
            false
        };

        if !removed_from_panel {
            ThreadMetadataStore::global(cx).update(cx, |store, cx| {
                store.delete(draft_id, cx);
            });
        }

        self.start_detached_archive_worktree_task(roots_to_archive, cx);

        if was_active {
            self.active_entry = None;
            if !activate_panel_draft {
                if neighbor
                    .as_ref()
                    .is_some_and(|neighbor| self.activate_entry(neighbor, window, cx))
                {
                    return;
                }
                self.sync_active_entry_from_active_workspace(cx);
            }
        }

        self.update_entries(cx);
    }

    fn create_new_entry(
        &mut self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if workspace_path_list(workspace, cx).paths().is_empty() {
            return;
        }

        if self.should_create_terminal_for_workspace(workspace, cx) {
            self.create_new_terminal(workspace, window, cx);
        } else {
            self.create_new_thread(workspace, window, cx);
        }
    }

    fn should_create_terminal_for_workspace(
        &self,
        workspace: &Entity<Workspace>,
        cx: &App,
    ) -> bool {
        workspace
            .read(cx)
            .panel::<AgentPanel>(cx)
            .is_some_and(|panel| panel.read(cx).should_create_terminal_for_new_entry(cx))
    }

    fn create_new_thread(
        &mut self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if workspace_path_list(workspace, cx).paths().is_empty() {
            return;
        }

        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.activate(workspace.clone(), None, window, cx);
        });

        let draft_id = workspace.update(cx, |workspace, cx| {
            let panel = workspace.panel::<AgentPanel>(cx)?;
            let draft_id = panel.update(cx, |panel, cx| {
                panel.activate_new_thread(true, AgentThreadSource::Sidebar, window, cx);
                panel.active_thread_id(cx)
            });
            workspace.focus_panel::<AgentPanel>(window, cx);
            draft_id
        });

        if let Some(draft_id) = draft_id {
            self.active_entry = Some(ActiveEntry::Thread {
                thread_id: draft_id,
                session_id: None,
                workspace: workspace.clone(),
            });
        }
    }

    fn create_new_terminal(
        &mut self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if workspace_path_list(workspace, cx).paths().is_empty() {
            return;
        }

        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.activate(workspace.clone(), None, window, cx);
        });

        workspace.update(cx, |workspace, cx| {
            if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.new_terminal(Some(workspace), AgentThreadSource::Sidebar, window, cx);
                });
            }
            workspace.focus_panel::<AgentPanel>(window, cx);
        });
    }

    fn selected_group_key(&self) -> Option<ProjectGroupKey> {
        let ix = self.selection?;
        match self.contents.entries.get(ix) {
            Some(ListEntry::ProjectHeader { key, .. }) => Some(key.clone()),
            Some(ListEntry::Thread(_) | ListEntry::Terminal(_)) => {
                (0..ix)
                    .rev()
                    .find_map(|i| match self.contents.entries.get(i) {
                        Some(ListEntry::ProjectHeader { key, .. }) => Some(key.clone()),
                        _ => None,
                    })
            }
            _ => None,
        }
    }

    /// Return the active workspace when it belongs to the group
    /// Otherwise, return the workspace for project path.
    fn workspace_for_group(&self, key: &ProjectGroupKey, cx: &App) -> Option<Entity<Workspace>> {
        let mw = self.multi_workspace.upgrade()?;
        let mw = mw.read(cx);
        if let Some(active) = self.active_workspace(cx) {
            let active_key = active.read(cx).project_group_key(cx);
            if active_key == *key {
                return Some(active);
            }
        }
        mw.workspace_for_paths(key.path_list(), key.host(), cx)
    }

    /// Activates or opens a workspace for the group, preferring its last active one.
    pub(crate) fn activate_or_open_workspace_for_group(
        &mut self,
        key: &ProjectGroupKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self
            .multi_workspace
            .upgrade()
            .and_then(|mw| mw.read(cx).last_active_workspace_for_group(key, cx))
            .or_else(|| self.workspace_for_group(key, cx));
        if let Some(workspace) = workspace {
            if self.is_active_workspace(&workspace, cx) {
                return;
            }
            self.activate_workspace(&workspace, window, cx);
        } else {
            self.open_workspace_for_group(key, window, cx);
        }
        self.selection = None;
        self.active_entry = None;
    }

    fn cycle_project_impl(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let spaces = self.space_entries(cx);
        if spaces.is_empty() {
            return;
        }

        let current_pos = self
            .resolved_active_space_id(cx)
            .and_then(|active_space_id| {
                spaces
                    .iter()
                    .position(|space| space.workspace_id == active_space_id)
            });

        let next_pos = match current_pos {
            Some(pos) => {
                if forward {
                    (pos + 1) % spaces.len()
                } else {
                    (pos + spaces.len() - 1) % spaces.len()
                }
            }
            None => 0,
        };

        let Some(space) = spaces.get(next_pos) else {
            return;
        };
        let Some(&header_entry_ix) = self.contents.project_header_indices.get(next_pos) else {
            return;
        };
        let Some(ListEntry::ProjectHeader { key, .. }) = self.contents.entries.get(header_entry_ix)
        else {
            return;
        };
        let workspace_id = space.workspace_id;
        let key = key.clone();

        self.activate_space(workspace_id, window, cx);

        // Uncollapse the target group so that threads become visible.
        self.set_group_expanded(&key, true, cx);

        if let Some(workspace) = self.multi_workspace.upgrade().and_then(|mw| {
            mw.read(cx)
                .workspace_for_paths(key.path_list(), key.host(), cx)
        }) {
            let _ = self.multi_workspace.update(cx, |multi_workspace, cx| {
                multi_workspace.activate(workspace, None, window, cx);
                multi_workspace.retain_active_workspace(cx);
            });
        } else {
            self.open_workspace_for_group(&key, window, cx);
        }
    }

    fn on_next_project(&mut self, _: &NextProject, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_project_impl(true, window, cx);
    }

    fn on_previous_project(
        &mut self,
        _: &PreviousProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_project_impl(false, window, cx);
    }

    fn cycle_thread_impl(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let thread_indices: Vec<usize> = self
            .contents
            .entries
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| match entry {
                ListEntry::Thread(_) | ListEntry::Terminal(_) => Some(ix),
                _ => None,
            })
            .collect();

        if thread_indices.is_empty() {
            return;
        }

        let current_thread_pos = self.active_entry.as_ref().and_then(|active| {
            thread_indices.iter().position(|&ix| {
                self.contents
                    .entries
                    .get(ix)
                    .is_some_and(|entry| active.matches_entry(entry))
            })
        });

        let next_pos = match current_thread_pos {
            Some(pos) => {
                let count = thread_indices.len();
                if forward {
                    (pos + 1) % count
                } else {
                    (pos + count - 1) % count
                }
            }
            None => 0,
        };

        let Some(&entry_ix) = thread_indices.get(next_pos) else {
            return;
        };
        match self.contents.entries.get(entry_ix) {
            Some(ListEntry::Thread(thread)) => {
                let metadata = thread.metadata.clone();
                match &thread.workspace {
                    ThreadEntryWorkspace::Open(workspace) => {
                        let workspace = workspace.clone();
                        self.activate_thread(metadata, &workspace, true, window, cx);
                    }
                    ThreadEntryWorkspace::Closed {
                        folder_paths,
                        project_group_key,
                    } => {
                        let folder_paths = folder_paths.clone();
                        let project_group_key = project_group_key.clone();
                        self.open_workspace_and_activate_thread(
                            metadata,
                            folder_paths,
                            &project_group_key,
                            window,
                            cx,
                        );
                    }
                }
            }
            Some(ListEntry::Terminal(terminal)) => {
                let metadata = terminal.metadata.clone();
                let workspace = terminal.workspace.clone();
                self.activate_terminal_entry(metadata, workspace, true, window, cx);
            }
            Some(ListEntry::ProjectHeader { .. }) | None => {}
        }
    }

    fn on_next_thread(&mut self, _: &NextThread, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_thread_impl(true, window, cx);
    }

    fn on_previous_thread(
        &mut self,
        _: &PreviousThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_thread_impl(false, window, cx);
    }

    fn render_no_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_query = self.has_filter_query(cx);
        let message = if has_query {
            "No threads match your search."
        } else {
            "No threads yet"
        };

        v_flex()
            .id("sidebar-no-results")
            .p_4()
            .size_full()
            .items_center()
            .justify_center()
            .child(
                Label::new(message)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        ProjectEmptyState::new(
            "Threads Sidebar",
            self.focus_handle(cx),
            KeyBinding::for_action(&workspace::Open::default(), cx),
        )
        .on_open_project(|_, window, cx| {
            let side = match AgentSettings::get_global(cx).sidebar_side() {
                SidebarSide::Left => "left",
                SidebarSide::Right => "right",
            };
            telemetry::event!("Sidebar Add Project Clicked", side = side);
            window.dispatch_action(
                Open {
                    create_new_window: Some(false),
                }
                .boxed_clone(),
                cx,
            );
        })
        .on_clone_repo(|_, window, cx| {
            window.dispatch_action(git::Clone.boxed_clone(), cx);
        })
    }

    fn open_acp_registry(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(Box::new(AcpRegistry), cx);
    }

    fn open_mcp_extensions(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(
            Box::new(Extensions {
                category_filter: Some(ExtensionCategoryFilter::ContextServers),
                id: None,
            }),
            cx,
        );
    }

    fn open_extensions(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(Box::new(Extensions::default()), cx);
    }

    fn open_settings(&self, window: &mut Window, cx: &mut Context<Self>) {
        // Open the graphical Settings pane as a workspace tab (sidebar + pages).
        // Do not open settings.json — that is OpenSettingsFile.
        window.dispatch_action(Box::new(zed_actions::OpenSettings), cx);
    }

    fn dx_sounds_enabled(&self, cx: &App) -> bool {
        AudioSettings::get_global(cx).dx_sounds
    }

    fn toggle_dx_sounds(&self, cx: &mut Context<Self>) {
        let enabled = self.dx_sounds_enabled(cx);
        let target = !enabled;

        // Apply change immediately to the in-memory store (via direct set on cloned user content)
        // so that AudioSettings::get_global and sound playback gates observe the flip right away.
        // We also persist via the production update_settings_file API (which requires an Fs and
        // performs the formatted on-disk write + eventual re-apply).
        SettingsStore::update_global(cx, |store, cx| {
            let mut user = store.raw_user_settings().cloned().unwrap_or_default();
            user.content.audio.get_or_insert_default().dx_sounds = Some(target);
            let new_text = serde_json::to_string(&user).unwrap();
            let _ = store.set_user_settings(&new_text, cx);
        });

        let workspace_for_fs = self.active_workspace(cx).or_else(|| {
            self.multi_workspace
                .upgrade()
                .and_then(|mw| mw.read(cx).workspaces().next().cloned())
        });
        if let Some(workspace) = workspace_for_fs {
            let fs = workspace.read(cx).project().read(cx).fs().clone();
            update_settings_file(fs, cx, move |content, _| {
                content.audio.get_or_insert_default().dx_sounds = Some(target);
            });
        }

        cx.notify();
    }

    fn render_dx_sounds_toggle_button(
        &self,
        id: &'static str,
        icon_size: IconSize,
        cx: &mut Context<Self>,
    ) -> IconButton {
        let sounds_enabled = self.dx_sounds_enabled(cx);
        let icon = if sounds_enabled {
            IconName::AudioOn
        } else {
            IconName::AudioOff
        };
        let tooltip = if sounds_enabled {
            "Mute Editor Sounds"
        } else {
            "Unmute Editor Sounds"
        };

        IconButton::new(id, icon)
            .shape(IconButtonShape::Square)
            .style(ButtonStyle::Subtle)
            .icon_size(icon_size)
            .toggle_state(!sounds_enabled)
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(|this, _, _window, cx| {
                // The mute/volume toggle must not disturb anything else on
                // screen: in particular it must not bubble to an ancestor that
                // dismisses the open web preview. Stop propagation here so the
                // click is fully consumed by the toggle itself.
                // (`stop_propagation` is on `App`, reached through `cx`.)
                cx.stop_propagation();
                this.toggle_dx_sounds(cx);
            }))
    }

    /// 16-cell grid of DX web tool icons + 3 other sidebar actions shown at the bottom of the
    /// sidebar. Cells 1-11 always show the 11 DX web tools (Whiteboard, Graphics,
    /// Spreadsheets, Video, CMS, Graph, Media, Train, Metasearch, Route, 3D, Shader)
    /// regardless of which workspace screen is active or whether the sidebar is expanded or
    /// collapsed. Cells 12-14 hold three other icons: DX Web (top-level dx_web entry), the editor
    /// sounds toggle, and a settings button.
    fn render_sidebar_dx_web_tool_grid(
        &self,
        chrome_width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_light = cx.theme().appearance.is_light();
        let chrome_width_f32: f32 = chrome_width.into();
        let is_collapsed = chrome_width_f32 <= 0.0;

        // 13 DX web tool icons shown in cells 1-13 (always, in both expanded and collapsed sidebar).
        let web_tool_cells: Vec<(&'static str, &'static str)> = vec![
            ("whiteboard", "Whiteboard"),
            ("graphics", "Graphics"),
            ("spreadsheets", "Spreadsheets"),
            ("video", "Video"),
            ("cms", "CMS"),
            ("graph", "Graph"),
            ("media", "Media"),
            ("train", "Train"),
            ("metasearch", "Metasearch"),
            ("route", "Route"),
            ("3d", "3D"),
            ("shader", "Shader"),
        ];

        let columns: usize = if is_collapsed { 1 } else { 6 };
        let cell_size: Pixels = px(28.0);
        let grid_gap: f32 = 4.0;
        let padding: f32 = 6.0;
        let available_width =
            (chrome_width_f32 - padding * 2.0 - grid_gap * (columns as f32 - 1.0)).max(0.0);
        let computed_cell_width: Pixels = if columns > 0 {
            Pixels::from(available_width / columns as f32)
        } else {
            cell_size
        };
        let final_cell_width: Pixels = computed_cell_width.max(cell_size);

        let cell_bg = cx.theme().colors().elevated_surface_background;
        let cell_border = cx.theme().colors().border_variant;
        let hover_bg = cx.theme().colors().element_hover;

        let web_tool_index = std::cell::Cell::new(0usize);
        let mut cells: Vec<AnyElement> = Vec::with_capacity(12);

        for (id, label) in web_tool_cells.iter() {
            let path = if is_light {
                format!("icons/dx_web_tools/{id}-light-transparent.svg")
            } else {
                format!("icons/dx_web_tools/{id}-dark-transparent.svg")
            };
            let id_string = id.to_string();
            let label_string = label.to_string();
            let cell_id = format!("sidebar-grid-dx-web-tool-{id}");

            let on_click_listener = std::rc::Rc::new(cx.listener({
                let id = id_string.clone();
                move |this, _, window, cx| {
                    let url = web_preview::server::local_preview_url(&id).unwrap_or_else(|| {
                        let port = cx
                            .try_global::<agent_ui::agent_thread_www_preview::WebPreviewServerPort>(
                            )
                            .map(|p| p.0)
                            .unwrap_or(0);
                        format!("http://127.0.0.1:{}/{}", port, id)
                    });
                    this.open_browser_grid_url(&url, window, cx);
                }
            }));

            cells.push(
                right_click_menu::<ContextMenu>(cell_id.clone())
                    .trigger({
                        let path = path.clone();
                        let label_string = label_string.clone();
                        let cell_id = cell_id.clone();
                        move |_is_menu_active, _window, _cx| {
                            div()
                                .id(cell_id.clone())
                                .w(final_cell_width)
                                .h(cell_size)
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_sm()
                                .bg(cell_bg)
                                .border_1()
                                .border_color(cell_border)
                                .cursor_pointer()
                                .hover(|style| style.bg(hover_bg))
                                .tooltip(Tooltip::text(label_string.clone()))
                                .on_click({
                                    let on_click_listener = on_click_listener.clone();
                                    move |event, window, cx| {
                                        on_click_listener(event, window, cx)
                                    }
                                })
                                .child(Icon::from_path(path).size(IconSize::Small).color(Color::Muted))
                                .into_any_element()
                        }
                    })
                    .menu(move |window, cx| {
                        ContextMenu::build(window, cx, |menu, _window, _cx| {
                            menu.header("Web Tool Options")
                                .item(ContextMenuEntry::new("Change URL").icon(IconName::Link).handler(|window, cx| {
                                    let _ = window.prompt(gpui::PromptLevel::Info, "Change URL", Some("Custom URL configuration is not available for built-in web tools."), &["OK"], cx);
                                }))
                                .item(ContextMenuEntry::new("Open in External Browser").icon(IconName::ArrowUpRight).handler(|window, cx| {
                                    let _ = window.prompt(gpui::PromptLevel::Info, "Open in External Browser", Some("Built-in web tools open in the web preview."), &["OK"], cx);
                                }))
                                .item(ContextMenuEntry::new("Delete").icon(IconName::Trash).handler(|window, cx| {
                                    let _ = window.prompt(gpui::PromptLevel::Warning, "Delete Tool", Some("Built-in web tools cannot be deleted."), &["OK"], cx);
                                }))
                                .item(ContextMenuEntry::new("Options").icon(IconName::Settings).handler(|window, cx| {
                                    let _ = window.prompt(gpui::PromptLevel::Info, "Options", Some("Additional options will be available in a future update."), &["OK"], cx);
                                }))
})
                    })
                    .into_any_element(),
            );
            web_tool_index.set(web_tool_index.get() + 1);
        }

        // Cell 10: DX Web (top-level dx_web entry, the same one rendered in title_bar/thread_view).
        let dx_web_path = if is_light {
            "icons/dx_web_tools/www-light-transparent.svg"
        } else {
            "icons/dx_web_tools/www-dark-transparent.svg"
        };

        let dx_web_click_listener = std::rc::Rc::new(cx.listener(|this, _, window, cx| {
            let url = web_preview::server::local_preview_url("dx-web").unwrap_or_else(|| {
                let port = cx
                    .try_global::<agent_ui::agent_thread_www_preview::WebPreviewServerPort>()
                    .map(|p| p.0)
                    .unwrap_or(0);
                format!("http://127.0.0.1:{}/dx-web/", port)
            });
            this.open_browser_grid_url(&url, window, cx);
        }));

        cells.push(
            right_click_menu::<ContextMenu>("sidebar-grid-dx-web-tool-dx-web")
                .trigger({
                    let dx_web_click_listener = dx_web_click_listener.clone();
                    move |_is_menu_active, _window, _cx| {
                    div()
                        .id("sidebar-grid-dx-web-tool-dx-web")
                        .w(final_cell_width)
                        .h(cell_size)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(cell_bg)
                        .border_1()
                        .border_color(cell_border)
                        .cursor_pointer()
                        .hover(|style| style.bg(hover_bg))
                        .tooltip(Tooltip::text("DX Web"))
                        .on_click({
                            let dx_web_click_listener = dx_web_click_listener.clone();
                            move |event, window, cx| dx_web_click_listener(event, window, cx)
                        })
                        .child(Icon::from_path(dx_web_path).size(IconSize::Small).color(Color::Muted))
                        .into_any_element()
                    }
                })
                .menu(move |window, cx| {
                    ContextMenu::build(window, cx, |menu, _window, _cx| {
                        menu.header("Web Tool Options")
                            .item(ContextMenuEntry::new("Change URL").icon(IconName::Link).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Change URL", Some("Custom URL configuration is not available for built-in web tools."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Open in External Browser").icon(IconName::ArrowUpRight).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Open in External Browser", Some("Built-in web tools open in the web preview."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Delete").icon(IconName::Trash).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Warning, "Delete Tool", Some("Built-in web tools cannot be deleted."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Options").icon(IconName::Settings).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Options", Some("Additional options will be available in a future update."), &["OK"], cx);
                            }))
})
                })
                .into_any_element(),
        );

        // Cell 11: Editor sounds toggle (mirrors the existing sidebar bottom sounds button).
        let sounds_enabled = self.dx_sounds_enabled(cx);
        let weak_sidebar = cx.weak_entity();
        cells.push(
            right_click_menu::<ContextMenu>("sidebar-grid-dx-web-tool-sounds")
                .trigger(move |_is_menu_active, _window, _cx| {
                    let weak_self = weak_sidebar.clone();
                    let icon = if sounds_enabled {
                        IconName::AudioOn
                    } else {
                        IconName::AudioOff
                    };
                    let tooltip = if sounds_enabled {
                        "Mute Editor Sounds"
                    } else {
                        "Unmute Editor Sounds"
                    };

                    div()
                        .id("sidebar-grid-dx-web-tool-sounds")
                        .w(final_cell_width)
                        .h(cell_size)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(cell_bg)
                        .border_1()
                        .border_color(cell_border)
                        .cursor_pointer()
                        .hover(|style| style.bg(hover_bg))
                        .child(
                            IconButton::new("sidebar-grid-dx-web-tool-sounds-button", icon)
                                .shape(IconButtonShape::Square)
                                .style(ButtonStyle::Subtle)
                                .icon_size(IconSize::Small)
                                .toggle_state(!sounds_enabled)
                                .tooltip(Tooltip::text(tooltip))
                                .on_click(move |_, _window, cx| {
                                    if let Some(this) = weak_self.upgrade() {
                                        this.update(cx, |this, cx| {
                                            this.toggle_dx_sounds(cx);
                                        });
                                    }
                                })
                        )
                        .into_any_element()
                })
                .menu(move |window, cx| {
                    ContextMenu::build(window, cx, |menu, _window, _cx| {
                        menu.header("Web Tool Options")
                            .item(ContextMenuEntry::new("Change URL").icon(IconName::Link).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Change URL", Some("Custom URL configuration is not available for built-in web tools."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Open in External Browser").icon(IconName::ArrowUpRight).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Open in External Browser", Some("Built-in web tools open in the web preview."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Delete").icon(IconName::Trash).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Warning, "Delete Tool", Some("Built-in web tools cannot be deleted."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Options").icon(IconName::Settings).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Options", Some("Additional options will be available in a future update."), &["OK"], cx);
                            }))
})
                })
                .into_any_element(),
        );

        // Cell 12: Settings (mirrors the existing sidebar bottom settings button).
        let weak_sidebar_settings = cx.weak_entity();
        cells.push(
            right_click_menu::<ContextMenu>("sidebar-grid-dx-web-tool-settings")
                .trigger(move |_is_menu_active, _window, _cx| {
                    let weak_self = weak_sidebar_settings.clone();
                    div()
                        .id("sidebar-grid-dx-web-tool-settings")
                        .w(final_cell_width)
                        .h(cell_size)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(cell_bg)
                        .border_1()
                        .border_color(cell_border)
                        .cursor_pointer()
                        .hover(|style| style.bg(hover_bg))
                        .child(
                            IconButton::new(
                                "sidebar-grid-dx-web-tool-settings-button",
                                dx_icon(DxUiIcon::Settings),
                            )
                            .icon_size(IconSize::Small)
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Settings"))
                            .on_click(move |_, window, cx| {
                                if let Some(this) = weak_self.upgrade() {
                                    this.update(cx, |this, cx| {
                                        this.open_settings(window, cx);
                                    });
                                }
                            }),
                        )
                        .into_any_element()
                })
                .menu(move |window, cx| {
                    ContextMenu::build(window, cx, |menu, _window, _cx| {
                        menu.header("Web Tool Options")
                            .item(ContextMenuEntry::new("Change URL").icon(IconName::Link).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Change URL", Some("Custom URL configuration is not available for built-in web tools."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Open in External Browser").icon(IconName::ArrowUpRight).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Open in External Browser", Some("Built-in web tools open in the web preview."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Delete").icon(IconName::Trash).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Warning, "Delete Tool", Some("Built-in web tools cannot be deleted."), &["OK"], cx);
                            }))
                            .item(ContextMenuEntry::new("Options").icon(IconName::Settings).handler(|window, cx| {
                                let _ = window.prompt(gpui::PromptLevel::Info, "Options", Some("Additional options will be available in a future update."), &["OK"], cx);
                            }))
})
                })
                .into_any_element(),
        );

        let column_count = columns.max(1);
        let mut rendered_rows: Vec<AnyElement> = Vec::new();
        let mut current_row: Vec<AnyElement> = Vec::new();
        let mut row_ix = 0;

        for cell in cells {
            current_row.push(cell);
            if current_row.len() == column_count {
                rendered_rows.push(
                    h_flex()
                        .id(format!("sidebar-dx-web-tool-grid-row-{row_ix}"))
                        .w_full()
                        .gap(px(grid_gap))
                        .children(std::mem::take(&mut current_row))
                        .into_any_element(),
                );
                row_ix += 1;
            }
        }
        if !current_row.is_empty() {
            rendered_rows.push(
                h_flex()
                    .id(format!("sidebar-dx-web-tool-grid-row-{row_ix}"))
                    .w_full()
                    .gap(px(grid_gap))
                    .children(std::mem::take(&mut current_row))
                    .into_any_element(),
            );
        }
        let grid = v_flex()
            .id("sidebar-dx-web-tool-grid")
            .w_full()
            .p(px(padding))
            .gap_1()
            .children(rendered_rows);

        if is_collapsed {
            div()
                .id("sidebar-dx-web-tool-grid-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(grid)
                .into_any_element()
        } else {
            grid.into_any_element()
        }
    }

    fn render_sidebar_panel_buttons(
        &self,
        cx: &mut Context<Self>,
        id_prefix: &'static str,
        icon_size: IconSize,
    ) -> Vec<AnyElement> {
        let button = |cx: &mut Context<Self>,
                      id: &'static str,
                      icon,
                      tooltip: &'static str,
                      on_click: fn(
            &mut Self,
            &gpui::ClickEvent,
            &mut Window,
            &mut Context<Self>,
        )| {
            IconButton::new(id, icon)
                .shape(IconButtonShape::Square)
                .style(ButtonStyle::Subtle)
                .icon_size(icon_size)
                .tooltip(Tooltip::text(tooltip))
                .on_click(cx.listener(on_click))
                .into_any_element()
        };

        let acp_id: &'static str = Box::leak(format!("{id_prefix}-acp-registry").into_boxed_str());
        let mcp_id: &'static str = Box::leak(format!("{id_prefix}-mcp").into_boxed_str());
        let ext_id: &'static str = Box::leak(format!("{id_prefix}-extensions").into_boxed_str());
        let _forge_id: &'static str = Box::leak(format!("{id_prefix}-forge").into_boxed_str());
        vec![
            // TODO(dx-sidebar): Commented out Forge button per request (hidden in both
            // expanded toolbar and collapsed activity bar).
            // button(
            //     cx,
            //     forge_id,
            //     dx_icon(DxUiIcon::Forge),
            //     "Forge",
            //     |_, _, window, cx| window.dispatch_action(Box::new(zed_actions::dx_forge::TogglePanel), cx),
            // ),
            button(
                cx,
                acp_id,
                dx_icon(DxUiIcon::Acp),
                "ACP Registry",
                |this, _, window, cx| this.open_acp_registry(window, cx),
            ),
            button(
                cx,
                mcp_id,
                dx_icon(DxUiIcon::Mcp),
                "MCP Servers",
                |this, _, window, cx| this.open_mcp_extensions(window, cx),
            ),
            button(
                cx,
                ext_id,
                dx_icon(DxUiIcon::Extensions),
                "Extensions",
                |this, _, window, cx| this.open_extensions(window, cx),
            ),
        ]
    }

    fn render_gen_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_archive = matches!(self.view, SidebarView::Archive(..));
        let show_import_button = is_archive && !self.should_render_acp_import_onboarding(cx);
        let panel_buttons =
            self.render_sidebar_panel_buttons(cx, "sidebar-toolbar", IconSize::Medium);
        let button = |id,
                      icon,
                      tooltip,
                      on_click: fn(
            &mut Self,
            &gpui::ClickEvent,
            &mut Window,
            &mut Context<Self>,
        )| {
            IconButton::new(id, icon)
                .shape(IconButtonShape::Square)
                .style(ButtonStyle::Subtle)
                .icon_size(IconSize::Medium)
                .tooltip(Tooltip::text(tooltip))
                .on_click(cx.listener(on_click))
        };

        h_flex()
            .w_full()
            .justify_between()
            .px_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(button(
                        "sidebar-toolbar-new-chat",
                        IconName::Plus,
                        "New Chat",
                        |this, _, window, cx| {
                            if let Some(workspace) = this.active_workspace(cx) {
                                this.create_new_thread(&workspace, window, cx);
                            }
                        },
                    ))
                    .children(panel_buttons), // TODO(dx-sidebar): Commented out Search button
                                              // .child(button(
                                              //     "sidebar-toolbar-search",
                                              //     dx_icon(DxUiIcon::Search),
                                              //     "Search",
                                              //     |this, _, window, cx| {
                                              //         this.activity_bar_expanded = true;
                                              //         this.show_thread_list(window, cx);
                                              //         this.focus_sidebar_filter(&FocusSidebarFilter, window, cx);
                                              //     },
                                              // ))
                                              // TODO(dx-sidebar): Commented out Mobile Preview button
                                              // .child(button(
                                              //     "sidebar-toolbar-mobile",
                                              //     dx_icon(DxUiIcon::Browser),
                                              //     "Mobile Preview",
                                              //     |this, _, window, cx| {
                                              //         this.activate_workspace_screen(
                                              //             WorkspaceScreenKind::Browser,
                                              //             window,
                                              //             cx,
                                              //         );
                                              //     },
                                              // ))
                                              // TODO(dx-sidebar): Commented out CLI button
                                              // .child(button(
                                              //     "sidebar-toolbar-cli",
                                              //     dx_icon(DxUiIcon::Commands),
                                              //     "CLI",
                                              //     |this, _, window, cx| {
                                              //         this.activate_workspace_screen(
                                              //             WorkspaceScreenKind::Terminal,
                                              //             window,
                                              //             cx,
                                              //         );
                                              //     },
                                              // ))
                                              // TODO(dx-sidebar): Commented out Plugins button per request.
                                              // .child(button(
                                              //     "sidebar-toolbar-plugins",
                                              //     dx_icon(DxUiIcon::Plugins),
                                              //     "Plugins",
                                              //     |this, _, window, cx| {
                                              //         this.activate_workspace_screen(WorkspaceScreenKind::Tools, window, cx);
                                              //     },
                                              // ))
                                              // TODO(dx-sidebar): Commented out Connections button per request.
                                              // .child(button(
                                              //     "sidebar-toolbar-connections",
                                              //     dx_icon(DxUiIcon::Connections),
                                              //     "Connections",
                                              //     |this, _, window, cx| {
                                              //         this.activate_workspace_screen(
                                              //             WorkspaceScreenKind::Connections,
                                              //             window,
                                              //             cx,
                                              //         );
                                              //     },
                                              // ))
                                              // TODO(dx-sidebar): Commented out Automations button
                                              // .child(button(
                                              //     "sidebar-toolbar-automations",
                                              //     dx_icon(DxUiIcon::Automations),
                                              //     "Automations",
                                              //     |this, _, window, cx| {
                                              //         this.activate_workspace_screen(
                                              //             WorkspaceScreenKind::Automations,
                                              //             window,
                                              //             cx,
                                              //         );
                                              //     },
                                              // )),
            )
            .child(
                h_flex()
                    .gap_1()
                    .when(show_import_button, |this| {
                        this.child(
                            IconButton::new("sidebar-toolbar-thread-import", IconName::Download)
                                .shape(IconButtonShape::Square)
                                .style(ButtonStyle::Subtle)
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text("Import ACP Threads"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.show_archive(window, cx);
                                    this.show_thread_import_modal("sidebar_toolbar", window, cx);
                                })),
                        )
                    })
                    .child(
                        IconButton::new("sidebar-toolbar-archive", IconName::Archive)
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .icon_size(IconSize::Small)
                            .toggle_state(is_archive)
                            .tooltip(move |window, cx| {
                                Tooltip::text("Toggle Archived Threads")(window, cx)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_archive(&ToggleThreadHistory, window, cx);
                            })),
                    ),
            )
    }

    fn render_coding_activity_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let button = |cx: &mut Context<Self>,
                      id: &'static str,
                      icon,
                      tooltip: &'static str,
                      on_click: fn(
            &mut Self,
            &gpui::ClickEvent,
            &mut Window,
            &mut Context<Self>,
        )| {
            let tooltip_str = tooltip.to_string();
            let on_click = cx.listener(on_click);
            right_click_menu::<ContextMenu>(format!("context-{id}"))
                .trigger(move |_, _, _| {
                    IconButton::new(id, icon)
                        .shape(IconButtonShape::Square)
                        .style(ButtonStyle::Subtle)
                        .icon_size(IconSize::Medium)
                        .tooltip(Tooltip::text(tooltip))
                        .on_click(on_click)
                        .into_any_element()
                })
                .menu({
                    let tooltip_str = tooltip_str;
                    move |_window, _cx| {
                        let tooltip_str = tooltip_str.clone();
                        ContextMenu::build(_window, _cx, move |menu, _window, cx| {
                            menu.header(format!("{} Options", tooltip_str))
                                .item(ContextMenuEntry::new("Rename").icon(IconName::Pencil).handler(|window, cx| {
                                    window.defer(cx, move |window, cx| {
                                        let _ = window.prompt(gpui::PromptLevel::Info, "Rename Cell", Some("Renaming built-in tools will be available in a future update."), &["OK"], cx);
                                    });
                                }))
                                .item(ContextMenuEntry::new("Edit").icon(IconName::Settings).handler(|window, cx| {
                                    window.defer(cx, move |window, cx| {
                                        let _ = window.prompt(gpui::PromptLevel::Info, "Edit Cell", Some("Cell settings will be available in a future update."), &["OK"], cx);
                                    });
                                }))
                                .item(ContextMenuEntry::new("Delete").icon(IconName::Trash).handler(|window, cx| {
                                    window.defer(cx, move |window, cx| {
                                        let _ = window.prompt(gpui::PromptLevel::Warning, "Delete Tool", Some("Built-in tools cannot be deleted."), &["OK"], cx);
                                    });
                                }))
                                .item(ContextMenuEntry::new("Options").icon(IconName::Settings).handler(|window, cx| {
                                    window.defer(cx, move |window, cx| {
                                        let _ = window.prompt(gpui::PromptLevel::Info, "Options", Some("Additional options will be available in a future update."), &["OK"], cx);
                                    });
                                }))
                        })
                    }
                })
        };

        let panel_buttons =
            self.render_sidebar_panel_buttons(cx, "sidebar-activity", IconSize::Medium);

        let primary_actions =
            vec![
                button(
                    cx,
                    "sidebar-activity-new-chat",
                    IconName::Plus,
                    "New Chat",
                    |this, _, window, cx| {
                        if let Some(workspace) = this.active_workspace(cx) {
                            this.create_new_thread(&workspace, window, cx);
                        }
                    },
                )
                .into_any_element(),
                button(
                    cx,
                    "sidebar-activity-search",
                    dx_icon(DxUiIcon::Search),
                    "Search",
                    |this, _, window, cx| {
                        this.activity_bar_expanded = true;
                        this.show_thread_list(window, cx);
                        this.focus_sidebar_filter(&FocusSidebarFilter, window, cx);
                    },
                )
                .into_any_element(),
            ]
            .into_iter()
            .chain(panel_buttons)
            // .chain(std::iter::once(self.render_sidebar_dx_web_tool_grid(px(0.0), cx).into_any_element()))
            .chain([
            // TODO(dx-sidebar): Restored Mobile Preview button
            // button(
            //     cx,
            //     "sidebar-activity-mobile",
            //     dx_icon(DxUiIcon::Browser),
            //     "Mobile Preview",
            //     |this, _, window, cx| {
            //         this.activate_workspace_screen(WorkspaceScreenKind::Browser, window, cx);
            //     },
            // )
            // .into_any_element(),

            // TODO(dx-sidebar): Restored CLI button
            // button(
            //     cx,
            //     "sidebar-activity-cli",
            //     dx_icon(DxUiIcon::Commands),
            //     "CLI",
            //     |this, _, window, cx| {
            //         this.activate_workspace_screen(WorkspaceScreenKind::Terminal, window, cx);
            //     },
            // )
            // .into_any_element(),

            // TODO(dx-sidebar): Commented out Plugins button per request (collapsed bar).
            // button(
            //     cx,
            //     "sidebar-activity-plugins",
            //     dx_icon(DxUiIcon::Plugins),
            //     "Plugins",
            //     |this, _, window, cx| {
            //         this.activate_workspace_screen(WorkspaceScreenKind::Tools, window, cx);
            //     },
            // )
            // .into_any_element(),
            // TODO(dx-sidebar): Commented out Connections button per request (collapsed bar).
            // button(
            //     cx,
            //     "sidebar-activity-connections",
            //     dx_icon(DxUiIcon::Connections),
            //     "Connections",
            //     |this, _, window, cx| {
            //         this.activate_workspace_screen(WorkspaceScreenKind::Connections, window, cx);
            //     },
            // )
            // .into_any_element(),
            // TODO(dx-sidebar): Restored Automations button

            // button(
            //     cx,
            //     "sidebar-activity-automations",
            //     dx_icon(DxUiIcon::Automations),
            //     "Automations",
            //     |this, _, window, cx| {
            //         this.activate_workspace_screen(WorkspaceScreenKind::Automations, window, cx);
            //     },
            // )
            // .into_any_element(),
        ])
            .chain(self.render_collapsed_thread_shortcuts(
                Self::collapsed_thread_shortcut_limit(window),
                cx,
            ))
            .collect();

        let secondary_actions = vec![
            self.render_space_carousel(SpaceCarouselOrientation::Vertical, cx)
                .into_any_element(),
            self.render_dx_sounds_toggle_button("sidebar-activity-sounds", IconSize::Medium, cx)
                .into_any_element(),
            button(
                cx,
                "sidebar-activity-settings",
                dx_icon(DxUiIcon::Settings),
                "Settings",
                |this, _, window, cx| this.open_settings(window, cx),
            )
            .into_any_element(),
            self.render_recent_projects_button(cx).into_any_element(),
            self.render_sidebar_toggle_button(cx).into_any_element(),
        ];

        coding_activity_bar::render_coding_activity_bar(primary_actions, secondary_actions)
    }

    fn collapsed_thread_shortcut_limit(window: &Window) -> usize {
        let viewport_height = f32::from(window.viewport_size().height);
        let reserved_top_actions = 8.0 * 36.0;
        let reserved_secondary_actions = 6.0 * 36.0;
        let reserved_padding = 40.0;
        let available =
            viewport_height - reserved_top_actions - reserved_secondary_actions - reserved_padding;

        ((available / 36.0).floor().max(0.0) as usize).min(MAX_COLLAPSED_THREAD_SHORTCUTS)
    }

    fn thread_display_icon(&self, thread: &ThreadEntry, used_icons: &[IconName]) -> IconName {
        if let Some(icon) = self
            .thread_icon_overrides
            .get(&thread.metadata.thread_id)
            .copied()
        {
            return icon;
        }

        let palette = [
            IconName::Sparkle,
            IconName::Chat,
            IconName::Thread,
            IconName::Hash,
            IconName::Code,
            IconName::Book,
            IconName::Flame,
            IconName::BoltOutlined,
            IconName::Star,
            IconName::Command,
            IconName::Box,
            IconName::Circle,
            IconName::AtSign,
            IconName::Paperclip,
            IconName::GitBranch,
            IconName::BookCopy,
            IconName::Keyboard,
            IconName::Reader,
            IconName::Quote,
        ];
        let hash = thread
            .metadata
            .thread_id
            .to_key_string()
            .bytes()
            .fold(0usize, |hash, byte| {
                hash.wrapping_mul(31).wrapping_add(byte as usize)
            });

        for offset in 0..palette.len() {
            let icon = palette[(hash + offset) % palette.len()];
            if !used_icons.contains(&icon) {
                return icon;
            }
        }

        palette[hash % palette.len()]
    }

    fn thread_display_icons_before(&self, ix: usize) -> Vec<IconName> {
        let mut used_icons = Vec::new();
        for entry in self.contents.entries.iter().take(ix) {
            let ListEntry::Thread(thread) = entry else {
                continue;
            };
            let icon = self.thread_display_icon(thread, &used_icons);
            used_icons.push(icon);
        }
        used_icons
    }

    fn render_collapsed_thread_shortcuts(
        &mut self,
        shortcut_limit: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if shortcut_limit == 0 {
            return Vec::new();
        }

        let mut shortcuts = Vec::new();
        let mut used_icons = Vec::new();

        for (entry_ix, entry) in self.contents.entries.iter().enumerate() {
            let ListEntry::Thread(thread) = entry else {
                continue;
            };
            let thread_id = thread.metadata.thread_id;
            let title = thread.metadata.display_title();
            let timestamp =
                format_history_entry_timestamp(Self::thread_display_time(&thread.metadata));
            let tooltip = if timestamp.is_empty() {
                title.to_string()
            } else {
                format!("{title}\n{timestamp}")
            };
            let is_active = self
                .active_entry
                .as_ref()
                .is_some_and(|entry| entry.is_active_thread(&thread_id));
            // Brand icon first (matches chat + thread list); palette only for
            // native/unknown agents.
            let icon =
                if thread.icon != IconName::Sparkle || thread.icon_from_external_svg.is_some() {
                    thread.icon
                } else {
                    let icon = self.thread_display_icon(thread, &used_icons);
                    used_icons.push(icon);
                    icon
                };

            let dragged_thread = DraggedSidebarThread {
                thread_id,
                icon,
                label: title.clone(),
                subtitle: (!timestamp.is_empty()).then_some(timestamp.clone().into()),
            };

            shortcuts.push((
                entry_ix,
                thread_id,
                icon,
                title,
                tooltip,
                is_active,
                dragged_thread,
                thread.metadata.session_id.clone(),
            ));
        }

        if shortcuts.is_empty() {
            return Vec::new();
        }

        let overflow_count = shortcuts.len().saturating_sub(shortcut_limit);
        shortcuts.truncate(shortcut_limit);

        let mut elements = Vec::with_capacity(shortcuts.len() + 2);
        elements.push(
            div()
                .id("sidebar-activity-thread-shortcuts-separator")
                .w(px(24.))
                .h(px(1.))
                .my_1()
                .bg(cx.theme().colors().border_variant)
                .into_any_element(),
        );

        let can_reorder_shortcuts = !self.has_filter_query(cx);
        let drop_target_background = cx.theme().colors().element_hover;
        let drop_target_border = cx.theme().colors().text_accent;
        for (entry_ix, thread_id, icon, title, tooltip, is_active, dragged_thread, session_id) in
            shortcuts
        {
            let thread_key = thread_id.to_key_string();
            let shortcut_button = IconButton::new(
                format!("sidebar-activity-thread-shortcut-{thread_key}"),
                icon,
            )
            .shape(IconButtonShape::Square)
            .style(ButtonStyle::Subtle)
            .icon_size(IconSize::Medium)
            .toggle_state(is_active)
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_thread_grid_shortcut(thread_id, window, cx);
            }));

            let drag_context = dragged_thread.clone();
            let shortcut = div()
                .id(("sidebar-activity-thread-drag-source", entry_ix))
                .when(can_reorder_shortcuts, |this| {
                    let target_thread_id = thread_id;
                    this.drag_over::<DraggedSidebarThread>(move |row, dragged, _, _cx| {
                        if dragged.thread_id == target_thread_id {
                            row
                        } else {
                            row.bg(drop_target_background)
                                .border_l_2()
                                .border_color(drop_target_border)
                        }
                    })
                    .on_drop(cx.listener(
                        move |this, dragged: &DraggedSidebarThread, _window, cx| {
                            this.reorder_thread_around(dragged.thread_id, target_thread_id, cx);
                        },
                    ))
                })
                .on_drag(drag_context, |dragged, _, _, cx| {
                    Audio::play_dx_sound(DxSoundEvent::DragWatchTick, cx);
                    cx.new(|_| dragged.clone())
                })
                .child(shortcut_button)
                .into_any_element();

            elements.push(
                right_click_menu::<ContextMenu>(format!(
                    "sidebar-activity-thread-menu-{thread_key}"
                ))
                .trigger(move |_, _, _| shortcut)
                .menu({
                    let sidebar = cx.weak_entity();
                    let title = title.clone();
                    let dragged_thread = dragged_thread.clone();
                    move |window, cx| {
                        Self::render_thread_context_menu(
                            sidebar.clone(),
                            entry_ix,
                            thread_id,
                            session_id.clone(),
                            title.clone(),
                            dragged_thread.clone(),
                            window,
                            cx,
                        )
                    }
                })
                .into_any_element(),
            );
        }

        if overflow_count > 0 {
            elements.push(
                IconButton::new("sidebar-activity-more-threads", IconName::Ellipsis)
                    .shape(IconButtonShape::Square)
                    .style(ButtonStyle::Subtle)
                    .icon_size(IconSize::Medium)
                    .tooltip(Tooltip::text(format!("{overflow_count} more chats")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.activity_bar_expanded = true;
                        this.show_thread_list(window, cx);
                    }))
                    .into_any_element(),
            );
        }

        elements
    }

    fn add_folder_to_active_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace) = self.active_workspace(cx) {
            workspace.update(cx, |workspace, cx| {
                workspace.add_folder_to_project(&AddFolderToProject, window, cx);
            });
        }
    }

    fn manage_space(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_space(workspace_id, window, cx);

        if let Some(multi_workspace) = self.multi_workspace.upgrade()
            && let Some(workspace) = multi_workspace
                .read(cx)
                .workspace_for_database_id(workspace_id, cx)
        {
            workspace.update(cx, |workspace, cx| {
                workspace.add_folder_to_project(&AddFolderToProject, window, cx);
            });
        }
    }

    fn delete_space(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };

        let neighbor_workspace_id = self
            .space_entries(cx)
            .iter()
            .position(|space| space.workspace_id == workspace_id)
            .and_then(|index| {
                self.space_entries
                    .get(index + 1)
                    .or_else(|| {
                        index
                            .checked_sub(1)
                            .and_then(|prev| self.space_entries.get(prev))
                    })
                    .map(|space| space.workspace_id)
            });

        self.space_labels.remove(&workspace_id);
        self.space_order
            .retain(|space_id| *space_id != workspace_id);

        multi_workspace.update(cx, |multi_workspace, cx| {
            let Some(workspace) = multi_workspace.workspace_for_database_id(workspace_id, cx)
            else {
                return;
            };

            // Upstream replaced the replacement-selecting closure with a
            // `RemovalIntent`. This fork wanted to land on a neighbouring space
            // (or a fresh empty local workspace when there is none), which is
            // what `KeepProject` expresses: the project bookkeeping survives and
            // a different workspace is shown.
            multi_workspace
                .remove(
                    [workspace],
                    workspace::RemovalIntent::KeepProject,
                    window,
                    cx,
                )
                .detach_and_log_err(cx);
        });
    }

    fn render_gen_search_row(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_query = self.has_filter_query(cx);

        h_flex()
            .w_full()
            .gap_1()
            .px_2()
            .py_1p5()
            .rounded_md()
            .bg(cx.theme().colors().elevated_surface_background)
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(self.render_filter_input(cx))
            .child(
                h_flex()
                    .gap_1()
                    .when(
                        self.selection.is_some()
                            && !self.filter_editor.focus_handle(cx).is_focused(window),
                        |this| this.child(KeyBinding::for_action(&FocusSidebarFilter, cx)),
                    )
                    .when(has_query, |this| {
                        this.child(
                            IconButton::new("clear_filter", IconName::Close)
                                .icon_size(IconSize::Small)
                                .shape(IconButtonShape::Square)
                                .style(ButtonStyle::Transparent)
                                .tooltip(Tooltip::text("Clear Search"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reset_filter_editor_text(window, cx);
                                    this.update_entries(cx);
                                })),
                        )
                    }),
            )
    }

    fn active_screen_kind(&self, cx: &App) -> WorkspaceScreenKind {
        self.active_workspace(cx)
            .and_then(|workspace| workspace.read(cx).active_item(cx))
            .map(|item| item.screen_kind(cx))
            .unwrap_or(WorkspaceScreenKind::Editor)
    }

    fn project_root_path(&self, cx: &App) -> Option<PathBuf> {
        self.active_workspace(cx).and_then(|workspace| {
            workspace
                .read(cx)
                .root_paths(cx)
                .first()
                .map(|path| path.as_ref().to_path_buf())
        })
    }

    fn read_directory_entries(root: &Path) -> Vec<(PathBuf, bool)> {
        let mut entries = std::fs::read_dir(root)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let file_type = entry.file_type().ok()?;
                Some((entry.path(), file_type.is_dir()))
            })
            .collect::<Vec<_>>();
        entries.sort_by(|(left_path, left_is_dir), (right_path, right_is_dir)| {
            right_is_dir.cmp(left_is_dir).then_with(|| {
                left_path
                    .file_name()
                    .unwrap_or_default()
                    .cmp(right_path.file_name().unwrap_or_default())
            })
        });
        entries
    }

    fn icon_for_path(path: &Path) -> IconName {
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("rs") => IconName::FileRust,
            Some("md") => IconName::FileMarkdown,
            Some("toml") => IconName::FileToml,
            Some("json") => IconName::Json,
            Some("js") | Some("ts") | Some("tsx") | Some("jsx") | Some("css") | Some("html") => {
                IconName::FileCode
            }
            Some("txt") | Some("log") => IconName::FileTextOutlined,
            _ => IconName::File,
        }
    }

    fn editor_grid_entries(&self, cx: &App) -> Vec<SidebarGridEntry> {
        const MAX_GRID_ITEMS: usize = 12;

        let Some(root_path) = self.project_root_path(cx) else {
            return vec![Self::add_folder_grid_entry(
                "sidebar-grid-add-folder-editor-empty",
            )];
        };

        let mut files = Self::read_directory_entries(&root_path)
            .into_iter()
            .filter(|(_, is_dir)| !*is_dir)
            .take(MAX_GRID_ITEMS)
            .map(|(path, _)| SidebarGridEntry {
                id: SharedString::from(format!("sidebar-grid-file-{}", path.display())),
                icon: Self::icon_for_path(&path),
                label: path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string())
                    .into(),
                subtitle: None,
                action: SidebarGridAction::OpenFile(path),
            })
            .collect::<Vec<_>>();

        if files.len() < MAX_GRID_ITEMS {
            files.push(Self::add_folder_grid_entry(
                "sidebar-grid-add-folder-editor",
            ));
        }

        files
    }

    fn browser_grid_entries(&self) -> Vec<SidebarGridEntry> {
        const SITES: [(&str, &str, IconName); 12] = [
            ("Google", "https://www.google.com", IconName::AiGoogle),
            ("GitHub", "https://github.com", IconName::Github),
            ("YouTube", "https://www.youtube.com", IconName::PlayFilled),
            ("Wikipedia", "https://www.wikipedia.org", IconName::Book),
            ("Reddit", "https://www.reddit.com", IconName::Chat),
            ("Figma", "https://www.figma.com", IconName::Pencil),
            ("ChatGPT", "https://chat.openai.com", IconName::AiOpenAi),
            ("LinkedIn", "https://www.linkedin.com", IconName::Person),
            ("MDN", "https://developer.mozilla.org", IconName::Book),
            (
                "Stack Overflow",
                "https://stackoverflow.com",
                IconName::Code,
            ),
            ("Rust", "https://doc.rust-lang.org", IconName::Terminal),
            ("npm", "https://www.npmjs.com", IconName::BoxOpen),
        ];

        SITES
            .into_iter()
            .map(|(label, url, icon)| SidebarGridEntry {
                id: SharedString::from(format!("sidebar-grid-site-{label}")),
                icon,
                label: label.into(),
                subtitle: None,
                action: SidebarGridAction::OpenWebsite(url.into()),
            })
            .collect()
    }

    fn terminal_grid_entries(&self, cx: &App) -> Vec<SidebarGridEntry> {
        const MAX_GRID_ITEMS: usize = 12;

        let root_path = self
            .project_root_path(cx)
            .or_else(|| std::env::current_dir().ok());

        let Some(root_path) = root_path else {
            return vec![Self::add_folder_grid_entry(
                "sidebar-grid-add-folder-terminal-empty",
            )];
        };

        let mut folders = Self::read_directory_entries(&root_path)
            .into_iter()
            .filter(|(_, is_dir)| *is_dir)
            .take(MAX_GRID_ITEMS)
            .map(|(path, _)| SidebarGridEntry {
                id: SharedString::from(format!("sidebar-grid-folder-{}", path.display())),
                icon: IconName::Folder,
                label: path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string())
                    .into(),
                subtitle: None,
                action: SidebarGridAction::OpenTerminalFolder(path),
            })
            .collect::<Vec<_>>();

        if folders.len() < MAX_GRID_ITEMS {
            folders.push(Self::add_folder_grid_entry(
                "sidebar-grid-add-folder-terminal",
            ));
        }

        folders
    }

    fn add_folder_grid_entry(id: &'static str) -> SidebarGridEntry {
        SidebarGridEntry {
            id: id.into(),
            icon: IconName::Plus,
            label: "Add Folder".into(),
            subtitle: None,
            action: SidebarGridAction::AddFolderToProject,
        }
    }

    fn grid_context(&self, cx: &App) -> (WorkspaceScreenKind, Option<PathBuf>, SidebarGridContext) {
        let kind = self.active_screen_kind(cx);
        let root_path = match kind {
            WorkspaceScreenKind::Browser => None,
            WorkspaceScreenKind::Terminal => self
                .project_root_path(cx)
                .or_else(|| std::env::current_dir().ok()),
            WorkspaceScreenKind::Agent
            | WorkspaceScreenKind::Automations
            | WorkspaceScreenKind::Connections
            | WorkspaceScreenKind::Tools
            | WorkspaceScreenKind::Editor
            | WorkspaceScreenKind::Onboarding
            | WorkspaceScreenKind::Other => self.project_root_path(cx),
        };
        let context = SidebarGridContext {
            screen_kind: kind.into(),
            root_path: root_path.clone(),
        };
        (kind, root_path, context)
    }

    fn generated_grid_entries(
        &self,
        kind: WorkspaceScreenKind,
        root_path: Option<PathBuf>,
        cx: &App,
    ) -> Vec<SidebarGridEntry> {
        let cache_key = (kind, root_path);
        if let Some(entries) = self.grid_entry_cache.borrow().get(&cache_key).cloned() {
            return entries;
        }

        let entries = match kind {
            WorkspaceScreenKind::Agent
            | WorkspaceScreenKind::Automations
            | WorkspaceScreenKind::Connections
            | WorkspaceScreenKind::Tools
            | WorkspaceScreenKind::Editor
            | WorkspaceScreenKind::Onboarding
            | WorkspaceScreenKind::Other => self.editor_grid_entries(cx),
            WorkspaceScreenKind::Browser => self.browser_grid_entries(),
            WorkspaceScreenKind::Terminal => self.terminal_grid_entries(cx),
        };

        let hidden = &self.hidden_grid_entry_ids;
        let entries: Vec<SidebarGridEntry> = entries
            .into_iter()
            .filter(|entry| !hidden.iter().any(|id| id == &entry.id.to_string()))
            .collect();

        self.grid_entry_cache
            .borrow_mut()
            .insert(cache_key, entries.clone());
        entries
    }

    fn pinned_grid_entries(&self, context: &SidebarGridContext, cx: &App) -> Vec<SidebarGridEntry> {
        self.grid_shortcuts
            .iter()
            .filter(|shortcut| shortcut.matches_context(context))
            .filter(|shortcut| match &shortcut.action {
                SerializedSidebarGridAction::OpenThread { thread_id } => {
                    ThreadMetadataStore::global(cx)
                        .read(cx)
                        .entry(*thread_id)
                        .is_some()
                }
                _ => true,
            })
            .take(SIDEBAR_SPACE_GRID_ITEMS)
            .map(SerializedSidebarGridShortcut::to_grid_entry)
            .collect()
    }

    fn grid_entries(&self, cx: &App) -> Vec<SidebarGridEntry> {
        let (kind, root_path, context) = self.grid_context(cx);
        let pinned_entries = self.pinned_grid_entries(&context, cx);
        let generated_entries = self.generated_grid_entries(kind, root_path, cx);
        let mut seen_actions = HashSet::new();

        let mut entries = Vec::new();
        // 9 web tools commented out from the expanded sidebar top 12 grids (screen based 12 cells restored).
        // The 9 now live and function in statusbar center (like they did in sidebar before).

        entries.extend(
            pinned_entries
                .into_iter()
                .chain(generated_entries)
                .filter(|entry| seen_actions.insert(entry.action.dedupe_key()))
                .take(SIDEBAR_SPACE_GRID_COLUMNS * 4),
        );

        entries
    }
    fn open_browser_grid_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_workspace_screen(WorkspaceScreenKind::Browser, window, cx);

        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        {
            if let Some(workspace) = self.active_workspace(cx) {
                workspace.update(cx, |workspace, cx| {
                    if url.starts_with("http") {
                        // Open external URLs or localhost server URLs in a new tab
                        WebPreviewView::open_new_url_in_active_pane(workspace, url, window, cx);
                    } else {
                        // For any other schemes
                        WebPreviewView::open_new_url_in_active_pane(workspace, url, window, cx);
                    }
                });
            }
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let _ = (url, window, cx);
        }
    }

    fn open_terminal_grid_folder(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(workspace) = self.active_workspace(cx) {
            workspace.update(cx, |workspace, cx| {
                TerminalPanel::add_center_terminal(
                    workspace,
                    window,
                    cx,
                    move |project: &mut Project, cx| project.create_terminal_shell(Some(path), cx),
                )
                .detach_and_log_err(cx);
            });
        }
    }

    fn open_thread_grid_shortcut(
        &mut self,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let metadata = ThreadMetadataStore::global(cx)
            .read(cx)
            .entry(thread_id)
            .cloned();
        if let Some(metadata) = metadata {
            self.activate_workspace_screen(WorkspaceScreenKind::Agent, window, cx);
            self.open_thread_from_archive(metadata, window, cx);
        }
    }

    fn pin_thread_grid_shortcut(&mut self, dragged: &DraggedSidebarThread, cx: &mut Context<Self>) {
        let (_, _, context) = self.grid_context(cx);
        let id = format!("thread-{}", dragged.thread_id.to_key_string());
        let shortcut = SerializedSidebarGridShortcut {
            screen_kind: context.screen_kind,
            root_path: context.root_path.clone(),
            id: id.clone(),
            icon: dragged.icon,
            label: dragged.label.to_string(),
            subtitle: None,
            action: SerializedSidebarGridAction::OpenThread {
                thread_id: dragged.thread_id,
            },
        };

        self.grid_shortcuts
            .retain(|existing| existing.id != id || !existing.matches_context(&context));
        self.grid_shortcuts.insert(0, shortcut);
        self.grid_shortcuts.truncate(MAX_SIDEBAR_GRID_SHORTCUTS);
        self.grid_entry_cache.borrow_mut().clear();
        Audio::play_dx_sound(DxSoundEvent::ChatDropMagic, cx);
        self.serialize(cx);
        cx.notify();
    }

    fn pin_grid_entry_shortcut(
        &mut self,
        dragged: &DraggedSidebarGridEntry,
        cx: &mut Context<Self>,
    ) {
        let (_, _, context) = self.grid_context(cx);
        let dragged_raw_id = dragged
            .id
            .trim_start_matches("sidebar-grid-pinned-")
            .to_string();
        let is_pinned = dragged.id.starts_with("sidebar-grid-pinned-");

        if is_pinned {
            if self
                .grid_shortcuts
                .iter()
                .any(|existing| existing.matches_context(&context) && existing.id == dragged_raw_id)
            {
                return;
            }
        }

        let shortcut = if is_pinned {
            let Some(shortcut) = self
                .grid_shortcuts
                .iter()
                .find(|existing| existing.id == dragged_raw_id)
                .cloned()
            else {
                return;
            };
            self.grid_shortcuts
                .retain(|existing| existing.id != dragged_raw_id);
            shortcut
        } else {
            SerializedSidebarGridShortcut {
                screen_kind: context.screen_kind,
                root_path: context.root_path.clone(),
                id: dragged_raw_id,
                icon: dragged.icon,
                label: dragged.label.to_string(),
                subtitle: dragged.subtitle.clone().map(|s| s.to_string()),
                action: dragged.action.to_serialized(),
            }
        };

        let insert_ix = self
            .grid_shortcuts
            .iter()
            .rposition(|existing| existing.matches_context(&context))
            .map(|ix| ix + 1)
            .unwrap_or(0);
        self.grid_shortcuts.insert(insert_ix, shortcut);
        self.grid_shortcuts.truncate(MAX_SIDEBAR_GRID_SHORTCUTS);
        self.grid_entry_cache.borrow_mut().clear();
        Audio::play_dx_sound(DxSoundEvent::ChatDropMagic, cx);
        self.serialize(cx);
        cx.notify();
    }

    fn delete_grid_shortcut(&mut self, entry_id: &str, cx: &mut Context<Self>) {
        let id = entry_id.trim_start_matches("sidebar-grid-pinned-");
        self.grid_shortcuts.retain(|existing| existing.id != id);
        self.grid_entry_cache.borrow_mut().clear();
        self.serialize(cx);
        cx.notify();
    }

    fn hide_grid_suggestion(&mut self, entry_id: &str, cx: &mut Context<Self>) {
        if !self.hidden_grid_entry_ids.iter().any(|id| id == entry_id) {
            self.hidden_grid_entry_ids.push(entry_id.to_string());
        }
        self.grid_entry_cache.borrow_mut().clear();
        self.serialize(cx);
        cx.notify();
    }

    fn add_grid_cell(&mut self, cx: &mut Context<Self>) {
        let (_, _, context) = self.grid_context(cx);
        let mut suffix = 0;
        while self.grid_shortcuts.iter().any(|existing| {
            existing.id == format!("add-folder-{suffix}") && existing.matches_context(&context)
        }) {
            suffix += 1;
        }
        let shortcut = SerializedSidebarGridShortcut {
            screen_kind: context.screen_kind,
            root_path: context.root_path,
            id: format!("add-folder-{suffix}"),
            icon: IconName::Plus,
            label: "Add Folder".into(),
            subtitle: None,
            action: SerializedSidebarGridAction::AddFolderToProject,
        };
        self.grid_shortcuts.insert(0, shortcut);
        self.grid_shortcuts.truncate(MAX_SIDEBAR_GRID_SHORTCUTS);
        self.grid_entry_cache.borrow_mut().clear();
        Audio::play_dx_sound(DxSoundEvent::ChatDropMagic, cx);
        self.serialize(cx);
        cx.notify();
    }

    fn reorder_grid_entry(
        &mut self,
        dragged: &DraggedSidebarGridEntry,
        target_id: &str,
        cx: &mut Context<Self>,
    ) {
        if dragged.id == target_id {
            return;
        }
        let (_, _, context) = self.grid_context(cx);
        let dragged_raw_id = dragged
            .id
            .trim_start_matches("sidebar-grid-pinned-")
            .to_string();
        let target_raw_id = target_id
            .trim_start_matches("sidebar-grid-pinned-")
            .to_string();

        let mut display = self.grid_entries(cx);
        let dragged_ix = display.iter().position(|entry| {
            entry.id.trim_start_matches("sidebar-grid-pinned-") == dragged_raw_id.as_str()
        });
        let target_ix = display.iter().position(|entry| {
            entry.id.trim_start_matches("sidebar-grid-pinned-") == target_raw_id.as_str()
        });
        let (Some(dragged_ix), Some(target_ix)) = (dragged_ix, target_ix) else {
            return;
        };
        if dragged_ix == target_ix {
            return;
        }

        // True swap: the dragged cell takes the target's position and the
        // target takes the dragged's position.
        display.swap(dragged_ix, target_ix);

        // The grid always shows pinned cells before auto-suggested ones, so a
        // suggested cell only holds its exact position if it is pinned. Pin:
        // - any suggested cell that lands at or above the last pinned cell (it
        //   would otherwise be pushed behind the whole pinned section), or
        // - when the swap happens entirely among suggested cells, the suggested
        //   cells from the swap region up.
        let pin_from = dragged_ix.min(target_ix);
        let last_pinned_ix = display
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                let raw_id = entry.id.trim_start_matches("sidebar-grid-pinned-");
                self.grid_shortcuts
                    .iter()
                    .any(|s| s.matches_context(&context) && s.id == raw_id)
            })
            .map(|(ix, _)| ix)
            .next_back();
        let (pin_start, pin_end) = match last_pinned_ix {
            Some(last) if pin_from <= last => (0, last),
            _ => (pin_from, display.len().saturating_sub(1)),
        };
        let mut new_pinned: Vec<SerializedSidebarGridShortcut> = Vec::new();
        for (ix, entry) in display.iter().enumerate() {
            let raw_id = entry
                .id
                .trim_start_matches("sidebar-grid-pinned-")
                .to_string();
            if let Some(shortcut) = self
                .grid_shortcuts
                .iter()
                .find(|s| s.matches_context(&context) && s.id == raw_id)
                .cloned()
            {
                new_pinned.push(shortcut);
            } else if ix >= pin_start && ix <= pin_end {
                new_pinned.push(SerializedSidebarGridShortcut {
                    screen_kind: context.screen_kind,
                    root_path: context.root_path.clone(),
                    id: raw_id,
                    icon: entry.icon,
                    label: entry.label.to_string(),
                    subtitle: entry.subtitle.clone().map(|s| s.to_string()),
                    action: entry.action.to_serialized(),
                });
            }
        }

        // Keep pinned shortcuts for this context that weren't visible (beyond the
        // display cap), preserving their order.
        for shortcut in self
            .grid_shortcuts
            .iter()
            .filter(|s| s.matches_context(&context))
        {
            if !new_pinned.iter().any(|s| s.id == shortcut.id) {
                new_pinned.push(shortcut.clone());
            }
        }

        // Replace this context's section of the list in place, preserving other
        // contexts' entries and order.
        let context_indices: Vec<usize> = self
            .grid_shortcuts
            .iter()
            .enumerate()
            .filter(|(_, s)| s.matches_context(&context))
            .map(|(ix, _)| ix)
            .collect();

        let mut result = Vec::with_capacity(self.grid_shortcuts.len() + new_pinned.len());
        if context_indices.is_empty() {
            result.extend(std::mem::take(&mut self.grid_shortcuts));
            result.extend(new_pinned);
        } else {
            let mut next = 0usize;
            let mut replaced = false;
            for (ix, shortcut) in std::mem::take(&mut self.grid_shortcuts)
                .into_iter()
                .enumerate()
            {
                if !replaced && ix == context_indices[next] {
                    if next + 1 == context_indices.len() {
                        replaced = true;
                        result.extend(std::mem::take(&mut new_pinned));
                    } else {
                        next += 1;
                    }
                    continue;
                }
                result.push(shortcut);
            }
        }
        self.grid_shortcuts = result;

        self.grid_shortcuts.truncate(MAX_SIDEBAR_GRID_SHORTCUTS);
        self.grid_entry_cache.borrow_mut().clear();
        Audio::play_dx_sound(DxSoundEvent::ChatDropMagic, cx);
        self.serialize(cx);
        cx.notify();
    }

    fn open_grid_entry(
        &mut self,
        action: SidebarGridAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SidebarGridAction::AddFolderToProject => {
                self.activate_workspace_screen(WorkspaceScreenKind::Editor, window, cx);
                if let Some(workspace) = self.active_workspace(cx) {
                    workspace.update(cx, |workspace, cx| {
                        workspace.add_folder_to_project(&AddFolderToProject, window, cx);
                    });
                }
            }
            SidebarGridAction::OpenFile(path) => {
                self.activate_workspace_screen(WorkspaceScreenKind::Editor, window, cx);
                if let Some(workspace) = self.active_workspace(cx) {
                    workspace.update(cx, |workspace, cx| {
                        workspace
                            .open_abs_path(
                                path,
                                OpenOptions {
                                    visible: Some(OpenVisible::All),
                                    ..Default::default()
                                },
                                window,
                                cx,
                            )
                            .detach_and_log_err(cx);
                    });
                }
            }
            SidebarGridAction::OpenWebsite(url) => {
                self.open_browser_grid_url(url.as_ref(), window, cx)
            }
            SidebarGridAction::OpenTerminalFolder(path) => {
                self.activate_workspace_screen(WorkspaceScreenKind::Terminal, window, cx);
                self.open_terminal_grid_folder(path, window, cx);
            }
            SidebarGridAction::OpenThread(thread_id) => {
                self.open_thread_grid_shortcut(thread_id, window, cx);
            }
        }
    }

    fn render_space_grid(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.grid_entries(cx);
        let sidebar_view = cx.entity().downgrade();
        let chrome_width = f32::from(self.width).max(220.0);
        let horizontal_padding = 16.0;
        let grid_gap = 8.0;
        let total_gap_width =
            horizontal_padding + grid_gap * SIDEBAR_SPACE_GRID_COLUMNS.saturating_sub(1) as f32;
        let available_width = (chrome_width - total_gap_width).max(0.0);
        let item_width = (available_width / SIDEBAR_SPACE_GRID_COLUMNS as f32).max(48.0);

        let item_bg = cx.theme().colors().elevated_surface_background;
        let item_border = cx.theme().colors().border_variant;
        let hover_bg = cx.theme().colors().element_hover;
        let hover_border = cx.theme().colors().border;

        v_flex()
            .id("sidebar-space-grid")
            .w_full()
            .gap_2()
            .drag_over::<DraggedSidebarThread>(move |grid, _dragged, _, _cx| {
                grid.bg(hover_bg).rounded_md()
            })
            .on_drop(
                cx.listener(|this, dragged: &DraggedSidebarThread, _window, cx| {
                    this.pin_thread_grid_shortcut(dragged, cx);
                }),
            )
            .drag_over::<DraggedSidebarGridEntry>(move |grid, _dragged, _, _cx| {
                grid.bg(hover_bg).rounded_md()
            })
            .on_drop(
                cx.listener(|this, dragged: &DraggedSidebarGridEntry, _window, cx| {
                    this.pin_grid_entry_shortcut(dragged, cx);
                }),
            )
            .children(entries.chunks(SIDEBAR_SPACE_GRID_COLUMNS).enumerate().map(
                |(row_ix, row)| {
                    h_flex()
                        .id(format!("sidebar-space-grid-row-{row_ix}"))
                        .w_full()
                        .gap_2()
                        .children(row.iter().cloned().map(|entry| {
                            let sidebar_view = sidebar_view.clone();
                            let action_for_entry = entry.action.clone();
                            let subtitle = if matches!(action_for_entry, SidebarGridAction::OpenThread(_)) {
                                None
                            } else {
                                entry.subtitle.clone()
                            };
                            let tooltip_label =
                                subtitle.clone().unwrap_or_else(|| entry.label.clone());
                            let action_for_menu = action_for_entry.clone();
                            let open_entry = cx.listener(move |this, _, window, cx| {
                                this.open_grid_entry(action_for_entry.clone(), window, cx);
                            });
                            let entry_id = entry.id.clone();
                            let entry_label = entry.label.clone();
                            let entry_subtitle = subtitle;
                            let is_dx_web_tool = entry.id.starts_with("dx-web-tool-");
                            let dx_web_tool_id = if is_dx_web_tool {
                                entry.id.trim_start_matches("dx-web-tool-").to_string()
                            } else {
                                String::new()
                            };
                            let entry_icon = entry.icon;
                            let entry_action = entry.action;

                            let is_light_theme = cx.theme().appearance.is_light();
                            let renaming_grid_shortcut_id = self.renaming_grid_shortcut_id.clone();
                            let thread_rename_editor = self.thread_rename_editor.clone();
                            let menu_entry_id = entry_id.clone();
                            let reorder_on_drop = {
                                let entry_id = entry_id.clone();
                                cx.listener(
                                    move |this, dragged: &DraggedSidebarGridEntry, _window, cx| {
                                        this.reorder_grid_entry(dragged, &entry_id, cx);
                                    },
                                )
                            };
                            right_click_menu::<ContextMenu>(format!("grid-context-{}", entry_id))
                                .trigger({
                                    let entry_label = entry_label.clone();
                                    let entry_id = entry_id;
                                    move |_is_menu_active, _window, _cx| {
                                    let icon_element: AnyElement = if is_dx_web_tool {
                                        let path = if is_light_theme {
                                            format!("icons/dx_web_tools/{}-light-transparent.svg", dx_web_tool_id)
                                        } else {
                                            format!("icons/dx_web_tools/{}-dark-transparent.svg", dx_web_tool_id)
                                        };
                                        Icon::from_path(path).size(IconSize::Medium).color(Color::Muted).into_any_element()
                                    } else {
                                        Icon::new(entry_icon)
                                            .size(IconSize::Medium)
                                            .color(Color::Muted)
                                            .into_any_element()
                                    };
                                    div()
                                        .id(entry_id.clone())
                                        .relative()
                                        .w(px(item_width))
                                        .h(px(52.0))
                                        .flex_shrink_0()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(item_border)
                                        .bg(item_bg)
                                        .flex()
                                        .flex_col()
                                        .px_1p5()
                                        .gap_1()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .tooltip(Tooltip::text(tooltip_label))
                                        .hover(|style| style.bg(hover_bg).border_color(hover_border))
                                        .on_click(open_entry)
                                        .on_drag(
                                            DraggedSidebarGridEntry {
                                                id: entry_id.clone(),
                                                icon: entry_icon,
                                                label: entry_label.clone(),
                                                subtitle: None,
                                                action: entry_action.clone(),
                                            },
                                            |dragged, _, _, cx| {
                                                Audio::play_dx_sound(DxSoundEvent::DragWatchTick, cx);
                                                cx.new(|_| dragged.clone())
                                            },
                                        )
                                        .drag_over::<DraggedSidebarGridEntry>(move |cell, _, _, _| {
                                            cell.bg(hover_bg).border_color(hover_border)
                                        })
                                        .on_drop(reorder_on_drop)
                                        .child(icon_element)
                                        .child(
                                            if renaming_grid_shortcut_id.as_ref() == Some(&entry_id.to_string()) {
                                                thread_rename_editor.clone().into_any_element()
                                            } else {
                                                div().w_full().text_center().child(
                                                    Label::new(entry_label.clone()).size(LabelSize::Small).truncate(),
                                                ).into_any_element()
                                            }
                                        )
                                        .when_some(entry_subtitle, |this, subtitle| {
                                            if renaming_grid_shortcut_id.as_ref() == Some(&entry_id.to_string()) {
                                                this
                                            } else {
                                                this.child(
                                                    div().w_full().text_center().child(
                                                        Label::new(subtitle)
                                                            .size(LabelSize::XSmall)
                                                            .color(Color::Muted)
                                                            .truncate(),
                                                    ),
                                                )
                                            }
                                        })
                                    }
                                })
                                .menu({
                                    let sidebar_view = sidebar_view;
                                    move |window, cx| {
                                    let entry_id = menu_entry_id.clone();
                                    let sidebar_view = sidebar_view.clone();
                                    let entry_label_for_rename = entry_label.to_string();
                                    let open_action = action_for_menu.clone();
                                    // Only user-pinned shortcuts (sidebar-grid-pinned-*) can be
                                    // renamed/deleted — they live in `grid_shortcuts`. Generated
                                    // entries (files/folders/sites) and built-in web tools are not
                                    // persisted shortcuts, so rename/delete would silently no-op.
                                    let is_pinned_shortcut = entry_id.starts_with("sidebar-grid-pinned-");
                                    ContextMenu::build(window, cx, move |menu, _window, cx| {
                                        let sidebar_view = sidebar_view.clone();
                                        let header_label = if is_pinned_shortcut {
                                            "Pinned Shortcut"
                                        } else {
                                            "Cell Options"
                                        };
                                        let mut menu = menu.header(header_label);

                                        // "Open" always works: it dispatches the entry's real action
                                        // (open file / folder / website / thread / web tool).
                                        menu = menu.item(
                                            ContextMenuEntry::new("Open")
                                                .icon(IconName::ArrowUpRight)
                                                .handler({
                                                    let open_action = open_action.clone();
                                                    let sidebar_view = sidebar_view.clone();
                                                    move |window, cx| {
                                                        let open_action = open_action.clone();
                                                        let sidebar_view = sidebar_view.clone();
                                                        window.defer(cx, move |_window, cx| {
                                                            if let Some(sidebar) = sidebar_view.upgrade() {
                                                                sidebar.update(cx, |sidebar, cx| {
                                                                    sidebar.open_grid_entry(open_action, _window, cx);
                                                                });
                                                            }
                                                        });
                                                    }
                                                }),
                                        );

                                        // Rename: only for user-pinned shortcuts (actually persisted +
                                        // editable). For other entries this would silently no-op, so we
                                        // hide it and instead surface a clear note below.
                                        if is_pinned_shortcut {
                                            menu = menu.item(
                                                ContextMenuEntry::new("Rename")
                                                    .icon(IconName::Pencil)
                                                    .handler({
                                                        let entry_id = entry_id.clone();
                                                        let sidebar_view = sidebar_view.clone();
                                                        let entry_label = entry_label_for_rename.clone();
                                                        move |window, cx| {
                                                            let entry_id = entry_id.clone();
                                                            let entry_label = entry_label.clone();
                                                            let sidebar_view = sidebar_view.clone();
                                                            window.defer(cx, move |window, cx| {
                                                                if let Some(sidebar) = sidebar_view.upgrade() {
                                                                    sidebar.update(cx, |sidebar, cx| {
                                                                        sidebar.start_renaming_grid_shortcut(entry_id.to_string(), entry_label.to_string(), window, cx);
                                                                    });
                                                                }
                                                            });
                                                        }
                                                    }),
                                            );
                                            // Delete: removes the pinned shortcut from grid_shortcuts.
                                            menu = menu.item(
                                                ContextMenuEntry::new("Remove Pin")
                                                    .icon(IconName::Trash)
                                                    .handler({
                                                        let entry_id = entry_id;
                                                        let sidebar_view = sidebar_view;
                                                        move |window, cx| {
                                                            let value = entry_id.clone();
                                                            let sidebar_view = sidebar_view.clone();
                                                            window.defer(cx, move |_window, cx| {
                                                                if let Some(sidebar) = sidebar_view.upgrade() {
                                                                    sidebar.update(cx, |sidebar, cx| {
                                                                        sidebar.delete_grid_shortcut(&value, cx);
                                                                    });
                                                                }
                                                            });
                                                        }
                                                    }),
                                            );
} else {
                                             // Non-pinned entries: allow removal and adding new cells.
                                             menu = menu.item(
                                                 ContextMenuEntry::new("Remove Suggestion")
                                                     .icon(IconName::Trash)
                                                     .handler({
                                                         let entry_id = entry_id;
                                                         let sidebar_view = sidebar_view.clone();
                                                         move |window, cx| {
                                                             let entry_id = entry_id.clone();
                                                             let sidebar_view = sidebar_view.clone();
                                                             window.defer(cx, move |_window, cx| {
                                                                 if let Some(sidebar) = sidebar_view.upgrade() {
                                                                     sidebar.update(cx, |sidebar, cx| {
                                                                         sidebar.hide_grid_suggestion(&entry_id, cx);
                                                                         cx.notify();
                                                                     });
                                                                 }
                                                             });
                                                         }
                                                     }),
                                             );
                                             menu = menu.item(
                                                 ContextMenuEntry::new("Add Cell")
                                                     .icon(IconName::Plus)
                                                     .handler({
                                                         let sidebar_view = sidebar_view;
                                                         move |window, cx| {
                                                             let sidebar_view = sidebar_view.clone();
                                                             window.defer(cx, move |_window, cx| {
                                                                 if let Some(sidebar) = sidebar_view.upgrade() {
                                                                     sidebar.update(cx, |sidebar, cx| {
                                                                         sidebar.add_grid_cell(cx);
                                                                         cx.notify();
                                                                     });
                                                                 }
                                                             });
                                                         }
                                                     }),
                                             );
                                         }

                                        menu
                                    })
                                    }
                                })
                        }))
                },
            ))
    }

    fn render_sidebar_header(
        &self,
        no_open_projects: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sidebar_on_left = self.side(cx) == SidebarSide::Left;
        let sidebar_on_right = self.side(cx) == SidebarSide::Right;
        let not_fullscreen = !window.is_fullscreen() && !window.is_simple_fullscreen();
        let traffic_lights = cfg!(target_os = "macos") && not_fullscreen && sidebar_on_left;
        let left_window_controls = !cfg!(target_os = "macos") && not_fullscreen && sidebar_on_left;
        let right_window_controls =
            !cfg!(target_os = "macos") && not_fullscreen && sidebar_on_right;
        let header_height = platform_title_bar_height(window);

        v_flex()
            .when(!no_open_projects, |this| {
                this.border_b_1().border_color(cx.theme().colors().border)
            })
            .child(
                h_flex()
                    .h(header_height)
                    .map(|header| match window.window_decorations() {
                        // Without projects there's no bottom border to match the title bar's.
                        Decorations::Client { .. } => apply_title_bar_insets(
                            header,
                            left_window_controls,
                            right_window_controls,
                            no_open_projects,
                        ),
                        Decorations::Server => header.mt_px().pb_px(),
                    })
                    .when(left_window_controls, |this| {
                        this.children(Self::render_left_window_controls(window, cx))
                    })
                    .map(|this| {
                        if traffic_lights {
                            this.pl(px(ui::utils::TRAFFIC_LIGHT_PADDING))
                        } else if !left_window_controls {
                            this.pl_1p5()
                        } else {
                            this
                        }
                    })
                    .when(!right_window_controls, |this| this)
                    .gap_1()
                    .when(traffic_lights, |this| {
                        this.child(Divider::vertical().color(ui::DividerColor::Border))
                    })
                    .child(self.render_gen_toolbar(cx))
                    .when(right_window_controls, |this| {
                        this
                            // Without projects, nothing flex-grows to push right-side window controls
                            // to the edge.
                            .when(no_open_projects, |this| this.justify_end())
                            .children(Self::render_right_window_controls(window, cx))
                    }),
            )
            .when(!no_open_projects, |this| {
                this.child(v_flex().px_2().pb_2().gap_2().when(
                    matches!(self.view, SidebarView::ThreadList),
                    |this| {
                        this.child(self.render_gen_search_row(window, cx))
                            .child(self.render_space_grid(cx))
                    },
                ))
            })
    }

    fn render_left_window_controls(window: &Window, cx: &mut App) -> Option<AnyElement> {
        platform_title_bar::render_left_window_controls(
            cx.button_layout(),
            Box::new(CloseWindow),
            window,
        )
    }

    fn render_right_window_controls(window: &Window, cx: &mut App) -> Option<AnyElement> {
        platform_title_bar::render_right_window_controls(
            cx.button_layout(),
            Box::new(CloseWindow),
            window,
        )
    }

    fn render_sidebar_toggle_button(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let on_right = AgentSettings::get_global(_cx).sidebar_side() == SidebarSide::Right;
        let is_activity_bar = !self.activity_bar_expanded;
        let sidebar = _cx.weak_entity();

        sidebar_side_context_menu("sidebar-toggle-menu", _cx)
            .anchor(if on_right {
                gpui::Anchor::BottomRight
            } else {
                gpui::Anchor::BottomLeft
            })
            .attach(if on_right {
                gpui::Anchor::TopRight
            } else {
                gpui::Anchor::TopLeft
            })
            .trigger(move |_is_active, _window, _cx| {
                let icon = match (on_right, is_activity_bar) {
                    (true, true) => IconName::ThreadsSidebarRightClosed,
                    (true, false) => IconName::ThreadsSidebarRightOpen,
                    (false, true) => IconName::ThreadsSidebarLeftClosed,
                    (false, false) => IconName::ThreadsSidebarLeftOpen,
                };
                IconButton::new("sidebar-close-toggle", icon)
                    .icon_size(if is_activity_bar {
                        IconSize::Medium
                    } else {
                        IconSize::Small
                    })
                    .tooltip(Tooltip::element(move |_window, cx| {
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .justify_between()
                                    .child(Label::new(if is_activity_bar {
                                        "Expand Sidebar"
                                    } else {
                                        "Collapse to Activity Bar"
                                    }))
                                    .child(KeyBinding::for_action(&ToggleWorkspaceSidebar, cx)),
                            )
                            .child(
                                h_flex()
                                    .pt_1()
                                    .gap_2()
                                    .border_t_1()
                                    .border_color(cx.theme().colors().border_variant)
                                    .justify_between()
                                    .child(Label::new("Focus Sidebar"))
                                    .child(KeyBinding::for_action(&FocusWorkspaceSidebar, cx)),
                            )
                            .into_any_element()
                    }))
                    .on_click(move |_, _window, cx| {
                        if is_activity_bar {
                            if let Some(sidebar) = sidebar.upgrade() {
                                sidebar.update(cx, |this, cx| {
                                    this.activity_bar_expanded = true;
                                    this.serialize(cx);
                                    cx.notify();
                                });
                            }
                        } else if let Some(sidebar) = sidebar.upgrade() {
                            sidebar.update(cx, |this, cx| {
                                this.activity_bar_expanded = false;
                                this.serialize(cx);
                                cx.notify();
                            });
                        }
                    })
            })
    }

    fn render_space_carousel(
        &mut self,
        orientation: SpaceCarouselOrientation,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let spaces = self.space_entries(cx);
        let active_space_id = self.active_space_id;
        let start = self
            .space_page_start
            .min(spaces.len().saturating_sub(MAX_VISIBLE_SPACE_DOTS));
        let can_go_previous = start > 0;
        let can_go_next = start + MAX_VISIBLE_SPACE_DOTS < spaces.len();
        let is_dragging = self.carousel_drag_start.is_some();
        let sidebar = cx.weak_entity();
        let vertical = orientation == SpaceCarouselOrientation::Vertical;

        // Show arrows only when there are more dots than can fit
        let show_arrows = spaces.len() > MAX_VISIBLE_SPACE_DOTS;
        // Hide entire carousel when there's only one space
        let show_carousel = spaces.len() > 1;
        let previous_arrow_id = if vertical {
            "space-carousel-up"
        } else {
            "space-carousel-left"
        };
        let next_arrow_id = if vertical {
            "space-carousel-down"
        } else {
            "space-carousel-right"
        };
        let previous_arrow_icon = if vertical {
            IconName::ChevronUp
        } else {
            IconName::ChevronLeft
        };
        let next_arrow_icon = if vertical {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let previous_tooltip = if vertical {
            "Show previous spaces (scroll up)"
        } else {
            "Show previous spaces (scroll left)"
        };
        let next_tooltip = if vertical {
            "Show more spaces (scroll down)"
        } else {
            "Show more spaces (scroll right)"
        };

        div()
            .flex()
            .gap_0()
            .items_center()
            .justify_center()
            .when(vertical, |this| this.flex_col())
            .when(!vertical, |this| this.flex_row())
            .when(!show_carousel, |this| this.invisible()) // Hide when only 1 space
            .when(show_arrows, |this| {
                this.child(
                    IconButton::new(previous_arrow_id, previous_arrow_icon)
                        .shape(IconButtonShape::Square)
                        .style(ButtonStyle::Transparent)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text(previous_tooltip))
                        .disabled(!can_go_previous)
                        .when(can_go_previous, |btn| {
                            btn.on_click(cx.listener(|this, _, _window, cx| {
                                this.show_previous_space_page(cx);
                            }))
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_0()
                    .items_center()
                    .when(vertical, |this| this.flex_col().py_1())
                    .when(!vertical, |this| this.flex_row().px_1())
                    .cursor(if is_dragging {
                        gpui::CursorStyle::ClosedHand
                    } else {
                        gpui::CursorStyle::OpenHand
                    })
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                            let position: f32 = if vertical {
                                event.position.y.into()
                            } else {
                                event.position.x.into()
                            };
                            this.carousel_drag_start = Some((position, this.space_page_start));
                            this.carousel_did_drag = false;
                            cx.notify();
                        }),
                    )
                    .on_mouse_up(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _event: &gpui::MouseUpEvent, _window, cx| {
                            this.carousel_drag_start = None;
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(
                        move |this, event: &gpui::MouseMoveEvent, _window, cx| {
                            if let Some((start_position, start_page)) = this.carousel_drag_start {
                                let current_position: f32 = if vertical {
                                    event.position.y.into()
                                } else {
                                    event.position.x.into()
                                };
                                let delta = current_position - start_position;
                                let dots_moved = (delta / 20.0).round() as i32;
                                let max_start = this
                                    .space_entries
                                    .len()
                                    .saturating_sub(MAX_VISIBLE_SPACE_DOTS);
                                let new_page = (start_page as i32 - dots_moved).max(0) as usize;
                                let new_page = new_page.min(max_start);

                                if delta.abs() > 3.0 {
                                    this.carousel_did_drag = true;
                                }
                                if this.space_page_start != new_page {
                                    this.space_page_start = new_page;
                                    cx.notify();
                                } else if delta.abs() > 3.0 {
                                    cx.notify();
                                }
                            }
                        },
                    ))
                    .children(
                        spaces
                            .into_iter()
                            .skip(start)
                            .take(MAX_VISIBLE_SPACE_DOTS)
                            .enumerate()
                            .map(|(visible_ix, space)| {
                                let absolute_ix = start + visible_ix;
                                let is_active = active_space_id == Some(space.workspace_id);
                                let dot_size = if is_active { px(7.0) } else { px(5.0) };
                                let tooltip_label = space.label.clone();
                                let tooltip_path = space.path_summary.clone();
                                let click_workspace_id = space.workspace_id;
                                let open_workspace_id = space.workspace_id;
                                let manage_workspace_id = space.workspace_id;
                                let delete_workspace_id = space.workspace_id;
                                let sidebar_for_menu = sidebar.clone();
                                let sidebar_for_click = sidebar.clone();

                                right_click_menu::<ContextMenu>(format!(
                                    "space-dot-menu-{absolute_ix}"
                                ))
                                .menu(move |window, cx| {
                                    let sidebar_for_open = sidebar_for_menu.clone();
                                    let sidebar_for_manage = sidebar_for_menu.clone();
                                    let sidebar_for_delete = sidebar_for_menu.clone();
                                    let open_workspace_id = open_workspace_id;
                                    let manage_workspace_id = manage_workspace_id;
                                    let delete_workspace_id = delete_workspace_id;

                                    ContextMenu::build(window, cx, move |menu, _window, _cx| {
                                        let menu = menu
                                            .entry("Open Space", None, {
                                                let sidebar = sidebar_for_open.clone();
                                                move |window, cx| {
                                                    sidebar
                                                        .update(cx, |this, cx| {
                                                            this.activate_space(
                                                                open_workspace_id,
                                                                window,
                                                                cx,
                                                            );
                                                        })
                                                        .ok();
                                                }
                                            })
                                            .entry("Manage Space", None, {
                                                let sidebar = sidebar_for_manage.clone();
                                                move |window, cx| {
                                                    sidebar
                                                        .update(cx, |this, cx| {
                                                            this.manage_space(
                                                                manage_workspace_id,
                                                                window,
                                                                cx,
                                                            );
                                                        })
                                                        .ok();
                                                }
                                            });

                                        menu.separator().entry("Delete Space", None, {
                                            let sidebar = sidebar_for_delete.clone();
                                            move |window, cx| {
                                                sidebar
                                                    .update(cx, |this, cx| {
                                                        this.delete_space(
                                                            delete_workspace_id,
                                                            window,
                                                            cx,
                                                        );
                                                    })
                                                    .ok();
                                            }
                                        })
                                    })
                                })
                                .trigger(
                                    move |is_menu_active, _window, cx| {
                                        div()
                                            .group("") // Group wrapper for hover effect
                                            .child(
                                                ButtonLike::new(format!("space-dot-{absolute_ix}"))
                                                    .style(ButtonStyle::Transparent)
                                                    .cursor_style(gpui::CursorStyle::OpenHand)
                                                    .tooltip(move |_window, cx| {
                                                        Tooltip::with_meta(
                                                            tooltip_label.clone(),
                                                            None,
                                                            tooltip_path.clone(),
                                                            cx,
                                                        )
                                                    })
                                                    .on_click({
                                                        let sidebar = sidebar_for_click.clone();
                                                        let click_workspace_id = click_workspace_id;
                                                        move |_, window, cx| {
                                                            sidebar
                                                                .update(cx, |this, cx| {
                                                                    if this.carousel_did_drag {
                                                                        this.carousel_did_drag =
                                                                            false;
                                                                        cx.notify();
                                                                        return;
                                                                    }

                                                                    this.activate_space(
                                                                        click_workspace_id,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                })
                                                                .ok();
                                                        }
                                                    })
                                                    .child(
                                                        // Wrapper with fixed size for better hover effect
                                                        div()
                                                            .w(px(20.)) // Reduced width for closer spacing
                                                            .h(px(20.)) // Reduced height
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .rounded_md() // Rounded hover background
                                                            .group_hover("", |this| {
                                                                // Hover color like sidebar grid items
                                                                this.bg(cx
                                                                    .theme()
                                                                    .colors()
                                                                    .element_hover)
                                                            })
                                                            .child(
                                                                div()
                                                                    .size(dot_size)
                                                                    .rounded_full()
                                                                    .flex_shrink_0()
                                                                    .when(is_active, |this| {
                                                                        this.bg(cx
                                                                            .theme()
                                                                            .colors()
                                                                            .text)
                                                                    })
                                                                    .when(!is_active, |this| {
                                                                        this.border_1()
                                                                    .border_color(
                                                                        cx.theme()
                                                                            .colors()
                                                                            .border_variant,
                                                                    )
                                                                    .bg(gpui::transparent_black())
                                                                    })
                                                                    .when(is_menu_active, |this| {
                                                                        this.border_1()
                                                                            .border_color(
                                                                                cx.theme()
                                                                                    .colors()
                                                                                    .text_accent,
                                                                            )
                                                                    }),
                                                            ),
                                                    ),
                                            )
                                            .into_any_element()
                                    },
                                )
                            }),
                    ),
            )
            .when(show_arrows, |this| {
                this.child(
                    IconButton::new(next_arrow_id, next_arrow_icon)
                        .shape(IconButtonShape::Square)
                        .style(ButtonStyle::Transparent)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text(next_tooltip))
                        .disabled(!can_go_next)
                        .when(can_go_next, |btn| {
                            btn.on_click(cx.listener(|this, _, _window, cx| {
                                this.show_next_space_page(cx);
                            }))
                        }),
                )
            })
    }

    fn render_sidebar_bottom_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_archive = matches!(self.view, SidebarView::Archive(..));
        let on_right = self.side(cx) == SidebarSide::Right;

        let left_slot = if on_right {
            self.render_recent_projects_button(cx).into_any_element()
        } else {
            self.render_sidebar_toggle_button(cx).into_any_element()
        };
        let right_slot = if on_right {
            self.render_sidebar_toggle_button(cx).into_any_element()
        } else {
            self.render_recent_projects_button(cx).into_any_element()
        };

        v_flex()
            .w_full()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().status_bar_background)
            // .child(self.render_sidebar_dx_web_tool_grid(self.width, cx))
            .child(
                h_flex()
                    .w_full()
                    .gap(DynamicSpacing::Base08.rems(cx))
                    .p(DynamicSpacing::Base04.rems(cx))
                    // Temporarily hidden duplicate; keep the outer bottom-bar separator above.
                    // .border_t_1()
                    // .border_color(cx.theme().colors().border_variant)
                    .child(left_slot)
                    // project (add/open) and time (history/clock) icons grouped on the left of expanded sidebar bottom
                    .child(
                        IconButton::new(
                            "sidebar-bottom-add-folder",
                            dx_icon(DxUiIcon::OpenProject),
                        )
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Add Folder to Project"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_folder_to_active_workspace(window, cx);
                        })),
                    )
                    .child(
                        IconButton::new("history", IconName::Clock)
                            .icon_size(IconSize::Small)
                            .toggle_state(is_archive)
                            .tooltip(move |_, cx| {
                                let label = if is_archive {
                                    "Hide Thread History"
                                } else {
                                    "Show Thread History"
                                };
                                Tooltip::for_action(label, &ToggleThreadHistory, cx)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_archive(&ToggleThreadHistory, window, cx);
                            })),
                    )
                    .child(h_flex().flex_1().justify_center().child(
                        self.render_space_carousel(SpaceCarouselOrientation::Horizontal, cx),
                    ))
                    // only settings cog and speaker (sounds) kept on the right of expanded sidebar bottom
                    .child(self.render_dx_sounds_toggle_button(
                        "sidebar-bottom-sounds",
                        IconSize::Small,
                        cx,
                    ))
                    .child(
                        IconButton::new("sidebar-bottom-settings", dx_icon(DxUiIcon::Settings))
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Settings"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings(window, cx);
                            })),
                    )
                    .child(right_slot),
            )
    }

    fn active_workspace(&self, _cx: &App) -> Option<Entity<Workspace>> {
        self.active_workspace.clone()
    }

    #[allow(dead_code)]
    fn dispatch_workspace_action(
        &self,
        action: &dyn gpui::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.active_workspace(cx) else {
            return;
        };

        let focus_handle = workspace.read(cx).focus_handle(cx);
        focus_handle.dispatch_action(action, window, cx);
    }

    #[allow(dead_code)]
    fn activate_workspace_screen(
        &self,
        kind: WorkspaceScreenKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            WorkspaceScreenKind::Tools => {
                let action = zed_actions::assistant::OpenTools.boxed_clone();
                self.dispatch_workspace_action(action.as_ref(), window, cx);
                return;
            }
            WorkspaceScreenKind::Connections => {
                let action = zed_actions::assistant::OpenConnections.boxed_clone();
                self.dispatch_workspace_action(action.as_ref(), window, cx);
                return;
            }
            WorkspaceScreenKind::Automations => {
                let action = zed_actions::assistant::OpenAutomations.boxed_clone();
                self.dispatch_workspace_action(action.as_ref(), window, cx);
                return;
            }
            _ => {}
        }

        let Some(workspace) = self.active_workspace(cx) else {
            return;
        };

        workspace.update(cx, |workspace, cx| {
            workspace.activate_screen_kind(kind, window, cx);
        });
    }

    fn show_thread_import_modal(
        &mut self,
        source: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        telemetry::event!(
            "Agent Threads Import Clicked",
            source = source,
            side = match self.side(cx) {
                SidebarSide::Left => "left",
                SidebarSide::Right => "right",
            }
        );

        let Some(active_workspace) = self.active_workspace(cx) else {
            return;
        };

        let Some(agent_registry_store) = AgentRegistryStore::try_global(cx) else {
            return;
        };

        let agent_server_store = active_workspace
            .read(cx)
            .project()
            .read(cx)
            .agent_server_store()
            .clone();

        let workspace_handle = active_workspace.downgrade();
        let multi_workspace = self.multi_workspace.clone();

        active_workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                ThreadImportModal::new(
                    agent_server_store,
                    agent_registry_store,
                    workspace_handle.clone(),
                    multi_workspace.clone(),
                    window,
                    cx,
                )
            });
        });
    }

    fn should_render_acp_import_onboarding(&self, cx: &App) -> bool {
        let has_external_agents = self
            .active_workspace(cx)
            .map(|ws| {
                ws.read(cx)
                    .project()
                    .read(cx)
                    .agent_server_store()
                    .read(cx)
                    .has_external_agents()
            })
            .unwrap_or(false);

        has_external_agents && !AcpThreadImportOnboarding::dismissed(cx)
    }

    fn render_acp_import_onboarding(
        &mut self,
        verbose_labels: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on_import = cx.listener(|this, _, window, cx| {
            this.show_archive(window, cx);
            this.show_thread_import_modal("external_agent_onboarding", window, cx);
        });
        render_import_onboarding_banner(
            "acp",
            "Looking for threads from external agents?",
            "Import threads from agents like Claude Agent, Codex, and more, whether started in Dx or another client.",
            if verbose_labels {
                "Import Threads from External Agents"
            } else {
                "Import Threads"
            },
            |_, _window, cx| AcpThreadImportOnboarding::dismiss(cx),
            on_import,
            cx,
        )
    }

    fn should_render_cross_channel_import_onboarding(&self, cx: &App) -> bool {
        !CrossChannelImportOnboarding::dismissed(cx)
            && !self.cross_channel_import_channels.is_empty()
    }

    fn render_cross_channel_import_onboarding(
        &mut self,
        verbose_labels: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let channel_names = self
            .cross_channel_import_channels
            .iter()
            .map(SharedString::as_str)
            .join(" and ");

        let description = format!(
            "Import threads from {} to continue where you left off.",
            channel_names
        );

        let on_import = cx.listener(|this, _, _window, cx| {
            telemetry::event!(
                "Agent Threads Import Clicked",
                source = "cross_channel_onboarding",
                side = match this.side(cx) {
                    SidebarSide::Left => "left",
                    SidebarSide::Right => "right",
                }
            );
            CrossChannelImportOnboarding::dismiss(cx);
            if let Some(workspace) = this.active_workspace(cx) {
                workspace.update(cx, |workspace, cx| {
                    import_threads_from_other_channels(workspace, cx);
                });
            }
        });
        render_import_onboarding_banner(
            "channel",
            "Threads found from other channels",
            description,
            if verbose_labels {
                "Import Threads from Other Channels"
            } else {
                "Import Threads"
            },
            |_, _window, cx| CrossChannelImportOnboarding::dismiss(cx),
            on_import,
            cx,
        )
    }

    fn toggle_archive(
        &mut self,
        _: &ToggleThreadHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.view {
            SidebarView::ThreadList => {
                self.show_archive(window, cx);
            }
            SidebarView::Archive(_) => self.show_thread_list(window, cx),
        }
    }

    fn show_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let side = match self.side(cx) {
            SidebarSide::Left => "left",
            SidebarSide::Right => "right",
        };
        telemetry::event!("Thread History Viewed", side = side);

        let Some(active_workspace) = self
            .multi_workspace
            .upgrade()
            .map(|w| w.read(cx).workspace().clone())
        else {
            return;
        };
        let Some(agent_panel) = active_workspace.read(cx).panel::<AgentPanel>(cx) else {
            return;
        };

        let agent_server_store = active_workspace
            .read(cx)
            .project()
            .read(cx)
            .agent_server_store()
            .downgrade();

        let agent_connection_store = agent_panel.read(cx).connection_store().downgrade();

        let archive_view = cx.new(|cx| {
            ThreadsArchiveView::new(
                active_workspace.downgrade(),
                agent_connection_store.clone(),
                agent_server_store.clone(),
                window,
                cx,
            )
        });

        let subscription = cx.subscribe_in(
            &archive_view,
            window,
            |this, _, event: &ThreadsArchiveViewEvent, window, cx| match event {
                ThreadsArchiveViewEvent::Close => {
                    this.show_thread_list(window, cx);
                }
                ThreadsArchiveViewEvent::Activate { thread } => {
                    this.open_thread_from_archive(thread.clone(), window, cx);
                }
                ThreadsArchiveViewEvent::CancelRestore { thread_id } => {
                    this.restoring_tasks.remove(thread_id);
                }
                ThreadsArchiveViewEvent::Import => {
                    this.show_thread_import_modal("thread_history", window, cx);
                }
                ThreadsArchiveViewEvent::NewThread => {
                    this.show_thread_list(window, cx);
                    if let Some(workspace) = this.active_workspace(cx) {
                        this.create_new_entry(&workspace, window, cx);
                    }
                }
            },
        );

        self._subscriptions.push(subscription);
        self.view = SidebarView::Archive(archive_view.clone());
        archive_view.update(cx, |view, cx| view.focus_filter_editor(window, cx));
        self.serialize(cx);
        cx.notify();
    }

    fn show_thread_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = SidebarView::ThreadList;
        self._subscriptions.clear();
        let handle = self.filter_editor.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        self.serialize(cx);
        cx.notify();
    }
}

fn render_import_onboarding_banner(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    button_label: impl Into<SharedString>,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_import: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let id: SharedString = id.into();
    let bg = cx.theme().colors().text_accent;

    v_flex()
        .min_w_0()
        .w_full()
        .p_2()
        .border_t_1()
        .border_color(cx.theme().colors().border)
        .bg(linear_gradient(
            360.,
            linear_color_stop(bg.opacity(0.06), 1.),
            linear_color_stop(bg.opacity(0.), 0.),
        ))
        .child(
            h_flex()
                .min_w_0()
                .w_full()
                .gap_1()
                .items_start()
                .justify_between()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(Label::new(title).size(LabelSize::Small)),
                )
                .child(
                    IconButton::new(
                        SharedString::from(format!("close-{id}-onboarding")),
                        IconName::Close,
                    )
                    .icon_size(IconSize::Small)
                    .on_click(on_dismiss),
                ),
        )
        .child(
            Label::new(description)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .mb_2(),
        )
        .child(
            Button::new(SharedString::from(format!("import-{id}")), button_label)
                .full_width()
                .style(ButtonStyle::OutlinedCustom(cx.theme().colors().border))
                .label_size(LabelSize::Small)
                .start_icon(
                    Icon::new(IconName::Download)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .on_click(on_import),
        )
}

impl WorkspaceSidebar for Sidebar {
    fn width(&self, _cx: &App) -> Pixels {
        if !self.activity_bar_expanded {
            CODING_ACTIVITY_BAR_WIDTH
        } else {
            self.width
        }
    }

    fn retains_project_group(
        &self,
        old_worktree_paths: &WorktreePaths,
        new_git_worktree_paths: &WorktreePaths,
        cx: &App,
    ) -> bool {
        let thread_store = ThreadMetadataStore::global(cx).read(cx);
        let terminal_store = TerminalThreadMetadataStore::global(cx).read(cx);
        let git_paths = |worktree_paths: &WorktreePaths| {
            legacy_delta_main_paths(worktree_paths)
                .unwrap_or_else(|| worktree_paths.main_worktree_path_list().clone())
        };
        let old_group_paths = old_worktree_paths.main_worktree_path_list();
        let old_folder_paths = old_worktree_paths.folder_path_list();
        let old_git_paths = old_folder_paths
            .ordered_paths()
            .map(|old_folder_path| {
                new_git_worktree_paths
                    .ordered_pairs()
                    .find(|(_, folder_path)| *folder_path == old_folder_path)
                    .map(|(git_main_path, _)| git_main_path.clone())
            })
            .collect::<Option<Vec<_>>>()
            .map(|git_main_paths| PathList::new(&git_main_paths))
            .unwrap_or_else(|| git_paths(old_worktree_paths));
        let repository_changed = old_git_paths != *new_git_worktree_paths.main_worktree_path_list();
        let stays_in_old_group = |worktree_paths: &WorktreePaths| {
            worktree_paths.folder_path_list() != old_folder_paths
                && (!repository_changed || git_paths(worktree_paths) != old_git_paths)
        };
        thread_store
            .entries_for_main_worktree_path(old_group_paths, None)
            .any(|thread| {
                stays_in_old_group(&thread.worktree_paths)
                    && (!thread.is_draft()
                        || agent_ui::draft_prompt_store::display_label_for_draft(
                            None,
                            thread.thread_id,
                            cx,
                        )
                        .is_some())
            })
            || terminal_store
                .entries_for_main_worktree_path(old_group_paths, None)
                .any(|terminal| stays_in_old_group(&terminal.worktree_paths))
    }

    fn set_width(&mut self, width: Option<Pixels>, cx: &mut Context<Self>) {
        // `None` is the reset gesture, which hands the width back to the setting.
        self.width_set_by_user = width.is_some();
        self.width = width
            .unwrap_or_else(|| AgentSettings::get_global(cx).threads_sidebar.default_width)
            .clamp(THREADS_LIST_MIN_WIDTH, THREADS_LIST_MAX_WIDTH);
        cx.notify();
    }

    fn has_notifications(&self, _cx: &App) -> bool {
        !self.contents.notified_threads.is_empty() || !self.contents.notified_terminals.is_empty()
    }

    fn is_threads_list_view_active(&self) -> bool {
        matches!(self.view, SidebarView::ThreadList)
    }

    fn side(&self, cx: &App) -> SidebarSide {
        AgentSettings::get_global(cx).sidebar_side()
    }

    fn prepare_for_focus(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.selection = None;
        cx.notify();
    }

    fn toggle_thread_switcher(
        &mut self,
        select_last: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_thread_switcher_impl(select_last, window, cx);
    }

    fn cycle_project(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_project_impl(forward, window, cx);
    }

    fn cycle_thread(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_thread_impl(forward, window, cx);
    }

    fn toggle_expanded_state(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.activity_bar_expanded = !self.activity_bar_expanded;
        if self.activity_bar_expanded {
            self.prepare_for_focus(window, cx);
            self.focus_handle.focus(window, cx);
        }
        self.serialize(cx);
        cx.notify();
        true
    }

    fn serialized_state(&self, _cx: &App) -> Option<String> {
        // Collapsed and expanded groups are owned by MultiWorkspace.
        let (collapsed_groups, expanded_groups) = self
            .multi_workspace
            .upgrade()
            .map(|_| {
                // Avoid duplicating MultiWorkspace state in sidebar JSON.
                (Vec::new(), Vec::new())
            })
            .unwrap_or_default();

        let serialized = SerializedSidebar {
            width: self.width_set_by_user.then(|| f32::from(self.width)),
            width_set_by_user: self.width_set_by_user,
            collapsed_groups,
            expanded_groups,
            space_labels: {
                let mut labels = self
                    .space_labels
                    .iter()
                    .map(|(workspace_id, label)| SerializedSpaceLabel {
                        workspace_id: Some(i64::from(*workspace_id)),
                        name: label.to_string(),
                    })
                    .collect::<Vec<_>>();
                labels.sort_by(|a, b| a.name.cmp(&b.name));
                labels
            },
            space_order: self
                .space_order
                .iter()
                .map(|workspace_id| i64::from(*workspace_id))
                .collect(),
            next_space_number: self.next_space_number,
            active_view: match self.view {
                SidebarView::ThreadList => SerializedSidebarView::ThreadList,
                SidebarView::Archive(_) => SerializedSidebarView::History,
            },
            activity_bar_expanded: self.activity_bar_expanded,
            grid_shortcuts: self.grid_shortcuts.clone(),
            hidden_grid_entry_ids: self.hidden_grid_entry_ids.clone(),
            thread_sort_mode: self.thread_sort_mode,
            manual_thread_order: self
                .manual_thread_order
                .iter()
                .copied()
                .take(MAX_SIDEBAR_MANUAL_THREAD_ORDER)
                .collect(),
            thread_icon_overrides: self
                .thread_icon_overrides
                .iter()
                .map(|(thread_id, icon)| SerializedThreadIconOverride {
                    thread_id: *thread_id,
                    icon: *icon,
                })
                .collect(),
        };
        serde_json::to_string(&serialized).ok()
    }

    fn restore_serialized_state(
        &mut self,
        state: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(serialized) = serde_json::from_str::<SerializedSidebar>(state).log_err() {
            // Legacy widths other than the old 300-pixel default imply a manual resize
            if let Some(width) = serialized
                .width
                .filter(|width| serialized.width_set_by_user || *width != 300.0)
            {
                self.width = px(width).clamp(THREADS_LIST_MIN_WIDTH, THREADS_LIST_MAX_WIDTH);
                self.width_set_by_user = true;
            }
            // collapsed_groups and expanded_groups are owned by MultiWorkspace.

            self.space_labels = serialized
                .space_labels
                .into_iter()
                .filter_map(|space| {
                    Some((
                        WorkspaceId::from_i64(space.workspace_id?),
                        SharedString::from(space.name),
                    ))
                })
                .collect();
            self.space_order = serialized
                .space_order
                .into_iter()
                .map(WorkspaceId::from_i64)
                .collect();
            self.next_space_number = serialized.next_space_number.max(1);
            self.activity_bar_expanded = serialized.activity_bar_expanded;
            self.grid_shortcuts = serialized
                .grid_shortcuts
                .into_iter()
                .take(MAX_SIDEBAR_GRID_SHORTCUTS)
                .collect();
            self.hidden_grid_entry_ids = serialized.hidden_grid_entry_ids;
            self.thread_sort_mode = serialized.thread_sort_mode;
            self.manual_thread_order = serialized
                .manual_thread_order
                .into_iter()
                .take(MAX_SIDEBAR_MANUAL_THREAD_ORDER)
                .collect();
            self.thread_icon_overrides = serialized
                .thread_icon_overrides
                .into_iter()
                .map(|override_entry| (override_entry.thread_id, override_entry.icon))
                .collect();
            if serialized.active_view == SerializedSidebarView::History {
                cx.defer_in(window, |this, window, cx| {
                    this.show_archive(window, cx);
                });
            }
        }
        cx.defer_in(window, |this, _window, cx| {
            this.sync_space_state(cx);
            cx.notify();
        });
    }
}

impl gpui::EventEmitter<workspace::SidebarEvent> for Sidebar {}

impl Focusable for Sidebar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _titlebar_height = ui::utils::platform_title_bar_height(window);
        let ui_font = theme_settings::setup_ui_font(window, cx);
        let use_activity_bar = !self.activity_bar_expanded;
        let sticky_header = (!use_activity_bar)
            .then(|| self.render_sticky_header(window, cx))
            .flatten();

        let color = cx.theme().colors();
        let bg = color.background.blend(color.panel_background);

        let no_open_projects = !self.contents.has_open_projects;
        let no_search_results = self.contents.entries.is_empty();
        let sidebar_width = if use_activity_bar {
            CODING_ACTIVITY_BAR_WIDTH
        } else {
            self.width
        };

        v_flex()
            .id("workspace-sidebar")
            .key_context(self.dispatch_context(window, cx))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::editor_move_down))
            .on_action(cx.listener(Self::editor_move_up))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::expand_selected_entry))
            .on_action(cx.listener(Self::collapse_selected_entry))
            .on_action(cx.listener(Self::toggle_selected_fold))
            .on_action(cx.listener(Self::fold_all))
            .on_action(cx.listener(Self::unfold_all))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::remove_selected_thread))
            .on_action(cx.listener(Self::archive_selected_thread))
            .on_action(cx.listener(Self::rename_selected_thread))
            .on_action(cx.listener(Self::new_thread_in_group))
            .on_action(cx.listener(Self::new_terminal_thread))
            .on_action(cx.listener(Self::toggle_archive))
            .on_action(cx.listener(Self::focus_sidebar_filter))
            .on_action(cx.listener(Self::on_toggle_thread_switcher))
            .on_action(cx.listener(Self::on_next_project))
            .on_action(cx.listener(Self::on_previous_project))
            .on_action(cx.listener(Self::on_next_thread))
            .on_action(cx.listener(Self::on_previous_thread))
            .on_action(cx.listener(|this, _: &OpenRecent, window, cx| {
                this.recent_projects_popover_handle.toggle(window, cx);
            }))
            .font(ui_font)
            .h_full()
            .w(sidebar_width)
            .map(|el| {
                let on_left = self.side(cx) == SidebarSide::Left;
                match window.window_decorations() {
                    Decorations::Server => el, // `el` already carries our `.h_full().w(sidebar_width)`,
                    // With client-side decorations the sidebar owns the window
                    // corners on its side, so round them like the title bar and
                    // status bar do. The sidebar is stretched 1px outwards over
                    // the window border on untiled edges (with compensating
                    // padding) so its rounded background lines up exactly with
                    // the window shape, avoiding a transparent gap in the
                    // rounded corners.
                    Decorations::Client { tiling, .. } => el
                        .absolute()
                        .top(if tiling.top { px(0.) } else { px(-1.) })
                        .bottom(if tiling.bottom { px(0.) } else { px(-1.) })
                        .when(!tiling.top, |el| el.pt_px())
                        .when(!tiling.bottom, |el| el.pb_px())
                        .map(|el| {
                            if on_left {
                                el.right(px(0.))
                                    .left(if tiling.left { px(0.) } else { px(-1.) })
                                    .when(!tiling.left, |el| el.pl(px(1.)))
                            } else {
                                el.left(px(0.))
                                    .right(if tiling.right { px(0.) } else { px(-1.) })
                                    .when(!tiling.right, |el| el.pr(px(1.)))
                            }
                        })
                        .when(on_left && !(tiling.top || tiling.left), |el| {
                            el.rounded_tl(CLIENT_SIDE_DECORATION_ROUNDING)
                        })
                        .when(on_left && !(tiling.bottom || tiling.left), |el| {
                            el.rounded_bl(CLIENT_SIDE_DECORATION_ROUNDING)
                        })
                        .when(!on_left && !(tiling.top || tiling.right), |el| {
                            el.rounded_tr(CLIENT_SIDE_DECORATION_ROUNDING)
                        })
                        .when(!on_left && !(tiling.bottom || tiling.right), |el| {
                            el.rounded_br(CLIENT_SIDE_DECORATION_ROUNDING)
                        }),
                }
            })
            .bg(bg)
            .when(self.side(cx) == SidebarSide::Left, |el| el.border_r_1())
            .when(self.side(cx) == SidebarSide::Right, |el| el.border_l_1())
            .border_color(color.border)
            .map(|this| {
                if use_activity_bar {
                    this.child(self.render_coding_activity_bar(window, cx))
                } else {
                    this.child(self.render_sidebar_header(no_open_projects, window, cx))
                        .map(|this| match &self.view {
                            SidebarView::ThreadList => this.map(|this| {
                                if no_open_projects {
                                    this.child(self.render_empty_state(cx))
                                } else {
                                    this.child(
                                        v_flex()
                                            .relative()
                                            .flex_1()
                                            .overflow_hidden()
                                            .child(
                                                list(
                                                    self.list_state.clone(),
                                                    cx.processor(Self::render_list_entry),
                                                )
                                                .flex_1()
                                                .size_full(),
                                            )
                                            .when(no_search_results, |this| {
                                                this.child(self.render_no_results(cx))
                                            })
                                            .when_some(sticky_header, |this, header| {
                                                this.child(header)
                                            })
                                            .custom_scrollbars(
                                                Scrollbars::new(ScrollAxes::Vertical)
                                                    .tracked_scroll_handle(&self.list_state),
                                                window,
                                                cx,
                                            ),
                                    )
                                }
                            }),
                            SidebarView::Archive(archive_view) => this.child(archive_view.clone()),
                        })
                        .map(|this| {
                            let show_acp = self.should_render_acp_import_onboarding(cx);
                            let show_cross_channel =
                                self.should_render_cross_channel_import_onboarding(cx);

                            let verbose = *self
                                .import_banners_use_verbose_labels
                                .get_or_insert(show_acp && show_cross_channel);

                            this.when(show_acp, |this| {
                                this.child(self.render_acp_import_onboarding(verbose, cx))
                            })
                            .when(show_cross_channel, |this| {
                                this.child(self.render_cross_channel_import_onboarding(verbose, cx))
                            })
                        })
                        .child(self.render_sidebar_bottom_bar(cx))
                }
            })
    }
}

fn all_thread_infos_for_workspace(
    workspace: &Entity<Workspace>,
    cx: &App,
) -> impl Iterator<Item = ActiveThreadInfo> {
    let Some(agent_panel) = workspace.read(cx).panel::<AgentPanel>(cx) else {
        return None.into_iter().flatten();
    };
    let agent_panel = agent_panel.read(cx);
    let threads = agent_panel
        .conversation_views()
        .into_iter()
        .filter_map(|conversation_view| {
            let is_waiting_for_input = conversation_view
                .read(cx)
                .root_thread_is_waiting_for_input(cx);
            let conversation_thread_id = conversation_view.read(cx).parent_id();
            let thread_view = conversation_view.read(cx).root_thread_view()?;
            let thread_view_ref = thread_view.read(cx);
            let thread = thread_view_ref.thread.read(cx);

            let icon = thread_view_ref.agent_icon;
            let icon_from_external_svg = thread_view_ref.agent_icon_from_external_svg.clone();
            let title = thread
                .title()
                .unwrap_or_else(|| DEFAULT_THREAD_TITLE.into());
            let is_title_generating = thread_view_ref
                .as_native_thread(cx)
                .is_some_and(|native_thread| native_thread.read(cx).is_generating_title());
            let session_id = thread.session_id().clone();
            let is_background = agent_panel.is_retained_thread(&conversation_thread_id);

            let status = if is_waiting_for_input {
                AgentThreadStatus::WaitingForConfirmation
            } else if thread.had_error() {
                AgentThreadStatus::Error
            } else {
                match thread.status() {
                    ThreadStatus::Unconfirmed => AgentThreadStatus::Unconfirmed,
                    ThreadStatus::Generating => AgentThreadStatus::Running,
                    ThreadStatus::Idle => AgentThreadStatus::Completed,
                }
            };

            let diff_stats = thread.action_log().read(cx).diff_stats(cx);

            Some(ActiveThreadInfo {
                session_id,
                title,
                status,
                icon,
                icon_from_external_svg,
                is_background,
                is_title_generating,
                diff_stats,
            })
        });

    Some(threads).into_iter().flatten()
}

pub fn dump_workspace_info(
    workspace: &mut Workspace,
    _: &DumpWorkspaceInfo,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<Workspace>,
) {
    use std::fmt::Write;

    let mut output = String::new();
    let this_entity = cx.entity();

    let multi_workspace = workspace.multi_workspace().and_then(|weak| weak.upgrade());
    let workspaces: Vec<gpui::Entity<Workspace>> = match &multi_workspace {
        Some(mw) => mw.read(cx).workspaces().cloned().collect(),
        None => vec![this_entity.clone()],
    };
    let active_workspace = multi_workspace
        .as_ref()
        .map(|mw| mw.read(cx).workspace().clone());

    writeln!(output, "MultiWorkspace: {} workspace(s)", workspaces.len()).ok();

    if let Some(mw) = &multi_workspace {
        let keys: Vec<_> = mw.read(cx).project_group_keys();
        writeln!(output, "Project group keys ({}):", keys.len()).ok();
        for key in keys {
            writeln!(output, "  - {key:?}").ok();
        }
    }

    writeln!(output).ok();

    for (index, ws) in workspaces.iter().enumerate() {
        let is_active = active_workspace.as_ref() == Some(ws);
        writeln!(
            output,
            "--- Workspace {index}{} ---",
            if is_active { " (active)" } else { "" }
        )
        .ok();

        // project_group_key_for_workspace internally reads the workspace,
        // so we can only call it for workspaces other than this_entity
        // (which is already being updated).
        if let Some(mw) = &multi_workspace {
            if *ws == this_entity {
                let workspace_key = workspace.project_group_key(cx);
                writeln!(output, "ProjectGroupKey: {workspace_key:?}").ok();
            } else {
                let effective_key = mw.read(cx).project_group_key_for_workspace(ws, cx);
                let workspace_key = ws.read(cx).project_group_key(cx);
                if effective_key != workspace_key {
                    writeln!(
                        output,
                        "ProjectGroupKey (multi_workspace): {effective_key:?}"
                    )
                    .ok();
                    writeln!(
                        output,
                        "ProjectGroupKey (workspace, DISAGREES): {workspace_key:?}"
                    )
                    .ok();
                } else {
                    writeln!(output, "ProjectGroupKey: {effective_key:?}").ok();
                }
            }
        } else {
            let workspace_key = workspace.project_group_key(cx);
            writeln!(output, "ProjectGroupKey: {workspace_key:?}").ok();
        }

        // The action handler is already inside an update on `this_entity`,
        // so we must avoid a nested read/update on that same entity.
        if *ws == this_entity {
            dump_single_workspace(workspace, &mut output, cx);
        } else {
            ws.read_with(cx, |ws, cx| {
                dump_single_workspace(ws, &mut output, cx);
            });
        }
    }

    let project = workspace.project().clone();
    cx.spawn_in(window, async move |_this, cx| {
        let buffer = project
            .update(cx, |project, cx| project.create_buffer(None, false, cx))
            .await?;

        buffer.update(cx, |buffer, cx| {
            buffer.set_text(output, cx);
        });

        let buffer = cx.new(|cx| {
            editor::MultiBuffer::singleton(buffer, cx).with_title("Workspace Info".into())
        });

        _this.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(
                Box::new(cx.new(|cx| {
                    let mut editor =
                        editor::Editor::for_multibuffer(buffer, Some(project.clone()), window, cx);
                    editor.set_read_only(true);
                    editor.set_should_serialize(false, cx);
                    editor.set_breadcrumb_header("Workspace Info".into());
                    editor
                })),
                None,
                true,
                window,
                cx,
            );
        })
    })
    .detach_and_log_err(cx);
}

fn dump_single_workspace(workspace: &Workspace, output: &mut String, cx: &gpui::App) {
    use std::fmt::Write;

    let workspace_db_id = workspace.database_id();
    match workspace_db_id {
        Some(id) => writeln!(output, "Workspace DB ID: {id:?}").ok(),
        None => writeln!(output, "Workspace DB ID: (none)").ok(),
    };

    let project = workspace.project().read(cx);

    let repos: Vec<_> = project
        .repositories(cx)
        .values()
        .map(|repo| repo.read(cx).snapshot())
        .collect();

    writeln!(output, "Worktrees:").ok();
    for worktree in project.worktrees(cx) {
        let worktree = worktree.read(cx);
        let abs_path = worktree.abs_path();
        let visible = worktree.is_visible();

        let repo_info = repos
            .iter()
            .find(|snapshot| abs_path.starts_with(&*snapshot.work_directory_abs_path));

        let is_linked = repo_info.map(|s| s.is_linked_worktree()).unwrap_or(false);
        let main_worktree_path = repo_info.and_then(|s| s.main_worktree_abs_path());
        let branch = repo_info.and_then(|s| s.branch.as_ref().map(|b| b.ref_name.clone()));

        write!(output, "  - {}", abs_path.display()).ok();
        if !visible {
            write!(output, " (hidden)").ok();
        }
        if let Some(branch) = &branch {
            write!(output, " [branch: {branch}]").ok();
        }
        if is_linked {
            if let Some(main_worktree_path) = main_worktree_path {
                write!(
                    output,
                    " [linked worktree -> {}]",
                    main_worktree_path.display()
                )
                .ok();
            } else {
                write!(output, " [linked worktree]").ok();
            }
        }
        writeln!(output).ok();
    }

    if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
        let panel = panel.read(cx);

        let panel_workspace_id = panel.workspace_id();
        if panel_workspace_id != workspace_db_id {
            writeln!(
                output,
                "  \u{26a0} workspace ID mismatch! panel has {panel_workspace_id:?}, workspace has {workspace_db_id:?}"
            )
            .ok();
        }

        if let Some(thread) = panel.active_agent_thread(cx) {
            let thread = thread.read(cx);
            let title = thread.title().unwrap_or_else(|| "(untitled)".into());
            let session_id = thread.session_id();
            let status = match thread.status() {
                ThreadStatus::Unconfirmed => "unconfirmed",
                ThreadStatus::Idle => "idle",
                ThreadStatus::Generating => "generating",
            };
            let entry_count = thread.entries().len();
            write!(output, "Active thread: {title} (session: {session_id})").ok();
            write!(output, " [{status}, {entry_count} entries").ok();
            if panel
                .active_conversation_view()
                .is_some_and(|conversation_view| {
                    conversation_view
                        .read(cx)
                        .root_thread_is_waiting_for_input(cx)
                })
            {
                write!(output, ", awaiting confirmation").ok();
            }
            writeln!(output, "]").ok();
        } else {
            writeln!(output, "Active thread: (none)").ok();
        }

        let background_threads = panel.retained_threads();
        if !background_threads.is_empty() {
            writeln!(
                output,
                "Background threads ({}): ",
                background_threads.len()
            )
            .ok();
            for (session_id, conversation_view) in background_threads {
                if let Some(thread_view) = conversation_view.read(cx).root_thread_view() {
                    let thread = thread_view.read(cx).thread.read(cx);
                    let title = thread.title().unwrap_or_else(|| "(untitled)".into());
                    let status = match thread.status() {
                        ThreadStatus::Unconfirmed => "unconfirmed",
                        ThreadStatus::Idle => "idle",
                        ThreadStatus::Generating => "generating",
                    };
                    let entry_count = thread.entries().len();
                    write!(output, "  - {title} (thread: {session_id:?})").ok();
                    write!(output, " [{status}, {entry_count} entries").ok();
                    if conversation_view
                        .read(cx)
                        .root_thread_is_waiting_for_input(cx)
                    {
                        write!(output, ", awaiting confirmation").ok();
                    }
                    writeln!(output, "]").ok();
                } else {
                    writeln!(output, "  - (not connected) (thread: {session_id:?})").ok();
                }
            }
        }
    } else {
        writeln!(output, "Agent panel: not loaded").ok();
    }

    writeln!(output).ok();
}
