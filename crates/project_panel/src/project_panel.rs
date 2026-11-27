mod disk_tree;
mod media_preview;
mod operation_status;
pub mod project_panel_settings;
mod storage;
mod storage_roots;
mod storage_roots_view;
mod undo;
mod utils;

use anyhow::{Context as _, Result};
use client::{ErrorCode, ErrorExt};
use collections::{BTreeSet, HashMap, hash_map};
use editor::{
    Editor, EditorEvent, MultiBufferOffset,
    items::{
        entry_diagnostic_aware_icon_decoration_and_color,
        entry_diagnostic_aware_icon_name_and_color, entry_git_aware_label_color,
    },
};
use file_icons::FileIcons;
use fs::TrashId;
use git::status::GitSummary;
use git_ui_core::file_diff_view::FileDiffView;
use gpui::{
    Action, Anchor, AnyElement, App, AsyncWindowContext, Bounds,
    ClipboardEntry as GpuiClipboardEntry, ClipboardItem, Context, CursorStyle, DismissEvent, Div,
    DragMoveEvent, Entity, EventEmitter, ExternalDragPayload, ExternalPaths, FileDragPaths,
    FileDropEvent, FocusHandle, FocusOutEvent, Focusable, FontWeight, Hsla, InteractiveElement,
    KeyContext, ListHorizontalSizingBehavior, ListSizingBehavior, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    PathPromptOptions, Pixels, Point, PromptLevel, Render, ScrollHandle, ScrollStrategy, Stateful,
    Styled, Subscription, Task, UniformListDecoration, UniformListScrollHandle, WeakEntity, Window,
    actions, anchored, deferred, div, hsla, linear_color_stop, linear_gradient, point, px, size,
    transparent_white, uniform_list,
};
use itertools::Itertools;
use language::DiagnosticSeverity;
use markdown_preview::markdown_preview_view::MarkdownPreviewView;
use menu::{Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use notifications::status_toast::StatusToast;
use project::{
    Entry, EntryKind, Fs, GitEntry, GitEntryRef, GitTraversal, Project, ProjectEntryId,
    ProjectPath, Worktree, WorktreeId,
    git_store::{GitStoreEvent, RepositoryEvent, git_traversal::ChildEntriesGitIter},
    project_settings::GoToDiagnosticSeverityFilter,
};
use project_panel_settings::ProjectPanelSettings;
use rayon::slice::ParallelSliceMut;
use schemars::JsonSchema;
use serde::Deserialize;
use settings::{
    DockSide, ProjectPanelEntrySpacing, Settings, SettingsStore, ShowDiagnostics, ShowIndentGuides,
    update_settings_file,
};
use smallvec::SmallVec;
use std::{
    any::TypeId,
    cell::{Cell, OnceCell, RefCell},
    cmp,
    collections::HashSet,
    ops::{Neg, Range},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use svg_preview::svg_preview_view::SvgPreviewView;
use theme_settings::ThemeSettings;
use ui::{
    ButtonStyle, Chip, Color, ContextMenu, DecoratedIcon, Divider, Icon, IconButton,
    IconButtonShape, IconDecoration, IconDecorationKind, IndentGuideColors, IndentGuideLayout,
    Indicator, KeyBinding, Label, LabelSize, ListHeader, ListItem, ListItemSpacing, PopoverMenu,
    ProjectEmptyState, ScrollAxes, ScrollableHandle, Scrollbars, StickyCandidate, Tooltip,
    WithScrollbar, prelude::*, v_flex,
};
use util::{
    ResultExt, TryFutureExt,
    markdown::MarkdownInlineCode,
    maybe,
    paths::{PathExt, PathStyle, compare_paths},
    rel_path::{RelPath, RelPathBuf},
};
use workspace::{
    DraggedSelection, OpenInTerminal, OpenMode, OpenOptions, OpenVisible, PreviewTabsSettings,
    SelectedEntry, SplitDirection, ToggleFileFinder, ToggleProjectSymbols, Workspace,
    WorkspaceSettings, copy_file_permalink,
    dock::{DockPosition, Panel, PanelEvent, side_panel_header_controls},
    focus_follows_mouse::FocusFollowsMouse as _,
    notifications::{DetachAndPromptErr, NotifyResultExt, NotifyTaskExt},
    open_file_permalink,
};
use worktree::{ChildEntriesOptions, CreatedEntry};
use zed_actions::{
    project_panel::{Toggle, ToggleDiskTree, ToggleFocus, ToggleStorageDetails},
    workspace::OpenWithSystem,
};

use crate::{
    disk_tree::model::Direction,
    project_panel_settings::ProjectPanelScrollbarProxy,
    undo::{Change, UndoManager, already_exists_error, project_path_display},
};
use storage::StorageSortMode;

const PROJECT_PANEL_KEY: &str = "ProjectPanel";
const NEW_ENTRY_ID: ProjectEntryId = ProjectEntryId::MAX;
const MAX_PROJECT_PANEL_VISIBLE_WORKTREES: usize = 256;
const MAX_PROJECT_PANEL_VISIBLE_ENTRIES: usize = 200_000;
const MAX_PROJECT_PANEL_VISIBLE_ENTRIES_PER_WORKTREE: usize = 50_000;
const MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE: usize = 50_000;
const MAX_PROJECT_PANEL_SELECTION_RANGE_ENTRIES: usize = 20_000;
const MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES: usize = 4_096;
const MAX_PROJECT_PANEL_MARQUEE_SELECTION_ENTRIES: usize = 20_000;
const PROJECT_PANEL_MARQUEE_MIN_DRAG_DISTANCE: Pixels = px(4.);
const PROJECT_PANEL_MARQUEE_AUTOSCROLL_TICK: Duration = Duration::from_millis(16);
const PROJECT_PANEL_MARQUEE_AUTOSCROLL_FAST_EDGE: f32 = 0.05;
const PROJECT_PANEL_MARQUEE_AUTOSCROLL_SLOW_EDGE: f32 = 0.15;
const MAX_PROJECT_PANEL_EXTERNAL_DROP_PATHS: usize = 4_096;
const MAX_PROJECT_PANEL_DOWNLOAD_FILES: usize = 10_000;
const MAX_PROJECT_PANEL_STICKY_PARENTS: usize = 128;
const MAX_PROJECT_PANEL_SIBLING_ENTRIES: usize = 20_000;
const MAX_PROJECT_PANEL_BACKGROUND_MEDIA_PREVIEW_FOLDERS: usize = 256;
const MAX_PROJECT_PANEL_BACKGROUND_FOLDER_STORAGE_DIRS: usize = 4_096;
const MAX_PROJECT_PANEL_FOLDER_STORAGE_SUMMARY_CACHE: usize = 4_096;
const MAX_PROJECT_PANEL_FOLDER_STORAGE_CHILD_FILES: usize = 512;
const PROJECT_PANEL_STORAGE_ROOT_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
fn project_panel_cap_hit(boundary: &'static str, cap: usize) {
    telemetry::event!(
        "Project Panel Materialization Capped",
        boundary = boundary,
        cap = cap as u64
    );
}

fn push_project_panel_expanded_dir(
    expanded_dir_ids: &mut Vec<ProjectEntryId>,
    entry_id: ProjectEntryId,
) -> bool {
    match expanded_dir_ids.binary_search(&entry_id) {
        Ok(_) => true,
        Err(ix) => {
            if expanded_dir_ids.len() >= MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE {
                project_panel_cap_hit(
                    "expanded-dir-ids",
                    MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE,
                );
                return false;
            }
            expanded_dir_ids.insert(ix, entry_id);
            true
        }
    }
}

fn cap_project_panel_entry_set(
    entries: BTreeSet<SelectedEntry>,
    boundary: &'static str,
) -> Option<BTreeSet<SelectedEntry>> {
    if entries.len() > MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES {
        project_panel_cap_hit(boundary, MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES);
        None
    } else {
        Some(entries)
    }
}

struct VisibleEntriesForWorktree {
    worktree_id: WorktreeId,
    entries: Vec<GitEntry>,
    index: OnceCell<HashSet<Arc<RelPath>>>,
}

/// Which storage surface the panel's storage area is showing.
///
/// One user-visible choice. It is derived from two `bool` fields rather than
/// stored, because `storage_details_visible` is pinned by name, type and default
/// in `script/dx-project-panel-source.test.ts:891-908`; see
/// `ProjectPanel::storage_surface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageSurface {
    /// The treemap: a mosaic of the storage root.
    Treemap,
    /// The largest-folders drilldown list.
    Details,
}

#[derive(Clone, Copy)]
enum DxExplorerSourceKind {
    Empty,
    LocalWorkspace,
    WslWorkspace,
    RemoteWorkspace,
    ReadOnlyWorkspace,
}

impl DxExplorerSourceKind {
    fn from_project(project: &Project, cx: &App) -> Self {
        if project.is_read_only(cx) {
            Self::ReadOnlyWorkspace
        } else if project.is_via_wsl_with_host_interop(cx) {
            Self::WslWorkspace
        } else if project.is_remote() {
            Self::RemoteWorkspace
        } else {
            Self::LocalWorkspace
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Empty => "No project",
            Self::LocalWorkspace => "Local",
            Self::WslWorkspace => "WSL",
            Self::RemoteWorkspace => "Remote",
            Self::ReadOnlyWorkspace => "Read-only",
        }
    }
}

#[derive(Clone, Copy)]
struct DxExplorerSummary {
    source_kind: DxExplorerSourceKind,
    worktree_count: usize,
    visible_entry_count: usize,
    skipped_entry_count: usize,
    visible_file_count: usize,
    visible_folder_count: usize,
    visible_file_bytes: u64,
    expanded_dir_count: usize,
    cached_media_folder_count: usize,
    cached_media_item_count: usize,
}

#[derive(Clone, Copy, Default)]
struct DxExplorerVisibleSummary {
    entry_count: usize,
    skipped_entry_count: usize,
    file_count: usize,
    folder_count: usize,
    file_bytes: u64,
}

impl DxExplorerVisibleSummary {
    fn record_entry(&mut self, entry: &Entry) {
        self.record_entry_kind(entry.kind, entry.size);
    }

    fn record_entry_kind(&mut self, kind: EntryKind, size: u64) {
        self.entry_count += 1;
        if kind.is_file() {
            self.file_count += 1;
            self.file_bytes = self.file_bytes.saturating_add(size);
        } else if kind.is_dir() {
            self.folder_count += 1;
        }
    }

    fn record_skipped_entry(&mut self) {
        self.skipped_entry_count += 1;
    }
}

struct State {
    last_worktree_root_id: Option<ProjectEntryId>,
    /// Maps from leaf project entry ID to the currently selected ancestor.
    /// Relevant only for auto-fold dirs, where a single project panel entry may actually consist of several
    /// project entries (and all non-leaf nodes are guaranteed to be directories).
    ancestors: HashMap<ProjectEntryId, FoldedAncestors>,
    visible_entries: Vec<VisibleEntriesForWorktree>,
    /// Directories known to show no rows when expanded, from the same snapshot as
    /// `visible_entries`.
    empty_dir_ids: HashSet<ProjectEntryId>,
    max_width_item_index: Option<usize>,
    edit_state: Option<EditState>,
    temporarily_unfolded_pending_state: Option<TemporaryUnfoldedPendingState>,
    unfolded_dir_ids: HashSet<ProjectEntryId>,
    expanded_dir_ids: HashMap<WorktreeId, Vec<ProjectEntryId>>,
    dx_explorer_visible_summary: DxExplorerVisibleSummary,
    dx_explorer_storage_overview: storage::StorageOverview,
    dx_explorer_storage_drilldown: Vec<storage::StorageFolderItem>,
}

impl State {
    fn is_unfolded(&self, entry_id: &ProjectEntryId) -> bool {
        self.unfolded_dir_ids.contains(entry_id)
            || self.edit_state.as_ref().map_or(false, |edit_state| {
                edit_state.temporarily_unfolded == Some(*entry_id)
            })
    }

    fn derive(old: &Self) -> Self {
        Self {
            last_worktree_root_id: None,
            ancestors: Default::default(),
            visible_entries: Default::default(),
            empty_dir_ids: Default::default(),
            max_width_item_index: None,
            edit_state: old.edit_state.clone(),
            temporarily_unfolded_pending_state: None,
            unfolded_dir_ids: old.unfolded_dir_ids.clone(),
            expanded_dir_ids: old.expanded_dir_ids.clone(),
            dx_explorer_visible_summary: Default::default(),
            dx_explorer_storage_overview: Default::default(),
            dx_explorer_storage_drilldown: Vec::new(),
        }
    }
}

pub struct ProjectPanel {
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    // An update loop that keeps incrementing/decrementing scroll offset while there is a dragged entry that's
    // hovered over the start/end of a list.
    hover_scroll_task: Option<Task<()>>,
    rendered_entries_len: usize,
    folded_directory_drag_target: Option<FoldedDirectoryDragTarget>,
    drag_target_entry: Option<DragTarget>,
    marked_entries: Vec<SelectedEntry>,
    selection: Option<SelectedEntry>,
    marquee_selection: Option<ProjectPanelMarqueeSelection>,
    marquee_layout: Rc<RefCell<Option<ProjectPanelMarqueeLayout>>>,
    context_menu: Option<DeployedContextMenu>,
    filename_editor: Entity<Editor>,
    clipboard: Option<ClipboardEntry>,
    _dragged_entry_destination: Option<Arc<Path>>,
    workspace: WeakEntity<Workspace>,
    diagnostics: HashMap<(WorktreeId, Arc<RelPath>), DiagnosticSeverity>,
    diagnostic_counts: HashMap<(WorktreeId, Arc<RelPath>), DiagnosticCount>,
    diagnostic_summary_update: Task<()>,
    // We keep track of the mouse down state on entries so we don't flash the UI
    // in case a user clicks to open a file.
    mouse_down: bool,
    hover_expand_task: Option<Task<()>>,
    previous_drag_position: Option<Point<Pixels>>,
    folder_storage_summaries:
        RefCell<HashMap<(WorktreeId, ProjectEntryId), storage::FolderStorageSummary>>,
    folder_storage_cache_generation: Cell<u64>,
    storage_root_shortcuts: Vec<storage_roots::StorageRootShortcut>,
    storage_root_refresh_generation: Cell<u64>,
    storage_root_refresh_requested_at: Cell<Option<Instant>>,
    storage_root_refresh_task: Task<()>,
    storage_sort_mode: storage::StorageSortMode,
    storage_details_visible: bool,
    /// The disk-tree sibling of `storage_details_visible`. Together they are one
    /// user-visible choice, resolved by `storage_surface()`. Built lazily: the
    /// treemap's first scan walks a volume, so a user who never opens it must not
    /// pay for it.
    disk_tree_visible: bool,
    disk_tree: Option<disk_tree::model::DiskTree>,
    /// The Media accordion's expanded state. Independent of the storage
    /// surfaces: this is the header of the media shelf, which owns its own
    /// `Disclosure`. Defaults to collapsed so the panel opens on the file tree.
    media_expanded: bool,
    /// The media shelf's own horizontal scroll handle, so scrolling the avatar
    /// strip never disturbs the file tree's scroll offset.
    media_scroll_handle: ScrollHandle,
    generated_media_metadata:
        RefCell<HashMap<(WorktreeId, ProjectEntryId), media_preview::GeneratedMediaMetadataIndex>>,
    media_metadata_generation_tasks: RefCell<HashMap<(WorktreeId, ProjectEntryId), Task<()>>>,
    folder_media_previews:
        RefCell<HashMap<(WorktreeId, ProjectEntryId), Option<media_preview::FolderMediaPreview>>>,
    media_preview_cache_generation: Cell<u64>,
    sticky_items_count: usize,
    last_reported_update: Instant,
    update_visible_entries_task: UpdateVisibleEntriesTask,
    undo_manager: UndoManager,
    state: State,
}

struct UpdateVisibleEntriesTask {
    _visible_entries_task: Task<()>,
    focus_filename_editor: bool,
    autoscroll: bool,
}

#[derive(Debug)]
struct TemporaryUnfoldedPendingState {
    previously_focused_leaf_entry: SelectedEntry,
    temporarily_unfolded_active_entry_id: ProjectEntryId,
}

impl Default for UpdateVisibleEntriesTask {
    fn default() -> Self {
        UpdateVisibleEntriesTask {
            _visible_entries_task: Task::ready(()),
            focus_filename_editor: Default::default(),
            autoscroll: Default::default(),
        }
    }
}

/// Where a context menu should appear when it is deployed.
#[derive(Copy, Clone, Debug, PartialEq)]
enum ContextMenuPlacement {
    /// Slightly offset from the given mouse position, e.g. for a right click.
    AtMouse(Point<Pixels>),
    /// Next to the row of the entry the menu is deployed for, e.g. when opened from the keyboard.
    AtEntry,
}

const CONTEXT_MENU_KEYBOARD_OFFSET: Point<Pixels> = point(px(2.), px(2.));

struct DeployedContextMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    /// Which corner of the menu is placed at `position`, determining the direction the menu opens
    /// in. When `None`, the menu is placed like any other anchored element.
    anchor: Option<Anchor>,
    _subscription: Subscription,
}

enum DragTarget {
    /// Dragging on an entry
    Entry {
        /// The entry currently under the mouse cursor during a drag operation
        entry_id: ProjectEntryId,
        /// Highlight this entry along with all of its children
        highlight_entry_id: ProjectEntryId,
    },
    /// Dragging on background
    Background,
}

#[derive(Copy, Clone, Debug, PartialEq)]
struct FoldedDirectoryDragTarget {
    entry_id: ProjectEntryId,
    index: usize,
    /// Whether we are dragging over the delimiter rather than the component itself.
    is_delimiter_target: bool,
}

#[derive(Clone, Debug)]
struct ProjectPanelMarqueeSelection {
    anchor: Point<Pixels>,
    current: Point<Pixels>,
    base_selection: Option<SelectedEntry>,
    base_marked_entries: Vec<SelectedEntry>,
    additive: bool,
    active: bool,
}

#[derive(Clone, Debug)]
struct ProjectPanelMarqueeLayout {
    visible_range: Range<usize>,
    bounds: Bounds<Pixels>,
    item_height: Pixels,
    item_count: usize,
}

#[derive(Clone)]
struct ProjectPanelMarqueeDecoration {
    layout: Rc<RefCell<Option<ProjectPanelMarqueeLayout>>>,
    selection: Option<ProjectPanelMarqueeSelection>,
}

#[derive(Clone, Debug)]
enum ValidationState {
    None,
    Warning(String),
    Error(String),
}

#[derive(Clone, Debug)]
struct EditState {
    worktree_id: WorktreeId,
    entry_id: ProjectEntryId,
    leaf_entry_id: Option<ProjectEntryId>,
    is_dir: bool,
    depth: usize,
    processing_filename: Option<Arc<RelPath>>,
    previously_focused: Option<SelectedEntry>,
    validation_state: ValidationState,
    temporarily_unfolded: Option<ProjectEntryId>,
}

impl EditState {
    fn is_new_entry(&self) -> bool {
        self.leaf_entry_id.is_none()
    }
}

#[derive(Clone, Debug)]
enum ClipboardEntry {
    Copied(BTreeSet<SelectedEntry>),
    Cut(BTreeSet<SelectedEntry>),
}

#[derive(Clone, Copy)]
enum EntryTransferOperation {
    Copy,
    Move,
}

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
struct DiagnosticCount {
    error_count: usize,
    warning_count: usize,
}

impl DiagnosticCount {
    fn capped_error_count(&self) -> String {
        Self::capped_count(self.error_count)
    }

    fn capped_warning_count(&self) -> String {
        Self::capped_count(self.warning_count)
    }

    fn capped_count(count: usize) -> String {
        if count > 99 {
            "99+".to_string()
        } else {
            count.to_string()
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct EntryDetails {
    filename: String,
    size: u64,
    folder_storage_summary: Option<storage::FolderStorageSummary>,
    media_preview: Option<media_preview::FolderMediaPreview>,
    chevron: Option<SharedString>,
    icon: Option<SharedString>,
    path: Arc<RelPath>,
    absolute_path: PathBuf,
    depth: usize,
    kind: EntryKind,
    is_ignored: bool,
    is_expanded: bool,
    is_selected: bool,
    is_marked: bool,
    is_editing: bool,
    is_processing: bool,
    is_cut: bool,
    sticky: Option<StickyDetails>,
    filename_text_color: Color,
    diagnostic_severity: Option<DiagnosticSeverity>,
    diagnostic_mark: Option<DiagnosticMark>,
    reserves_chevron_slot: bool,
    diagnostic_count: Option<DiagnosticCount>,
    git_status: GitSummary,
    is_private: bool,
    worktree_id: WorktreeId,
    canonical_path: Option<Arc<Path>>,
}

#[derive(Debug, Clone)]
struct ActiveMediaFolder {
    worktree_id: WorktreeId,
    entry_id: ProjectEntryId,
    selected_media_entry_id: Option<ProjectEntryId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaShelfNavigationDirection {
    Previous,
    Next,
}

/// The glyph a row's diagnostic mark decorates, and the shape of that mark.
///
/// A row has one indicator slot, so the mark decorates whichever glyph already fills
/// it rather than claiming a slot of its own. `Standalone` covers rows that draw no
/// glyph at all.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum DiagnosticMark {
    OnIcon(IconDecorationKind),
    OnChevron(IconDecorationKind),
    Standalone(IconName),
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct StickyDetails {
    sticky_index: usize,
}

/// Permanently deletes the selected file or directory.
#[derive(PartialEq, Clone, Default, Debug, Deserialize, JsonSchema, Action)]
#[action(namespace = project_panel)]
#[serde(deny_unknown_fields)]
struct Delete {
    #[serde(default)]
    pub skip_prompt: bool,
}

/// Moves the selected file or directory to the system trash.
#[derive(PartialEq, Clone, Default, Debug, Deserialize, JsonSchema, Action)]
#[action(namespace = project_panel)]
#[serde(deny_unknown_fields)]
struct Trash {
    #[serde(default)]
    pub skip_prompt: bool,
}

/// Selects the next entry with diagnostics.
#[derive(PartialEq, Clone, Default, Debug, Deserialize, JsonSchema, Action)]
#[action(namespace = project_panel)]
#[serde(deny_unknown_fields)]
struct SelectNextDiagnostic {
    #[serde(default)]
    pub severity: GoToDiagnosticSeverityFilter,
}

/// Selects the previous entry with diagnostics.
#[derive(PartialEq, Clone, Default, Debug, Deserialize, JsonSchema, Action)]
#[action(namespace = project_panel)]
#[serde(deny_unknown_fields)]
struct SelectPrevDiagnostic {
    #[serde(default)]
    pub severity: GoToDiagnosticSeverityFilter,
}

actions!(
    project_panel,
    [
        /// Expands the selected entry in the project tree.
        ExpandSelectedEntry,
        /// Collapses the selected entry in the project tree.
        CollapseSelectedEntry,
        /// Collapses the selected entry and its children in the project tree.
        CollapseSelectedEntryAndChildren,
        /// Expands the selected entry and its children in the project tree.
        ExpandSelectedEntryAndChildren,
        /// Collapses all entries in the project tree.
        CollapseAllEntries,
        /// Expands all entries in the project tree.
        ExpandAllEntries,
        /// Creates a new directory.
        NewDirectory,
        /// Creates a new file.
        NewFile,
        /// Copies the selected file or directory.
        Copy,
        /// Duplicates the selected file or directory.
        Duplicate,
        /// Reveals the selected item in the system file manager.
        RevealInFileManager,
        /// Removes the selected folder from the project.
        RemoveFromProject,
        /// Cuts the selected file or directory.
        Cut,
        /// Pastes the previously cut or copied item.
        Paste,
        /// Downloads the selected remote file
        DownloadFromRemote,
        /// Renames the selected file or directory.
        Rename,
        /// Opens the selected file in the editor.
        Open,
        /// Opens the selected file in a permanent tab.
        OpenPermanent,
        /// Opens the selected file in a vertical split.
        OpenSplitVertical,
        /// Opens the selected file in a horizontal split.
        OpenSplitHorizontal,
        /// Toggles visibility of git-ignored files.
        ToggleHideGitIgnore,
        /// Toggles visibility of hidden files.
        ToggleHideHidden,
        /// Starts a new search in the selected directory.
        NewSearchInDirectory,
        /// Unfolds the selected directory.
        UnfoldDirectory,
        /// Folds the selected directory.
        FoldDirectory,
        /// Scroll half a page upwards
        ScrollUp,
        /// Scroll half a page downwards
        ScrollDown,
        /// Scroll until the cursor displays at the center
        ScrollCursorCenter,
        /// Scroll until the cursor displays at the top
        ScrollCursorTop,
        /// Scroll until the cursor displays at the bottom
        ScrollCursorBottom,
        /// Selects the parent directory.
        SelectParent,
        /// Selects the next entry with git changes.
        SelectNextGitEntry,
        /// Selects the previous entry with git changes.
        SelectPrevGitEntry,
        /// Selects the next directory.
        SelectNextDirectory,
        /// Selects the previous directory.
        SelectPrevDirectory,
        /// Opens a diff view to compare two marked files.
        CompareMarkedFiles,
        /// Undoes the last file operation.
        Undo,
        /// Redoes the last undone file operation.
        Redo,
        /// Opens a markdown preview for the selected file.
        OpenMarkdownPreview,
        /// Opens the context menu for the selected entry.
        OpenContextMenu,
        /// Opens an SVG preview for the selected file.
        OpenSvgPreview,
    ]
);

#[derive(Clone, Debug, Default)]
struct FoldedAncestors {
    current_ancestor_depth: usize,
    ancestors: Vec<ProjectEntryId>,
}

impl FoldedAncestors {
    fn max_ancestor_depth(&self) -> usize {
        self.ancestors.len()
    }

    /// Note: This returns None for last item in ancestors list
    fn active_ancestor(&self) -> Option<ProjectEntryId> {
        if self.current_ancestor_depth == 0 {
            return None;
        }
        self.ancestors.get(self.current_ancestor_depth).copied()
    }

    fn active_index(&self) -> usize {
        self.max_ancestor_depth()
            .saturating_sub(1)
            .saturating_sub(self.current_ancestor_depth)
    }

    fn set_active_index(&mut self, index: usize) -> bool {
        let new_depth = self
            .max_ancestor_depth()
            .saturating_sub(1)
            .saturating_sub(index);
        if self.current_ancestor_depth != new_depth {
            self.current_ancestor_depth = new_depth;
            true
        } else {
            false
        }
    }

    fn active_component(&self, file_name: &str) -> Option<String> {
        Path::new(file_name)
            .components()
            .nth(self.active_index())
            .map(|comp| comp.as_os_str().to_string_lossy().into_owned())
    }
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<ProjectPanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &Toggle, window, cx| {
            if !workspace.toggle_panel_focus::<ProjectPanel>(window, cx) {
                workspace.close_panel::<ProjectPanel>(window, cx);
            }
        });

        workspace.register_action(|workspace, _: &ToggleHideGitIgnore, _, cx| {
            let fs = workspace.app_state().fs.clone();
            update_settings_file(fs, cx, move |setting, _| {
                setting.project_panel.get_or_insert_default().hide_gitignore = Some(
                    !setting
                        .project_panel
                        .get_or_insert_default()
                        .hide_gitignore
                        .unwrap_or(false),
                );
            })
        });

        workspace.register_action(|workspace, _: &ToggleHideHidden, _, cx| {
            let fs = workspace.app_state().fs.clone();
            update_settings_file(fs, cx, move |setting, _| {
                setting.project_panel.get_or_insert_default().hide_hidden = Some(
                    !setting
                        .project_panel
                        .get_or_insert_default()
                        .hide_hidden
                        .unwrap_or(false),
                );
            })
        });

        workspace.register_action(|workspace, action: &CollapseAllEntries, window, cx| {
            if let Some(panel) = workspace.panel::<ProjectPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.collapse_all_entries(action, window, cx);
                });
            }
        });

        workspace.register_action(|workspace, action: &ExpandAllEntries, window, cx| {
            if let Some(panel) = workspace.panel::<ProjectPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.expand_all_entries(action, window, cx);
                });
            }
        });

        workspace.register_action(|workspace, action: &Rename, window, cx| {
            workspace.open_panel::<ProjectPanel>(window, cx);
            if let Some(panel) = workspace.panel::<ProjectPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    if let Some(first_marked) = panel.marked_entries.first() {
                        let first_marked = *first_marked;
                        panel.marked_entries.clear();
                        panel.selection = Some(first_marked);
                    }
                    panel.rename(action, window, cx);
                });
            }
        });

        workspace.register_action(|workspace, action: &Duplicate, window, cx| {
            workspace.open_panel::<ProjectPanel>(window, cx);
            if let Some(panel) = workspace.panel::<ProjectPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.duplicate(action, window, cx);
                });
            }
        });

        workspace.register_action(|workspace, action: &Delete, window, cx| {
            if let Some(panel) = workspace.panel::<ProjectPanel>(cx) {
                panel.update(cx, |panel, cx| panel.delete(action, window, cx));
            }
        });

        // Forwards `git::FileHistory` to the file history opener installed by
        // `git_ui` when the project panel is the focused source of selection.
        // Lives here (and not in `git_ui`) so that `git_ui` does not need to
        // depend on `project_panel`, which would create a dependency cycle.
        workspace.register_action_renderer(|div, workspace, window, cx| {
            let Some(panel) = workspace.panel::<ProjectPanel>(cx) else {
                return div;
            };
            if !panel.read(cx).focus_handle(cx).contains_focused(window, cx) {
                return div;
            }
            if panel.read(cx).selected_entry_project_path(cx).is_none() {
                return div;
            }
            let workspace = workspace.weak_handle();
            div.capture_action(move |_: &git::FileHistory, window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        let Some(panel) = workspace.panel::<ProjectPanel>(cx) else {
                            return;
                        };
                        let Some(project_path) = panel.read(cx).selected_entry_project_path(cx)
                        else {
                            return;
                        };
                        git_ui_core::open_file_history(workspace, &project_path, window, cx);
                    })
                    .log_err();
                cx.stop_propagation();
            })
        });
    })
    .detach();
}

#[derive(Debug)]
pub enum Event {
    OpenedEntry {
        entry_id: ProjectEntryId,
        focus_opened_item: bool,
        allow_preview: bool,
    },
    SplitEntry {
        entry_id: ProjectEntryId,
        allow_preview: bool,
        split_direction: Option<SplitDirection>,
    },
    Focus,
}

struct DraggedProjectEntryView {
    selection: SelectedEntry,
    chevron: Option<SharedString>,
    icon: Option<SharedString>,
    filename: String,
    click_offset: Point<Pixels>,
    selections: Arc<[SelectedEntry]>,
}

struct ItemColors {
    default: Hsla,
    hover: Hsla,
    drag_over: Hsla,
    marked: Hsla,
    focused: Hsla,
}

fn get_item_color(is_sticky: bool, cx: &App) -> ItemColors {
    let colors = cx.theme().colors();

    ItemColors {
        default: if is_sticky {
            colors.panel_overlay_background
        } else {
            colors.panel_background
        },
        hover: if is_sticky {
            colors.panel_overlay_hover
        } else {
            colors.element_hover
        },
        marked: colors.element_selected,
        focused: colors.panel_focused_border,
        drag_over: colors.drop_target_background,
    }
}

enum DeleteEntryOutcome {
    /// Entry was successfully trashed, returning the `Change` that can be
    /// recorded to the undo stack.
    Trashed(Change),
    /// Entry was successfully deleted, or there was nothing to delete.
    Deleted,
    /// Deleting or trashing the entry failed at the OS level.
    Failed,
}

/// Small wrapper around a pending task returned by either
/// [`Project::trash_entry`] or [`Project::delete_entry`].
///
/// Since the two operations return different types, this enum lets
/// [`ProjectPanel::remove`] collect and resolve both uniformly, while carrying
/// the intention (trash vs delete).
enum RemoveEntryTask {
    Trash(Task<Result<TrashId>>),
    Delete(Task<Result<()>>),
}

struct RemovalPrompt {
    message: String,
    detail: Option<&'static str>,
    confirmation_label: &'static str,
}

enum RemovalKind {
    Trash,
    Delete,
}

impl ProjectPanel {
    fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let git_store = project.read(cx).git_store().clone();
        let path_style = project.read(cx).path_style(cx);
        let project_panel = cx.new(|cx| {
            let focus_handle = cx.focus_handle();
            cx.on_focus(&focus_handle, window, Self::focus_in).detach();
            cx.on_focus_out(&focus_handle, window, Self::focus_out)
                .detach();

            cx.subscribe_in(
                &git_store,
                window,
                |this, _, event, window, cx| match event {
                    GitStoreEvent::RepositoryUpdated(_, RepositoryEvent::StatusesChanged, _)
                    | GitStoreEvent::RepositoryAdded
                    | GitStoreEvent::DiffBaseChanged(_)
                    | GitStoreEvent::RepositoryRemoved(_) => {
                        this.update_visible_entries(None, false, false, window, cx);
                        cx.notify();
                    }
                    _ => {}
                },
            )
            .detach();

            cx.subscribe_in(
                &project,
                window,
                |this, project, event, window, cx| match event {
                    project::Event::ActiveEntryChanged(Some(entry_id)) => {
                        if ProjectPanelSettings::get_global(cx).auto_reveal_entries {
                            this.reveal_entry(project.clone(), *entry_id, true, window, cx)
                                .ok();
                        }
                    }
                    project::Event::ActiveEntryChanged(None) => {
                        let is_active_item_file_diff_view = this
                            .workspace
                            .upgrade()
                            .and_then(|ws| ws.read(cx).active_item(cx))
                            .map(|item| {
                                item.act_as_type(TypeId::of::<FileDiffView>(), cx).is_some()
                            })
                            .unwrap_or(false);
                        if !is_active_item_file_diff_view {
                            this.marked_entries.clear();
                        }
                    }
                    project::Event::RevealInProjectPanel(entry_id) => {
                        if let Some(()) = this
                            .reveal_entry(project.clone(), *entry_id, false, window, cx)
                            .log_err()
                        {
                            cx.emit(PanelEvent::Activate);
                        }
                    }
                    project::Event::ActivateProjectPanel => {
                        cx.emit(PanelEvent::Activate);
                    }
                    project::Event::DiskBasedDiagnosticsFinished { .. }
                    | project::Event::DiagnosticsUpdated { .. } => {
                        if ProjectPanelSettings::get_global(cx).show_diagnostics
                            != ShowDiagnostics::Off
                        {
                            this.diagnostic_summary_update = cx.spawn(async move |this, cx| {
                                cx.background_executor()
                                    .timer(Duration::from_millis(30))
                                    .await;
                                this.update(cx, |this, cx| {
                                    this.update_diagnostics(cx);
                                    cx.notify();
                                })
                                .log_err();
                            });
                        }
                    }
                    project::Event::WorktreeRemoved(id) => {
                        this.folder_storage_summaries
                            .borrow_mut()
                            .retain(|(worktree_id, _), _| *worktree_id != *id);
                        this.bump_folder_storage_cache_generation();
                        this.folder_media_previews
                            .borrow_mut()
                            .retain(|(worktree_id, _), _| *worktree_id != *id);
                        this.generated_media_metadata
                            .borrow_mut()
                            .retain(|(worktree_id, _), _| *worktree_id != *id);
                        this.media_metadata_generation_tasks
                            .borrow_mut()
                            .retain(|(worktree_id, _), _| *worktree_id != *id);
                        this.bump_media_preview_cache_generation();
                        this.state.expanded_dir_ids.remove(id);
                        this.update_visible_entries(None, false, false, window, cx);
                        cx.notify();
                    }
                    project::Event::WorktreeUpdatedEntries(_, _)
                    | project::Event::WorktreeAdded(_)
                    | project::Event::WorktreeOrderChanged => {
                        this.clear_dx_explorer_media_and_storage_caches();
                        this.update_visible_entries(None, false, false, window, cx);
                        cx.notify();
                    }
                    project::Event::ExpandedAllForEntry(worktree_id, entry_id) => {
                        this.synchronously_expand_all_directories(
                            *worktree_id,
                            *entry_id,
                            window,
                            cx,
                        );
                    }
                    _ => {}
                },
            )
            .detach();

            let filename_editor = cx.new(|cx| Editor::single_line(window, cx));

            cx.subscribe_in(
                &filename_editor,
                window,
                |project_panel, _, editor_event, window, cx| match editor_event {
                    EditorEvent::BufferEdited => {
                        project_panel.populate_validation_error(cx);
                        project_panel.autoscroll(cx);
                    }
                    EditorEvent::SelectionsChanged { .. } => {
                        project_panel.autoscroll(cx);
                    }
                    EditorEvent::Blurred if window.is_window_active() => {
                        if project_panel
                            .state
                            .edit_state
                            .as_ref()
                            .is_some_and(|state| state.processing_filename.is_none())
                        {
                            match project_panel.confirm_edit(false, window, cx) {
                                Some(task) => {
                                    task.detach_and_notify_err(
                                        project_panel.workspace.clone(),
                                        window,
                                        cx,
                                    );
                                }
                                None => {
                                    project_panel.discard_edit_state(window, cx);
                                }
                            }
                        }
                    }
                    _ => {}
                },
            )
            .detach();

            cx.observe_global::<FileIcons>(|_, cx| {
                cx.notify();
            })
            .detach();

            let mut project_panel_settings = *ProjectPanelSettings::get_global(cx);
            cx.observe_global_in::<SettingsStore>(window, move |this, window, cx| {
                let new_settings = *ProjectPanelSettings::get_global(cx);
                if project_panel_settings != new_settings {
                    if project_panel_settings.hide_gitignore != new_settings.hide_gitignore {
                        this.clear_dx_explorer_media_and_storage_caches();
                        this.update_visible_entries(None, false, false, window, cx);
                    }
                    if project_panel_settings.hide_root != new_settings.hide_root {
                        this.update_visible_entries(None, false, false, window, cx);
                    }
                    if project_panel_settings.hide_hidden != new_settings.hide_hidden {
                        this.clear_dx_explorer_media_and_storage_caches();
                        this.update_visible_entries(None, false, false, window, cx);
                    }
                    if project_panel_settings.sort_mode != new_settings.sort_mode {
                        this.update_visible_entries(None, false, false, window, cx);
                    }
                    if project_panel_settings.sort_order != new_settings.sort_order {
                        this.update_visible_entries(None, false, false, window, cx);
                    }
                    if project_panel_settings.sticky_scroll && !new_settings.sticky_scroll {
                        this.sticky_items_count = 0;
                    }
                    project_panel_settings = new_settings;
                    this.update_diagnostics(cx);
                    cx.notify();
                }
            })
            .detach();

            let scroll_handle = UniformListScrollHandle::new();
            let weak_project_panel = cx.weak_entity();
            let mut this = Self {
                project: project.clone(),
                hover_scroll_task: None,
                fs: workspace.app_state().fs.clone(),
                focus_handle,
                rendered_entries_len: 0,
                folded_directory_drag_target: None,
                drag_target_entry: None,
                marked_entries: Default::default(),
                selection: None,
                marquee_selection: None,
                marquee_layout: Default::default(),
                context_menu: None,
                filename_editor,
                clipboard: None,
                _dragged_entry_destination: None,
                workspace: workspace.weak_handle(),
                diagnostics: Default::default(),
                diagnostic_counts: Default::default(),
                diagnostic_summary_update: Task::ready(()),
                scroll_handle,
                mouse_down: false,
                hover_expand_task: None,
                previous_drag_position: None,
                folder_storage_summaries: Default::default(),
                folder_storage_cache_generation: Cell::new(0),
                storage_root_shortcuts: Vec::new(),
                storage_root_refresh_generation: Cell::new(0),
                storage_root_refresh_requested_at: Cell::new(None),
                storage_root_refresh_task: Task::ready(()),
                storage_sort_mode: storage::StorageSortMode::default(),
                storage_details_visible: false,
                disk_tree_visible: false,
                disk_tree: None,
                media_expanded: true,
                media_scroll_handle: ScrollHandle::new(),
                generated_media_metadata: Default::default(),
                media_metadata_generation_tasks: Default::default(),
                folder_media_previews: Default::default(),
                media_preview_cache_generation: Cell::new(0),
                sticky_items_count: 0,
                last_reported_update: Instant::now(),
                state: State {
                    max_width_item_index: None,
                    edit_state: None,
                    temporarily_unfolded_pending_state: None,
                    last_worktree_root_id: Default::default(),
                    visible_entries: Default::default(),
                    empty_dir_ids: Default::default(),
                    ancestors: Default::default(),
                    expanded_dir_ids: Default::default(),
                    unfolded_dir_ids: Default::default(),
                    dx_explorer_visible_summary: Default::default(),
                    dx_explorer_storage_overview: Default::default(),
                    dx_explorer_storage_drilldown: Default::default(),
                },
                update_visible_entries_task: Default::default(),
                undo_manager: UndoManager::new(
                    workspace.weak_handle(),
                    weak_project_panel,
                    project.read(cx).is_via_collab(),
                    &cx,
                ),
            };
            if this.storage_root_shortcuts_allowed(cx) {
                this.refresh_dx_explorer_storage_roots(cx);
            }
            this.update_visible_entries(None, false, false, window, cx);

            this
        });

        cx.subscribe_in(&project_panel, window, {
            let project_panel = project_panel.downgrade();
            move |workspace, _, event, window, cx| match event {
                &Event::OpenedEntry {
                    entry_id,
                    focus_opened_item,
                    allow_preview,
                } => {
                    if let Some(worktree) = project.read(cx).worktree_for_entry(entry_id, cx)
                        && let Some(entry) = worktree.read(cx).entry_for_id(entry_id) {
                            let file_path = entry.path.clone();
                            let worktree_id = worktree.read(cx).id();
                            let entry_id = entry.id;
                            let is_via_ssh = project.read(cx).is_via_remote_server();

                            workspace
                                .open_path_preview(
                                    ProjectPath {
                                        worktree_id,
                                        path: file_path.clone(),
                                    },
                                    None,
                                    focus_opened_item,
                                    allow_preview,
                                    true,
                                    window, cx,
                                )
                                .detach_and_prompt_err("Failed to open file", window, cx, move |e, _, _| {
                                    match e.error_code() {
                                        ErrorCode::Disconnected => if is_via_ssh {
                                            Some("Disconnected from SSH host".to_string())
                                        } else {
                                            Some("Disconnected from remote project".to_string())
                                        },
                                        ErrorCode::UnsharedItem => Some(format!(
                                            "{} is not shared by the host. This could be because it has been marked as `private`",
                                            file_path.display(path_style)
                                        )),
                                        // See note in worktree.rs where this error originates. Returning Some in this case prevents
                                        // the error popup from saying "Try Again", which is a red herring in this case
                                        ErrorCode::Internal if e.to_string().contains("File is too large to load") => Some(e.to_string()),
                                        _ => None,
                                    }
                                });

                            if let Some(project_panel) = project_panel.upgrade() {
                                // Always select and mark the entry, regardless of whether it is opened or not.
                                project_panel.update(cx, |project_panel, _| {
                                    let entry = SelectedEntry { worktree_id, entry_id };
                                    project_panel.marked_entries.clear();
                                    project_panel.marked_entries.push(entry);
                                    project_panel.selection = Some(entry);
                                });
                                if !focus_opened_item {
                                    let focus_handle = project_panel.read(cx).focus_handle.clone();
                                    window.focus(&focus_handle, cx);
                                }
                            }
                        }
                }
                &Event::SplitEntry {
                    entry_id,
                    allow_preview,
                    split_direction,
                } => {
                    if let Some(worktree) = project.read(cx).worktree_for_entry(entry_id, cx)
                        && let Some(entry) = worktree.read(cx).entry_for_id(entry_id) {
                            workspace
                                .split_path_preview(
                                    ProjectPath {
                                        worktree_id: worktree.read(cx).id(),
                                        path: entry.path.clone(),
                                    },
                                    allow_preview,
                                    split_direction,
                                    window, cx,
                                )
                                .detach_and_log_err(cx);
                        }
                }

                _ => {}
            }
        })
        .detach();

        project_panel
    }

    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            ProjectPanel::new(workspace, window, cx)
        })
    }

    fn update_diagnostics(&mut self, cx: &mut Context<Self>) {
        let mut diagnostics: HashMap<(WorktreeId, Arc<RelPath>), DiagnosticSeverity> =
            Default::default();
        let show_diagnostics_setting = ProjectPanelSettings::get_global(cx).show_diagnostics;

        if show_diagnostics_setting != ShowDiagnostics::Off {
            self.project
                .read(cx)
                .diagnostic_summaries(false, cx)
                .filter_map(|(path, _, diagnostic_summary)| {
                    if diagnostic_summary.error_count > 0 {
                        Some((path, DiagnosticSeverity::ERROR))
                    } else if show_diagnostics_setting == ShowDiagnostics::All
                        && diagnostic_summary.warning_count > 0
                    {
                        Some((path, DiagnosticSeverity::WARNING))
                    } else {
                        None
                    }
                })
                .for_each(|(project_path, diagnostic_severity)| {
                    let ancestors = project_path.path.ancestors().collect::<Vec<_>>();
                    for path in ancestors.into_iter().rev() {
                        Self::update_strongest_diagnostic_severity(
                            &mut diagnostics,
                            &project_path,
                            path.into(),
                            diagnostic_severity,
                        );
                    }
                });
        }
        self.diagnostics = diagnostics;

        let diagnostic_badges = ProjectPanelSettings::get_global(cx).diagnostic_badges;
        self.diagnostic_counts =
            if diagnostic_badges && show_diagnostics_setting != ShowDiagnostics::Off {
                self.project.read(cx).diagnostic_summaries(false, cx).fold(
                    HashMap::default(),
                    |mut counts, (project_path, _, summary)| {
                        let entry = counts
                            .entry((project_path.worktree_id, project_path.path))
                            .or_default();
                        entry.error_count += summary.error_count;
                        if show_diagnostics_setting == ShowDiagnostics::All {
                            entry.warning_count += summary.warning_count;
                        }
                        counts
                    },
                )
            } else {
                Default::default()
            };
    }

    fn update_strongest_diagnostic_severity(
        diagnostics: &mut HashMap<(WorktreeId, Arc<RelPath>), DiagnosticSeverity>,
        project_path: &ProjectPath,
        path_buffer: Arc<RelPath>,
        diagnostic_severity: DiagnosticSeverity,
    ) {
        diagnostics
            .entry((project_path.worktree_id, path_buffer))
            .and_modify(|strongest_diagnostic_severity| {
                *strongest_diagnostic_severity =
                    cmp::min(*strongest_diagnostic_severity, diagnostic_severity);
            })
            .or_insert(diagnostic_severity);
    }

    fn focus_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_dx_explorer_storage_roots_after_interval(cx);
        if !self.focus_handle.contains_focused(window, cx) {
            cx.emit(Event::Focus);
        }
    }

    fn focus_out(&mut self, _: FocusOutEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // Clicking outside the project panel clears the current file/folder
        // highlight. A click inside the panel always sets `selection` /
        // `marked_entries` first, so reaching focus-out means the user clicked
        // something that is not another panel entry.
        // Keep the selection while renaming or while the context menu is open:
        // both move focus outside the panel's tracked tree but still belong
        // to the current selection gesture.
        if self.state.edit_state.is_some() || self.context_menu.is_some() {
            return;
        }
        if self.selection.is_some() || !self.marked_entries.is_empty() {
            self.selection = None;
            self.marked_entries.clear();
            cx.notify();
        }
    }

    /// Whether keyboard focus is within the panel, including a deployed context menu.
    ///
    /// `contains_focused` answers from the last rendered frame's element tree. On the frame a
    /// context menu is deployed, its focus node is not part of that tree yet, so the menu has
    /// to be checked directly against the window's current focus.
    ///
    /// TODO: We really really should fix context menu focus to not have to deal with
    /// this everywhere as this is not a proper fix here but a mere workaround. Yet
    /// a fix would require some more time and thought to not break other users of this
    fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self
                .context_menu
                .as_ref()
                .is_some_and(|context_menu| context_menu.menu.focus_handle(cx).is_focused(window))
    }

    fn deploy_context_menu(
        &mut self,
        placement: ContextMenuPlacement,
        entry_id: ProjectEntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.read(cx);

        let worktree_id = if let Some(id) = project.worktree_id_for_entry(entry_id, cx) {
            id
        } else {
            return;
        };

        self.selection = Some(SelectedEntry {
            worktree_id,
            entry_id,
        });

        if let Some((worktree, entry)) = self.selected_sub_entry(cx) {
            let auto_fold_dirs = ProjectPanelSettings::get_global(cx).auto_fold_dirs;
            let worktree = worktree.read(cx);
            let is_root = Some(entry) == worktree.root_entry();
            let is_dir = entry.is_dir();
            let is_foldable = auto_fold_dirs && self.is_foldable(entry, worktree);
            let is_unfoldable = auto_fold_dirs && self.is_unfoldable(entry, worktree);
            let is_read_only = project.is_read_only(cx);
            let is_remote = project.is_remote();
            let is_collab = project.is_via_collab();
            let is_local = project.is_local() || project.is_via_wsl_with_host_interop(cx);
            let file_name = Path::new(entry_file_name(entry, worktree.root_name()));
            let is_markdown =
                !is_dir && MarkdownPreviewView::is_markdown_path(file_name, project.languages());
            let is_svg = !is_dir && SvgPreviewView::is_svg_path(file_name);

            let settings = ProjectPanelSettings::get_global(cx);
            let visible_worktrees_count = project.visible_worktrees(cx).count();
            let should_hide_rename = is_root
                && (cfg!(target_os = "windows")
                    || (settings.hide_root && visible_worktrees_count == 1));
            let should_show_compare = !is_dir && self.file_abs_paths_to_diff(cx).is_some();

            let (has_git_repo, has_history) = {
                let project_path = project::ProjectPath {
                    worktree_id,
                    path: entry.path.clone(),
                };
                let git_store = project.git_store().read(cx);
                let has_git_repo = git_store
                    .repository_and_path_for_project_path(&project_path, cx)
                    .is_some();
                let has_history = has_git_repo
                    && !git_store
                        .project_path_git_status(&project_path, cx)
                        .is_some_and(|status| status.is_created());
                (has_git_repo, has_history)
            };

            let has_pasteable_content = self.has_pasteable_content(cx);
            let context_menu = ContextMenu::build(window, cx, |menu, _, _| {
                menu.context(self.focus_handle.clone()).map(|menu| {
                    if is_read_only {
                        menu.when(is_markdown, |menu| {
                            menu.action("Open Markdown Preview", Box::new(OpenMarkdownPreview))
                        })
                        .when(is_svg, |menu| {
                            menu.action("Open SVG Preview", Box::new(OpenSvgPreview))
                        })
                        .when(is_dir, |menu| {
                            menu.action("Search Inside", Box::new(NewSearchInDirectory))
                        })
                    } else {
                        menu.action("New File", Box::new(NewFile))
                            .action("New Folder", Box::new(NewDirectory))
                            .separator()
                            .when(is_local, |menu| {
                                menu.action(
                                    ui::utils::reveal_in_file_manager_label(is_remote),
                                    Box::new(RevealInFileManager),
                                )
                            })
                            .when(is_local, |menu| {
                                menu.action("Open in Default App", Box::new(OpenWithSystem))
                            })
                            .action("Open in Terminal", Box::new(OpenInTerminal))
                            .when(is_markdown, |menu| {
                                menu.action("Open Markdown Preview", Box::new(OpenMarkdownPreview))
                            })
                            .when(is_svg, |menu| {
                                menu.action("Open SVG Preview", Box::new(OpenSvgPreview))
                            })
                            .when(is_dir, |menu| {
                                menu.separator()
                                    .action("Find in Folder…", Box::new(NewSearchInDirectory))
                            })
                            .when(is_unfoldable, |menu| {
                                menu.action("Unfold Directory", Box::new(UnfoldDirectory))
                            })
                            .when(is_foldable, |menu| {
                                menu.action("Fold Directory", Box::new(FoldDirectory))
                            })
                            .when(should_show_compare, |menu| {
                                menu.separator()
                                    .action("Compare Marked Files", Box::new(CompareMarkedFiles))
                            })
                            .separator()
                            .action("Cut", Box::new(Cut))
                            .action("Copy", Box::new(Copy))
                            .action("Duplicate", Box::new(Duplicate))
                            .action_disabled_when(!has_pasteable_content, "Paste", Box::new(Paste))
                            .when(!is_collab, |menu| {
                                let can_undo = self.undo_manager.can_undo();
                                let can_redo = self.undo_manager.can_redo();

                                menu.action_disabled_when(!can_undo, "Undo", Box::new(Undo))
                                    .action_disabled_when(!can_redo, "Redo", Box::new(Redo))
                            })
                            .when(is_remote, |menu| {
                                menu.separator()
                                    .action("Download...", Box::new(DownloadFromRemote))
                            })
                            .separator()
                            .action("Copy Path", Box::new(zed_actions::workspace::CopyPath))
                            .action(
                                "Copy Relative Path",
                                Box::new(zed_actions::workspace::CopyRelativePath),
                            )
                            .when(has_git_repo, |menu| {
                                menu.separator()
                                    .when(!is_dir && self.has_git_changes(entry_id), |menu| {
                                        menu.action(
                                            "Restore File",
                                            Box::new(git::RestoreFile { skip_prompt: false }),
                                        )
                                    })
                                    .action("Add to .gitignore", Box::new(git::AddToGitignore))
                                    .action(
                                        "Add to .git/info/exclude",
                                        Box::new(git::AddToGitInfoExclude),
                                    )
                                    .when(has_history, |menu| {
                                        menu.action("View History", Box::new(git::FileHistory))
                                    })
                                    .when(!is_dir, |menu| {
                                        menu.action(
                                            "Open File Permalink",
                                            git::OpenFilePermalink.boxed_clone(),
                                        )
                                        .action(
                                            "Copy File Permalink",
                                            git::CopyFilePermalink.boxed_clone(),
                                        )
                                    })
                            })
                            .when(!should_hide_rename, |menu| {
                                menu.separator().action("Rename", Box::new(Rename))
                            })
                            .when(!is_root && !is_collab, |menu| {
                                menu.action("Trash", Box::new(Trash { skip_prompt: false }))
                            })
                            .when(!is_root, |menu| {
                                menu.action("Delete", Box::new(Delete { skip_prompt: false }))
                            })
                            .when(!is_collab && is_root, |menu| {
                                menu.separator()
                                    .action(
                                        "Add Folders to Project…",
                                        Box::new(workspace::AddFolderToProject),
                                    )
                                    .action("Remove from Project", Box::new(RemoveFromProject))
                            })
                            .when(is_dir && !is_root, |menu| {
                                menu.separator()
                                    .action("Expand All", Box::new(ExpandSelectedEntryAndChildren))
                                    .action(
                                        "Collapse All",
                                        Box::new(CollapseSelectedEntryAndChildren),
                                    )
                            })
                            .when(is_dir && is_root, |menu| {
                                menu.separator()
                                    .action("Expand All", Box::new(ExpandAllEntries))
                                    .action("Collapse All", Box::new(CollapseAllEntries))
                            })
                    }
                })
            });

            let (position, anchor) = match placement {
                ContextMenuPlacement::AtMouse(mouse_position) => (mouse_position, None),
                ContextMenuPlacement::AtEntry => match self.scroll_selection_into_view() {
                    Some(entry_bounds) => {
                        let (position, anchor) =
                            Self::context_menu_placement_for_entry(entry_bounds, window, cx);

                        let shifted_position = position
                            + if anchor.is_bottom() {
                                -CONTEXT_MENU_KEYBOARD_OFFSET
                            } else {
                                CONTEXT_MENU_KEYBOARD_OFFSET
                            };

                        (shifted_position, Some(anchor))
                    }
                    None => (window.mouse_position(), None),
                },
            };

            window.focus(&context_menu.focus_handle(cx), cx);
            let subscription = cx.subscribe(&context_menu, |this, _, _: &DismissEvent, cx| {
                this.context_menu.take();
                cx.notify();
            });
            self.context_menu = Some(DeployedContextMenu {
                menu: context_menu,
                position,
                anchor,
                _subscription: subscription,
            });
        }

        cx.notify();
    }

    fn open_context_menu(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry_id = if let Some(selection) = &self.selection {
            selection.entry_id
        } else if let Some(entry_id) = self.state.last_worktree_root_id {
            entry_id
        } else {
            return;
        };

        self.deploy_context_menu(ContextMenuPlacement::AtEntry, entry_id, window, cx);
    }

    /// Opens the menu downwards from the entry when the entry is in the upper half of the window
    /// and upwards otherwise, and always towards the center of the window from the side the panel
    /// is docked on, so that the menu has the most room to grow into.
    fn context_menu_placement_for_entry(
        entry_bounds: Bounds<Pixels>,
        window: &Window,
        cx: &App,
    ) -> (Point<Pixels>, Anchor) {
        let opens_downwards = entry_bounds.center().y <= window.viewport_size().center().y;
        // The menu's anchored corner sits on the diagonally opposite corner of the entry.
        match (ProjectPanelSettings::get_global(cx).dock, opens_downwards) {
            (DockSide::Left, true) => (entry_bounds.bottom_left(), Anchor::TopLeft),
            (DockSide::Left, false) => (entry_bounds.origin, Anchor::BottomLeft),
            (DockSide::Right, true) => (entry_bounds.bottom_right(), Anchor::TopRight),
            (DockSide::Right, false) => (entry_bounds.top_right(), Anchor::BottomRight),
        }
    }

    /// The height of a single row in the entries list, as measured by the list during its last layout.
    fn entry_row_height(&self) -> Option<Pixels> {
        let item_count: usize = self
            .state
            .visible_entries
            .iter()
            .map(|worktree| worktree.entries.len())
            .sum();
        if item_count == 0 {
            return None;
        }
        let last_item_size = self.scroll_handle.0.borrow().last_item_size?;
        let row_height = last_item_size.contents.height / item_count as f32;
        (row_height > Pixels::ZERO).then_some(row_height)
    }

    /// Scrolls the entries list the minimal amount needed for the selected entry to be fully
    /// visible, and returns the bounds of the entry's row in window coordinates.
    fn scroll_selection_into_view(&self) -> Option<Bounds<Pixels>> {
        let selection = self.selection?;
        let (_, _, index) = self.index_for_selection(selection)?;
        let row_height = self.entry_row_height()?;

        let viewport = self.scroll_handle.viewport();
        let current_offset = self.scroll_handle.offset();
        let row_top = row_height * index;
        let row_bottom = row_top + row_height;
        // Sticky entries are drawn over the top rows of the list, so a row underneath them is not
        // actually visible.
        let visible_top = row_height * self.sticky_items_count;

        let mut offset = current_offset;
        if row_top + offset.y < visible_top {
            offset.y = visible_top - row_top;
        } else if row_bottom + offset.y > viewport.size.height {
            offset.y = viewport.size.height - row_bottom;
        }
        offset.y = offset
            .y
            .clamp(-self.scroll_handle.max_offset().y, Pixels::ZERO);
        if offset != current_offset {
            self.scroll_handle.set_offset(offset);
        }

        Some(Bounds::new(
            point(viewport.left(), viewport.top() + offset.y + row_top),
            size(viewport.size.width, row_height),
        ))
    }

    fn has_git_changes(&self, entry_id: ProjectEntryId) -> bool {
        for visible in &self.state.visible_entries {
            if let Some(git_entry) = visible.entries.iter().find(|e| e.id == entry_id) {
                let total_modified =
                    git_entry.git_summary.index.modified + git_entry.git_summary.worktree.modified;
                let total_deleted =
                    git_entry.git_summary.index.deleted + git_entry.git_summary.worktree.deleted;
                return total_modified > 0 || total_deleted > 0;
            }
        }
        false
    }

    fn is_unfoldable(&self, entry: &Entry, worktree: &Worktree) -> bool {
        if !entry.is_dir() || self.state.unfolded_dir_ids.contains(&entry.id) {
            return false;
        }

        if let Some(parent_path) = entry.path.parent() {
            let snapshot = worktree.snapshot();
            let mut child_entries = snapshot.child_entries(parent_path);
            if let Some(child) = child_entries.next()
                && child_entries.next().is_none()
            {
                return child.kind.is_dir();
            }
        };
        false
    }

    fn is_foldable(&self, entry: &Entry, worktree: &Worktree) -> bool {
        if entry.is_dir() {
            let snapshot = worktree.snapshot();

            let mut child_entries = snapshot.child_entries(&entry.path);
            if let Some(child) = child_entries.next()
                && child_entries.next().is_none()
            {
                return child.kind.is_dir();
            }
        }
        false
    }

    fn expand_selected_entry(
        &mut self,
        _: &ExpandSelectedEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((worktree, entry)) = self.selected_entry(cx) {
            if let Some(folded_ancestors) = self.state.ancestors.get_mut(&entry.id)
                && folded_ancestors.current_ancestor_depth > 0
            {
                folded_ancestors.current_ancestor_depth -= 1;
                cx.notify();
                return;
            }
            if entry.is_dir() {
                let worktree_id = worktree.id();
                let entry_id = entry.id;
                let expanded_dir_ids = if let Some(expanded_dir_ids) =
                    self.state.expanded_dir_ids.get_mut(&worktree_id)
                {
                    expanded_dir_ids
                } else {
                    return;
                };

                if expanded_dir_ids.binary_search(&entry_id).is_ok() {
                    self.select_next(&SelectNext, window, cx);
                } else {
                    if push_project_panel_expanded_dir(expanded_dir_ids, entry_id) {
                        self.project.update(cx, |project, cx| {
                            project.expand_entry(worktree_id, entry_id, cx);
                        });

                        self.update_visible_entries(None, false, false, window, cx);
                        cx.notify();
                    }
                }
            }
        }
    }

    fn collapse_selected_entry(
        &mut self,
        _: &CollapseSelectedEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((worktree, entry)) = self.selected_entry_handle(cx) else {
            return;
        };
        self.collapse_entry(entry.clone(), worktree, window, cx)
    }

    fn collapse_entry(
        &mut self,
        entry: Entry,
        worktree: Entity<Worktree>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let worktree = worktree.read(cx);
        if let Some(folded_ancestors) = self.state.ancestors.get_mut(&entry.id)
            && folded_ancestors.current_ancestor_depth + 1 < folded_ancestors.max_ancestor_depth()
        {
            folded_ancestors.current_ancestor_depth += 1;
            cx.notify();
            return;
        }
        let worktree_id = worktree.id();
        let expanded_dir_ids =
            if let Some(expanded_dir_ids) = self.state.expanded_dir_ids.get_mut(&worktree_id) {
                expanded_dir_ids
            } else {
                return;
            };

        let mut entry = &entry;
        loop {
            let entry_id = entry.id;
            match expanded_dir_ids.binary_search(&entry_id) {
                Ok(ix) if entry.is_dir() => {
                    expanded_dir_ids.remove(ix);
                    self.selection = Some(SelectedEntry {
                        worktree_id,
                        entry_id,
                    });
                    self.update_visible_entries(
                        Some((worktree_id, entry_id)),
                        false,
                        true,
                        window,
                        cx,
                    );
                    cx.notify();
                    break;
                }
                Ok(_) | Err(_) => {
                    if let Some(parent_entry) =
                        entry.path.parent().and_then(|p| worktree.entry_for_path(p))
                    {
                        entry = parent_entry;
                    } else {
                        break;
                    }
                }
            }
        }
    }

    fn collapse_selected_entry_and_children(
        &mut self,
        _: &CollapseSelectedEntryAndChildren,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((worktree, entry)) = self.selected_entry(cx) {
            let worktree_id = worktree.id();
            let entry_id = entry.id;

            self.collapse_all_for_entry(worktree_id, entry_id, cx);

            self.update_visible_entries(Some((worktree_id, entry_id)), false, false, window, cx);
            cx.notify();
        }
    }

    fn collapse_worktree_expanded_dirs(
        &mut self,
        worktree_id: WorktreeId,
        root_id: ProjectEntryId,
        cx: &App,
    ) {
        let single_worktree = self.project.read(cx).visible_worktrees(cx).count() == 1;
        if let Some(expanded_dir_ids) = self.state.expanded_dir_ids.get_mut(&worktree_id) {
            if single_worktree {
                expanded_dir_ids.retain(|id| id == &root_id);
            } else {
                expanded_dir_ids.clear();
            }
        }
    }

    fn all_worktree_roots(&self, cx: &App) -> Vec<(WorktreeId, ProjectEntryId)> {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .filter_map(|worktree| {
                let worktree = worktree.read(cx);
                Some((worktree.id(), worktree.root_entry()?.id))
            })
            .collect()
    }

    fn expand_worktree_roots(
        &mut self,
        roots: Vec<(WorktreeId, ProjectEntryId)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (worktree_id, root_id) in roots {
            self.expand_all_for_entry(worktree_id, root_id, cx);
            self.synchronously_expand_all_directories_internal(worktree_id, root_id, cx);
        }

        self.update_visible_entries(None, false, false, window, cx);
        cx.notify();
    }

    fn collapse_worktree_roots(
        &mut self,
        roots: Vec<(WorktreeId, ProjectEntryId)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (worktree_id, root_id) in roots {
            self.collapse_worktree_expanded_dirs(worktree_id, root_id, cx);
        }

        self.update_visible_entries(None, false, false, window, cx);
        cx.notify();
    }

    fn collapse_all_entries(
        &mut self,
        _: &CollapseAllEntries,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roots = self.all_worktree_roots(cx);
        self.collapse_worktree_roots(roots, window, cx);
    }

    fn expand_all_entries(
        &mut self,
        _: &ExpandAllEntries,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roots = self.all_worktree_roots(cx);
        self.expand_worktree_roots(roots, window, cx);
    }

    fn expand_all_for_entry_and_refresh(
        &mut self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.expand_all_for_entry(worktree_id, entry_id, cx);
        self.synchronously_expand_all_directories(worktree_id, entry_id, window, cx);
    }

    fn expand_selected_entry_and_children(
        &mut self,
        _: &ExpandSelectedEntryAndChildren,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((worktree, entry)) = self.selected_entry(cx) {
            let worktree_id = worktree.id();
            let entry_id = entry.id;
            self.expand_all_for_entry_and_refresh(worktree_id, entry_id, window, cx);
        }
    }

    fn synchronously_expand_all_directories(
        &mut self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.synchronously_expand_all_directories_internal(worktree_id, entry_id, cx);
        self.update_visible_entries(None, false, false, window, cx);
        cx.notify();
    }

    fn synchronously_expand_all_directories_internal(
        &mut self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.read(cx);
        let Some((worktree, expanded_dir_ids)) = project
            .worktree_for_id(worktree_id, cx)
            .zip(self.state.expanded_dir_ids.get_mut(&worktree_id))
        else {
            return;
        };

        let worktree = worktree.read(cx);
        let Some(entry) = worktree.entry_for_id(entry_id) else {
            return;
        };
        let include_ignored_dirs = !entry.is_ignored;

        if entry.is_dir() && !push_project_panel_expanded_dir(expanded_dir_ids, entry_id) {
            return;
        }

        let mut dirs_to_expand = vec![entry_id];
        while let Some(current_id) = dirs_to_expand.pop() {
            let Some(current_entry) = worktree.entry_for_id(current_id) else {
                continue;
            };
            for child in worktree.child_entries(&current_entry.path) {
                if !child.is_dir() || (include_ignored_dirs && child.is_ignored) {
                    continue;
                }

                if dirs_to_expand.len() >= MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE {
                    project_panel_cap_hit(
                        "expand-all-worklist",
                        MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE,
                    );
                    break;
                }
                dirs_to_expand.push(child.id);

                if push_project_panel_expanded_dir(expanded_dir_ids, child.id) {
                    self.state.unfolded_dir_ids.insert(child.id);
                }
                self.state.unfolded_dir_ids.insert(child.id);
            }
        }
    }

    fn toggle_expanded(
        &mut self,
        entry_id: ProjectEntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(worktree_id) = self.project.read(cx).worktree_id_for_entry(entry_id, cx)
            && let Some(expanded_dir_ids) = self.state.expanded_dir_ids.get_mut(&worktree_id)
        {
            self.project.update(cx, |project, cx| {
                match expanded_dir_ids.binary_search(&entry_id) {
                    Ok(ix) => {
                        expanded_dir_ids.remove(ix);
                    }
                    Err(_) => {
                        if push_project_panel_expanded_dir(expanded_dir_ids, entry_id) {
                            project.expand_entry(worktree_id, entry_id, cx);
                        }
                    }
                }
            });
            self.update_visible_entries(Some((worktree_id, entry_id)), false, false, window, cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn toggle_expand_all(
        &mut self,
        entry_id: ProjectEntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(worktree_id) = self.project.read(cx).worktree_id_for_entry(entry_id, cx)
            && let Some(expanded_dir_ids) = self.state.expanded_dir_ids.get_mut(&worktree_id)
        {
            match expanded_dir_ids.binary_search(&entry_id) {
                Ok(_ix) => {
                    self.collapse_all_for_entry(worktree_id, entry_id, cx);
                }
                Err(_ix) => {
                    self.expand_all_for_entry(worktree_id, entry_id, cx);
                }
            }
            self.update_visible_entries(Some((worktree_id, entry_id)), false, false, window, cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn expand_all_for_entry(
        &mut self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
        cx: &mut Context<Self>,
    ) {
        self.project.update(cx, |project, cx| {
            if let Some((worktree, expanded_dir_ids)) = project
                .worktree_for_id(worktree_id, cx)
                .zip(self.state.expanded_dir_ids.get_mut(&worktree_id))
            {
                if expanded_dir_ids.len() >= MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE
                    && expanded_dir_ids.binary_search(&entry_id).is_err()
                {
                    project_panel_cap_hit(
                        "expand-all-project-fanout",
                        MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE,
                    );
                    return;
                }

                if let Some(task) = project.expand_all_for_entry(worktree_id, entry_id, cx) {
                    task.detach();
                }

                let worktree = worktree.read(cx);

                if let Some(mut entry) = worktree.entry_for_id(entry_id) {
                    loop {
                        if entry.is_dir()
                            && !push_project_panel_expanded_dir(expanded_dir_ids, entry.id)
                        {
                            break;
                        }

                        if let Some(parent_entry) =
                            entry.path.parent().and_then(|p| worktree.entry_for_path(p))
                        {
                            entry = parent_entry;
                        } else {
                            break;
                        }
                    }
                }
            }
        });
    }

    fn collapse_all_for_entry(
        &mut self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
        cx: &mut Context<Self>,
    ) {
        self.project.update(cx, |project, cx| {
            if let Some((worktree, expanded_dir_ids)) = project
                .worktree_for_id(worktree_id, cx)
                .zip(self.state.expanded_dir_ids.get_mut(&worktree_id))
            {
                let worktree = worktree.read(cx);
                let mut dirs_to_collapse = vec![entry_id];
                let auto_fold_enabled = ProjectPanelSettings::get_global(cx).auto_fold_dirs;
                while let Some(current_id) = dirs_to_collapse.pop() {
                    let Some(current_entry) = worktree.entry_for_id(current_id) else {
                        continue;
                    };
                    if let Ok(ix) = expanded_dir_ids.binary_search(&current_id) {
                        expanded_dir_ids.remove(ix);
                    }
                    if auto_fold_enabled {
                        self.state.unfolded_dir_ids.remove(&current_id);
                    }
                    for child in worktree.child_entries(&current_entry.path) {
                        if child.is_dir() {
                            if dirs_to_collapse.len()
                                >= MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE
                            {
                                project_panel_cap_hit(
                                    "collapse-all-worklist",
                                    MAX_PROJECT_PANEL_EXPANDED_DIRS_PER_WORKTREE,
                                );
                                break;
                            }
                            dirs_to_collapse.push(child.id);
                        }
                    }
                }
            }
        });
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit_state) = &self.state.edit_state
            && edit_state.processing_filename.is_none()
        {
            self.filename_editor.update(cx, |editor, cx| {
                editor.move_to_beginning_of_line(
                    &editor::actions::MoveToBeginningOfLine {
                        stop_at_soft_wraps: false,
                        stop_at_indent: false,
                    },
                    window,
                    cx,
                );
            });
            return;
        }
        if let Some(previous_selection) = self.selection {
            if self.select_media_shelf_entry(
                MediaShelfNavigationDirection::Previous,
                window.modifiers().shift,
                cx,
            ) {
                return;
            }

            let (mut worktree_ix, mut entry_ix, _) = self
                .index_for_selection(previous_selection)
                .unwrap_or_default();
            if entry_ix > 0 {
                entry_ix -= 1;
            } else if worktree_ix > 0 {
                worktree_ix -= 1;
                let Some(last_entry_ix) = self
                    .state
                    .visible_entries
                    .get(worktree_ix)
                    .and_then(|visible_entries| visible_entries.entries.len().checked_sub(1))
                else {
                    return;
                };
                entry_ix = last_entry_ix;
            } else {
                return;
            }

            let Some(VisibleEntriesForWorktree {
                worktree_id,
                entries,
                ..
            }) = self.state.visible_entries.get(worktree_ix)
            else {
                return;
            };
            let Some(entry) = entries.get(entry_ix) else {
                return;
            };
            let selection = SelectedEntry {
                worktree_id: *worktree_id,
                entry_id: entry.id,
            };
            self.selection = Some(selection);
            if window.modifiers().shift {
                self.extend_marked_entries(previous_selection, selection);
            }
            self.autoscroll(cx);
            cx.notify();
        } else {
            self.select_first(&SelectFirst {}, window, cx);
        }
    }

    fn extend_marked_entries(
        &mut self,
        previous_selection: SelectedEntry,
        selection: SelectedEntry,
    ) {
        // Mark the entry the selection started from too, so that extending a selection
        // with the keyboard includes it, the same as a shift-click range does.
        if !self.marked_entries.contains(&previous_selection) {
            self.marked_entries.push(previous_selection);
        }
        if !self.marked_entries.contains(&selection) {
            self.marked_entries.push(selection);
        }
        self.select_outermost_folded_ancestor(selection.entry_id);
    }

    // A vertical selection gesture says nothing about which segment of a folded
    // directory is meant, so select the whole folded directory.
    fn select_outermost_folded_ancestor(&mut self, entry_id: ProjectEntryId) {
        if let Some(folds) = self.state.ancestors.get_mut(&entry_id) {
            folds.set_active_index(0);
        }
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(task) = self.confirm_edit(true, window, cx) {
            task.detach_and_notify_err(self.workspace.clone(), window, cx);
        }
    }

    fn open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let preview_tabs_enabled =
            PreviewTabsSettings::get_global(cx).enable_preview_from_project_panel;
        self.open_internal(
            preview_tabs_enabled,
            !preview_tabs_enabled,
            None,
            window,
            cx,
        );
    }

    fn open_permanent(&mut self, _: &OpenPermanent, window: &mut Window, cx: &mut Context<Self>) {
        self.open_internal(false, true, None, window, cx);
    }

    fn open_split_vertical(
        &mut self,
        _: &OpenSplitVertical,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_internal(false, true, Some(SplitDirection::vertical(cx)), window, cx);
    }

    fn open_split_horizontal(
        &mut self,
        _: &OpenSplitHorizontal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_internal(
            false,
            true,
            Some(SplitDirection::horizontal(cx)),
            window,
            cx,
        );
    }

    fn open_markdown_preview(
        &mut self,
        _: &OpenMarkdownPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((project_path, file_name)) = self.selected_file(cx) else {
            return;
        };
        if !MarkdownPreviewView::is_markdown_path(
            Path::new(file_name),
            self.project.read(cx).languages(),
        ) {
            return;
        }
        self.workspace
            .update(cx, |workspace, cx| {
                MarkdownPreviewView::open_for_project_path(project_path, workspace, window, cx);
            })
            .ok();
    }

    fn open_svg_preview(
        &mut self,
        _: &OpenSvgPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((project_path, file_name)) = self.selected_file(cx) else {
            return;
        };
        if !SvgPreviewView::is_svg_path(Path::new(file_name)) {
            return;
        }
        self.workspace
            .update(cx, |workspace, cx| {
                SvgPreviewView::open_for_project_path(project_path, workspace, window, cx)
            })
            .ok();
    }

    fn open_internal(
        &mut self,
        allow_preview: bool,
        focus_opened_item: bool,
        split_direction: Option<SplitDirection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, entry)) = self.selected_entry(cx) {
            if entry.is_file() {
                if split_direction.is_some() {
                    self.split_entry(entry.id, allow_preview, split_direction, cx);
                } else {
                    self.open_entry(entry.id, focus_opened_item, allow_preview, cx);
                }
                cx.notify();
            } else {
                self.toggle_expanded(entry.id, window, cx);
            }
        }
    }

    fn populate_validation_error(&mut self, cx: &mut Context<Self>) {
        let edit_state = match self.state.edit_state.as_mut() {
            Some(state) => state,
            None => return,
        };
        let filename = self.filename_editor.read(cx).text(cx);
        if !filename.is_empty() {
            let trimmed_filename = filename.trim();
            if trimmed_filename.is_empty() {
                edit_state.validation_state =
                    ValidationState::Error("File or directory name cannot be empty.".to_string());
                cx.notify();
                return;
            }

            if trimmed_filename != filename {
                edit_state.validation_state = ValidationState::Warning(
                    "File or directory name contains leading or trailing whitespace.".to_string(),
                );
                cx.notify();
                return;
            }
            let trimmed_filename = trimmed_filename.trim_start_matches('/');

            let Ok(filename) = RelPath::from_unix_str(trimmed_filename) else {
                edit_state.validation_state = ValidationState::Warning(
                    "File or directory name contains leading or trailing whitespace.".to_string(),
                );
                cx.notify();
                return;
            };

            let project = self.project.read(cx);
            if let Some(worktree) = project.worktree_for_id(edit_state.worktree_id, cx)
                && let Some(entry) = worktree.read(cx).entry_for_id(edit_state.entry_id)
            {
                let mut already_exists = false;
                if edit_state.is_new_entry() {
                    let new_path = entry.path.join(filename);
                    if worktree.read(cx).entry_for_path(&new_path).is_some() {
                        already_exists = true;
                    }
                } else {
                    let new_path = match entry.path.parent() {
                        Some(parent) => parent.join(&filename),
                        None => filename.to_owned(),
                    };

                    // We skip the collision check for worktree roots as the
                    // lookup resolves paths relative to the root itself,
                    // whereas renaming the root should resolve it against its
                    // parent directory. Otherwise, renaming `bar/` to `foo/`
                    // would report a false collision with `bar/foo/`.
                    if !project.entry_is_worktree_root(entry.id, cx)
                        && let Some(existing) = worktree.read(cx).entry_for_path(&new_path)
                        && existing.id != entry.id
                    {
                        already_exists = true;
                    }
                };
                if already_exists {
                    edit_state.validation_state = ValidationState::Error(format!(
                        "File or directory '{}' already exists at location. Please choose a different name.",
                        filename.as_unix_str()
                    ));
                    cx.notify();
                    return;
                }
            }
        }
        edit_state.validation_state = ValidationState::None;
        cx.notify();
    }

    fn confirm_edit(
        &mut self,
        refocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let edit_state = self.state.edit_state.as_mut()?;
        let worktree_id = edit_state.worktree_id;
        let is_new_entry = edit_state.is_new_entry();
        let mut filename = self.filename_editor.read(cx).text(cx);
        let path_style = self.project.read(cx).path_style(cx);
        if path_style.is_windows() {
            // on windows, trailing dots are ignored in paths
            // this can cause project panel to create a new entry with a trailing dot
            // while the actual one without the dot gets populated by the file watcher
            filename.truncate(filename.trim_end_matches('.').len());
        }
        if filename.trim().is_empty() {
            return None;
        }

        let filename_indicates_dir = if path_style.is_windows() {
            filename.ends_with('/') || filename.ends_with('\\')
        } else {
            filename.ends_with('/')
        };
        let filename = if path_style.is_windows() {
            filename.trim_start_matches(&['/', '\\'])
        } else {
            filename.trim_start_matches('/')
        };
        let filename = RelPath::new(filename.as_ref(), path_style).ok()?.into_arc();

        edit_state.is_dir =
            edit_state.is_dir || (edit_state.is_new_entry() && filename_indicates_dir);
        let is_dir = edit_state.is_dir;
        let worktree = self.project.read(cx).worktree_for_id(worktree_id, cx)?;
        let entry = worktree.read(cx).entry_for_id(edit_state.entry_id)?.clone();

        let edit_task;
        let edited_entry_id;
        let new_project_path: ProjectPath;
        let changes: Vec<Change>;

        if is_new_entry {
            self.selection = Some(SelectedEntry {
                worktree_id,
                entry_id: NEW_ENTRY_ID,
            });
            let new_path = entry.path.join(&filename);
            if worktree.read(cx).entry_for_path(&new_path).is_some() {
                return None;
            }

            edited_entry_id = NEW_ENTRY_ID;
            new_project_path = (worktree_id, new_path).into();
            edit_task = self.project.update(cx, |project, cx| {
                project.create_entry(new_project_path.clone(), is_dir, cx)
            });
            changes = vec![Change::Created(new_project_path)];
        } else {
            let new_path = match entry.path.parent() {
                Some(parent) => parent.join(&filename).into(),
                None => filename.clone(),
            };

            // We skip the collision check for worktree roots as the lookup
            // resolves paths relative to the root itself, whereas renaming the
            // root should resolve it against its parent directory. Otherwise,
            // renaming `bar/` to `foo/` would report a false collision with
            // `bar/foo/`.
            if !self.project.read(cx).entry_is_worktree_root(entry.id, cx)
                && let Some(existing) = worktree.read(cx).entry_for_path(&new_path)
            {
                if existing.id == entry.id && refocus {
                    window.focus(&self.focus_handle, cx);
                }
                return None;
            }
            edited_entry_id = entry.id;
            new_project_path = (worktree_id, new_path).into();

            // Before renaming, keep track of which directories will need to be
            // created, so we can remove these when undoing.
            let created_dirs = crate::undo::missing_parent_dirs(
                worktree.read(cx),
                worktree_id,
                new_project_path.path.as_ref(),
            );

            edit_task = self.project.update(cx, |project, cx| {
                project.rename_entry(edited_entry_id, new_project_path.clone(), cx)
            });

            // Record the directory creations shallowest-first, then the rename,
            // so undoing reverses them in the right order.
            changes = created_dirs
                .into_iter()
                .rev()
                .map(Change::DirCreated)
                .chain(std::iter::once(Change::Renamed(
                    (worktree_id, entry.path).into(),
                    new_project_path,
                )))
                .collect();
        };

        if refocus {
            window.focus(&self.focus_handle, cx);
        }
        edit_state.processing_filename = Some(filename);
        cx.notify();

        Some(cx.spawn_in(window, async move |project_panel, cx| {
            let new_entry = edit_task.await;
            project_panel.update(cx, |project_panel, cx| {
                project_panel.state.edit_state = None;
                cx.notify();
            })?;

            match new_entry {
                Err(e) => {
                    project_panel
                        .update_in(cx, |project_panel, window, cx| {
                            project_panel.marked_entries.clear();
                            project_panel.update_visible_entries(None, false, false, window, cx);
                        })
                        .ok();
                    Err(e)?;
                }
                Ok(CreatedEntry::Included(new_entry)) => {
                    project_panel.update_in(cx, |project_panel, window, cx| {
                        // Only recording changes in included files as otherwise
                        // undoing some operations would fail, as
                        // `Worktree::entry_for_path` would return `None` for
                        // excluded paths.
                        // In the future we can look into adding support for recording
                        // changes in excluded paths, but that would mean updating
                        // methods that rely on `EntryId` to now rely on the actual
                        // paths.
                        project_panel.undo_manager.record(changes).log_err();

                        if let Some(selection) = &mut project_panel.selection
                            && selection.entry_id == edited_entry_id
                        {
                            selection.worktree_id = worktree_id;
                            selection.entry_id = new_entry.id;
                            project_panel.marked_entries.clear();
                            project_panel.expand_to_selection(cx);
                        }
                        project_panel.update_visible_entries(None, false, false, window, cx);
                        if is_new_entry && !is_dir {
                            let settings = ProjectPanelSettings::get_global(cx);
                            if settings.auto_open.should_open_on_create() {
                                project_panel.open_entry(new_entry.id, true, false, cx);
                            }
                        }
                        cx.notify();
                    })?;
                }
                Ok(CreatedEntry::Excluded { abs_path }) => {
                    if let Some(open_task) = project_panel
                        .update_in(cx, |project_panel, window, cx| {
                            project_panel.marked_entries.clear();
                            project_panel.update_visible_entries(None, false, false, window, cx);

                            if is_dir {
                                project_panel.project.update(cx, |_, cx| {
                                    cx.emit(project::Event::Toast {
                                        notification_id: "excluded-directory".into(),
                                        message: format!(
                                            concat!(
                                                "Created an excluded directory at {:?}.\n",
                                                "Alter `file_scan_exclusions` in the settings ",
                                                "to show it in the panel"
                                            ),
                                            abs_path
                                        ),
                                        link: None,
                                    })
                                });
                                None
                            } else {
                                project_panel
                                    .workspace
                                    .update(cx, |workspace, cx| {
                                        workspace.open_abs_path(
                                            abs_path,
                                            OpenOptions {
                                                visible: Some(OpenVisible::All),
                                                ..Default::default()
                                            },
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok()
                            }
                        })
                        .ok()
                        .flatten()
                    {
                        let _ = open_task.await?;
                    }
                }
            }
            Ok(())
        }))
    }

    async fn resolve_delete_entry(
        task: Option<RemoveEntryTask>,
        worktree_id: WorktreeId,
    ) -> DeleteEntryOutcome {
        let Some(task) = task else {
            // If there's no task to be awaited on, it means that the entry, or
            // worktree, were likely already deleted.
            return DeleteEntryOutcome::Deleted;
        };

        match task {
            RemoveEntryTask::Trash(task) => match task.await {
                Ok(trash_id) => DeleteEntryOutcome::Trashed(Change::Trashed(worktree_id, trash_id)),
                Err(err) => {
                    log::error!("Failed to trash an entry: {err:#}",);
                    DeleteEntryOutcome::Failed
                }
            },
            RemoveEntryTask::Delete(task) => match task.await {
                Ok(()) => DeleteEntryOutcome::Deleted,
                Err(err) => {
                    log::error!("Failed to delete an entry: {err:#}",);
                    DeleteEntryOutcome::Failed
                }
            },
        }
    }

    fn discard_edit_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit_state) = self.state.edit_state.take() {
            self.state.temporarily_unfolded_pending_state = edit_state
                .temporarily_unfolded
                .and_then(|temporarily_unfolded_entry_id| {
                    let previously_focused_leaf_entry = edit_state.previously_focused?;
                    let folded_ancestors =
                        self.state.ancestors.get(&temporarily_unfolded_entry_id)?;
                    Some(TemporaryUnfoldedPendingState {
                        previously_focused_leaf_entry,
                        temporarily_unfolded_active_entry_id: folded_ancestors
                            .active_ancestor()
                            .unwrap_or(temporarily_unfolded_entry_id),
                    })
                });
            let previously_focused = edit_state
                .previously_focused
                .map(|entry| (entry.worktree_id, entry.entry_id));
            self.update_visible_entries(
                previously_focused,
                false,
                previously_focused.is_some(),
                window,
                cx,
            );
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if cx.stop_active_drag(window) {
            self.clear_drag_state(cx);
            return;
        }
        self.marked_entries.clear();
        cx.notify();
        self.discard_edit_state(window, cx);
        window.focus(&self.focus_handle, cx);
    }

    fn open_entry(
        &mut self,
        entry_id: ProjectEntryId,
        focus_opened_item: bool,
        allow_preview: bool,

        cx: &mut Context<Self>,
    ) {
        cx.emit(Event::OpenedEntry {
            entry_id,
            focus_opened_item,
            allow_preview,
        });
    }

    fn split_entry(
        &mut self,
        entry_id: ProjectEntryId,
        allow_preview: bool,
        split_direction: Option<SplitDirection>,

        cx: &mut Context<Self>,
    ) {
        cx.emit(Event::SplitEntry {
            entry_id,
            allow_preview,
            split_direction,
        });
    }

    fn new_file(&mut self, _: &NewFile, window: &mut Window, cx: &mut Context<Self>) {
        self.add_entry(false, window, cx)
    }

    fn new_directory(&mut self, _: &NewDirectory, window: &mut Window, cx: &mut Context<Self>) {
        self.add_entry(true, window, cx)
    }

    fn add_entry(&mut self, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((worktree_id, entry_id)) = self
            .selection
            .map(|entry| (entry.worktree_id, entry.entry_id))
            .or_else(|| {
                let entry_id = self.state.last_worktree_root_id?;
                let worktree_id = self
                    .project
                    .read(cx)
                    .worktree_for_entry(entry_id, cx)?
                    .read(cx)
                    .id();

                self.selection = Some(SelectedEntry {
                    worktree_id,
                    entry_id,
                });

                Some((worktree_id, entry_id))
            })
        else {
            return;
        };

        let directory_id;
        let new_entry_id = self.resolve_entry(entry_id);
        if let Some(worktree) = self.project.read(cx).worktree_for_id(worktree_id, cx) {
            let worktree = worktree.read(cx);
            let expanded_dir_ids = match self.state.expanded_dir_ids.entry(worktree_id) {
                hash_map::Entry::Occupied(entry) => entry.into_mut(),
                hash_map::Entry::Vacant(entry) => {
                    let Some(root_entry_id) = worktree.root_entry().map(|entry| entry.id) else {
                        return;
                    };
                    entry.insert(vec![root_entry_id])
                }
            };

            if let Some(mut entry) = worktree.entry_for_id(new_entry_id) {
                loop {
                    if entry.is_dir() {
                        if !push_project_panel_expanded_dir(expanded_dir_ids, entry.id) {
                            return;
                        }
                        directory_id = entry.id;
                        break;
                    } else {
                        if let Some(parent_path) = entry.path.parent()
                            && let Some(parent_entry) = worktree.entry_for_path(parent_path)
                        {
                            entry = parent_entry;
                            continue;
                        }
                        return;
                    }
                }
            } else {
                return;
            };
        } else {
            return;
        };

        self.marked_entries.clear();
        self.state.edit_state = Some(EditState {
            worktree_id,
            entry_id: directory_id,
            leaf_entry_id: None,
            is_dir,
            processing_filename: None,
            previously_focused: self.selection,
            depth: 0,
            validation_state: ValidationState::None,
            temporarily_unfolded: (new_entry_id != entry_id).then_some(new_entry_id),
        });
        self.filename_editor.update(cx, |editor, cx| {
            editor.clear(window, cx);
        });
        self.update_visible_entries(Some((worktree_id, NEW_ENTRY_ID)), true, true, window, cx);
        cx.notify();
    }

    fn unflatten_entry_id(&self, leaf_entry_id: ProjectEntryId) -> ProjectEntryId {
        if let Some(ancestors) = self.state.ancestors.get(&leaf_entry_id) {
            ancestors
                .ancestors
                .get(ancestors.current_ancestor_depth)
                .copied()
                .unwrap_or(leaf_entry_id)
        } else {
            leaf_entry_id
        }
    }

    pub fn undo(&mut self, _: &Undo, _window: &mut Window, _cx: &mut Context<Self>) {
        self.undo_manager.undo().log_err();
    }

    pub fn redo(&mut self, _: &Redo, _window: &mut Window, _cx: &mut Context<Self>) {
        self.undo_manager.redo().log_err();
    }

    fn rename_impl(
        &mut self,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(SelectedEntry {
            worktree_id,
            entry_id,
        }) = self.selection
            && let Some(worktree) = self.project.read(cx).worktree_for_id(worktree_id, cx)
        {
            let sub_entry_id = self.unflatten_entry_id(entry_id);
            if let Some(entry) = worktree.read(cx).entry_for_id(sub_entry_id) {
                #[cfg(target_os = "windows")]
                if Some(entry) == worktree.read(cx).root_entry() {
                    return;
                }

                if Some(entry) == worktree.read(cx).root_entry() {
                    let settings = ProjectPanelSettings::get_global(cx);
                    let visible_worktrees_count =
                        self.project.read(cx).visible_worktrees(cx).count();
                    if settings.hide_root && visible_worktrees_count == 1 {
                        return;
                    }
                }

                self.state.edit_state = Some(EditState {
                    worktree_id,
                    entry_id: sub_entry_id,
                    leaf_entry_id: Some(entry_id),
                    is_dir: entry.is_dir(),
                    processing_filename: None,
                    previously_focused: None,
                    depth: 0,
                    validation_state: ValidationState::None,
                    temporarily_unfolded: None,
                });
                let file_name = entry.path.file_name().unwrap_or_default().to_string();
                let selection = selection.unwrap_or_else(|| {
                    // Folders have no extension, so select the whole name. Only
                    // files keep their extension unselected for quick renames.
                    let selection_end = if entry.is_dir() {
                        file_name.len()
                    } else {
                        let file_stem = entry.path.file_stem();
                        file_stem.map_or(file_name.len(), |file_stem| file_stem.len())
                    };
                    0..selection_end
                });
                self.filename_editor.update(cx, |editor, cx| {
                    editor.set_text(file_name, window, cx);
                    editor.change_selections(Default::default(), window, cx, |s| {
                        s.select_ranges([
                            MultiBufferOffset(selection.start)..MultiBufferOffset(selection.end)
                        ])
                    });
                });
                self.update_visible_entries(None, true, true, window, cx);
                cx.notify();
            }
        }
    }

    fn rename(&mut self, _: &Rename, window: &mut Window, cx: &mut Context<Self>) {
        self.rename_impl(None, window, cx);
    }

    fn trash(&mut self, action: &Trash, window: &mut Window, cx: &mut Context<Self>) {
        self.remove(true, action.skip_prompt, window, cx);
    }

    fn delete(&mut self, action: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        self.remove(false, action.skip_prompt, window, cx);
    }

    fn restore_file(
        &mut self,
        action: &git::RestoreFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let selection = self.selection?;
            let project = self.project.read(cx);

            let (_worktree, entry) = self.selected_sub_entry(cx)?;
            if entry.is_dir() {
                return None;
            }

            let project_path = project.path_for_entry(selection.entry_id, cx)?;

            let git_store = project.git_store();
            let (repository, repo_path) = git_store
                .read(cx)
                .repository_and_path_for_project_path(&project_path, cx)?;

            let snapshot = repository.read(cx).snapshot();
            let status = snapshot.status_for_path(&repo_path)?;
            if !status.status.is_modified() && !status.status.is_deleted() {
                return None;
            }

            let file_name = entry.path.file_name()?.to_string();

            let answer = if !action.skip_prompt {
                let prompt = format!("Discard changes to {}?", MarkdownInlineCode(&file_name));
                Some(window.prompt(PromptLevel::Info, &prompt, None, &["Restore", "Cancel"], cx))
            } else {
                None
            };

            cx.spawn_in(window, async move |panel, cx| {
                if let Some(answer) = answer
                    && answer.await != Ok(0)
                {
                    return anyhow::Ok(());
                }

                let task = panel.update(cx, |_panel, cx| {
                    repository.update(cx, |repo, cx| {
                        repo.checkout_files(Some("HEAD"), vec![repo_path], cx)
                    })
                })?;

                if let Err(e) = task.await {
                    panel
                        .update(cx, |panel, cx| {
                            let message = format!("Failed to restore {}: {}", file_name, e);
                            let toast = StatusToast::new(message, cx, |this, _| {
                                this.icon(
                                    Icon::new(IconName::XCircle)
                                        .size(IconSize::Small)
                                        .color(Color::Error),
                                )
                                .dismiss_button(true)
                            });
                            panel
                                .workspace
                                .update(cx, |workspace, cx| {
                                    workspace.toggle_status_toast(toast, cx);
                                })
                                .ok();
                        })
                        .ok();
                }

                panel
                    .update(cx, |panel, cx| {
                        panel.project.update(cx, |project, cx| {
                            if let Some(buffer_id) = project
                                .buffer_store()
                                .read(cx)
                                .buffer_id_for_project_path(&project_path)
                            {
                                if let Some(buffer) = project.buffer_for_id(*buffer_id, cx) {
                                    buffer.update(cx, |buffer, cx| {
                                        let _ = buffer.reload(cx);
                                    });
                                }
                            }
                        })
                    })
                    .ok();

                anyhow::Ok(())
            })
            .detach_and_log_err(cx);

            Some(())
        });
    }

    fn add_to_gitignore(
        &mut self,
        _: &git::AddToGitignore,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let selection = self.selection?;
            let (_, entry) = self.selected_sub_entry(cx)?;
            let is_dir = entry.is_dir();
            let project = self.project.read(cx);

            let project_path = project.path_for_entry(selection.entry_id, cx)?;

            let git_store = project.git_store();
            let (repository, repo_path) = git_store
                .read(cx)
                .repository_and_path_for_project_path(&project_path, cx)?;

            let workspace = self.workspace.clone();
            let receiver =
                repository.update(cx, |repo, _| repo.add_path_to_gitignore(&repo_path, is_dir));

            cx.spawn(async move |_, cx| {
                if let Err(e) = receiver.await? {
                    if let Some(workspace) = workspace.upgrade() {
                        cx.update(|cx| {
                            let message = format!("Failed to add to .gitignore: {}", e);
                            let toast = StatusToast::new(message, cx, |this, _| {
                                this.icon(Icon::new(IconName::XCircle).color(Color::Error))
                                    .dismiss_button(true)
                            });
                            workspace.update(cx, |workspace, cx| {
                                workspace.toggle_status_toast(toast, cx);
                            });
                        });
                    }
                }
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);

            Some(())
        });
    }

    fn add_to_git_info_exclude(
        &mut self,
        _: &git::AddToGitInfoExclude,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let selection = self.selection?;
            let (_, entry) = self.selected_sub_entry(cx)?;
            let is_dir = entry.is_dir();
            let project = self.project.read(cx);

            let project_path = project.path_for_entry(selection.entry_id, cx)?;

            let git_store = project.git_store();
            let (repository, repo_path) = git_store
                .read(cx)
                .repository_and_path_for_project_path(&project_path, cx)?;

            let workspace = self.workspace.clone();
            let receiver = repository.update(cx, |repo, _| {
                repo.add_path_to_git_info_exclude(&repo_path, is_dir)
            });

            cx.spawn(async move |_, cx| {
                if let Err(e) = receiver.await? {
                    if let Some(workspace) = workspace.upgrade() {
                        cx.update(|cx| {
                            let message = format!("Failed to add to .git/info/exclude: {}", e);
                            let toast = StatusToast::new(message, cx, |this, _| {
                                this.icon(Icon::new(IconName::XCircle).color(Color::Error))
                                    .dismiss_button(true)
                            });
                            workspace.update(cx, |workspace, cx| {
                                workspace.toggle_status_toast(toast, cx);
                            });
                        });
                    }
                }
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);

            Some(())
        });
    }

    /// Builds the confirmation prompt shared by direct removal and undo/redo.
    ///
    /// The `names` slice must contain every path being removed, and this
    /// function will apply markdown formatting and display truncation. The
    /// `dirty_buffers` parameter should be the number of those paths that have
    /// unsaved changes.
    fn build_removal_prompt<S>(
        kind: RemovalKind,
        names: &[S],
        dirty_buffers: usize,
    ) -> RemovalPrompt
    where
        S: AsRef<str>,
    {
        let (message_start, confirmation_label, detail) = match kind {
            RemovalKind::Trash => ("Do you want to trash", "Trash", None),
            RemovalKind::Delete => (
                "Are you sure you want to permanently delete",
                "Delete",
                Some("This cannot be undone."),
            ),
        };

        let mut message = match names {
            [name] => format!("{message_start} {}?", MarkdownInlineCode(name.as_ref())),
            _ => {
                const CUTOFF_POINT: usize = 10;
                let mut listed_names = names
                    .iter()
                    .take(CUTOFF_POINT)
                    .map(|name| MarkdownInlineCode(name.as_ref()).to_string())
                    .collect::<Vec<_>>();
                let omitted_count = names.len().saturating_sub(CUTOFF_POINT);
                if omitted_count == 1 {
                    listed_names.push(".. 1 file not shown".into());
                } else if omitted_count > 1 {
                    listed_names.push(format!(".. {omitted_count} files not shown"));
                }

                format!(
                    "{message_start} the following {} files?\n{}",
                    names.len(),
                    listed_names.join("\n")
                )
            }
        };
        match dirty_buffers {
            0 => {}
            1 if names.len() == 1 => {
                message.push_str("\n\nIt has unsaved changes, which will be lost.");
            }
            1 => {
                message.push_str("\n\n1 of these has unsaved changes, which will be lost.");
            }
            dirty_buffers => {
                message.push_str(&format!(
                    "\n\n{dirty_buffers} of these have unsaved changes, which will be lost."
                ));
            }
        }

        RemovalPrompt {
            message,
            detail,
            confirmation_label,
        }
    }

    // TODO(yara|dino): trashing and deleting are conceptually distinct, even
    // more so with the fact that trashing can now be undone, whereas deleting
    // cannot.
    // Worth splitting them, and exploring dropping the trash confirmation now
    // that trash is undoable.
    fn remove(
        &mut self,
        trash: bool,
        skip_prompt: bool,
        window: &mut Window,
        cx: &mut Context<ProjectPanel>,
    ) {
        maybe!({
            let items_to_delete = self.disjoint_effective_entries_excluding_roots(cx);
            if items_to_delete.is_empty() {
                return None;
            }
            let project = self.project.read(cx);

            let mut dirty_buffers = 0;
            let file_paths = items_to_delete
                .iter()
                .filter_map(|selection| {
                    let project_path = project.path_for_entry(selection.entry_id, cx)?;
                    dirty_buffers +=
                        project.dirty_buffers(cx).any(|path| path == project_path) as usize;

                    Some((
                        selection.entry_id,
                        selection.worktree_id,
                        project_path.path.file_name()?.to_string(),
                    ))
                })
                .collect::<Vec<_>>();
            if file_paths.is_empty() {
                return None;
            }
            let answer = if !skip_prompt {
                let names = file_paths
                    .iter()
                    .map(|(_, _, name)| name.as_str())
                    .collect::<Vec<_>>();

                let removal_kind = if trash {
                    RemovalKind::Trash
                } else {
                    RemovalKind::Delete
                };

                let prompt = Self::build_removal_prompt(removal_kind, &names, dirty_buffers);

                Some(window.prompt(
                    PromptLevel::Info,
                    &prompt.message,
                    prompt.detail,
                    &[prompt.confirmation_label, "Cancel"],
                    cx,
                ))
            } else {
                None
            };
            let next_selection = self.find_next_selection_after_deletion(items_to_delete, cx);
            cx.spawn_in(window, async move |panel, cx| {
                if let Some(answer) = answer
                    && answer.await != Ok(0)
                {
                    return anyhow::Ok(());
                }

                let mut changes = Vec::new();
                let total_count = file_paths.len();
                let mut failed_count = 0;

                let tasks = panel.update(cx, |panel, cx| {
                    panel.project.update(cx, |project, cx| {
                        file_paths
                            .into_iter()
                            .map(|(entry_id, worktree_id, _)| {
                                let task = if trash {
                                    project
                                        .trash_entry(entry_id, cx)
                                        .map(RemoveEntryTask::Trash)
                                } else {
                                    project
                                        .delete_entry(entry_id, cx)
                                        .map(RemoveEntryTask::Delete)
                                };

                                (worktree_id, task)
                            })
                            .collect::<Vec<_>>()
                    })
                })?;

                for (worktree_id, task) in tasks {
                    match Self::resolve_delete_entry(task, worktree_id).await {
                        DeleteEntryOutcome::Deleted => {}
                        DeleteEntryOutcome::Trashed(change) => changes.push(change),
                        DeleteEntryOutcome::Failed => failed_count += 1,
                    }
                }

                panel.update_in(cx, |panel, window, cx| {
                    if trash {
                        panel.undo_manager.record(changes).log_err();
                    }

                    if failed_count > 0 {
                        panel.show_remove_failure_toast(trash, total_count, failed_count, cx);
                    }

                    if let Some(next_selection) = next_selection {
                        panel.update_visible_entries(
                            Some((next_selection.worktree_id, next_selection.entry_id)),
                            false,
                            true,
                            window,
                            cx,
                        );
                    } else {
                        panel.select_last(&SelectLast {}, window, cx);
                    }
                })?;
                Ok(())
            })
            .detach_and_log_err(cx);
            Some(())
        });
    }

    /// Displays a toast notification, informing that the application was not
    /// able to delete/trash some of the files the user intended to
    /// delete/trash.
    fn show_remove_failure_toast(
        &self,
        trash: bool,
        total_count: usize,
        failed_count: usize,
        cx: &mut Context<Self>,
    ) {
        let message = match (trash, total_count) {
            (true, 1) => format!("Failed to trash {failed_count} of {total_count} file."),
            (true, _) => format!("Failed to trash {failed_count} of {total_count} files."),
            (false, 1) => format!("Failed to delete {failed_count} of {total_count} file."),
            (false, _) => format!("Failed to delete {failed_count} of {total_count} files."),
        };

        let toast = StatusToast::new(message, cx, |this, _| {
            this.icon(
                Icon::new(IconName::XCircle)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .dismiss_button(true)
        });

        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_status_toast(toast, cx);
            })
            .ok();
    }

    fn find_next_selection_after_deletion(
        &self,
        sanitized_entries: BTreeSet<SelectedEntry>,
        cx: &mut Context<Self>,
    ) -> Option<SelectedEntry> {
        if sanitized_entries.is_empty() {
            return None;
        }
        let project = self.project.read(cx);
        let (worktree_id, worktree) = sanitized_entries
            .iter()
            .map(|entry| entry.worktree_id)
            .filter_map(|id| project.worktree_for_id(id, cx).map(|w| (id, w.read(cx))))
            .max_by(|(_, a), (_, b)| a.root_name().cmp(b.root_name()))?;
        let git_store = project.git_store().read(cx);

        let marked_entries_in_worktree = sanitized_entries
            .iter()
            .filter(|e| e.worktree_id == worktree_id)
            .collect::<HashSet<_>>();
        let latest_entry = marked_entries_in_worktree
            .iter()
            .max_by(|a, b| {
                match (
                    worktree.entry_for_id(a.entry_id),
                    worktree.entry_for_id(b.entry_id),
                ) {
                    (Some(a), Some(b)) => compare_paths(
                        (a.path.as_std_path(), a.is_file()),
                        (b.path.as_std_path(), b.is_file()),
                    ),
                    _ => cmp::Ordering::Equal,
                }
            })
            .and_then(|e| worktree.entry_for_id(e.entry_id))?;

        let parent_path = latest_entry.path.parent()?;
        let parent_entry = worktree.entry_for_path(parent_path)?;

        // Remove all siblings that are being deleted except the last marked entry
        let repo_snapshots = git_store.display_repo_snapshots(cx);
        let worktree_snapshot = worktree.snapshot();
        let hide_gitignore = ProjectPanelSettings::get_global(cx).hide_gitignore;
        let mut siblings = Vec::new();
        for sibling in ChildEntriesGitIter::new(&repo_snapshots, &worktree_snapshot, parent_path) {
            if (sibling.id == latest_entry.id)
                || (!marked_entries_in_worktree.contains(&&SelectedEntry {
                    worktree_id,
                    entry_id: sibling.id,
                }) && (!hide_gitignore || !sibling.is_ignored))
            {
                if siblings.len() >= MAX_PROJECT_PANEL_SIBLING_ENTRIES {
                    project_panel_cap_hit(
                        "delete-sibling-entries",
                        MAX_PROJECT_PANEL_SIBLING_ENTRIES,
                    );
                    break;
                }
                siblings.push(sibling.to_owned());
            }
        }

        let sort_mode = ProjectPanelSettings::get_global(cx).sort_mode;
        let sort_order = ProjectPanelSettings::get_global(cx).sort_order;
        sort_worktree_entries(&mut siblings, sort_mode, sort_order);
        let sibling_entry_index = siblings
            .iter()
            .position(|sibling| sibling.id == latest_entry.id)?;

        if let Some(next_sibling) = sibling_entry_index
            .checked_add(1)
            .and_then(|i| siblings.get(i))
        {
            return Some(SelectedEntry {
                worktree_id,
                entry_id: next_sibling.id,
            });
        }
        if let Some(prev_sibling) = sibling_entry_index
            .checked_sub(1)
            .and_then(|i| siblings.get(i))
        {
            return Some(SelectedEntry {
                worktree_id,
                entry_id: prev_sibling.id,
            });
        }
        // No neighbour sibling found, fall back to parent
        Some(SelectedEntry {
            worktree_id,
            entry_id: parent_entry.id,
        })
    }

    fn unfold_directory(
        &mut self,
        _: &UnfoldDirectory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((worktree, entry)) = self.selected_entry(cx) {
            self.state.unfolded_dir_ids.insert(entry.id);

            let snapshot = worktree.snapshot();
            let mut parent_path = entry.path.parent();
            while let Some(path) = parent_path {
                if let Some(parent_entry) = worktree.entry_for_path(path) {
                    let mut children_iter = snapshot.child_entries(path);

                    if children_iter.by_ref().take(2).count() > 1 {
                        break;
                    }

                    self.state.unfolded_dir_ids.insert(parent_entry.id);
                    parent_path = path.parent();
                } else {
                    break;
                }
            }

            self.update_visible_entries(None, false, true, window, cx);
            cx.notify();
        }
    }

    fn fold_directory(&mut self, _: &FoldDirectory, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((worktree, entry)) = self.selected_entry(cx) {
            self.state.unfolded_dir_ids.remove(&entry.id);

            let snapshot = worktree.snapshot();
            let mut path = &*entry.path;
            loop {
                let mut child_entries_iter = snapshot.child_entries(path);
                if let Some(child) = child_entries_iter.next() {
                    if child_entries_iter.next().is_none() && child.is_dir() {
                        self.state.unfolded_dir_ids.remove(&child.id);
                        path = &*child.path;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }

            self.update_visible_entries(None, false, true, window, cx);
            cx.notify();
        }
    }

    fn scroll_up(&mut self, _: &ScrollUp, window: &mut Window, cx: &mut Context<Self>) {
        for _ in 0..self.rendered_entries_len / 2 {
            window.dispatch_action(SelectPrevious.boxed_clone(), cx);
        }
    }

    fn scroll_down(&mut self, _: &ScrollDown, window: &mut Window, cx: &mut Context<Self>) {
        for _ in 0..self.rendered_entries_len / 2 {
            window.dispatch_action(SelectNext.boxed_clone(), cx);
        }
    }

    fn scroll_cursor_center(
        &mut self,
        _: &ScrollCursorCenter,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, _, index)) = self.selection.and_then(|s| self.index_for_selection(s)) {
            self.scroll_handle
                .scroll_to_item_strict(index, ScrollStrategy::Center);
            cx.notify();
        }
    }

    fn scroll_cursor_top(&mut self, _: &ScrollCursorTop, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, index)) = self.selection.and_then(|s| self.index_for_selection(s)) {
            self.scroll_handle
                .scroll_to_item_strict(index, ScrollStrategy::Top);
            cx.notify();
        }
    }

    fn scroll_cursor_bottom(
        &mut self,
        _: &ScrollCursorBottom,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, _, index)) = self.selection.and_then(|s| self.index_for_selection(s)) {
            self.scroll_handle
                .scroll_to_item_strict(index, ScrollStrategy::Bottom);
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit_state) = &self.state.edit_state
            && edit_state.processing_filename.is_none()
        {
            self.filename_editor.update(cx, |editor, cx| {
                editor.move_to_end_of_line(
                    &editor::actions::MoveToEndOfLine {
                        stop_at_soft_wraps: false,
                    },
                    window,
                    cx,
                );
            });
            return;
        }
        if let Some(previous_selection) = self.selection {
            if self.select_media_shelf_entry(
                MediaShelfNavigationDirection::Next,
                window.modifiers().shift,
                cx,
            ) {
                return;
            }

            let (mut worktree_ix, mut entry_ix, _) = self
                .index_for_selection(previous_selection)
                .unwrap_or_default();
            if let Some(worktree_entries) = self
                .state
                .visible_entries
                .get(worktree_ix)
                .map(|v| &v.entries)
            {
                if entry_ix + 1 < worktree_entries.len() {
                    entry_ix += 1;
                } else {
                    worktree_ix += 1;
                    entry_ix = 0;
                }
            }

            if let Some(VisibleEntriesForWorktree {
                worktree_id,
                entries,
                ..
            }) = self.state.visible_entries.get(worktree_ix)
                && let Some(entry) = entries.get(entry_ix)
            {
                let selection = SelectedEntry {
                    worktree_id: *worktree_id,
                    entry_id: entry.id,
                };
                self.selection = Some(selection);
                if window.modifiers().shift {
                    self.extend_marked_entries(previous_selection, selection);
                }

                self.autoscroll(cx);
                cx.notify();
            }
        } else {
            self.select_first(&SelectFirst {}, window, cx);
        }
    }

    fn select_prev_diagnostic(
        &mut self,
        action: &SelectPrevDiagnostic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.find_entry(
            self.selection.as_ref(),
            true,
            &|entry: GitEntryRef, worktree_id: WorktreeId| {
                self.selection.is_none_or(|selection| {
                    if selection.worktree_id == worktree_id {
                        selection.entry_id != entry.id
                    } else {
                        true
                    }
                }) && entry.is_file()
                    && self
                        .diagnostics
                        .get(&(worktree_id, entry.path.clone()))
                        .is_some_and(|severity| action.severity.matches(*severity))
            },
            cx,
        );

        if let Some(selection) = selection {
            self.selection = Some(selection);
            self.expand_entry(selection.worktree_id, selection.entry_id, cx);
            self.update_visible_entries(
                Some((selection.worktree_id, selection.entry_id)),
                false,
                true,
                window,
                cx,
            );
            cx.notify();
        }
    }

    fn select_next_diagnostic(
        &mut self,
        action: &SelectNextDiagnostic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.find_entry(
            self.selection.as_ref(),
            false,
            &|entry: GitEntryRef, worktree_id: WorktreeId| {
                self.selection.is_none_or(|selection| {
                    if selection.worktree_id == worktree_id {
                        selection.entry_id != entry.id
                    } else {
                        true
                    }
                }) && entry.is_file()
                    && self
                        .diagnostics
                        .get(&(worktree_id, entry.path.clone()))
                        .is_some_and(|severity| action.severity.matches(*severity))
            },
            cx,
        );

        if let Some(selection) = selection {
            self.selection = Some(selection);
            self.expand_entry(selection.worktree_id, selection.entry_id, cx);
            self.update_visible_entries(
                Some((selection.worktree_id, selection.entry_id)),
                false,
                true,
                window,
                cx,
            );
            cx.notify();
        }
    }

    fn select_prev_git_entry(
        &mut self,
        _: &SelectPrevGitEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.find_entry(
            self.selection.as_ref(),
            true,
            &|entry: GitEntryRef, worktree_id: WorktreeId| {
                (self.selection.is_none()
                    || self.selection.is_some_and(|selection| {
                        if selection.worktree_id == worktree_id {
                            selection.entry_id != entry.id
                        } else {
                            true
                        }
                    }))
                    && entry.is_file()
                    && entry.git_summary.index.modified + entry.git_summary.worktree.modified > 0
            },
            cx,
        );

        if let Some(selection) = selection {
            self.selection = Some(selection);
            self.expand_entry(selection.worktree_id, selection.entry_id, cx);
            self.update_visible_entries(
                Some((selection.worktree_id, selection.entry_id)),
                false,
                true,
                window,
                cx,
            );
            cx.notify();
        }
    }

    fn select_prev_directory(
        &mut self,
        _: &SelectPrevDirectory,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.find_visible_entry(
            self.selection.as_ref(),
            true,
            &|entry: GitEntryRef, worktree_id: WorktreeId| {
                self.selection.is_none_or(|selection| {
                    if selection.worktree_id == worktree_id {
                        selection.entry_id != entry.id
                    } else {
                        true
                    }
                }) && entry.is_dir()
            },
            cx,
        );

        if let Some(selection) = selection {
            self.selection = Some(selection);
            self.autoscroll(cx);
            cx.notify();
        }
    }

    fn select_next_directory(
        &mut self,
        _: &SelectNextDirectory,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.find_visible_entry(
            self.selection.as_ref(),
            false,
            &|entry: GitEntryRef, worktree_id: WorktreeId| {
                self.selection.is_none_or(|selection| {
                    if selection.worktree_id == worktree_id {
                        selection.entry_id != entry.id
                    } else {
                        true
                    }
                }) && entry.is_dir()
            },
            cx,
        );

        if let Some(selection) = selection {
            self.selection = Some(selection);
            self.autoscroll(cx);
            cx.notify();
        }
    }

    fn select_next_git_entry(
        &mut self,
        _: &SelectNextGitEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = self.find_entry(
            self.selection.as_ref(),
            false,
            &|entry: GitEntryRef, worktree_id: WorktreeId| {
                self.selection.is_none_or(|selection| {
                    if selection.worktree_id == worktree_id {
                        selection.entry_id != entry.id
                    } else {
                        true
                    }
                }) && entry.is_file()
                    && entry.git_summary.index.modified + entry.git_summary.worktree.modified > 0
            },
            cx,
        );

        if let Some(selection) = selection {
            self.selection = Some(selection);
            self.expand_entry(selection.worktree_id, selection.entry_id, cx);
            self.update_visible_entries(
                Some((selection.worktree_id, selection.entry_id)),
                false,
                true,
                window,
                cx,
            );
            cx.notify();
        }
    }

    fn select_parent(&mut self, _: &SelectParent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((worktree, entry)) = self.selected_sub_entry(cx) {
            if let Some(parent) = entry.path.parent() {
                let worktree = worktree.read(cx);
                if let Some(parent_entry) = worktree.entry_for_path(parent) {
                    self.selection = Some(SelectedEntry {
                        worktree_id: worktree.id(),
                        entry_id: parent_entry.id,
                    });
                    self.autoscroll(cx);
                    cx.notify();
                }
            }
        } else {
            self.select_first(&SelectFirst {}, window, cx);
        }
    }

    fn select_first(&mut self, _: &SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(VisibleEntriesForWorktree {
            worktree_id,
            entries,
            ..
        }) = self.state.visible_entries.first()
            && let Some(entry) = entries.first()
        {
            let selection = SelectedEntry {
                worktree_id: *worktree_id,
                entry_id: entry.id,
            };
            self.selection = Some(selection);
            if window.modifiers().shift {
                self.marked_entries.push(selection);
            }
            self.autoscroll(cx);
            cx.notify();
        }
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(VisibleEntriesForWorktree {
            worktree_id,
            entries,
            ..
        }) = self.state.visible_entries.last()
        {
            let worktree = self.project.read(cx).worktree_for_id(*worktree_id, cx);
            if let (Some(worktree), Some(entry)) = (worktree, entries.last()) {
                let worktree = worktree.read(cx);
                if let Some(entry) = worktree.entry_for_id(entry.id) {
                    let selection = SelectedEntry {
                        worktree_id: *worktree_id,
                        entry_id: entry.id,
                    };
                    self.selection = Some(selection);
                    self.autoscroll(cx);
                    cx.notify();
                }
            }
        }
    }

    fn autoscroll(&mut self, cx: &mut Context<Self>) {
        if let Some((_, _, index)) = self.selection.and_then(|s| self.index_for_selection(s)) {
            self.scroll_handle.scroll_to_item_with_offset(
                index,
                ScrollStrategy::Center,
                self.sticky_items_count,
            );
            cx.notify();
        }
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        let entries = self.disjoint_effective_entries_excluding_roots(cx);
        if !entries.is_empty() {
            self.write_entries_to_system_clipboard(&entries, cx);
            self.clipboard = Some(ClipboardEntry::Cut(entries));
            cx.notify();
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let entries = self.disjoint_effective_entries_excluding_roots(cx);
        if !entries.is_empty() {
            self.write_entries_to_system_clipboard(&entries, cx);
            self.clipboard = Some(ClipboardEntry::Copied(entries));
            cx.notify();
        }
    }

    fn create_paste_path(
        &self,
        source: &SelectedEntry,
        (worktree, target_entry): (Entity<Worktree>, &Entry),
        cx: &App,
    ) -> Option<(Arc<RelPath>, Option<Range<usize>>)> {
        let mut new_path = target_entry.path.to_rel_path_buf();
        // If we're pasting into a file, or a directory into itself, go up one level.
        if target_entry.is_file() || (target_entry.is_dir() && target_entry.id == source.entry_id) {
            new_path.pop();
        }

        let source_worktree = self
            .project
            .read(cx)
            .worktree_for_entry(source.entry_id, cx)?;
        let source_entry = source_worktree.read(cx).entry_for_id(source.entry_id)?;

        let source_file_name = source_entry.path.file_name()?.to_string();
        let Ok(source_file_name_path) = RelPath::from_unix_str(&source_file_name) else {
            return None;
        };
        new_path.push(source_file_name_path);

        let (extension, file_name_without_extension) = if source_entry.is_file() {
            (
                new_path.extension().map(|s| s.to_string()),
                new_path.file_stem()?.to_string(),
            )
        } else {
            (None, source_file_name)
        };

        let file_name_len = file_name_without_extension.len();
        let mut disambiguation_range = None;
        let mut ix = 0;
        {
            let worktree = worktree.read(cx);
            while worktree.entry_for_path(&new_path).is_some() {
                new_path.pop();

                let mut new_file_name = file_name_without_extension.to_string();

                let disambiguation = " copy";
                let mut disambiguation_len = disambiguation.len();

                new_file_name.push_str(disambiguation);

                if ix > 0 {
                    let extra_disambiguation = format!(" {}", ix);
                    disambiguation_len += extra_disambiguation.len();
                    new_file_name.push_str(&extra_disambiguation);
                }
                if let Some(extension) = extension.as_ref() {
                    new_file_name.push_str(".");
                    new_file_name.push_str(extension);
                }

                let Ok(new_file_name_path) = RelPath::from_unix_str(&new_file_name) else {
                    return None;
                };
                new_path.push(new_file_name_path);

                disambiguation_range = Some(0..(file_name_len + disambiguation_len));
                ix += 1;
            }
        }
        Some((new_path.as_rel_path().into(), disambiguation_range))
    }

    fn create_move_path(
        source_entry: &Entry,
        source_path: &ProjectPath,
        destination_path: &ProjectPath,
        destination_is_file: bool,
        destination_worktree: &Worktree,
    ) -> Option<RelPathBuf> {
        let destination_dir = if destination_is_file {
            destination_path.path.parent().unwrap_or(RelPath::empty())
        } else {
            destination_path.path.as_ref()
        };

        let source_name = source_path.path.file_name()?;
        let Ok(source_name_path) = RelPath::from_unix_str(source_name) else {
            return None;
        };

        let mut new_path = destination_dir.to_rel_path_buf();
        new_path.push(source_name_path);
        if destination_path.worktree_id == source_path.worktree_id
            && new_path.as_rel_path() == source_path.path.as_ref()
        {
            return None;
        }

        let (extension, file_name_without_extension) = if source_entry.is_file() {
            (
                new_path.extension().map(|extension| extension.to_string()),
                new_path.file_stem()?.to_string(),
            )
        } else {
            (None, source_name.to_string())
        };

        let mut ix = 0;
        while destination_worktree.entry_for_path(&new_path).is_some() {
            new_path.pop();

            let mut new_file_name = file_name_without_extension.to_string();
            let disambiguation = " copy";
            new_file_name.push_str(disambiguation);

            if ix > 0 {
                new_file_name.push_str(&format!(" {}", ix));
            }
            if let Some(extension) = extension.as_ref() {
                new_file_name.push('.');
                new_file_name.push_str(extension);
            }

            let Ok(new_file_name_path) = RelPath::from_unix_str(&new_file_name) else {
                return None;
            };
            new_path.push(new_file_name_path);
            ix += 1;
        }

        Some(new_path)
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(external_paths) = self.external_paths_from_system_clipboard(cx) {
            let target_entry_id = self
                .selection
                .map(|s| s.entry_id)
                .or(self.state.last_worktree_root_id);
            if let Some(entry_id) = target_entry_id {
                self.drop_external_files(external_paths.paths(), entry_id, window, cx);
            }
            return;
        }

        self.paste_from_internal_clipboard(window, cx);
    }

    fn paste_from_internal_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clipboard_entry) = self
            .clipboard
            .clone()
            .filter(|clipboard_entry| !clipboard_entry.items().is_empty())
        else {
            return;
        };

        let (entries, operation) = match clipboard_entry {
            ClipboardEntry::Copied(entries) => (entries, EntryTransferOperation::Copy),
            ClipboardEntry::Cut(entries) => (entries, EntryTransferOperation::Move),
        };
        // Ours converts the clipboard's cut entry to a copy entry itself, once
        // the transfer has actually completed and only if the clipboard still
        // holds the same cut entries - so upstream's unconditional conversion
        // here would only undo that.
        self.transfer_entries(entries, operation, window, cx);
    }

    fn transfer_entries(
        &mut self,
        entries: BTreeSet<SelectedEntry>,
        operation: EntryTransferOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        maybe!({
            let (worktree, entry) = self.selected_entry_handle(cx)?;
            let entry = entry.clone();
            let worktree_id = worktree.read(cx).id();

            enum EntryTransferTask {
                Rename {
                    task: Task<Result<CreatedEntry>>,
                    from: ProjectPath,
                    to: ProjectPath,
                },
                Copy {
                    task: Task<Result<Option<Entry>>>,
                    destination: ProjectPath,
                },
            }

            let mut transfer_tasks = Vec::new();
            let mut disambiguation_range = None;
            let clip_is_cut = matches!(operation, EntryTransferOperation::Move);
            if entries.len() > MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES {
                project_panel_cap_hit("paste-selection", MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES);
                return None;
            }
            for source_entry in &entries {
                let (new_path, new_disambiguation_range) =
                    self.create_paste_path(source_entry, self.selected_sub_entry(cx)?, cx)?;
                let source_entry_id = source_entry.entry_id;
                let destination: ProjectPath = (worktree_id, new_path).into();
                let task = match operation {
                    EntryTransferOperation::Copy => {
                        let task = self.project.update(cx, |project, cx| {
                            project.copy_entry(source_entry_id, destination.clone(), cx)
                        });
                        EntryTransferTask::Copy { task, destination }
                    }
                    EntryTransferOperation::Move => {
                        let original_path =
                            self.project.read(cx).path_for_entry(source_entry_id, cx)?;
                        let task = self.project.update(cx, |project, cx| {
                            project.rename_entry(source_entry_id, destination.clone(), cx)
                        });
                        EntryTransferTask::Rename {
                            task,
                            from: original_path,
                            to: destination,
                        }
                    }
                };
                transfer_tasks.push(task);
                disambiguation_range = new_disambiguation_range.or(disambiguation_range);
            }

            let item_count = transfer_tasks.len();
            let workspace = self.workspace.clone();
            let original_cut_entries = clip_is_cut.then(|| entries.iter().cloned().collect());

            cx.spawn_in(window, async move |project_panel, mut cx| {
                let mut last_succeed = None;
                let mut changes = Vec::new();

                for task in transfer_tasks {
                    match task {
                        EntryTransferTask::Rename { task, from, to } => {
                            if let Some(CreatedEntry::Included(entry)) = task
                                .await
                                .notify_workspace_async_err(workspace.clone(), &mut cx)
                            {
                                changes.push(Change::Renamed(from, to));
                                last_succeed = Some(entry);
                            }
                        }
                        EntryTransferTask::Copy { task, destination } => {
                            if let Some(Some(entry)) = task
                                .await
                                .notify_workspace_async_err(workspace.clone(), &mut cx)
                            {
                                changes.push(Change::Created(destination));
                                last_succeed = Some(entry);
                            }
                        }
                    }
                }

                let completed_cut_paste = clip_is_cut && !changes.is_empty();
                project_panel
                    .update(cx, |this, cx| {
                        if completed_cut_paste {
                            if let Some(cut_entries) =
                                original_cut_entries.as_ref().filter(|cut_entries| {
                                    matches!(
                                        this.clipboard.as_ref(),
                                        Some(ClipboardEntry::Cut(current_entries))
                                            if current_entries == *cut_entries
                                    )
                                })
                            {
                                this.clipboard = Some(ClipboardEntry::Copied(cut_entries.clone()));
                                cx.notify();
                            }
                        }
                        this.undo_manager.record(changes).log_err();
                    })
                    .ok();

                // update selection
                if let Some(entry) = last_succeed {
                    project_panel
                        .update_in(cx, |project_panel, window, cx| {
                            project_panel.selection = Some(SelectedEntry {
                                worktree_id,
                                entry_id: entry.id,
                            });

                            if item_count == 1 {
                                // open entry if not dir, setting is enabled, and only focus if rename is not pending
                                if !entry.is_dir() {
                                    let settings = ProjectPanelSettings::get_global(cx);
                                    if settings.auto_open.should_open_on_paste() {
                                        project_panel.open_entry(
                                            entry.id,
                                            disambiguation_range.is_none(),
                                            false,
                                            cx,
                                        );
                                    }
                                }

                                if disambiguation_range.is_some() {
                                    cx.defer_in(window, |this, window, cx| {
                                        this.rename_impl(disambiguation_range, window, cx);
                                    });
                                }
                            }
                        })
                        .ok();
                }

                anyhow::Ok(())
            })
            .detach_and_log_err(cx);

            self.expand_entry(worktree_id, entry.id, cx);
            Some(())
        })
    }

    fn download_from_remote(
        &mut self,
        _: &DownloadFromRemote,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.effective_entries();
        if entries.is_empty() {
            return;
        }

        let project = self.project.read(cx);

        // Collect file entries with their worktree_id, path, and relative path for destination
        // For directories, we collect all files under them recursively
        let mut files_to_download: Vec<(WorktreeId, Arc<RelPath>, PathBuf)> = Vec::new();

        'download_entries: for selected in entries.iter() {
            let Some(worktree) = project.worktree_for_id(selected.worktree_id, cx) else {
                continue;
            };
            let worktree = worktree.read(cx);
            let Some(entry) = worktree.entry_for_id(selected.entry_id) else {
                continue;
            };

            if entry.is_file() {
                // Single file: use just the filename
                let filename = entry
                    .path
                    .file_name()
                    .map(str::to_string)
                    .unwrap_or_default();
                if files_to_download.len() >= MAX_PROJECT_PANEL_DOWNLOAD_FILES {
                    project_panel_cap_hit(
                        "remote-download-files",
                        MAX_PROJECT_PANEL_DOWNLOAD_FILES,
                    );
                    break 'download_entries;
                }
                files_to_download.push((
                    selected.worktree_id,
                    entry.path.clone(),
                    PathBuf::from(filename),
                ));
            } else if entry.is_dir() {
                // Directory: collect all files recursively, preserving relative paths
                let dir_name = entry
                    .path
                    .file_name()
                    .map(str::to_string)
                    .unwrap_or_default();
                let base_path = entry.path.clone();

                // Use traverse_from_path to iterate all entries under this directory
                let mut traversal = worktree.traverse_from_path(true, true, true, &entry.path);
                while let Some(child_entry) = traversal.entry() {
                    // Stop when we're no longer under the directory
                    if !child_entry.path.starts_with(&base_path) {
                        break;
                    }

                    if child_entry.is_file() {
                        // Calculate relative path from the directory root
                        let relative_path = child_entry
                            .path
                            .strip_prefix(&base_path)
                            .map(|p| PathBuf::from(dir_name.clone()).join(p.as_unix_str()))
                            .unwrap_or_else(|_| {
                                PathBuf::from(
                                    child_entry
                                        .path
                                        .file_name()
                                        .map(str::to_string)
                                        .unwrap_or_default(),
                                )
                            });
                        if files_to_download.len() >= MAX_PROJECT_PANEL_DOWNLOAD_FILES {
                            project_panel_cap_hit(
                                "remote-download-files",
                                MAX_PROJECT_PANEL_DOWNLOAD_FILES,
                            );
                            break 'download_entries;
                        }
                        files_to_download.push((
                            selected.worktree_id,
                            child_entry.path.clone(),
                            relative_path,
                        ));
                    }
                    traversal.advance();
                }
            }
        }

        if files_to_download.is_empty() {
            return;
        }

        let total_files = files_to_download.len();
        let workspace = self.workspace.clone();

        let destination_dir = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Download".into()),
        });

        let fs = self.fs.clone();
        let notification_id =
            workspace::notifications::NotificationId::Named("download-progress".into());
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = destination_dir.await {
                if let Some(dest_dir) = paths.pop() {
                    // Show initial toast
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_toast(
                                workspace::Toast::new(
                                    notification_id.clone(),
                                    format!("Downloading 0/{} files...", total_files),
                                ),
                                cx,
                            );
                        })
                        .ok();

                    for (index, (worktree_id, entry_path, relative_path)) in
                        files_to_download.into_iter().enumerate()
                    {
                        // Update progress toast
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.show_toast(
                                    workspace::Toast::new(
                                        notification_id.clone(),
                                        format!(
                                            "Downloading {}/{} files...",
                                            index + 1,
                                            total_files
                                        ),
                                    ),
                                    cx,
                                );
                            })
                            .ok();

                        let destination_path = dest_dir.join(&relative_path);

                        // Create parent directories if needed
                        if let Some(parent) = destination_path.parent() {
                            fs.create_dir(parent).await.log_err();
                        }

                        let download_task = this.update(cx, |this, cx| {
                            let project = this.project.clone();
                            project.update(cx, |project, cx| {
                                project.download_file(worktree_id, entry_path, destination_path, cx)
                            })
                        });
                        if let Ok(task) = download_task {
                            task.await.log_err();
                        }
                    }

                    // Show completion toast
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_toast(
                                workspace::Toast::new(
                                    notification_id.clone(),
                                    format!("Downloaded {} files", total_files),
                                ),
                                cx,
                            );
                        })
                        .ok();
                }
            }
        })
        .detach();
    }

    fn duplicate(&mut self, _: &Duplicate, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.disjoint_effective_entries_excluding_roots(cx);
        if entries.is_empty() {
            return;
        }

        self.transfer_entries(entries, EntryTransferOperation::Copy, window, cx);
    }

    fn copy_path(
        &mut self,
        _: &zed_actions::workspace::CopyPath,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let abs_file_paths = {
            let project = self.project.read(cx);
            self.effective_entries()
                .into_iter()
                .filter_map(|entry| {
                    let entry_path = project.path_for_entry(entry.entry_id, cx)?.path;
                    Some(
                        project
                            .worktree_for_id(entry.worktree_id, cx)?
                            .read(cx)
                            .absolutize(&entry_path)
                            .to_string_lossy()
                            .to_string(),
                    )
                })
                .collect::<Vec<_>>()
        };
        if !abs_file_paths.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(abs_file_paths.join("\n")));
        }
    }

    fn copy_relative_path(
        &mut self,
        _: &zed_actions::workspace::CopyRelativePath,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path_style = self.project.read(cx).path_style(cx);
        let file_paths = {
            let project = self.project.read(cx);
            self.effective_entries()
                .into_iter()
                .filter_map(|entry| {
                    Some(
                        project
                            .path_for_entry(entry.entry_id, cx)?
                            .path
                            .display(path_style)
                            .into_owned(),
                    )
                })
                .collect::<Vec<_>>()
        };
        if !file_paths.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(file_paths.join("\n")));
        }
    }

    fn open_file_permalink(
        &mut self,
        _: &git::OpenFilePermalink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project_path) = self.selected_file_project_path(cx) else {
            return;
        };
        open_file_permalink(
            self.project.clone(),
            project_path,
            self.workspace.clone(),
            window,
            cx,
        );
    }

    fn copy_file_permalink(
        &mut self,
        _: &git::CopyFilePermalink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project_path) = self.selected_file_project_path(cx) else {
            return;
        };
        copy_file_permalink(
            self.project.clone(),
            project_path,
            self.workspace.clone(),
            window,
            cx,
        );
    }

    fn selected_file_project_path(&self, cx: &App) -> Option<ProjectPath> {
        self.selected_file(cx).map(|(project_path, _)| project_path)
    }

    fn selected_file<'a>(&self, cx: &'a App) -> Option<(ProjectPath, &'a str)> {
        let (worktree, entry) = self.selected_sub_entry(cx)?;
        if entry.is_dir() {
            return None;
        }
        let worktree = worktree.read(cx);
        let project_path = ProjectPath {
            worktree_id: worktree.id(),
            path: entry.path.clone(),
        };
        Some((project_path, entry_file_name(entry, worktree.root_name())))
    }

    fn reveal_in_finder(
        &mut self,
        _: &RevealInFileManager,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.reveal_in_file_manager_path(cx) {
            self.project
                .update(cx, |project, cx| project.reveal_path(&path, cx));
        }
    }

    fn remove_from_project(
        &mut self,
        _: &RemoveFromProject,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for entry in self.effective_entries().iter() {
            let worktree_id = entry.worktree_id;
            self.project
                .update(cx, |project, cx| project.remove_worktree(worktree_id, cx));
        }
    }

    fn file_abs_paths_to_diff(&self, cx: &Context<Self>) -> Option<(PathBuf, PathBuf)> {
        let mut selections_abs_path = self
            .marked_entries
            .iter()
            .filter_map(|entry| {
                let project = self.project.read(cx);
                let worktree = project.worktree_for_id(entry.worktree_id, cx)?;
                let entry = worktree.read(cx).entry_for_id(entry.entry_id)?;
                if !entry.is_file() {
                    return None;
                }
                Some(worktree.read(cx).absolutize(&entry.path))
            })
            .rev();

        let last_path = selections_abs_path.next()?;
        let previous_to_last = selections_abs_path.next()?;
        Some((previous_to_last, last_path))
    }

    fn compare_marked_files(
        &mut self,
        _: &CompareMarkedFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected_files = self.file_abs_paths_to_diff(cx);
        if let Some((file_path1, file_path2)) = selected_files {
            self.workspace
                .update(cx, |workspace, cx| {
                    FileDiffView::open(
                        file_path1,
                        file_path2,
                        None,
                        workspace.weak_handle(),
                        window,
                        cx,
                    )
                    .detach_and_log_err(cx);
                })
                .ok();
        }
    }

    fn open_system(&mut self, _: &OpenWithSystem, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((worktree, entry)) = self.selected_entry(cx) {
            let abs_path = worktree.absolutize(&entry.path);
            cx.open_with_system(&abs_path);
        }
    }

    fn open_in_terminal(
        &mut self,
        _: &OpenInTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((worktree, entry)) = self.selected_sub_entry(cx) {
            let abs_path = match &entry.canonical_path {
                Some(canonical_path) => canonical_path.to_path_buf(),
                None => worktree.read(cx).absolutize(&entry.path),
            };

            let working_directory = if entry.is_dir() {
                Some(abs_path)
            } else {
                abs_path.parent().map(|path| path.to_path_buf())
            };
            if let Some(working_directory) = working_directory {
                window.dispatch_action(
                    workspace::OpenTerminal {
                        working_directory,
                        local: false,
                    }
                    .boxed_clone(),
                    cx,
                )
            }
        }
    }

    pub fn new_search_in_directory(
        &mut self,
        _: &NewSearchInDirectory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((worktree, entry)) = self.selected_sub_entry(cx) {
            let dir_path = if entry.is_dir() {
                entry.path.clone()
            } else {
                // entry is a file, use its parent directory
                match entry.path.parent() {
                    Some(parent) => Arc::from(parent),
                    None => {
                        // File at root, open search with empty filter
                        window.dispatch_action(
                            Box::new(zed_actions::search::NewSearchInDirectory::default()),
                            cx,
                        );
                        return;
                    }
                }
            };

            let include_root = self.project.read(cx).visible_worktrees(cx).count() > 1;
            let dir_path = if include_root {
                worktree.read(cx).root_name().join(&dir_path)
            } else {
                dir_path.to_rel_path_buf()
            };

            let directory = dir_path
                .display(self.project.read(cx).path_style(cx))
                .into_owned();
            window.dispatch_action(
                Box::new(zed_actions::search::NewSearchInDirectory { directory }),
                cx,
            );
        }
    }

    fn move_worktree_root(
        &mut self,
        entry_to_move: ProjectEntryId,
        destination: ProjectEntryId,
        cx: &mut Context<Self>,
    ) {
        self.project.update(cx, |project, cx| {
            let Some(worktree_to_move) = project.worktree_for_entry(entry_to_move, cx) else {
                return;
            };
            let Some(destination_worktree) = project.worktree_for_entry(destination, cx) else {
                return;
            };

            let worktree_id = worktree_to_move.read(cx).id();
            let destination_id = destination_worktree.read(cx).id();

            project
                .move_worktree(worktree_id, destination_id, cx)
                .log_err();
        });
    }

    fn move_worktree_entry(
        &mut self,
        entry_to_move: ProjectEntryId,
        destination_entry: ProjectEntryId,
        destination_is_file: bool,
        cx: &mut Context<Self>,
    ) -> Option<(ProjectPath, Task<Result<CreatedEntry>>)> {
        if entry_to_move == destination_entry {
            return None;
        }

        let (destination_worktree, rename) = self.project.update(cx, |project, cx| {
            let Some(source_path) = project.path_for_entry(entry_to_move, cx) else {
                return (None, None);
            };
            let Some(destination_path) = project.path_for_entry(destination_entry, cx) else {
                return (None, None);
            };
            let destination_worktree_id = destination_path.worktree_id;
            let Some(source_worktree) = project.worktree_for_entry(entry_to_move, cx) else {
                return (None, None);
            };
            let Some(destination_worktree) = project.worktree_for_id(destination_worktree_id, cx)
            else {
                return (None, None);
            };
            let new_path = {
                let source_worktree = source_worktree.read(cx);
                let Some(source_entry) = source_worktree.entry_for_id(entry_to_move) else {
                    return (Some(destination_worktree_id), None);
                };
                let destination_worktree = destination_worktree.read(cx);
                let Some(new_path) = Self::create_move_path(
                    source_entry,
                    &source_path,
                    &destination_path,
                    destination_is_file,
                    &destination_worktree,
                ) else {
                    return (Some(destination_worktree_id), None);
                };
                new_path
            };
            // Ours' `create_move_path` keeps the fork's disambiguation (a move onto
            // an existing name becomes "name copy.ext"); upstream's shape carries
            // the new path back so the caller can explain a failed move.
            let new_project_path: ProjectPath = (destination_worktree_id, new_path).into();
            let rename = (new_project_path.path.as_ref() != source_path.path.as_ref()).then(|| {
                let task = project.rename_entry(entry_to_move, new_project_path.clone(), cx);
                (new_project_path, task)
            });

            (Some(destination_worktree_id), rename)
        });

        if let Some(destination_worktree) = destination_worktree {
            self.expand_entry(destination_worktree, destination_entry, cx);
        }
        rename
    }

    fn index_for_selection(&self, selection: SelectedEntry) -> Option<(usize, usize, usize)> {
        self.index_for_entry(selection.entry_id, selection.worktree_id)
    }

    fn disjoint_effective_entries(&self, cx: &App) -> BTreeSet<SelectedEntry> {
        let entries = self.disjoint_entries(self.effective_entries(), cx);
        cap_project_panel_entry_set(entries, "effective-selection").unwrap_or_default()
    }

    fn disjoint_effective_entries_excluding_roots(&self, cx: &App) -> BTreeSet<SelectedEntry> {
        let project = self.project.read(cx);
        let entries = self
            .effective_entries()
            .into_iter()
            .filter(|entry| !project.entry_is_worktree_root(entry.entry_id, cx))
            .collect();
        self.disjoint_entries(entries, cx)
    }

    fn disjoint_entries(
        &self,
        entries: BTreeSet<SelectedEntry>,
        cx: &App,
    ) -> BTreeSet<SelectedEntry> {
        let mut sanitized_entries = BTreeSet::new();
        if entries.is_empty() {
            return sanitized_entries;
        }

        let Some(entries) = cap_project_panel_entry_set(entries, "disjoint-selection") else {
            return sanitized_entries;
        };

        let project = self.project.read(cx);
        let entries_by_worktree: HashMap<WorktreeId, Vec<SelectedEntry>> = entries
            .into_iter()
            .fold(HashMap::default(), |mut map, entry| {
                map.entry(entry.worktree_id).or_default().push(entry);
                map
            });

        for (worktree_id, worktree_entries) in entries_by_worktree {
            if let Some(worktree) = project.worktree_for_id(worktree_id, cx) {
                let worktree = worktree.read(cx);
                let dir_paths = worktree_entries
                    .iter()
                    .filter_map(|entry| {
                        worktree.entry_for_id(entry.entry_id).and_then(|entry| {
                            if entry.is_dir() {
                                Some(entry.path.as_ref())
                            } else {
                                None
                            }
                        })
                    })
                    .collect::<BTreeSet<_>>();

                sanitized_entries.extend(worktree_entries.into_iter().filter(|entry| {
                    let Some(entry_info) = worktree.entry_for_id(entry.entry_id) else {
                        return false;
                    };
                    let entry_path = entry_info.path.as_ref();
                    let inside_selected_dir = dir_paths.iter().any(|&dir_path| {
                        entry_path != dir_path && entry_path.starts_with(dir_path)
                    });
                    !inside_selected_dir
                }));
            }
        }

        sanitized_entries
    }

    fn drag_move_entries(
        &self,
        entries: BTreeSet<SelectedEntry>,
        cx: &App,
    ) -> BTreeSet<SelectedEntry> {
        {
            let project = self.project.read(cx);
            if entries.len() == 1
                && let Some(entry) = entries.iter().next().copied()
                && project.entry_is_worktree_root(entry.entry_id, cx)
            {
                return BTreeSet::from([entry]);
            }
        }

        self.disjoint_entries(entries, cx)
    }

    fn effective_entries(&self) -> BTreeSet<SelectedEntry> {
        if let Some(selection) = self.selection {
            let selection = SelectedEntry {
                entry_id: self.resolve_entry(selection.entry_id),
                worktree_id: selection.worktree_id,
            };

            // Default to using just the selected item when nothing is marked.
            if self.marked_entries.is_empty() {
                return BTreeSet::from([selection]);
            }

            // Allow operating on the selected item even when something else is marked,
            // making it easier to perform one-off actions without clearing a mark.
            if self.marked_entries.len() == 1 && !self.marked_entries.contains(&selection) {
                return BTreeSet::from([selection]);
            }
        }

        // Return only marked entries since we've already handled special cases where
        // only selection should take precedence. At this point, marked entries may or
        // may not include the current selection, which is intentional.
        let marked_entries = self
            .marked_entries
            .iter()
            .take(MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES + 1)
            .map(|entry| SelectedEntry {
                entry_id: self.resolve_entry(entry.entry_id),
                worktree_id: entry.worktree_id,
            })
            .collect::<BTreeSet<_>>();
        cap_project_panel_entry_set(marked_entries, "marked-selection").unwrap_or_default()
    }

    fn selected_entries_count(&self, cx: &App) -> usize {
        self.disjoint_effective_entries(cx).len()
    }

    fn selected_entries_count_label(selected_count: usize) -> String {
        if selected_count == 1 {
            "1 selected".to_string()
        } else {
            format!("{selected_count} selected")
        }
    }

    fn clipboard_operation_summary(&self) -> Option<operation_status::ClipboardOperationSummary> {
        let clipboard = self.clipboard.as_ref()?;
        let mode = if clipboard.is_cut() {
            operation_status::ClipboardOperationMode::Move
        } else {
            operation_status::ClipboardOperationMode::Copy
        };
        operation_status::ClipboardOperationSummary::new(mode, clipboard.items().len())
    }

    fn dx_explorer_summary(&self, source_kind: DxExplorerSourceKind) -> DxExplorerSummary {
        let visible_summary = self.state.dx_explorer_visible_summary;
        let folder_media_previews = self.folder_media_previews.borrow();
        let cached_media_folder_count = folder_media_previews
            .values()
            .filter(|preview| preview.is_some())
            .count();
        let cached_media_item_count = folder_media_previews
            .values()
            .filter_map(|preview| preview.as_ref())
            .map(|preview| preview.total_count)
            .sum();
        let source_kind = if self.state.visible_entries.is_empty() {
            DxExplorerSourceKind::Empty
        } else {
            source_kind
        };

        DxExplorerSummary {
            source_kind,
            worktree_count: self.state.visible_entries.len(),
            visible_entry_count: visible_summary.entry_count,
            skipped_entry_count: visible_summary.skipped_entry_count,
            expanded_dir_count: self
                .state
                .expanded_dir_ids
                .values()
                .map(|entries| entries.len())
                .sum(),
            visible_file_count: visible_summary.file_count,
            visible_folder_count: visible_summary.folder_count,
            visible_file_bytes: visible_summary.file_bytes,
            cached_media_folder_count,
            cached_media_item_count,
        }
    }

    fn visible_storage_entries(state: &State) -> impl Iterator<Item = (WorktreeId, &Entry)> + '_ {
        state.visible_entries.iter().flat_map(|visible_worktree| {
            visible_worktree
                .entries
                .iter()
                .map(move |entry| (visible_worktree.worktree_id, entry.as_ref()))
        })
    }

    fn dx_explorer_count_label(value: usize, singular: &str, plural: &str) -> String {
        if value == 1 {
            format!("1 {singular}")
        } else {
            format!("{value} {plural}")
        }
    }

    fn render_dx_explorer_metric(label: String) -> AnyElement {
        Label::new(label)
            .size(LabelSize::Small)
            .color(Color::Muted)
            .truncate()
            .into_any_element()
    }

    fn render_dx_explorer_storage_drilldown(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.storage_details_visible {
            return None;
        }

        let overview = self.state.dx_explorer_storage_overview.clone();
        let items = self.state.dx_explorer_storage_drilldown.clone();
        if items.is_empty() && overview.visible_file_count == 0 && overview.cached_folder_count == 0
        {
            return None;
        }

        let rows = items
            .into_iter()
            .map(|item| self.render_dx_explorer_storage_drilldown_row(item, cx))
            .collect::<Vec<_>>();
        let sort_mode = self.storage_sort_mode;
        let panel = cx.entity().downgrade();
        let panel_id = cx.entity().entity_id();
        let storage_sort_menu_id =
            SharedString::from(format!("dx-explorer-storage-sort-menu-{panel_id:?}"));
        let storage_sort_button_id =
            SharedString::from(format!("dx-explorer-storage-sort-button-{panel_id:?}"));
        let mut metrics = Vec::new();
        if overview.visible_file_count > 0 {
            metrics.push(Self::dx_explorer_count_label(
                overview.visible_file_count,
                "file",
                "files",
            ));
            metrics.push(storage::format_file_size(overview.visible_file_bytes));
        }
        if overview.cached_direct_file_count > 0 {
            metrics.push(Self::dx_explorer_count_label(
                overview.cached_direct_file_count,
                "indexed file",
                "indexed files",
            ));
            metrics.push(format!(
                "{} indexed",
                storage::format_file_size(overview.cached_direct_file_bytes)
            ));
        }
        if let Some(modified_label) = storage::format_modified_label(overview.latest_modified_at) {
            metrics.push(modified_label);
        }
        let storage_sort_tooltip = if metrics.is_empty() {
            format!("Sort by {}", sort_mode.label())
        } else {
            format!("Sort by {}\n{}", sort_mode.label(), metrics.join("\n"))
        };

        Some(
            v_flex()
                .id("dx-explorer-storage-drilldown")
                .w_full()
                .gap_0p5()
                .px_1()
                .py_0p5()
                .border_b_1()
                .border_color(cx.theme().colors().border.opacity(0.6))
                .bg(cx.theme().colors().panel_background)
                .child(
                    ListHeader::new("Folder Storage")
                        .start_slot(
                            Icon::new(dx_icon(DxUiIcon::Storage))
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .end_slot::<AnyElement>(
                            h_flex()
                                .min_w_0()
                                .items_center()
                                .gap_1()
                                .child(Self::render_dx_explorer_metric(sort_mode.status_label()))
                                .child(
                                    div().flex_none().child(
                                        PopoverMenu::new(storage_sort_menu_id)
                                        .trigger_with_tooltip(
                                            IconButton::new(
                                                storage_sort_button_id,
                                                IconName::ListFilter,
                                            )
                                            .shape(IconButtonShape::Square)
                                            .style(ButtonStyle::Subtle)
                                            .icon_size(IconSize::Small)
                                            .icon_color(Color::Muted)
                                            .tab_index(0_isize)
                                            .track_focus(&self.focus_handle(cx)),
                                            Tooltip::text(storage_sort_tooltip),
                                        )
                                        .anchor(gpui::Anchor::TopRight)
                                        .menu(move |window, cx| {
                                            let panel = panel.clone();
                                            Some(ContextMenu::build(
                                                window,
                                                cx,
                                                move |menu, _window, _cx| {
                                                    StorageSortMode::ALL.into_iter().fold(
                                                        menu.header("Sort Folders"),
                                                        |menu, mode| {
                                                            let panel = panel.clone();
                                                            let label = mode.menu_label(sort_mode);
                                                            menu.entry(
                                                                label,
                                                                None,
                                                                move |_window, cx| {
                                                                    panel
                                                                        .update_in(
                                                                            cx,
                                                                            |this, window, cx| {
                                                                                this.storage_sort_mode = mode;
                                                                                this.update_visible_entries(
                                                                                    None, false, false, window, cx,
                                                                                );
                                                                                cx.notify();
                                                                            },
                                                                        )
                                                                        .log_err();
                                                                },
                                                            )
                                                        },
                                                    )
                                                },
                                            ))
                                        })
                                        .into_any_element(),
                                    )
                                )
                                .into_any_element(),
                        ),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    fn render_dx_explorer_storage_drilldown_row(
        &self,
        item: storage::StorageFolderItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = SelectedEntry {
            worktree_id: item.worktree_id,
            entry_id: item.entry_id,
        };
        let is_selected = self.selection == Some(target);
        let file_count = Self::dx_explorer_count_label(item.file_count, "file", "files");
        let storage_label = storage::format_file_size(item.file_bytes);
        let modified_label = storage::format_modified_label(item.latest_modified_at);
        let largest_files = item
            .largest_files
            .iter()
            .map(|file| {
                format!(
                    "{} {}",
                    file.label,
                    storage::format_file_size(file.file_bytes)
                )
            })
            .collect::<Vec<_>>();
        let tooltip = if largest_files.is_empty() {
            format!("{} - {file_count} - {storage_label}", item.path_label)
        } else {
            format!(
                "{} - {file_count} - {storage_label} - Largest files: {}",
                item.path_label,
                largest_files.join(" / ")
            )
        };

        ListItem::new(SharedString::from(format!(
            "dx-explorer-storage-drilldown-{}-{}",
            item.worktree_id.to_usize(),
            item.entry_id.to_usize()
        )))
        .spacing(ListItemSpacing::Dense)
        .toggle_state(is_selected)
        .tab_index(0_isize)
        .track_focus(&self.focus_handle(cx))
        .tooltip(move |_window, cx| Tooltip::with_meta("Folder", None, tooltip.clone(), cx))
        .on_click(cx.listener(move |this, _, window, cx| {
            let target_is_current_dir = {
                let project = this.project.read(cx);
                project
                    .worktree_for_id(target.worktree_id, cx)
                    .and_then(|worktree| {
                        worktree
                            .read(cx)
                            .entry_for_id(target.entry_id)
                            .map(|entry| entry.is_dir())
                    })
                    .unwrap_or(false)
            };
            if !target_is_current_dir {
                return;
            }

            this.focus_handle(cx).focus(window, cx);
            this.expand_entry(target.worktree_id, target.entry_id, cx);
            this.update_visible_entries(
                Some((target.worktree_id, target.entry_id)),
                false,
                true,
                window,
                cx,
            );
        }))
        .start_slot::<AnyElement>(
            h_flex()
                .items_center()
                .gap_1()
                .child(render_dx_explorer_storage_heat_indicator(item.heat_level))
                .into_any_element(),
        )
        .child(
            Label::new(item.label)
                .size(LabelSize::Small)
                .color(Color::Default)
                .truncate(),
        )
        .end_slot::<AnyElement>(
            h_flex()
                .gap_1()
                .justify_end()
                .overflow_hidden()
                .when_some(modified_label, |this, modified_label| {
                    this.child(
                        Label::new(modified_label)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                })
                .child(
                    Label::new(format!("{file_count} / {storage_label}"))
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                )
                .into_any_element(),
        )
        .into_any_element()
    }

    fn storage_root_shortcuts_allowed(&self, cx: &mut Context<Self>) -> bool {
        if !self.storage_details_visible {
            return false;
        }

        let project = self.project.read(cx);
        !project.is_read_only(cx)
            && (project.is_local() || project.is_via_wsl_with_host_interop(cx))
    }

    fn toggle_storage_details_visible(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The treemap and the drilldown are one user-visible choice, so showing
        // one hides the other. See `storage_surface()`.
        self.disk_tree_visible = false;

        self.storage_details_visible = !self.storage_details_visible;

        if self.storage_details_visible {
            self.refresh_dx_explorer_storage_roots(cx);
        } else {
            self.storage_root_shortcuts.clear();
        }

        self.update_visible_entries(None, false, false, window, cx);
        cx.notify();
    }

    /// Show the treemap, or hide it if it is already showing.
    ///
    /// The treemap gets the Storage strip too - it is the same set of roots, and
    /// picking a volume is the first thing anyone wants from a disk view.
    ///
    /// The scan is *not* started here. Building the tree is cheap; the first scan
    /// walks a volume and takes seconds, so it belongs to the treemap's first
    /// render, where it can show progress rather than appearing to hang.
    pub fn toggle_disk_tree_visible(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = !self.disk_tree_visible;
        self.disk_tree_visible = next;
        self.storage_details_visible = false;

        if next {
            self.refresh_dx_explorer_storage_roots(cx);
            self.ensure_disk_tree(cx);
        }

        self.update_visible_entries(None, false, false, window, cx);
        cx.notify();
    }

    /// Flip the Media accordion. The shelf itself is a pure function of the
    /// flag; the Disclosure in its header calls back here through the entity.
    pub(crate) fn toggle_media_expanded(&mut self, cx: &mut Context<Self>) {
        self.media_expanded = !self.media_expanded;
        cx.notify();
    }

    fn render_dx_explorer_storage_root_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.storage_root_shortcuts_allowed(cx) {
            return None;
        }

        storage_roots_view::render_storage_root_strip(
            self.storage_root_shortcuts.clone(),
            cx.entity().downgrade(),
            self.focus_handle(cx),
            cx,
        )
    }

    fn refresh_dx_explorer_storage_roots(&mut self, cx: &mut Context<Self>) {
        if !self.storage_root_shortcuts_allowed(cx) {
            self.storage_root_shortcuts.clear();
            return;
        }

        let generation = self.storage_root_refresh_generation.get().saturating_add(1);
        self.storage_root_refresh_generation.set(generation);
        self.storage_root_refresh_requested_at
            .set(Some(Instant::now()));
        self.storage_root_refresh_task = cx.spawn(async move |this, cx| {
            let shortcuts = cx
                .background_spawn(async move { storage_roots::collect_storage_root_shortcuts() })
                .await;
            this.update(cx, move |this, cx| {
                if this.storage_root_refresh_generation.get() != generation {
                    return;
                }
                if !this.storage_root_shortcuts_allowed(cx) {
                    this.storage_root_shortcuts.clear();
                    cx.notify();
                    return;
                }
                this.storage_root_shortcuts = shortcuts;
                cx.notify();
            })
            .log_err();
        });
    }

    fn refresh_dx_explorer_storage_roots_after_interval(&mut self, cx: &mut Context<Self>) {
        if !self.storage_root_shortcuts_allowed(cx) {
            self.storage_root_shortcuts.clear();
            return;
        }

        if self
            .storage_root_refresh_requested_at
            .get()
            .is_some_and(|requested_at| {
                requested_at.elapsed() < PROJECT_PANEL_STORAGE_ROOT_REFRESH_INTERVAL
            })
        {
            return;
        }

        self.refresh_dx_explorer_storage_roots(cx);
    }

    pub(crate) fn open_dx_explorer_storage_root(
        &mut self,
        path: PathBuf,
        shortcut_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.storage_root_shortcuts_allowed(cx) {
            return;
        }

        if !path.is_absolute() || !path.is_dir() {
            return;
        }

        // With the treemap up, a drive in the strip is a place to *look*, not a
        // workspace to open: it retargets the treemap and rescans from there.
        // Opening `C:\` as a workspace would drop the user out of the panel
        // they clicked in, which is not what a storage strip promises.
        if self.storage_surface() == Some(StorageSurface::Treemap) {
            disk_tree::scan::set_root(self, path, shortcut_id, cx);
            return;
        }

        if let Some(task) = self
            .workspace
            .update(cx, |workspace, cx| {
                workspace.open_workspace_for_paths(OpenMode::Activate, vec![path], window, cx)
            })
            .log_err()
        {
            task.detach_and_log_err(cx);
        }
    }

    fn render_dx_explorer_header(
        &self,
        summary: DxExplorerSummary,
        has_worktree: bool,
        is_read_only: bool,
        selected_count: usize,
        selection_toolbar: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let project_panel_settings = ProjectPanelSettings::get_global(cx);
        let show_ignored_entries = !project_panel_settings.hide_gitignore;
        let show_hidden_entries = !project_panel_settings.hide_hidden;
        let source_label = summary.source_kind.label();
        let header_focus_handle = self.focus_handle(cx);
        let open_project_focus_handle = header_focus_handle.clone();
        let open_file_focus_handle = header_focus_handle.clone();
        let open_file_tooltip_focus_handle = open_file_focus_handle.clone();
        let new_file_focus_handle = header_focus_handle.clone();
        let new_file_tooltip_focus_handle = new_file_focus_handle.clone();
        let new_folder_focus_handle = header_focus_handle.clone();
        let new_folder_tooltip_focus_handle = new_folder_focus_handle.clone();
        let storage_details_focus_handle = header_focus_handle.clone();
        let disk_tree_focus_handle = header_focus_handle.clone();
        let project_options_focus_handle = header_focus_handle.clone();
        let panel_for_project_options = cx.entity().downgrade();
        let panel_id = cx.entity().entity_id();
        let project_options_menu_id =
            SharedString::from(format!("dx-explorer-project-options-menu-{panel_id:?}"));
        let project_options_button_id =
            SharedString::from(format!("dx-explorer-project-options-{panel_id:?}"));
        let storage_details_button_id =
            SharedString::from(format!("dx-explorer-storage-details-{panel_id:?}"));
        let disk_tree_button_id = SharedString::from(format!("dx-explorer-disk-tree-{panel_id:?}"));
        // Read through `storage_surface()`, not straight off the field, so the header
        // cannot disagree with what is actually drawn below it.
        let disk_tree_visible = self.storage_surface() == Some(StorageSurface::Treemap);
        let storage_details_visible = self.storage_details_visible;

        let _header_summary_meta = [
            format!("Source: {source_label}"),
            format!(
                "Roots: {}",
                Self::dx_explorer_count_label(summary.worktree_count, "root", "roots")
            ),
            format!(
                "Files: {}",
                Self::dx_explorer_count_label(summary.visible_file_count, "file", "files")
            ),
            format!(
                "Folders: {}",
                Self::dx_explorer_count_label(summary.visible_folder_count, "folder", "folders")
            ),
            format!(
                "Entries: {}",
                Self::dx_explorer_count_label(summary.visible_entry_count, "entry", "entries")
            ),
            format!(
                "Omitted: {}",
                Self::dx_explorer_count_label(summary.skipped_entry_count, "omitted", "omitted")
            ),
            format!(
                "Size: {}",
                storage::format_file_size(summary.visible_file_bytes)
            ),
            format!(
                "Expanded: {}",
                Self::dx_explorer_count_label(summary.expanded_dir_count, "folder", "folders")
            ),
            format!(
                "Media folders: {}",
                Self::dx_explorer_count_label(
                    summary.cached_media_folder_count,
                    "folder",
                    "folders"
                )
            ),
            format!(
                "Media items: {}",
                Self::dx_explorer_count_label(summary.cached_media_item_count, "item", "items")
            ),
        ]
        .join("\n");

        let _legacy_header_controls = h_flex()
            .flex_none()
            .items_center()
            .gap_0p5()
            .child(
                h_flex()
                    .id("dx-explorer-source-controls")
                    .gap_0p5()
                    .child(
                        IconButton::new("dx-explorer-open-project", dx_icon(DxUiIcon::OpenProject))
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .icon_size(IconSize::Small)
                            .tab_index(0_isize)
                            .track_focus(&open_project_focus_handle)
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action_in(
                                    "Open project",
                                    &workspace::Open::default(),
                                    &open_project_focus_handle,
                                    cx,
                                )
                            })
                            .on_click(move |_, window, cx| {
                                window
                                    .dispatch_action(workspace::Open::default().boxed_clone(), cx);
                            }),
                    )
                    .child(
                        IconButton::new("dx-explorer-open-file", dx_icon(DxUiIcon::OpenFile))
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .icon_size(IconSize::Small)
                            .disabled(!has_worktree)
                            .when(has_worktree, |button| {
                                button
                                    .tab_index(0_isize)
                                    .track_focus(&open_file_focus_handle)
                            })
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action_in(
                                    "Open file",
                                    &ToggleFileFinder::default(),
                                    &open_file_tooltip_focus_handle,
                                    cx,
                                )
                            })
                            .on_click(move |_, window, cx| {
                                window
                                    .dispatch_action(ToggleFileFinder::default().boxed_clone(), cx);
                            }),
                    ),
            )
            .child(Divider::vertical().color(ui::DividerColor::BorderFaded))
            .child(
                h_flex()
                    .id("dx-explorer-edit-controls")
                    .gap_0p5()
                    .child(
                        IconButton::new("dx-explorer-new-file", IconName::File)
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .icon_size(IconSize::Small)
                            .disabled(is_read_only || !has_worktree)
                            .when(!is_read_only && has_worktree, |button| {
                                button
                                    .tab_index(0_isize)
                                    .track_focus(&new_file_focus_handle)
                            })
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action_in(
                                    "New file",
                                    &NewFile,
                                    &new_file_tooltip_focus_handle,
                                    cx,
                                )
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.focus_handle(cx).focus(window, cx);
                                this.new_file(&NewFile, window, cx);
                            })),
                    )
                    .child(
                        IconButton::new("dx-explorer-new-folder", IconName::FolderOpenAdd)
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .icon_size(IconSize::Small)
                            .disabled(is_read_only || !has_worktree)
                            .when(!is_read_only && has_worktree, |button| {
                                button
                                    .tab_index(0_isize)
                                    .track_focus(&new_folder_focus_handle)
                            })
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action_in(
                                    "New folder",
                                    &NewDirectory,
                                    &new_folder_tooltip_focus_handle,
                                    cx,
                                )
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.focus_handle(cx).focus(window, cx);
                                this.new_directory(&NewDirectory, window, cx);
                            })),
                    ),
            )
            .child(
                PopoverMenu::new(project_options_menu_id)
                    .trigger_with_tooltip(
                        ui::Button::new(project_options_button_id, "Options")
                            .style(ButtonStyle::Subtle)
                            .label_size(ui::LabelSize::Small)
                            .tab_index(0_isize)
                            .track_focus(&project_options_focus_handle),
                        Tooltip::text("Project options"),
                    )
                    .anchor(gpui::Anchor::TopRight)
                    .menu(move |window, cx| {
                        let panel = panel_for_project_options.clone();
                        let panel_for_storage_details = panel;
                        Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                            menu.header("Project View")
                                .action_checked_with_disabled(
                                    if show_ignored_entries {
                                        "Ignored files visible"
                                    } else {
                                        "Ignored files hidden"
                                    },
                                    ToggleHideGitIgnore.boxed_clone(),
                                    show_ignored_entries,
                                    !has_worktree,
                                )
                                .action_checked_with_disabled(
                                    if show_hidden_entries {
                                        "Hidden files visible"
                                    } else {
                                        "Hidden files hidden"
                                    },
                                    ToggleHideHidden.boxed_clone(),
                                    show_hidden_entries,
                                    !has_worktree,
                                )
                                .entry(
                                    if storage_details_visible {
                                        "Hide storage details"
                                    } else {
                                        "Show storage details"
                                    },
                                    None,
                                    move |_window, cx| {
                                        if has_worktree {
                                            panel_for_storage_details
                                                .update_in(cx, |this, window, cx| {
                                                    this.toggle_storage_details_visible(window, cx);
                                                })
                                                .log_err();
                                        }
                                    },
                                )
                                .action_disabled_when(
                                    !has_worktree,
                                    "Project symbols",
                                    ToggleProjectSymbols.boxed_clone(),
                                )
                                .action_disabled_when(
                                    !has_worktree,
                                    "Collapse folders",
                                    CollapseAllEntries.boxed_clone(),
                                )
                        }))
                    }),
            )
            .child(
                IconButton::new(storage_details_button_id, dx_icon(DxUiIcon::Storage))
                    .shape(IconButtonShape::Square)
                    .style(ButtonStyle::Subtle)
                    .icon_size(IconSize::Small)
                    .icon_color(if storage_details_visible {
                        Color::Accent
                    } else {
                        Color::Muted
                    })
                    .disabled(!has_worktree)
                    .when(has_worktree, |button| {
                        button
                            .tab_index(0_isize)
                            .track_focus(&storage_details_focus_handle)
                    })
                    .tooltip(Tooltip::text(if storage_details_visible {
                        "Hide storage details"
                    } else {
                        "Show storage details"
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_storage_details_visible(window, cx);
                    })),
            )
            // The treemap's own toggle, immediately beside the drilldown's, so the
            // relationship between "the list" and "the picture of the same data"
            // is visible rather than something to discover in the palette.
            .when(has_worktree, |header| {
                header.child(
                    IconButton::new(disk_tree_button_id, dx_icon(DxUiIcon::Storage))
                        .shape(IconButtonShape::Square)
                        .style(ButtonStyle::Subtle)
                        .icon_size(IconSize::Small)
                        .icon_color(if disk_tree_visible {
                            Color::Accent
                        } else {
                            Color::Muted
                        })
                        .tab_index(0_isize)
                        .track_focus(&disk_tree_focus_handle)
                        .tooltip(Tooltip::text(if disk_tree_visible {
                            "Show storage list"
                        } else {
                            "Show disk tree"
                        }))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_disk_tree_visible(window, cx);
                        })),
                )
            })
            .child(self.render_side_panel_header_controls("dx-explorer", cx));

        let more_menu_id = SharedString::from(format!("dx-explorer-more-menu-{panel_id:?}"));
        let more_button_id = SharedString::from(format!("dx-explorer-more-{panel_id:?}"));
        let panel_for_more_storage = cx.entity().downgrade();
        let more_control = PopoverMenu::new(more_menu_id)
            .trigger_with_tooltip(
                IconButton::new(more_button_id, IconName::Ellipsis)
                    .shape(IconButtonShape::Square)
                    .style(ButtonStyle::Subtle)
                    .icon_size(IconSize::Small)
                    .tab_index(0_isize)
                    .track_focus(&header_focus_handle),
                Tooltip::text("More project actions"),
            )
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| {
                let storage_panel = panel_for_more_storage.clone();
                Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                    menu.action("Open Project", workspace::Open::default().boxed_clone())
                        .action_disabled_when(
                            !has_worktree,
                            "Open File",
                            ToggleFileFinder::default().boxed_clone(),
                        )
                        .separator()
                        .action_disabled_when(
                            is_read_only || !has_worktree,
                            "New File",
                            NewFile.boxed_clone(),
                        )
                        .action_disabled_when(
                            is_read_only || !has_worktree,
                            "New Folder",
                            NewDirectory.boxed_clone(),
                        )
                        .separator()
                        .entry(
                            if storage_details_visible {
                                "Hide Storage Details"
                            } else {
                                "Show Storage Details"
                            },
                            None,
                            move |_window, cx| {
                                if has_worktree {
                                    storage_panel
                                        .update_in(cx, |this, window, cx| {
                                            this.toggle_storage_details_visible(window, cx);
                                        })
                                        .log_err();
                                }
                            },
                        )
                        .separator()
                        .header("Project View")
                        .action_checked_with_disabled(
                            if show_ignored_entries {
                                "Ignored files visible"
                            } else {
                                "Ignored files hidden"
                            },
                            ToggleHideGitIgnore.boxed_clone(),
                            show_ignored_entries,
                            !has_worktree,
                        )
                        .action_checked_with_disabled(
                            if show_hidden_entries {
                                "Hidden files visible"
                            } else {
                                "Hidden files hidden"
                            },
                            ToggleHideHidden.boxed_clone(),
                            show_hidden_entries,
                            !has_worktree,
                        )
                        .action_disabled_when(
                            !has_worktree,
                            "Project Symbols",
                            ToggleProjectSymbols.boxed_clone(),
                        )
                        .action_disabled_when(
                            !has_worktree,
                            "Collapse Folders",
                            CollapseAllEntries.boxed_clone(),
                        )
                        .separator()
                        .action("Project Settings", zed_actions::OpenSettings.boxed_clone())
                }))
            })
            .into_any_element();

        let header_controls = h_flex()
            .items_center()
            .gap_0p5()
            .when_some(selection_toolbar, |this, toolbar| this.child(toolbar))
            .child(more_control)
            .child(self.render_side_panel_header_controls("dx-explorer", cx));

        // Relocated custom toolbar into the native tree header area
        let header_title = if selected_count > 0 {
            Self::selected_entries_count_label(selected_count)
        } else {
            "Project".to_string()
        };
        ListHeader::new(header_title)
            .inset(true)
            .end_slot::<AnyElement>(header_controls.into_any_element())
            .into_any_element()
    }

    fn render_side_panel_header_controls(
        &self,
        id_prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div().pr_0p5().child(side_panel_header_controls(
            id_prefix,
            self.workspace.clone(),
            cx.entity().entity_id(),
            cx,
        ))
    }

    fn render_selected_entries_toolbar(
        &self,
        is_read_only: bool,
        is_remote: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let clipboard_operation = self.clipboard_operation_summary();
        let clipboard_operation_for_paste = clipboard_operation;
        let can_paste_to_selection = clipboard_operation_for_paste.is_some();
        let paste_tooltip = clipboard_operation_for_paste
            .map(|operation| operation.mode.paste_tooltip())
            .unwrap_or("Paste Here");
        let toolbar_focus_handle = self.focus_handle(cx);
        let copy_selection_focus_handle = toolbar_focus_handle.clone();
        let copy_selection_tooltip_focus_handle = copy_selection_focus_handle.clone();
        let cut_selection_focus_handle = toolbar_focus_handle.clone();
        let cut_selection_tooltip_focus_handle = cut_selection_focus_handle.clone();
        let duplicate_selection_focus_handle = toolbar_focus_handle.clone();
        let duplicate_selection_tooltip_focus_handle = duplicate_selection_focus_handle.clone();
        let paste_selection_focus_handle = toolbar_focus_handle.clone();
        let paste_selection_tooltip_focus_handle = paste_selection_focus_handle.clone();
        let trash_selection_focus_handle = toolbar_focus_handle;
        let trash_selection_tooltip_focus_handle = trash_selection_focus_handle.clone();

        h_flex()
            .id("project-panel-selection-toolbar")
            .items_center()
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap_0p5()
                    .child(
                        IconButton::new("project-panel-copy-selection", dx_icon(DxUiIcon::Copy))
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .icon_size(IconSize::Small)
                            .tab_index(0_isize)
                            .track_focus(&copy_selection_focus_handle)
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action_in(
                                    "Copy selected",
                                    &Copy {},
                                    &copy_selection_tooltip_focus_handle,
                                    cx,
                                )
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.focus_handle(cx).focus(window, cx);
                                this.copy(&Copy {}, window, cx);
                            })),
                    )
                    .when(!is_read_only, |this| {
                        this.child(
                            IconButton::new("project-panel-cut-selection", IconName::Scissors)
                                .shape(IconButtonShape::Square)
                                .style(ButtonStyle::Subtle)
                                .icon_size(IconSize::Small)
                                .tab_index(0_isize)
                                .track_focus(&cut_selection_focus_handle)
                                .tooltip(move |_window, cx| {
                                    Tooltip::for_action_in(
                                        "Cut selected",
                                        &Cut {},
                                        &cut_selection_tooltip_focus_handle,
                                        cx,
                                    )
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.focus_handle(cx).focus(window, cx);
                                    this.cut(&Cut {}, window, cx);
                                })),
                        )
                    })
                    .when(!is_read_only, |this| {
                        this.child(
                            IconButton::new(
                                "project-panel-duplicate-selection",
                                dx_icon(DxUiIcon::Duplicate),
                            )
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .icon_size(IconSize::Small)
                            .tab_index(0_isize)
                            .track_focus(&duplicate_selection_focus_handle)
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action_in(
                                    "Duplicate selected",
                                    &Duplicate {},
                                    &duplicate_selection_tooltip_focus_handle,
                                    cx,
                                )
                            })
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.focus_handle(cx).focus(window, cx);
                                    this.duplicate(&Duplicate {}, window, cx);
                                },
                            )),
                        )
                    })
                    .when(!is_read_only && can_paste_to_selection, |this| {
                        this.child(
                            IconButton::new(
                                "project-panel-paste-selection-target",
                                dx_icon(DxUiIcon::PasteInto),
                            )
                            .shape(IconButtonShape::Square)
                            .style(ButtonStyle::Subtle)
                            .icon_size(IconSize::Small)
                            .tab_index(0_isize)
                            .track_focus(&paste_selection_focus_handle)
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action_in(
                                    paste_tooltip,
                                    &Paste {},
                                    &paste_selection_tooltip_focus_handle,
                                    cx,
                                )
                            })
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.focus_handle(cx).focus(window, cx);
                                    this.paste(&Paste {}, window, cx);
                                },
                            )),
                        )
                    })
                    .when(!is_read_only && !is_remote, |this| {
                        this.child(
                            IconButton::new("project-panel-trash-selection", IconName::Trash)
                                .shape(IconButtonShape::Square)
                                .style(ButtonStyle::Subtle)
                                .icon_size(IconSize::Small)
                                .tab_index(0_isize)
                                .track_focus(&trash_selection_focus_handle)
                                .tooltip(move |_window, cx| {
                                    Tooltip::for_action_in(
                                        "Trash selected",
                                        &Trash { skip_prompt: false },
                                        &trash_selection_tooltip_focus_handle,
                                        cx,
                                    )
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.focus_handle(cx).focus(window, cx);
                                    this.trash(&Trash { skip_prompt: false }, window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn start_marquee_selection(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left
            || event.click_count != 1
            || self.state.edit_state.is_some()
        {
            cx.propagate();
            return;
        }

        window.focus(&self.focus_handle, cx);
        self.marquee_selection = Some(ProjectPanelMarqueeSelection {
            anchor: event.position,
            current: event.position,
            base_selection: self.selection,
            base_marked_entries: self.marked_entries.clone(),
            additive: event.modifiers.secondary(cx),
            active: false,
        });
        cx.propagate();
    }

    fn update_marquee_selection(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(marquee) = self.marquee_selection.as_mut() else {
            return;
        };

        if !event.dragging() {
            self.marquee_selection = None;
            self.stop_marquee_autoscroll();
            cx.notify();
            return;
        }

        marquee.current = event.position;
        let drag_delta = point(
            (marquee.current.x - marquee.anchor.x).abs(),
            (marquee.current.y - marquee.anchor.y).abs(),
        );
        if !marquee.active
            && drag_delta.x.max(drag_delta.y) < PROJECT_PANEL_MARQUEE_MIN_DRAG_DISTANCE
        {
            return;
        }

        marquee.active = true;
        self.update_marquee_autoscroll(window, cx);
        self.apply_marquee_selection(cx);
        cx.stop_propagation();
    }

    fn finish_marquee_selection(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            cx.propagate();
            return;
        }

        let Some(marquee) = self.marquee_selection.take() else {
            cx.propagate();
            return;
        };

        let was_active = marquee.active;
        self.mouse_down = false;
        self.stop_marquee_autoscroll();

        if was_active {
            cx.notify();
            cx.stop_propagation();
        } else {
            cx.propagate();
        }
    }

    fn apply_marquee_selection(&mut self, cx: &mut Context<Self>) {
        let Some(marquee) = self
            .marquee_selection
            .as_ref()
            .filter(|marquee| marquee.active)
            .cloned()
        else {
            return;
        };

        let Some(layout) = self.marquee_layout.borrow().clone() else {
            return;
        };

        let Some(selection_range) = project_panel_marquee_entry_range(&marquee, &layout) else {
            if !marquee.additive {
                self.marked_entries.clear();
                self.selection = None;
                cx.notify();
            }
            return;
        };

        let mut selected_entries = if marquee.additive {
            marquee
                .base_marked_entries
                .into_iter()
                .take(MAX_PROJECT_PANEL_MARQUEE_SELECTION_ENTRIES)
                .collect()
        } else {
            Vec::new()
        };
        let mut latest_selection = marquee.base_selection.filter(|_| marquee.additive);

        for index in selection_range {
            let Some((worktree_id, entry)) = self.entry_at_index(index) else {
                continue;
            };
            let selected_entry = SelectedEntry {
                worktree_id,
                entry_id: entry.id,
            };
            latest_selection = Some(selected_entry);
            if !selected_entries.contains(&selected_entry) {
                if selected_entries.len() >= MAX_PROJECT_PANEL_MARQUEE_SELECTION_ENTRIES {
                    project_panel_cap_hit(
                        "marquee-selection-range",
                        MAX_PROJECT_PANEL_MARQUEE_SELECTION_ENTRIES,
                    );
                    break;
                }
                selected_entries.push(selected_entry);
            }
        }

        self.selection = latest_selection.or_else(|| selected_entries.last().copied());
        self.marked_entries = selected_entries;
        cx.notify();
    }

    fn update_marquee_autoscroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(marquee) = self
            .marquee_selection
            .as_ref()
            .filter(|marquee| marquee.active)
        else {
            self.stop_marquee_autoscroll();
            return;
        };
        let Some(layout) = self.marquee_layout.borrow().clone() else {
            self.stop_marquee_autoscroll();
            return;
        };
        let Some(adjustment) =
            project_panel_marquee_autoscroll_adjustment(marquee.current, &layout)
        else {
            self.stop_marquee_autoscroll();
            return;
        };

        self.hover_scroll_task.take();
        self.hover_scroll_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let should_continue = this
                    .update(cx, |this, cx| {
                        this.hover_scroll_task.as_ref()?;
                        this.marquee_selection
                            .as_ref()
                            .filter(|marquee| marquee.active)?;
                        let handle = this.scroll_handle.0.borrow_mut();
                        let offset = handle.base_handle.offset();
                        handle.base_handle.set_offset(offset + adjustment);
                        drop(handle);
                        this.apply_marquee_selection(cx);
                        Some(())
                    })
                    .ok()
                    .flatten()
                    .is_some();
                if !should_continue {
                    return;
                }
                cx.background_executor()
                    .timer(PROJECT_PANEL_MARQUEE_AUTOSCROLL_TICK)
                    .await;
            }
        }));
    }

    fn stop_marquee_autoscroll(&mut self) {
        self.hover_scroll_task.take();
    }

    /// Finds the currently selected subentry for a given leaf entry id. If a given entry
    /// has no ancestors, the project entry ID that's passed in is returned as-is.
    fn resolve_entry(&self, id: ProjectEntryId) -> ProjectEntryId {
        self.state
            .ancestors
            .get(&id)
            .and_then(|ancestors| ancestors.active_ancestor())
            .unwrap_or(id)
    }

    pub fn selected_entry<'a>(&self, cx: &'a App) -> Option<(&'a Worktree, &'a project::Entry)> {
        let (worktree, entry) = self.selected_entry_handle(cx)?;
        Some((worktree.read(cx), entry))
    }

    pub fn selected_entry_project_path(&self, cx: &App) -> Option<ProjectPath> {
        let (worktree, entry) = self.selected_sub_entry(cx)?;
        Some(ProjectPath {
            worktree_id: worktree.read(cx).id(),
            path: entry.path.clone(),
        })
    }

    /// Compared to selected_entry, this function resolves to the currently
    /// selected subentry if dir auto-folding is enabled.
    fn selected_sub_entry<'a>(
        &self,
        cx: &'a App,
    ) -> Option<(Entity<Worktree>, &'a project::Entry)> {
        let (worktree, mut entry) = self.selected_entry_handle(cx)?;

        let resolved_id = self.resolve_entry(entry.id);
        if resolved_id != entry.id {
            let worktree = worktree.read(cx);
            entry = worktree.entry_for_id(resolved_id)?;
        }
        Some((worktree, entry))
    }

    fn reveal_in_file_manager_path(&self, cx: &App) -> Option<PathBuf> {
        if let Some((worktree, entry)) = self.selected_sub_entry(cx) {
            return Some(worktree.read(cx).absolutize(&entry.path));
        }

        let root_entry_id = self.state.last_worktree_root_id?;
        let project = self.project.read(cx);
        let worktree = project.worktree_for_entry(root_entry_id, cx)?;
        let worktree = worktree.read(cx);
        let root_entry = worktree.entry_for_id(root_entry_id)?;
        Some(worktree.absolutize(&root_entry.path))
    }

    fn write_entries_to_system_clipboard(&self, entries: &BTreeSet<SelectedEntry>, cx: &mut App) {
        if entries.len() > MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES {
            project_panel_cap_hit(
                "clipboard-entry-paths",
                MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES,
            );
        }
        let project = self.project.read(cx);
        let paths: Vec<String> = entries
            .iter()
            .take(MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES)
            .filter_map(|entry| {
                let worktree = project.worktree_for_id(entry.worktree_id, cx)?;
                let worktree = worktree.read(cx);
                let worktree_entry = worktree.entry_for_id(entry.entry_id)?;
                Some(
                    worktree
                        .abs_path()
                        .join(worktree_entry.path.as_std_path())
                        .to_string_lossy()
                        .to_string(),
                )
            })
            .collect();
        if !paths.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\n")));
        }
    }

    fn external_paths_from_system_clipboard(&self, cx: &App) -> Option<ExternalPaths> {
        let clipboard_item = cx.read_from_clipboard()?;
        for entry in clipboard_item.entries() {
            if let GpuiClipboardEntry::ExternalPaths(paths) = entry {
                if !paths.paths().is_empty() {
                    return Some(paths.clone());
                }
            }
        }
        None
    }

    fn has_pasteable_content(&self, cx: &App) -> bool {
        if self
            .clipboard
            .as_ref()
            .is_some_and(|c| !c.items().is_empty())
        {
            return true;
        }
        self.external_paths_from_system_clipboard(cx).is_some()
    }

    fn selected_entry_handle<'a>(
        &self,
        cx: &'a App,
    ) -> Option<(Entity<Worktree>, &'a project::Entry)> {
        let selection = self.selection?;
        let project = self.project.read(cx);
        let worktree = project.worktree_for_id(selection.worktree_id, cx)?;
        let entry = worktree.read(cx).entry_for_id(selection.entry_id)?;
        Some((worktree, entry))
    }

    fn expand_to_selection(&mut self, cx: &mut Context<Self>) -> Option<()> {
        let (worktree, entry) = self.selected_entry(cx)?;
        let expanded_dir_ids = self
            .state
            .expanded_dir_ids
            .entry(worktree.id())
            .or_default();

        for path in entry.path.ancestors() {
            let Some(entry) = worktree.entry_for_path(path) else {
                continue;
            };
            if entry.is_dir() && !push_project_panel_expanded_dir(expanded_dir_ids, entry.id) {
                break;
            }
        }

        Some(())
    }

    fn create_new_git_entry(
        parent_entry: &Entry,
        git_summary: GitSummary,
        new_entry_kind: EntryKind,
    ) -> GitEntry {
        GitEntry {
            entry: Entry {
                id: NEW_ENTRY_ID,
                kind: new_entry_kind,
                path: parent_entry
                    .path
                    .join(RelPath::from_unix_str("\0").unwrap())
                    .into(),
                inode: 0,
                mtime: parent_entry.mtime,
                size: parent_entry.size,
                is_ignored: parent_entry.is_ignored,
                is_hidden: parent_entry.is_hidden,
                is_external: false,
                is_private: false,
                is_always_included: parent_entry.is_always_included,
                canonical_path: parent_entry.canonical_path.clone(),
                char_bag: parent_entry.char_bag,
                is_fifo: parent_entry.is_fifo,
            },
            git_summary,
        }
    }

    fn bump_media_preview_cache_generation(&self) {
        self.media_preview_cache_generation
            .set(self.media_preview_cache_generation.get().wrapping_add(1));
    }

    fn bump_folder_storage_cache_generation(&self) {
        self.folder_storage_cache_generation
            .set(self.folder_storage_cache_generation.get().wrapping_add(1));
    }

    fn clear_dx_explorer_media_caches(&self) {
        self.bump_media_preview_cache_generation();
        self.generated_media_metadata.borrow_mut().clear();
        self.media_metadata_generation_tasks.borrow_mut().clear();
        self.folder_media_previews.borrow_mut().clear();
    }

    fn clear_dx_explorer_media_and_storage_caches(&self) {
        self.bump_folder_storage_cache_generation();
        self.folder_storage_summaries.borrow_mut().clear();
        self.clear_dx_explorer_media_caches();
    }

    fn visible_folder_storage_summary_keys(state: &State) -> HashSet<(WorktreeId, ProjectEntryId)> {
        let mut keys = HashSet::default();
        for visible_worktree in &state.visible_entries {
            for entry in &visible_worktree.entries {
                if !entry.kind.is_dir() {
                    continue;
                }
                if keys.len() >= MAX_PROJECT_PANEL_FOLDER_STORAGE_SUMMARY_CACHE {
                    project_panel_cap_hit(
                        "folder-storage-summary-cache",
                        MAX_PROJECT_PANEL_FOLDER_STORAGE_SUMMARY_CACHE,
                    );
                    return keys;
                }
                keys.insert((visible_worktree.worktree_id, entry.id));
            }
        }
        keys
    }

    fn cached_folder_storage_summaries_for_keys(
        &self,
        visible_folder_keys: &HashSet<(WorktreeId, ProjectEntryId)>,
    ) -> HashMap<(WorktreeId, ProjectEntryId), storage::FolderStorageSummary> {
        let folder_storage_summaries = self.folder_storage_summaries.borrow();
        visible_folder_keys
            .iter()
            .filter_map(|key| {
                folder_storage_summaries
                    .get(key)
                    .cloned()
                    .map(|summary| (*key, summary))
            })
            .collect()
    }

    fn retain_visible_folder_storage_summaries(
        folder_storage_summaries: &mut HashMap<
            (WorktreeId, ProjectEntryId),
            storage::FolderStorageSummary,
        >,
        visible_folder_keys: &HashSet<(WorktreeId, ProjectEntryId)>,
    ) {
        folder_storage_summaries.retain(|cache_key, _| visible_folder_keys.contains(cache_key));
    }

    fn update_visible_entries(
        &mut self,
        new_selected_entry: Option<(WorktreeId, ProjectEntryId)>,
        focus_filename_editor: bool,
        autoscroll: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let settings = ProjectPanelSettings::get_global(cx);
        let auto_collapse_dirs = settings.auto_fold_dirs;
        let hide_gitignore = settings.hide_gitignore;
        let sort_mode = settings.sort_mode;
        let sort_order = settings.sort_order;
        let media_preview_enabled = {
            let project = self.project.read(cx);
            project.is_local() || project.is_via_wsl_with_host_interop(cx)
        };
        let active_media_folder_for_visibility = media_preview_enabled
            .then(|| {
                self.active_media_folder_for_selection(cx)
                    .map(|folder| (folder.worktree_id, folder.entry_id))
            })
            .flatten();
        let storage_details_visible = self.storage_details_visible;
        let active_media_shelf_entry_ids: HashSet<ProjectEntryId> =
            active_media_folder_for_visibility
                .as_ref()
                .and_then(|cache_key| {
                    self.folder_media_previews
                        .borrow()
                        .get(cache_key)
                        .cloned()
                        .flatten()
                })
                .map(|preview| {
                    preview
                        .items
                        .into_iter()
                        .map(|item| item.entry_id)
                        .collect()
                })
                .unwrap_or_default();
        let cached_media_preview_keys = self
            .folder_media_previews
            .borrow()
            .keys()
            .copied()
            .collect::<HashSet<_>>();
        let visible_folder_storage_summary_keys = if storage_details_visible {
            Self::visible_folder_storage_summary_keys(&self.state)
        } else {
            HashSet::default()
        };
        let cached_folder_storage_summaries =
            self.cached_folder_storage_summaries_for_keys(&visible_folder_storage_summary_keys);
        let cached_folder_storage_summary_keys = cached_folder_storage_summaries
            .keys()
            .copied()
            .collect::<HashSet<_>>();
        let folder_storage_cache_generation = self.folder_storage_cache_generation.get();
        let storage_sort_mode = self.storage_sort_mode;
        let generated_media_metadata = self.generated_media_metadata.borrow().clone();
        let media_preview_cache_generation = self.media_preview_cache_generation.get();
        let project = self.project.read(cx);
        let repo_snapshots = project.git_store().read(cx).display_repo_snapshots(cx);

        let old_ancestors = self.state.ancestors.clone();
        let temporary_unfolded_pending_state = self.state.temporarily_unfolded_pending_state.take();
        let mut new_state = State::derive(&self.state);
        new_state.last_worktree_root_id = project
            .visible_worktrees(cx)
            .next_back()
            .and_then(|worktree| worktree.read(cx).root_entry())
            .map(|entry| entry.id);
        let mut max_width_item = None;

        let mut visible_worktree_iter = project.visible_worktrees(cx);
        let visible_worktrees: Vec<_> = visible_worktree_iter
            .by_ref()
            .take(MAX_PROJECT_PANEL_VISIBLE_WORKTREES)
            .map(|worktree| {
                let worktree = worktree.read(cx);
                (worktree.snapshot(), worktree.is_local())
            })
            .collect();
        if visible_worktree_iter.next().is_some() {
            project_panel_cap_hit("visible-worktrees", MAX_PROJECT_PANEL_VISIBLE_WORKTREES);
        }
        let hide_root = settings.hide_root && visible_worktrees.len() == 1;
        let hide_hidden = settings.hide_hidden;

        let visible_entries_task = cx.spawn_in(window, async move |this, cx| {
            let (new_state, media_preview_updates, folder_storage_summary_updates) = cx
                .background_spawn(async move {
                    let mut visible_entries_total = 0usize;
                    let mut active_media_shelf_entry_ids = active_media_shelf_entry_ids;
                    let mut media_preview_updates = Vec::new();
                    let mut folder_storage_summary_updates = Vec::new();
                    let mut media_preview_background_cap_reported = false;
                    let mut folder_storage_background_cap_reported = false;
                    let mut folder_storage_child_cap_reported = false;
                    let mut folder_storage_summary_cache = cached_folder_storage_summaries;
                    for (worktree_snapshot, is_local) in visible_worktrees {
                        if visible_entries_total >= MAX_PROJECT_PANEL_VISIBLE_ENTRIES {
                            project_panel_cap_hit(
                                "visible-entries-total",
                                MAX_PROJECT_PANEL_VISIBLE_ENTRIES,
                            );
                            break;
                        }

                        let worktree_id = worktree_snapshot.id();

                        let mut new_entry_parent_id = None;
                        let mut new_entry_kind = EntryKind::Dir;
                        if let Some(edit_state) = &new_state.edit_state
                            && edit_state.worktree_id == worktree_id
                            && edit_state.is_new_entry()
                        {
                            new_entry_parent_id = Some(edit_state.entry_id);
                            new_entry_kind = if edit_state.is_dir {
                                EntryKind::Dir
                            } else {
                                EntryKind::File
                            };
                        }

                        let mut visible_worktree_entries = Vec::new();
                        let mut entry_iter =
                            GitTraversal::new(&repo_snapshots, worktree_snapshot.entries(true, 0));
                        let mut auto_folded_ancestors = vec![];
                        let worktree_abs_path = worktree_snapshot.abs_path();
                        while let Some(entry) = entry_iter.entry() {
                            if hide_root && Some(entry.entry) == worktree_snapshot.root_entry() {
                                if new_entry_parent_id == Some(entry.id) {
                                    if visible_worktree_entries.len()
                                        >= MAX_PROJECT_PANEL_VISIBLE_ENTRIES_PER_WORKTREE
                                        || visible_entries_total + visible_worktree_entries.len()
                                            >= MAX_PROJECT_PANEL_VISIBLE_ENTRIES
                                    {
                                        project_panel_cap_hit(
                                            "visible-entry-rows",
                                            MAX_PROJECT_PANEL_VISIBLE_ENTRIES_PER_WORKTREE,
                                        );
                                        break;
                                    }
                                    new_state
                                        .dx_explorer_visible_summary
                                        .record_entry_kind(new_entry_kind, 0);
                                    let new_entry = Self::create_new_git_entry(
                                        entry.entry,
                                        entry.git_summary,
                                        new_entry_kind,
                                    );
                                    visible_worktree_entries.push(new_entry);
                                    new_entry_parent_id = None;
                                }
                                entry_iter.advance();
                                continue;
                            }
                            if auto_collapse_dirs && entry.kind.is_dir() {
                                auto_folded_ancestors.push(entry.id);
                                if !new_state.is_unfolded(&entry.id)
                                    && let Some(root_path) = worktree_snapshot.root_entry()
                                {
                                    let mut child_entries =
                                        worktree_snapshot.child_entries(&entry.path);
                                    if let Some(child) = child_entries.next()
                                        && entry.path != root_path.path
                                        && child_entries.next().is_none()
                                        && child.kind.is_dir()
                                    {
                                        entry_iter.advance();

                                        continue;
                                    }
                                }
                                let depth = temporary_unfolded_pending_state
                                    .as_ref()
                                    .and_then(|state| {
                                        if state.previously_focused_leaf_entry.worktree_id
                                            == worktree_id
                                            && state.previously_focused_leaf_entry.entry_id
                                                == entry.id
                                        {
                                            auto_folded_ancestors.iter().rev().position(|id| {
                                                *id == state.temporarily_unfolded_active_entry_id
                                            })
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or_else(|| {
                                        old_ancestors
                                            .get(&entry.id)
                                            .map(|ancestor| ancestor.current_ancestor_depth)
                                            .unwrap_or_default()
                                    })
                                    .min(auto_folded_ancestors.len());
                                if let Some(edit_state) = &mut new_state.edit_state
                                    && edit_state.entry_id == entry.id
                                {
                                    edit_state.depth = depth;
                                }
                                let mut ancestors = std::mem::take(&mut auto_folded_ancestors);
                                if ancestors.len() > 1 {
                                    ancestors.reverse();
                                    new_state.ancestors.insert(
                                        entry.id,
                                        FoldedAncestors {
                                            current_ancestor_depth: depth,
                                            ancestors,
                                        },
                                    );
                                }
                            }
                            auto_folded_ancestors.clear();
                            let entry_is_visible = (!hide_gitignore || !entry.is_ignored)
                                && (!hide_hidden || !entry.is_hidden);
                            let cache_key = (worktree_id, entry.id);
                            if storage_details_visible
                                && entry_is_visible
                                && entry.kind.is_dir()
                                && !cached_folder_storage_summary_keys.contains(&cache_key)
                            {
                                if folder_storage_summary_updates.len()
                                    < MAX_PROJECT_PANEL_BACKGROUND_FOLDER_STORAGE_DIRS
                                {
                                    let mut summary = storage::FolderStorageSummary::default();
                                    // `child_file_count` is the loop index from
                                    // `enumerate()` rather than a manual counter.
                                    for (child_file_count, child) in worktree_snapshot
                                        .child_entries_with_options(
                                            &entry.path,
                                            ChildEntriesOptions {
                                                include_files: true,
                                                include_dirs: false,
                                                include_ignored: !hide_gitignore,
                                            },
                                        )
                                        .filter(|child| !hide_hidden || !child.is_hidden)
                                        .enumerate()
                                    {
                                        if child_file_count
                                            >= MAX_PROJECT_PANEL_FOLDER_STORAGE_CHILD_FILES
                                        {
                                            if !folder_storage_child_cap_reported {
                                                folder_storage_child_cap_reported = true;
                                                project_panel_cap_hit(
                                                    "folder-storage-child-files",
                                                    MAX_PROJECT_PANEL_FOLDER_STORAGE_CHILD_FILES,
                                                );
                                            }
                                            break;
                                        }
                                        summary.record_file(child);
                                    }
                                    folder_storage_summary_updates.push((cache_key, summary));
                                } else if !folder_storage_background_cap_reported {
                                    folder_storage_background_cap_reported = true;
                                    project_panel_cap_hit(
                                        "background-folder-storage-summaries",
                                        MAX_PROJECT_PANEL_BACKGROUND_FOLDER_STORAGE_DIRS,
                                    );
                                }
                            }
                            let entry_is_active_media_shelf_child = entry_is_visible
                                && active_media_shelf_entry_ids.contains(&entry.id)
                                && active_media_folder_for_visibility.is_some_and(
                                    |(active_worktree_id, active_folder_id)| {
                                        active_worktree_id == worktree_id
                                            && entry.is_file()
                                            && media_preview::is_media_path(
                                                entry.path.as_std_path(),
                                            )
                                            && entry.path.parent().is_some_and(|parent_path| {
                                                worktree_snapshot
                                                    .entry_for_path(parent_path)
                                                    .is_some_and(|parent| {
                                                        parent.id == active_folder_id
                                                    })
                                            })
                                    },
                                );

                            if entry_is_visible && !entry_is_active_media_shelf_child {
                                if visible_worktree_entries.len()
                                    >= MAX_PROJECT_PANEL_VISIBLE_ENTRIES_PER_WORKTREE
                                    || visible_entries_total + visible_worktree_entries.len()
                                        >= MAX_PROJECT_PANEL_VISIBLE_ENTRIES
                                {
                                    project_panel_cap_hit(
                                        "visible-entry-rows",
                                        MAX_PROJECT_PANEL_VISIBLE_ENTRIES_PER_WORKTREE,
                                    );
                                    break;
                                }
                                new_state
                                    .dx_explorer_visible_summary
                                    .record_entry(entry.entry);
                                visible_worktree_entries.push(entry.to_owned());
                            }
                            let precedes_new_entry = if let Some(new_entry_id) = new_entry_parent_id
                            {
                                entry.id == new_entry_id || {
                                    new_state.ancestors.get(&entry.id).is_some_and(|entries| {
                                        entries.ancestors.contains(&new_entry_id)
                                    })
                                }
                            } else {
                                false
                            };
                            if is_entry_shown(&entry, hide_gitignore, hide_hidden) {
                                // A remote host sends a directory it has not loaded yet as `Dir`,
                                // so only a local one counts.
                                let is_loaded = is_local && entry.kind == EntryKind::Dir;
                                // A missing chevron reads as "empty", so a directory keeps it until
                                // it is loaded.
                                if is_loaded
                                    && !precedes_new_entry
                                    && !worktree_snapshot.child_entries(&entry.path).any(|child| {
                                        is_entry_shown(child, hide_gitignore, hide_hidden)
                                    })
                                {
                                    new_state.empty_dir_ids.insert(entry.id);
                                }
                            }
                            if precedes_new_entry && entry_is_visible {
                                if visible_worktree_entries.len()
                                    >= MAX_PROJECT_PANEL_VISIBLE_ENTRIES_PER_WORKTREE
                                    || visible_entries_total + visible_worktree_entries.len()
                                        >= MAX_PROJECT_PANEL_VISIBLE_ENTRIES
                                {
                                    project_panel_cap_hit(
                                        "visible-entry-rows",
                                        MAX_PROJECT_PANEL_VISIBLE_ENTRIES_PER_WORKTREE,
                                    );
                                    break;
                                }
                                new_state
                                    .dx_explorer_visible_summary
                                    .record_entry_kind(new_entry_kind, 0);
                                let new_entry = Self::create_new_git_entry(
                                    entry.entry,
                                    entry.git_summary,
                                    new_entry_kind,
                                );
                                visible_worktree_entries.push(new_entry);
                            }

                            if entry_is_active_media_shelf_child {
                                new_state.dx_explorer_visible_summary.record_skipped_entry();
                                entry_iter.advance();
                                continue;
                            }

                            let (depth, chars) = if Some(entry.entry)
                                == worktree_snapshot.root_entry()
                            {
                                let Some(path_name) = worktree_abs_path.file_name() else {
                                    new_state.dx_explorer_visible_summary.record_skipped_entry();
                                    entry_iter.advance();
                                    continue;
                                };
                                let depth = 0;
                                (depth, path_name.to_string_lossy().chars().count())
                            } else if entry.is_file() {
                                let Some(path_name) = entry
                                    .path
                                    .file_name()
                                    .with_context(|| {
                                        format!("Non-root entry has no file name: {entry:?}")
                                    })
                                    .log_err()
                                else {
                                    new_state.dx_explorer_visible_summary.record_skipped_entry();
                                    entry_iter.advance();
                                    continue;
                                };
                                let depth = entry.path.ancestors().count() - 1;
                                (depth, path_name.chars().count())
                            } else {
                                let path = new_state
                                    .ancestors
                                    .get(&entry.id)
                                    .and_then(|ancestors| {
                                        let outermost_ancestor = ancestors.ancestors.last()?;
                                        let root_folded_entry = worktree_snapshot
                                            .entry_for_id(*outermost_ancestor)?
                                            .path
                                            .as_ref();
                                        entry.path.strip_prefix(root_folded_entry).ok().and_then(
                                            |suffix| {
                                                Some(
                                                    RelPath::from_unix_str(
                                                        root_folded_entry.file_name()?,
                                                    )
                                                    .unwrap()
                                                    .join(suffix),
                                                )
                                            },
                                        )
                                    })
                                    .or_else(|| {
                                        entry.path.file_name().map(|file_name| {
                                            RelPath::from_unix_str(file_name).unwrap().to_owned()
                                        })
                                    })
                                    .unwrap_or_else(|| entry.path.to_rel_path_buf());
                                let depth = path.components().count();
                                (depth, path.as_unix_str().chars().count())
                            };
                            let width_estimate =
                                item_width_estimate(depth, chars, entry.canonical_path.is_some());

                            match max_width_item.as_mut() {
                                Some((id, worktree_id, width)) => {
                                    if *width < width_estimate {
                                        *id = entry.id;
                                        *worktree_id = worktree_snapshot.id();
                                        *width = width_estimate;
                                    }
                                }
                                None => {
                                    max_width_item =
                                        Some((entry.id, worktree_snapshot.id(), width_estimate))
                                }
                            }

                            let expanded_dir_ids =
                                match new_state.expanded_dir_ids.entry(worktree_id) {
                                    hash_map::Entry::Occupied(e) => e.into_mut(),
                                    hash_map::Entry::Vacant(e) => {
                                        // The first time a worktree's root entry becomes available,
                                        // mark that root entry as expanded.
                                        if let Some(entry) = worktree_snapshot.root_entry() {
                                            e.insert(vec![entry.id]).as_slice()
                                        } else {
                                            &[]
                                        }
                                    }
                                };

                            let is_active_media_folder =
                                active_media_folder_for_visibility == Some(cache_key);
                            if entry_is_visible
                                && entry.kind.is_dir()
                                && expanded_dir_ids.binary_search(&entry.id).is_ok()
                                    && media_preview_enabled
                                    && (is_active_media_folder
                                    || media_preview_updates.len()
                                        < MAX_PROJECT_PANEL_BACKGROUND_MEDIA_PREVIEW_FOLDERS)
                            {
                                if !cached_media_preview_keys.contains(&cache_key) {
                                    let absolute_path = entry
                                        .canonical_path
                                        .as_ref()
                                        .map(|path| path.to_path_buf())
                                        .unwrap_or_else(|| worktree_snapshot.absolutize(&entry.path));
                                    let children = worktree_snapshot
                                        .child_entries_with_options(
                                            &entry.path,
                                            ChildEntriesOptions {
                                                include_files: true,
                                                include_dirs: false,
                                                include_ignored: !hide_gitignore,
                                            },
                                        )
                                        .filter(|child| !hide_hidden || !child.is_hidden)
                                        .filter(|child| child.is_file());
                                    let preview = match generated_media_metadata.get(&cache_key) {
                                        Some(generated_metadata) => {
                                            media_preview::build_folder_media_preview_with_generated_metadata(
                                                &absolute_path,
                                                children,
                                                Some(generated_metadata),
                                            )
                                        }
                                        None => media_preview::build_folder_media_preview(
                                            &absolute_path,
                                            children,
                                        ),
                                    };
                                    if is_active_media_folder
                                        && let Some(preview) = preview.as_ref()
                                    {
                                        active_media_shelf_entry_ids.extend(
                                            preview.items.iter().map(|item| item.entry_id),
                                        );
                                    }
                                    media_preview_updates.push((cache_key, preview));
                                }
                            } else if !is_active_media_folder
                                && media_preview_updates.len()
                                >= MAX_PROJECT_PANEL_BACKGROUND_MEDIA_PREVIEW_FOLDERS
                                && !media_preview_background_cap_reported
                            {
                                media_preview_background_cap_reported = true;
                                project_panel_cap_hit(
                                    "background-media-preview-folders",
                                    MAX_PROJECT_PANEL_BACKGROUND_MEDIA_PREVIEW_FOLDERS,
                                );
                            }

                            if expanded_dir_ids.binary_search(&entry.id).is_err()
                                && entry_iter.advance_to_sibling()
                            {
                                continue;
                            }
                            entry_iter.advance();
                        }

                        par_sort_worktree_entries(
                            &mut visible_worktree_entries,
                            sort_mode,
                            sort_order,
                        );
                        if visible_entries_total >= MAX_PROJECT_PANEL_VISIBLE_ENTRIES {
                            project_panel_cap_hit(
                                "visible-entries-total",
                                MAX_PROJECT_PANEL_VISIBLE_ENTRIES,
                            );
                            break;
                        }
                        visible_entries_total += visible_worktree_entries.len();
                        new_state.visible_entries.push(VisibleEntriesForWorktree {
                            worktree_id,
                            entries: visible_worktree_entries,
                            index: OnceCell::new(),
                        })
                    }
                    if let Some((project_entry_id, worktree_id, _)) = max_width_item {
                        let mut visited_worktrees_length = 0;
                        let index = new_state
                            .visible_entries
                            .iter()
                            .find_map(|visible_entries| {
                                if worktree_id == visible_entries.worktree_id {
                                    visible_entries
                                        .entries
                                        .iter()
                                        .position(|entry| entry.id == project_entry_id)
                                } else {
                                    visited_worktrees_length += visible_entries.entries.len();
                                    None
                                }
                            });
                        if let Some(index) = index {
                            new_state.max_width_item_index = Some(visited_worktrees_length + index);
                        }
                    }
                    for (cache_key, summary) in &folder_storage_summary_updates {
                        folder_storage_summary_cache
                            .entry(*cache_key)
                            .or_insert_with(|| summary.clone());
                    }
                    if storage_details_visible {
                        let visible_summary = new_state.dx_explorer_visible_summary;
                        new_state.dx_explorer_storage_overview = storage::storage_overview(
                            visible_summary.file_count,
                            visible_summary.file_bytes,
                            Self::visible_storage_entries(&new_state),
                            &folder_storage_summary_cache,
                        );
                        new_state.dx_explorer_storage_drilldown = storage::storage_folder_items(
                            Self::visible_storage_entries(&new_state),
                            &folder_storage_summary_cache,
                            storage_sort_mode,
                        );
                    } else {
                        new_state.dx_explorer_storage_overview = Default::default();
                        new_state.dx_explorer_storage_drilldown.clear();
                    }
                    (new_state, media_preview_updates, folder_storage_summary_updates)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let mut new_state = new_state;
                let folder_storage_cache_current =
                    this.folder_storage_cache_generation.get() == folder_storage_cache_generation;
                let visible_folder_storage_summary_keys = if this.storage_details_visible {
                    Self::visible_folder_storage_summary_keys(&new_state)
                } else {
                    HashSet::default()
                };
                if folder_storage_cache_current {
                    let mut folder_storage_summaries =
                        this.folder_storage_summaries.borrow_mut();
                    for (cache_key, summary) in folder_storage_summary_updates {
                        folder_storage_summaries.entry(cache_key).or_insert(summary);
                    }
                    Self::retain_visible_folder_storage_summaries(
                        &mut folder_storage_summaries,
                        &visible_folder_storage_summary_keys,
                    );
                } else {
                    new_state.dx_explorer_storage_overview = Default::default();
                    new_state.dx_explorer_storage_drilldown.clear();
                }
                if !media_preview_updates.is_empty()
                    && this.media_preview_cache_generation.get() == media_preview_cache_generation
                {
                    let mut folder_media_previews = this.folder_media_previews.borrow_mut();
                    for (cache_key, preview) in media_preview_updates {
                        folder_media_previews.entry(cache_key).or_insert(preview);
                    }
                }
                this.state = new_state;
                if let Some((worktree_id, entry_id)) = new_selected_entry {
                    this.selection = Some(SelectedEntry {
                        worktree_id,
                        entry_id,
                    });
                }
                let elapsed = now.elapsed();
                if this.last_reported_update.elapsed() > Duration::from_secs(3600) {
                    telemetry::event!(
                        "Project Panel Updated",
                        elapsed_ms = elapsed.as_millis() as u64,
                        worktree_entries = this
                            .state
                            .visible_entries
                            .iter()
                            .map(|worktree| worktree.entries.len())
                            .sum::<usize>(),
                    )
                }
                if this.update_visible_entries_task.focus_filename_editor {
                    this.update_visible_entries_task.focus_filename_editor = false;
                    this.filename_editor.update(cx, |editor, cx| {
                        window.focus(&editor.focus_handle(cx), cx);
                    });
                }
                if this.update_visible_entries_task.autoscroll {
                    this.update_visible_entries_task.autoscroll = false;
                    this.autoscroll(cx);
                }
                this.preload_initial_entry_icons(window, cx);
                cx.notify();
            })
            .ok();
        });

        self.update_visible_entries_task = UpdateVisibleEntriesTask {
            _visible_entries_task: visible_entries_task,
            focus_filename_editor: focus_filename_editor
                || self.update_visible_entries_task.focus_filename_editor,
            autoscroll: autoscroll || self.update_visible_entries_task.autoscroll,
        };
    }

    fn preload_initial_entry_icons(&self, window: &Window, cx: &mut Context<Self>) {
        if self.state.edit_state.is_some() {
            return;
        }
        {
            let scroll = self.scroll_handle.0.borrow();
            if scroll
                .last_item_size
                .is_some_and(|size| size.contents.height > Pixels::ZERO)
                || scroll.base_handle.offset().y != Pixels::ZERO
                || scroll.deferred_scroll_to_item.is_some()
            {
                return;
            }
        }

        let Some(workspace) = Workspace::for_window(window, cx)
            .filter(|workspace| workspace.entity_id() == self.workspace.entity_id())
        else {
            return;
        };
        let workspace = workspace.read(cx);
        let panel_id = cx.entity_id();
        if workspace
            .zoomed_item()
            .and_then(|view| view.upgrade())
            .is_some_and(|view| view.entity_id() != panel_id)
            || !workspace.all_docks().into_iter().any(|dock| {
                dock.read(cx)
                    .visible_panel()
                    .is_some_and(|panel| panel.panel_id() == panel_id)
            })
        {
            return;
        }

        let scale_factor = window.scale_factor();
        if !scale_factor.is_finite() || scale_factor <= 0.0 {
            return;
        }
        let font_size = ThemeSettings::get_global(cx).ui_font_size(cx).as_f32();
        let minimum_row_height = (1.5 * font_size * scale_factor).floor() / scale_factor;
        let row_count = (window.viewport_size().height.as_f32() / minimum_row_height).ceil();
        if minimum_row_height <= 0.0 || !row_count.is_finite() || row_count <= 0.0 {
            return;
        }
        let row_count = (row_count as usize).saturating_add(1);
        for (worktree_id, entry) in self
            .state
            .visible_entries
            .iter()
            .flat_map(|worktree| {
                worktree
                    .entries
                    .iter()
                    .map(move |entry| (worktree.worktree_id, entry))
            })
            .take(row_count)
        {
            let is_expanded = self
                .state
                .expanded_dir_ids
                .get(&worktree_id)
                .is_some_and(|entries| entries.binary_search(&entry.id).is_ok());
            let (chevron, icon) = Self::entry_icons(entry, is_expanded, cx);
            for path in chevron.into_iter().chain(icon) {
                Icon::from_path(path).preload(cx);
            }
        }
    }

    fn expand_entry(
        &mut self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
        cx: &mut Context<Self>,
    ) {
        self.project.update(cx, |project, cx| {
            if let Some((worktree, expanded_dir_ids)) = project
                .worktree_for_id(worktree_id, cx)
                .zip(self.state.expanded_dir_ids.get_mut(&worktree_id))
            {
                project.expand_entry(worktree_id, entry_id, cx);
                let worktree = worktree.read(cx);

                if let Some(mut entry) = worktree.entry_for_id(entry_id) {
                    loop {
                        if entry.is_dir()
                            && !push_project_panel_expanded_dir(expanded_dir_ids, entry.id)
                        {
                            break;
                        }

                        if let Some(parent_entry) =
                            entry.path.parent().and_then(|p| worktree.entry_for_path(p))
                        {
                            entry = parent_entry;
                        } else {
                            break;
                        }
                    }
                }
            }
        });
    }

    fn drop_external_files(
        &mut self,
        paths: &[PathBuf],
        entry_id: ProjectEntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.len() > MAX_PROJECT_PANEL_EXTERNAL_DROP_PATHS {
            project_panel_cap_hit("external-drop-paths", MAX_PROJECT_PANEL_EXTERNAL_DROP_PATHS);
        }
        let mut paths: Vec<Arc<Path>> = paths
            .iter()
            .take(MAX_PROJECT_PANEL_EXTERNAL_DROP_PATHS)
            .map(|path| Arc::from(path.clone()))
            .collect();

        let open_file_after_drop = paths.len() == 1 && paths[0].is_file();

        let Some((target_directory, worktree, fs)) = maybe!({
            let project = self.project.read(cx);
            let fs = project.fs().clone();
            let worktree = project.worktree_for_entry(entry_id, cx)?;
            let entry = worktree.read(cx).entry_for_id(entry_id)?;
            let path = entry.path.clone();
            let target_directory = if entry.is_dir() {
                path
            } else {
                path.parent()?.into()
            };
            Some((target_directory, worktree, fs))
        }) else {
            return;
        };

        let mut paths_to_replace = Vec::new();
        for path in &paths {
            if let Some(name) = path.file_name()
                && let Some(name) = name.to_str()
            {
                let Ok(name) = RelPath::from_unix_str(name) else {
                    continue;
                };
                let target_path = target_directory.join(name);
                if worktree.read(cx).entry_for_path(&target_path).is_some() {
                    paths_to_replace.push((
                        utils::bounded_project_panel_label(name.as_unix_str().to_owned()),
                        path.clone(),
                    ));
                }
            }
        }

        cx.spawn_in(window, async move |this, cx| {
            async move {
                for (filename, original_path) in &paths_to_replace {
                    let prompt_message = format!(
                        concat!(
                            "A file or folder with name {} ",
                            "already exists in the destination folder. ",
                            "Do you want to replace it?"
                        ),
                        MarkdownInlineCode(filename)
                    );
                    let answer = cx
                        .update(|window, cx| {
                            window.prompt(
                                PromptLevel::Info,
                                &prompt_message,
                                None,
                                &["Replace", "Cancel"],
                                cx,
                            )
                        })?
                        .await?;

                    if answer == 1
                        && let Some(item_idx) = paths.iter().position(|p| p == original_path)
                    {
                        paths.remove(item_idx);
                    }
                }

                if paths.is_empty() {
                    return Ok(());
                }

                let (worktree_id, task) = worktree.update(cx, |worktree, cx| {
                    (
                        worktree.id(),
                        worktree.copy_external_entries(target_directory, paths, fs, cx),
                    )
                });

                let opened_entries: Vec<_> = task
                    .await
                    .with_context(|| "failed to copy external paths")?;
                this.update_in(cx, |this, window, cx| {
                    let mut did_open = false;
                    if open_file_after_drop && !opened_entries.is_empty() {
                        let settings = ProjectPanelSettings::get_global(cx);
                        if settings.auto_open.should_open_on_drop() {
                            this.open_entry(opened_entries[0], true, false, cx);
                            did_open = true;
                        }
                    }

                    if !did_open {
                        let new_selection = opened_entries
                            .last()
                            .map(|&entry_id| (worktree_id, entry_id));
                        for &entry_id in &opened_entries {
                            this.expand_entry(worktree_id, entry_id, cx);
                        }
                        this.marked_entries.clear();
                        this.update_visible_entries(new_selection, false, false, window, cx);
                    }

                    let changes: Vec<Change> = opened_entries
                        .iter()
                        .filter_map(|entry_id| {
                            worktree.read(cx).entry_for_id(*entry_id).map(|entry| {
                                Change::Created(ProjectPath {
                                    worktree_id,
                                    path: entry.path.clone(),
                                })
                            })
                        })
                        .collect();

                    this.undo_manager.record(changes).log_err();
                })
            }
            .log_err()
            .await
        })
        .detach();
    }

    fn refresh_drag_cursor_style(
        &self,
        modifiers: &Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing_cursor) = cx.active_drag_cursor_style() {
            let new_cursor = if Self::is_copy_modifier_set(modifiers) {
                CursorStyle::DragCopy
            } else {
                CursorStyle::PointingHand
            };
            if existing_cursor != new_cursor {
                cx.set_active_drag_cursor_style(new_cursor, window);
            }
        }
    }

    fn update_folded_directory_drag_target(
        &mut self,
        is_hovered: bool,
        target: FoldedDirectoryDragTarget,
    ) {
        if is_hovered {
            self.folded_directory_drag_target = Some(target);
        } else if self.folded_directory_drag_target == Some(target) {
            self.folded_directory_drag_target = None;
        }
    }

    fn clear_drag_state(&mut self, cx: &mut Context<Self>) {
        let had_drag_state = self.drag_target_entry.take().is_some()
            | self.folded_directory_drag_target.take().is_some()
            | self.hover_scroll_task.take().is_some()
            | self.hover_expand_task.take().is_some()
            | self.previous_drag_position.take().is_some();
        if had_drag_state {
            cx.notify();
        }
    }

    fn is_copy_modifier_set(modifiers: &Modifiers) -> bool {
        cfg!(target_os = "macos") && modifiers.alt
            || cfg!(not(target_os = "macos")) && modifiers.control
    }

    fn file_drag_paths_for_selections(
        project: &Entity<Project>,
        selections: impl IntoIterator<Item = SelectedEntry>,
        cx: &App,
    ) -> Option<FileDragPaths> {
        let project = project.read(cx);
        let paths = selections
            .into_iter()
            .filter_map(|selection| {
                let worktree = project.worktree_for_id(selection.worktree_id, cx)?.read(cx);
                if !worktree.is_local() {
                    return None;
                }
                let entry = worktree.entry_for_id(selection.entry_id)?;
                Some((worktree.absolutize(&entry.path), entry.is_dir()))
            })
            .collect::<SmallVec<[_; 2]>>();

        (!paths.is_empty()).then(|| FileDragPaths::new(paths))
    }

    fn external_paths_for_dragged_selection(
        &self,
        selections: &DraggedSelection,
        cx: &App,
    ) -> Option<FileDragPaths> {
        let resolved_selections = selections
            .items()
            .map(|selection| SelectedEntry {
                worktree_id: selection.worktree_id,
                entry_id: self.resolve_entry(selection.entry_id),
            })
            .collect::<BTreeSet<SelectedEntry>>();
        let entries = self.disjoint_entries(resolved_selections, cx);
        Self::file_drag_paths_for_selections(&self.project, entries, cx)
    }

    fn drag_onto(
        &mut self,
        selections: &DraggedSelection,
        target_entry_id: ProjectEntryId,
        is_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut raw_selection_count = 0usize;
        let resolved_selections = selections
            .items()
            .take(MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES + 1)
            .inspect(|_| raw_selection_count += 1)
            .map(|entry| SelectedEntry {
                entry_id: self.resolve_entry(entry.entry_id),
                worktree_id: entry.worktree_id,
            })
            .collect::<BTreeSet<SelectedEntry>>();
        if raw_selection_count > MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES {
            project_panel_cap_hit("drag-selection", MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES);
            return;
        }
        let Some(resolved_selections) =
            cap_project_panel_entry_set(resolved_selections, "drag-selection")
        else {
            return;
        };
        let entries = if Self::is_copy_modifier_set(&window.modifiers()) {
            self.disjoint_entries(resolved_selections, cx)
        } else {
            self.drag_move_entries(resolved_selections, cx)
        };
        let Some(entries) = cap_project_panel_entry_set(entries, "drag-disjoint-selection") else {
            return;
        };

        let root_entries: Vec<ProjectEntryId> = {
            let project = self.project.read(cx);
            entries
                .iter()
                .filter(|entry| project.entry_is_worktree_root(entry.entry_id, cx))
                .map(|entry| entry.entry_id)
                .collect()
        };
        if !root_entries.is_empty() {
            for entry_id in root_entries {
                self.move_worktree_root(entry_id, target_entry_id, cx);
            }
            return;
        }

        if Self::is_copy_modifier_set(&window.modifiers()) {
            let _ = maybe!({
                let project = self.project.read(cx);
                let target_worktree = project.worktree_for_entry(target_entry_id, cx)?;
                let worktree_id = target_worktree.read(cx).id();
                let target_entry = target_worktree
                    .read(cx)
                    .entry_for_id(target_entry_id)?
                    .clone();

                let mut copy_tasks = Vec::new();
                let mut disambiguation_range = None;
                for selection in &entries {
                    let (new_path, new_disambiguation_range) = self.create_paste_path(
                        selection,
                        (target_worktree.clone(), &target_entry),
                        cx,
                    )?;

                    let task = self.project.update(cx, |project, cx| {
                        project.copy_entry(selection.entry_id, (worktree_id, new_path).into(), cx)
                    });
                    copy_tasks.push(task);
                    disambiguation_range = new_disambiguation_range.or(disambiguation_range);
                }

                let item_count = copy_tasks.len();

                cx.spawn_in(window, async move |project_panel, cx| {
                    let mut last_succeed = None;
                    let mut changes = Vec::new();
                    for task in copy_tasks.into_iter() {
                        if let Some(Some(entry)) = task.await.log_err() {
                            last_succeed = Some(entry.id);
                            changes.push(Change::Created((worktree_id, entry.path).into()));
                        }
                    }
                    // update selection
                    if let Some(entry_id) = last_succeed {
                        project_panel
                            .update_in(cx, |project_panel, window, cx| {
                                project_panel.selection = Some(SelectedEntry {
                                    worktree_id,
                                    entry_id,
                                });
                                // if only one entry was dragged and it was disambiguated, open the rename editor
                                if item_count == 1 && disambiguation_range.is_some() {
                                    project_panel.rename_impl(disambiguation_range, window, cx);
                                }

                                project_panel.undo_manager.record(changes)
                            })?
                            .log_err();
                    }

                    std::result::Result::Ok::<(), anyhow::Error>(())
                })
                .detach();
                Some(())
            });
        } else {
            let update_marks = !self.marked_entries.is_empty();
            let active_selection = selections.active_selection;

            // For folded selections, track the leaf suffix relative to the resolved
            // entry so we can refresh it after the move completes.
            let (folded_selection_info, folded_selection_entries): (
                Vec<(ProjectEntryId, RelPathBuf)>,
                HashSet<SelectedEntry>,
            ) = {
                let project = self.project.read(cx);
                let mut info = Vec::new();
                let mut folded_entries = HashSet::default();

                for selection in selections
                    .items()
                    .take(MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES)
                {
                    let resolved_id = self.resolve_entry(selection.entry_id);
                    if resolved_id == selection.entry_id {
                        continue;
                    }
                    folded_entries.insert(*selection);
                    let Some(source_path) = project.path_for_entry(resolved_id, cx) else {
                        continue;
                    };
                    let Some(leaf_path) = project.path_for_entry(selection.entry_id, cx) else {
                        continue;
                    };
                    let Ok(suffix) = leaf_path.path.strip_prefix(source_path.path.as_ref()) else {
                        continue;
                    };
                    if suffix.as_unix_str().is_empty() {
                        continue;
                    }

                    info.push((resolved_id, suffix.to_rel_path_buf()));
                }
                (info, folded_entries)
            };

            // Capture old paths before moving so we can record undo operations.
            let old_paths: HashMap<ProjectEntryId, ProjectPath> = {
                let project = self.project.read(cx);
                entries
                    .iter()
                    .filter_map(|entry| {
                        let path = project.path_for_entry(entry.entry_id, cx)?;
                        Some((entry.entry_id, path))
                    })
                    .collect()
            };
            let destination_worktree_id = self
                .project
                .read(cx)
                .worktree_for_entry(target_entry_id, cx)
                .map(|wt| wt.read(cx).id());

            let path_style = self.project.read(cx).path_style(cx);

            let mut move_tasks: Vec<(
                ProjectEntryId,
                Option<(String, String)>,
                Task<Result<CreatedEntry>>,
            )> = Vec::new();
            for entry in entries {
                if let Some((destination, task)) =
                    self.move_worktree_entry(entry.entry_id, target_entry_id, is_file, cx)
                {
                    let names = old_paths.get(&entry.entry_id).map(|from| {
                        let project = self.project.read(cx);
                        (
                            project_path_display(project, from, path_style, cx),
                            project_path_display(project, &destination, path_style, cx),
                        )
                    });
                    move_tasks.push((entry.entry_id, names, task));
                }
            }

            if move_tasks.is_empty() {
                return;
            }

            let workspace = self.workspace.clone();
            if folded_selection_info.is_empty() {
                cx.spawn_in(window, async move |project_panel, mut cx| {
                    let mut changes = Vec::new();
                    let mut last_moved_entry = None;
                    for (entry_id, names, task) in move_tasks {
                        if let Some(CreatedEntry::Included(new_entry)) = task
                            .await
                            .map_err(|err| explain_move_error(err, names.as_ref()))
                            .notify_workspace_async_err(workspace.clone(), &mut cx)
                        {
                            if let (Some(old_path), Some(worktree_id)) =
                                (old_paths.get(&entry_id), destination_worktree_id)
                            {
                                changes.push(Change::Renamed(
                                    old_path.clone(),
                                    (worktree_id, new_entry.path.clone()).into(),
                                ));
                                last_moved_entry = Some(SelectedEntry {
                                    worktree_id,
                                    entry_id: new_entry.id,
                                });
                            }
                        }
                    }
                    project_panel
                        .update_in(cx, |this, window, cx| {
                            this.undo_manager.record(changes).log_err();
                            if let Some(selection) = last_moved_entry {
                                this.selection = Some(selection);
                                this.expand_entry(selection.worktree_id, selection.entry_id, cx);
                                this.update_visible_entries(
                                    Some((selection.worktree_id, selection.entry_id)),
                                    false,
                                    true,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .ok();
                })
                .detach();
            } else {
                cx.spawn_in(window, async move |project_panel, mut cx| {
                    // Await all move tasks and collect successful results
                    let mut move_results: Vec<(ProjectEntryId, Entry)> = Vec::new();
                    let mut operations = Vec::new();
                    for (entry_id, names, task) in move_tasks {
                        if let Some(CreatedEntry::Included(new_entry)) = task
                            .await
                            .map_err(|err| explain_move_error(err, names.as_ref()))
                            .notify_workspace_async_err(workspace.clone(), &mut cx)
                        {
                            if let (Some(old_path), Some(worktree_id)) =
                                (old_paths.get(&entry_id), destination_worktree_id)
                            {
                                operations.push(Change::Renamed(
                                    old_path.clone(),
                                    (worktree_id, new_entry.path.clone()).into(),
                                ));
                            }
                            move_results.push((entry_id, new_entry));
                        }
                    }

                    if move_results.is_empty() {
                        return;
                    }

                    project_panel
                        .update(cx, |this, _| {
                            this.undo_manager.record(operations).log_err();
                        })
                        .ok();

                    // For folded selections, we need to refresh the leaf paths (with suffixes)
                    // because they may not be indexed yet after the parent directory was moved.
                    // First collect the paths to refresh, then refresh them.
                    let paths_to_refresh: Vec<(Entity<Worktree>, Arc<RelPath>)> = project_panel
                        .update(cx, |project_panel, cx| {
                            let project = project_panel.project.read(cx);
                            folded_selection_info
                                .iter()
                                .filter_map(|(resolved_id, suffix)| {
                                    let (_, new_entry) =
                                        move_results.iter().find(|(id, _)| id == resolved_id)?;
                                    let worktree = project.worktree_for_entry(new_entry.id, cx)?;
                                    let leaf_path = new_entry.path.join(suffix);
                                    Some((worktree, leaf_path.into()))
                                })
                                .collect()
                        })
                        .ok()
                        .unwrap_or_default();

                    let refresh_tasks: Vec<_> = paths_to_refresh
                        .into_iter()
                        .filter_map(|(worktree, leaf_path)| {
                            worktree.update(cx, |worktree, cx| {
                                worktree
                                    .as_local_mut()
                                    .map(|local| local.refresh_entry(leaf_path, None, cx))
                            })
                        })
                        .collect();

                    for task in refresh_tasks {
                        task.await.log_err();
                    }

                    if update_marks && !folded_selection_entries.is_empty() {
                        project_panel
                            .update(cx, |project_panel, cx| {
                                project_panel.marked_entries.retain(|entry| {
                                    !folded_selection_entries.contains(entry)
                                        || *entry == active_selection
                                });
                                cx.notify();
                            })
                            .ok();
                    }
                })
                .detach();
            }
        }
    }

    fn index_for_entry(
        &self,
        entry_id: ProjectEntryId,
        worktree_id: WorktreeId,
    ) -> Option<(usize, usize, usize)> {
        let mut total_ix = 0;
        for (worktree_ix, visible) in self.state.visible_entries.iter().enumerate() {
            if worktree_id != visible.worktree_id {
                total_ix += visible.entries.len();
                continue;
            }

            return visible
                .entries
                .iter()
                .enumerate()
                .find(|(_, entry)| entry.id == entry_id)
                .map(|(ix, _)| (worktree_ix, ix, total_ix + ix));
        }
        None
    }

    fn entry_at_index(&self, index: usize) -> Option<(WorktreeId, GitEntryRef<'_>)> {
        let mut offset = 0;
        for worktree in &self.state.visible_entries {
            let current_len = worktree.entries.len();
            if index < offset + current_len {
                return worktree
                    .entries
                    .get(index - offset)
                    .map(|entry| (worktree.worktree_id, entry.to_ref()));
            }
            offset += current_len;
        }
        None
    }

    fn iter_visible_entries(
        &self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<ProjectPanel>,
        callback: &mut dyn FnMut(
            &Entry,
            usize,
            &HashSet<Arc<RelPath>>,
            &mut Window,
            &mut Context<ProjectPanel>,
        ),
    ) {
        let mut ix = 0;
        for visible in &self.state.visible_entries {
            if ix >= range.end {
                return;
            }

            if ix + visible.entries.len() <= range.start {
                ix += visible.entries.len();
                continue;
            }

            let end_ix = range.end.min(ix + visible.entries.len());
            let entry_range = range.start.saturating_sub(ix)..end_ix - ix;
            let entries = visible
                .index
                .get_or_init(|| visible.entries.iter().map(|e| e.path.clone()).collect());
            let base_index = ix + entry_range.start;
            if let Some(entries_for_range) = visible.entries.get(entry_range) {
                for (i, entry) in entries_for_range.iter().enumerate() {
                    let global_index = base_index + i;
                    callback(entry, global_index, entries, window, cx);
                }
            }
            ix = end_ix;
        }
    }

    fn for_each_visible_entry(
        &self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<ProjectPanel>,
        callback: &mut dyn FnMut(
            ProjectEntryId,
            EntryDetails,
            &mut Window,
            &mut Context<ProjectPanel>,
        ),
    ) {
        let mut ix = 0;
        for visible in &self.state.visible_entries {
            if ix >= range.end {
                return;
            }

            if ix + visible.entries.len() <= range.start {
                ix += visible.entries.len();
                continue;
            }

            let end_ix = range.end.min(ix + visible.entries.len());
            let git_status_setting = {
                let settings = ProjectPanelSettings::get_global(cx);
                settings.git_status
            };
            if let Some(worktree) = self
                .project
                .read(cx)
                .worktree_for_id(visible.worktree_id, cx)
            {
                let snapshot = worktree.read(cx).snapshot();
                let root_name = snapshot.root_name();

                let entry_range = range.start.saturating_sub(ix)..end_ix - ix;
                let entries = visible
                    .index
                    .get_or_init(|| visible.entries.iter().map(|e| e.path.clone()).collect());
                if let Some(entries_for_range) = visible.entries.get(entry_range) {
                    for entry in entries_for_range {
                        let status = git_status_setting
                            .then_some(entry.git_summary)
                            .unwrap_or_default();

                        let mut details = self.details_for_entry(
                            entry,
                            visible.worktree_id,
                            root_name,
                            entries,
                            status,
                            None,
                            window,
                            cx,
                        );

                        if let Some(edit_state) = &self.state.edit_state {
                            let is_edited_entry = if edit_state.is_new_entry() {
                                entry.id == NEW_ENTRY_ID
                            } else {
                                entry.id == edit_state.entry_id
                                    || self.state.ancestors.get(&entry.id).is_some_and(
                                        |auto_folded_dirs| {
                                            auto_folded_dirs
                                                .ancestors
                                                .contains(&edit_state.entry_id)
                                        },
                                    )
                            };

                            if is_edited_entry {
                                if let Some(processing_filename) = &edit_state.processing_filename {
                                    details.is_processing = true;
                                    if let Some(ancestors) = edit_state
                                        .leaf_entry_id
                                        .and_then(|entry| self.state.ancestors.get(&entry))
                                    {
                                        if let Some(position) = ancestors
                                            .ancestors
                                            .iter()
                                            .position(|entry_id| *entry_id == edit_state.entry_id)
                                        {
                                            let position = position + 1;
                                            let all_components = ancestors.ancestors.len();

                                            let prefix_components = all_components - position;
                                            let suffix_components = position.checked_sub(1);
                                            let mut previous_components =
                                                Path::new(&details.filename).components();
                                            let mut new_path = previous_components
                                                .by_ref()
                                                .take(prefix_components)
                                                .collect::<PathBuf>();
                                            if let Some(last_component) =
                                                processing_filename.components().next_back()
                                            {
                                                new_path.push(last_component);
                                                previous_components.next();
                                            }

                                            if suffix_components.is_some() {
                                                new_path.push(previous_components);
                                            }
                                            if let Some(str) = new_path.to_str() {
                                                details.filename.clear();
                                                details.filename.push_str(str);
                                            }
                                        } else {
                                            details.filename.clear();
                                            details
                                                .filename
                                                .push_str(processing_filename.as_unix_str());
                                        }
                                    } else {
                                        details.filename.clear();
                                        details
                                            .filename
                                            .push_str(processing_filename.as_unix_str());
                                    }
                                } else {
                                    if edit_state.is_new_entry() {
                                        details.filename.clear();
                                    }
                                    details.is_editing = true;
                                }
                            }
                        }

                        callback(entry.id, details, window, cx);
                    }
                }
            }
            ix = end_ix;
        }
    }

    fn find_entry_in_worktree(
        &self,
        worktree_id: WorktreeId,
        reverse_search: bool,
        only_visible_entries: bool,
        predicate: &dyn Fn(GitEntryRef, WorktreeId) -> bool,
        cx: &mut Context<Self>,
    ) -> Option<GitEntry> {
        if only_visible_entries {
            let entries = self
                .state
                .visible_entries
                .iter()
                .find_map(|visible| {
                    if worktree_id == visible.worktree_id {
                        Some(&visible.entries)
                    } else {
                        None
                    }
                })?
                .clone();

            return utils::ReversibleIterable::new(entries.iter(), reverse_search)
                .find(|ele| predicate(ele.to_ref(), worktree_id))
                .cloned();
        }

        let repo_snapshots = self
            .project
            .read(cx)
            .git_store()
            .read(cx)
            .display_repo_snapshots(cx);
        let worktree = self.project.read(cx).worktree_for_id(worktree_id, cx)?;
        worktree.read_with(cx, |tree, _| {
            utils::ReversibleIterable::new(
                GitTraversal::new(&repo_snapshots, tree.entries(true, 0usize)),
                reverse_search,
            )
            .find_single_ended(|ele| predicate(*ele, worktree_id))
            .map(|ele| ele.to_owned())
        })
    }

    fn find_entry(
        &self,
        start: Option<&SelectedEntry>,
        reverse_search: bool,
        predicate: &dyn Fn(GitEntryRef, WorktreeId) -> bool,
        cx: &mut Context<Self>,
    ) -> Option<SelectedEntry> {
        let mut worktree_ids: Vec<_> = self
            .state
            .visible_entries
            .iter()
            .map(|worktree| worktree.worktree_id)
            .collect();
        let repo_snapshots = self
            .project
            .read(cx)
            .git_store()
            .read(cx)
            .display_repo_snapshots(cx);

        let mut last_found: Option<SelectedEntry> = None;

        if let Some(start) = start {
            let worktree = self
                .project
                .read(cx)
                .worktree_for_id(start.worktree_id, cx)?
                .read(cx);

            let search = {
                let entry = worktree.entry_for_id(start.entry_id)?;
                let root_entry = worktree.root_entry()?;
                let tree_id = worktree.id();

                let mut first_iter = GitTraversal::new(
                    &repo_snapshots,
                    worktree.traverse_from_path(true, true, true, entry.path.as_ref()),
                );

                if reverse_search {
                    first_iter.next();
                }

                let first = first_iter
                    .enumerate()
                    .take_while_inclusive(|(count, entry)| {
                        entry.entry != root_entry || *count == 0usize
                    })
                    .map(|(_, entry)| entry)
                    .find(|ele| predicate(*ele, tree_id))
                    .map(|ele| ele.to_owned());

                let second_iter =
                    GitTraversal::new(&repo_snapshots, worktree.entries(true, 0usize));

                let second = if reverse_search {
                    second_iter
                        .take_while_inclusive(|ele| ele.id != start.entry_id)
                        .filter(|ele| predicate(*ele, tree_id))
                        .last()
                        .map(|ele| ele.to_owned())
                } else {
                    second_iter
                        .take_while(|ele| ele.id != start.entry_id)
                        .filter(|ele| predicate(*ele, tree_id))
                        .last()
                        .map(|ele| ele.to_owned())
                };

                if reverse_search {
                    Some((second, first))
                } else {
                    Some((first, second))
                }
            };

            if let Some((first, second)) = search {
                let first = first.map(|entry| SelectedEntry {
                    worktree_id: start.worktree_id,
                    entry_id: entry.id,
                });

                let second = second.map(|entry| SelectedEntry {
                    worktree_id: start.worktree_id,
                    entry_id: entry.id,
                });

                if first.is_some() {
                    return first;
                }
                last_found = second;

                let idx = worktree_ids
                    .iter()
                    .enumerate()
                    .find(|(_, ele)| **ele == start.worktree_id)
                    .map(|(idx, _)| idx);

                if let Some(idx) = idx {
                    worktree_ids.rotate_left(idx + 1usize);
                    worktree_ids.pop();
                }
            }
        }

        for tree_id in worktree_ids.into_iter() {
            if let Some(found) =
                self.find_entry_in_worktree(tree_id, reverse_search, false, &predicate, cx)
            {
                return Some(SelectedEntry {
                    worktree_id: tree_id,
                    entry_id: found.id,
                });
            }
        }

        last_found
    }

    fn find_visible_entry(
        &self,
        start: Option<&SelectedEntry>,
        reverse_search: bool,
        predicate: &dyn Fn(GitEntryRef, WorktreeId) -> bool,
        cx: &mut Context<Self>,
    ) -> Option<SelectedEntry> {
        let mut worktree_ids: Vec<_> = self
            .state
            .visible_entries
            .iter()
            .map(|worktree| worktree.worktree_id)
            .collect();

        let mut last_found: Option<SelectedEntry> = None;

        if let Some(start) = start {
            let entries = self
                .state
                .visible_entries
                .iter()
                .find(|worktree| worktree.worktree_id == start.worktree_id)
                .map(|worktree| &worktree.entries)?;

            let mut start_idx = entries
                .iter()
                .enumerate()
                .find(|(_, ele)| ele.id == start.entry_id)
                .map(|(idx, _)| idx)?;

            if reverse_search {
                start_idx = start_idx.saturating_add(1usize);
            }

            let (left, right) = entries.split_at_checked(start_idx)?;

            let (first_iter, second_iter) = if reverse_search {
                (
                    utils::ReversibleIterable::new(left.iter(), reverse_search),
                    utils::ReversibleIterable::new(right.iter(), reverse_search),
                )
            } else {
                (
                    utils::ReversibleIterable::new(right.iter(), reverse_search),
                    utils::ReversibleIterable::new(left.iter(), reverse_search),
                )
            };

            let first_search = first_iter.find(|ele| predicate(ele.to_ref(), start.worktree_id));
            let second_search = second_iter.find(|ele| predicate(ele.to_ref(), start.worktree_id));

            if first_search.is_some() {
                return first_search.map(|entry| SelectedEntry {
                    worktree_id: start.worktree_id,
                    entry_id: entry.id,
                });
            }

            last_found = second_search.map(|entry| SelectedEntry {
                worktree_id: start.worktree_id,
                entry_id: entry.id,
            });

            let idx = worktree_ids
                .iter()
                .enumerate()
                .find(|(_, ele)| **ele == start.worktree_id)
                .map(|(idx, _)| idx);

            if let Some(idx) = idx {
                worktree_ids.rotate_left(idx + 1usize);
                worktree_ids.pop();
            }
        }

        for tree_id in worktree_ids.into_iter() {
            if let Some(found) =
                self.find_entry_in_worktree(tree_id, reverse_search, true, &predicate, cx)
            {
                return Some(SelectedEntry {
                    worktree_id: tree_id,
                    entry_id: found.id,
                });
            }
        }

        last_found
    }

    fn calculate_depth_and_difference(
        entry: &Entry,
        visible_worktree_entries: &HashSet<Arc<RelPath>>,
    ) -> (usize, usize) {
        let (depth, difference) = entry
            .path
            .ancestors()
            .skip(1) // Skip the entry itself
            .find_map(|ancestor| {
                if let Some(parent_entry) = visible_worktree_entries.get(ancestor) {
                    let entry_path_components_count = entry.path.components().count();
                    let parent_path_components_count = parent_entry.components().count();
                    let difference = entry_path_components_count - parent_path_components_count;
                    let depth = parent_entry
                        .ancestors()
                        .skip(1)
                        .filter(|ancestor| visible_worktree_entries.contains(*ancestor))
                        .count();
                    Some((depth + 1, difference))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| (0, entry.path.components().count()));

        (depth, difference)
    }

    fn highlight_entry_for_external_drag(
        &self,
        target_entry: &Entry,
        target_worktree: &Worktree,
    ) -> Option<ProjectEntryId> {
        // Always highlight directory or parent directory if it's file
        if target_entry.is_dir() {
            Some(target_entry.id)
        } else {
            target_entry
                .path
                .parent()
                .and_then(|parent_path| target_worktree.entry_for_path(parent_path))
                .map(|parent_entry| parent_entry.id)
        }
    }

    fn highlight_entry_for_selection_drag(
        &self,
        target_entry: &Entry,
        target_worktree: &Worktree,
        drag_state: &DraggedSelection,
        cx: &Context<Self>,
    ) -> Option<ProjectEntryId> {
        let target_parent_path = target_entry.path.parent();

        // In case of single item drag, we do not highlight existing
        // directory which item belongs too
        if drag_state.items().count() == 1
            && drag_state.active_selection.worktree_id == target_worktree.id()
        {
            let active_entry_path = self
                .project
                .read(cx)
                .path_for_entry(drag_state.active_selection.entry_id, cx)?;

            if let Some(active_parent_path) = active_entry_path.path.parent() {
                // Do not highlight active entry parent
                if active_parent_path == target_entry.path.as_ref() {
                    return None;
                }

                // Do not highlight active entry sibling files
                if Some(active_parent_path) == target_parent_path && target_entry.is_file() {
                    return None;
                }
            }
        }

        // Always highlight directory or parent directory if it's file
        if target_entry.is_dir() {
            Some(target_entry.id)
        } else {
            target_parent_path
                .and_then(|parent_path| target_worktree.entry_for_path(parent_path))
                .map(|parent_entry| parent_entry.id)
        }
    }

    fn should_highlight_background_for_selection_drag(
        &self,
        drag_state: &DraggedSelection,
        last_root_id: ProjectEntryId,
        cx: &App,
    ) -> bool {
        // Always highlight for multiple entries
        if drag_state.items().count() > 1 {
            return true;
        }

        // Since root will always have empty relative path
        if let Some(entry_path) = self
            .project
            .read(cx)
            .path_for_entry(drag_state.active_selection.entry_id, cx)
        {
            if let Some(parent_path) = entry_path.path.parent() {
                if !parent_path.is_empty() {
                    return true;
                }
            }
        }

        // If parent is empty, check if different worktree
        if let Some(last_root_worktree_id) = self
            .project
            .read(cx)
            .worktree_id_for_entry(last_root_id, cx)
        {
            if drag_state.active_selection.worktree_id != last_root_worktree_id {
                return true;
            }
        }

        false
    }

    fn render_entry_info_badge(
        &self,
        kind: EntryKind,
        size: u64,
        folder_storage_summary: Option<storage::FolderStorageSummary>,
        _absolute_path: &Path,
    ) -> AnyElement {
        let label = if kind.is_dir() {
            let Some(summary) = folder_storage_summary else {
                return div().into_any_element();
            };
            let file_count = if summary.file_count == 1 {
                "1 file".to_string()
            } else {
                format!("{} files", summary.file_count)
            };
            SharedString::from(if summary.file_bytes > 0 {
                format!(
                    "{file_count} / {}",
                    storage::format_file_size(summary.file_bytes)
                )
            } else {
                file_count
            })
        } else {
            SharedString::from(storage::format_file_size(size))
        };
        let tooltip = label.clone();
        div()
            .visible_on_hover("list_item")
            .flex_none()
            .max_w(rems(9.))
            .overflow_hidden()
            .child(
                Chip::new(label)
                    .label_color(Color::Muted)
                    .truncate()
                    .tooltip(Tooltip::text(tooltip)),
            )
            .into_any_element()
    }

    fn render_entry_label(
        &self,
        file_name: String,
        kind: EntryKind,
        filename_text_color: Color,
        bold_folder_labels: bool,
    ) -> AnyElement {
        if kind.is_file() {
            render_file_label(file_name, filename_text_color)
        } else {
            Label::new(file_name)
                .single_line()
                .truncate()
                .color(filename_text_color)
                .when(bold_folder_labels, |this| this.weight(FontWeight::SEMIBOLD))
                .into_any_element()
        }
    }

    fn render_entry(
        &self,
        entry_id: ProjectEntryId,
        details: EntryDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        const GROUP_NAME: &str = "project_entry";

        let kind = details.kind;
        let is_sticky = details.sticky.is_some();
        let sticky_index = details.sticky.as_ref().map(|this| this.sticky_index);
        let settings = ProjectPanelSettings::get_global(cx);
        let file_icons = settings.file_icons;
        let drag_and_drop = settings.drag_and_drop;
        let indent_size = settings.indent_size;
        let entry_spacing = settings.entry_spacing;
        let bold_folder_labels = settings.bold_folder_labels;
        let show_git_status_indicator = settings.git_status_indicator;
        let show_editor = details.is_editing && !details.is_processing;

        let selection = SelectedEntry {
            worktree_id: details.worktree_id,
            entry_id,
        };

        let is_marked = self.marked_entries.contains(&selection);
        let is_active = self
            .selection
            .is_some_and(|selection| selection.entry_id == entry_id);

        let file_name = details.filename.clone();

        let chevron = details.chevron.clone();
        let mut icon = details.icon.clone();
        if file_icons && show_editor && details.kind.is_file() {
            let filename = self.filename_editor.read(cx).text(cx);
            if filename.len() > 2 {
                icon = FileIcons::get_icon(Path::new(&filename), cx);
            }
        }

        let filename_text_color = details.filename_text_color;
        let diagnostic_severity = details.diagnostic_severity;
        let diagnostic_mark = details.diagnostic_mark;
        let reserves_chevron_slot = details.reserves_chevron_slot;
        let diagnostic_count = details.diagnostic_count;
        let item_colors = get_item_color(is_sticky, cx);

        let canonical_path = details
            .canonical_path
            .as_ref()
            .map(|f| f.to_string_lossy().into_owned());
        let hover_badge = self.render_entry_info_badge(
            kind,
            details.size,
            details.folder_storage_summary,
            &details.absolute_path,
        );
        let path_style = self.project.read(cx).path_style(cx);
        let path = details.path.clone();

        let depth = details.depth;
        let worktree_id = details.worktree_id;
        let marked_selections: Arc<[SelectedEntry]> =
            if self.marked_entries.len() > MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES {
                project_panel_cap_hit(
                    "drag-preview-selection",
                    MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES,
                );
                Arc::from(
                    self.marked_entries
                        .iter()
                        .take(MAX_PROJECT_PANEL_DRAG_SELECTION_ENTRIES)
                        .copied()
                        .collect::<Vec<_>>(),
                )
            } else {
                Arc::from(self.marked_entries.clone())
            };
        let bg_color = if is_marked {
            item_colors.marked
        } else {
            item_colors.default
        };

        let bg_hover_color = if is_marked {
            item_colors.marked
        } else {
            item_colors.hover
        };

        let validation_color_and_message = if show_editor {
            match self
                .state
                .edit_state
                .as_ref()
                .map_or(ValidationState::None, |e| e.validation_state.clone())
            {
                ValidationState::Error(msg) => Some((Color::Error.color(cx), msg)),
                ValidationState::Warning(msg) => Some((Color::Warning.color(cx), msg)),
                ValidationState::None => None,
            }
        } else {
            None
        };

        let show_focused_border = !self.mouse_down && is_active && self.contains_focus(window, cx);

        let border_color = if show_focused_border {
            match validation_color_and_message {
                Some((color, _)) => color,
                None => item_colors.focused,
            }
        } else {
            bg_color
        };

        let border_hover_color = if show_focused_border {
            match validation_color_and_message {
                Some((color, _)) => color,
                None => item_colors.focused,
            }
        } else {
            bg_hover_color
        };

        let folded_directory_drag_target = self.folded_directory_drag_target;
        let is_highlighted = {
            if let Some(highlight_entry_id) =
                self.drag_target_entry
                    .as_ref()
                    .and_then(|drag_target| match drag_target {
                        DragTarget::Entry {
                            highlight_entry_id, ..
                        } => Some(*highlight_entry_id),
                        DragTarget::Background => self.state.last_worktree_root_id,
                    })
            {
                // Highlight if same entry or it's children
                if entry_id == highlight_entry_id {
                    true
                } else {
                    maybe!({
                        let worktree = self.project.read(cx).worktree_for_id(worktree_id, cx)?;
                        let highlight_entry = worktree.read(cx).entry_for_id(highlight_entry_id)?;
                        Some(path.starts_with(&highlight_entry.path))
                    })
                    .unwrap_or(false)
                }
            } else {
                false
            }
        };
        let git_indicator = show_git_status_indicator
            .then(|| git_status_indicator(details.git_status))
            .flatten();

        let id: ElementId = if is_sticky {
            SharedString::from(format!("project_panel_sticky_item_{}", entry_id.to_usize())).into()
        } else {
            (entry_id.to_proto() as usize).into()
        };

        let tooltip_path = self
            .project
            .read(cx)
            .worktree_for_id(worktree_id, cx)
            .map(|worktree| {
                worktree
                    .read(cx)
                    .absolutize(&path)
                    .compact()
                    .to_string_lossy()
                    .into_owned()
            });

        div()
            .id(id.clone())
            .relative()
            .group(GROUP_NAME)
            .when_some(
                tooltip_path.and_then(|path| {
                    let delay = match settings.title_tooltip_delay {
                        settings::ProjectPanelTitleTooltipDelay::Default => 1500,
                        settings::ProjectPanelTitleTooltipDelay::Custom(delay_ms) => delay_ms.0,
                        settings::ProjectPanelTitleTooltipDelay::Disabled => {
                            return None;
                        }
                    };
                    Some((path, delay))
                }),
                |this, (path, delay)| {
                    this.tooltip_show_delay(Duration::from_millis(delay))
                        .tooltip(Tooltip::text(path))
                },
            )
            .cursor_pointer()
            .rounded_none()
            .bg(bg_color)
            .border_1()
            .border_r_2()
            .border_color(border_color)
            .hover(|style| style.bg(bg_hover_color).border_color(border_hover_color))
            .when(is_sticky, |this| this.block_mouse_except_scroll())
            .when(!is_sticky, |this| {
                this.when(
                    is_highlighted && folded_directory_drag_target.is_none(),
                    |this| {
                        this.border_color(transparent_white())
                            .bg(item_colors.drag_over)
                    },
                )
                .when(drag_and_drop, |this| {
                    let path_for_external_paths = path.clone();
                    let path_for_dragged_selection = path.clone();
                    let dragged_selection = DraggedSelection {
                        active_selection: selection,
                        marked_selections,
                    };

                    this.on_drag_move::<ExternalPaths>(cx.listener(
                        move |this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                            let is_current_target =
                                this.drag_target_entry
                                    .as_ref()
                                    .and_then(|entry| match entry {
                                        DragTarget::Entry {
                                            entry_id: target_id,
                                            ..
                                        } => Some(*target_id),
                                        DragTarget::Background { .. } => None,
                                    })
                                    == Some(entry_id);

                            if !event.bounds.contains(&event.event.position) {
                                // Entry responsible for setting drag target is also responsible to
                                // clear it up after drag is out of bounds
                                if is_current_target {
                                    this.drag_target_entry = None;
                                }
                                return;
                            }

                            if is_current_target {
                                return;
                            }

                            this.marked_entries.clear();

                            let Some((entry_id, highlight_entry_id)) = maybe!({
                                let target_worktree = this
                                    .project
                                    .read(cx)
                                    .worktree_for_id(selection.worktree_id, cx)?
                                    .read(cx);
                                let target_entry =
                                    target_worktree.entry_for_path(&path_for_external_paths)?;
                                let highlight_entry_id = this.highlight_entry_for_external_drag(
                                    target_entry,
                                    target_worktree,
                                )?;
                                Some((target_entry.id, highlight_entry_id))
                            }) else {
                                return;
                            };

                            this.drag_target_entry = Some(DragTarget::Entry {
                                entry_id,
                                highlight_entry_id,
                            });
                        },
                    ))
                    .on_drop(cx.listener(
                        move |this, external_paths: &ExternalPaths, window, cx| {
                            this.clear_drag_state(cx);
                            this.drop_external_files(external_paths.paths(), entry_id, window, cx);
                            cx.stop_propagation();
                        },
                    ))
                    .on_drag_move::<DraggedSelection>(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedSelection>, window, cx| {
                            let is_current_target =
                                this.drag_target_entry
                                    .as_ref()
                                    .and_then(|entry| match entry {
                                        DragTarget::Entry {
                                            entry_id: target_id,
                                            ..
                                        } => Some(*target_id),
                                        DragTarget::Background { .. } => None,
                                    })
                                    == Some(entry_id);

                            if !event.bounds.contains(&event.event.position) {
                                // Entry responsible for setting drag target is also responsible to
                                // clear it up after drag is out of bounds
                                if is_current_target {
                                    this.drag_target_entry = None;
                                }
                                return;
                            }

                            if is_current_target {
                                return;
                            }

                            let drag_state = event.drag(cx);

                            if drag_state.items().count() == 1 {
                                this.marked_entries.clear();
                                this.marked_entries.push(drag_state.active_selection);
                            }

                            let Some((entry_id, highlight_entry_id)) = maybe!({
                                let target_worktree = this
                                    .project
                                    .read(cx)
                                    .worktree_for_id(selection.worktree_id, cx)?
                                    .read(cx);
                                let target_entry =
                                    target_worktree.entry_for_path(&path_for_dragged_selection)?;
                                let highlight_entry_id = this.highlight_entry_for_selection_drag(
                                    target_entry,
                                    target_worktree,
                                    drag_state,
                                    cx,
                                )?;
                                Some((target_entry.id, highlight_entry_id))
                            }) else {
                                return;
                            };

                            this.drag_target_entry = Some(DragTarget::Entry {
                                entry_id,
                                highlight_entry_id,
                            });

                            this.hover_expand_task.take();

                            if !kind.is_dir()
                                || this
                                    .state
                                    .expanded_dir_ids
                                    .get(&details.worktree_id)
                                    .is_some_and(|ids| ids.binary_search(&entry_id).is_ok())
                            {
                                return;
                            }

                            let bounds = event.bounds;
                            this.hover_expand_task =
                                Some(cx.spawn_in(window, async move |this, cx| {
                                    cx.background_executor()
                                        .timer(Duration::from_millis(500))
                                        .await;
                                    this.update_in(cx, |this, window, cx| {
                                        this.hover_expand_task.take();
                                        if this.drag_target_entry.as_ref().and_then(|entry| {
                                            match entry {
                                                DragTarget::Entry {
                                                    entry_id: target_id,
                                                    ..
                                                } => Some(*target_id),
                                                DragTarget::Background { .. } => None,
                                            }
                                        }) == Some(entry_id)
                                            && bounds.contains(&window.mouse_position())
                                        {
                                            this.expand_entry(worktree_id, entry_id, cx);
                                            this.update_visible_entries(
                                                Some((worktree_id, entry_id)),
                                                false,
                                                false,
                                                window,
                                                cx,
                                            );
                                            cx.notify();
                                        }
                                    })
                                    .ok();
                                }));
                        },
                    ))
                    .on_drag(dragged_selection, {
                        let active_component =
                            self.state.ancestors.get(&entry_id).and_then(|ancestors| {
                                ancestors.active_component(&details.filename)
                            });
                        move |selection, click_offset, _window, cx| {
                            let filename = active_component
                                .as_ref()
                                .unwrap_or_else(|| &details.filename);
                            cx.new(|_| DraggedProjectEntryView {
                                chevron: details.chevron.clone(),
                                icon: details.icon.clone(),
                                filename: filename.clone(),
                                click_offset,
                                selection: selection.active_selection,
                                selections: selection.marked_selections.clone(),
                            })
                        }
                    })
                    .external_drag_payload({
                        let project_panel = cx.entity();
                        move |selection: &DraggedSelection, _window, cx| {
                            project_panel
                                .read(cx)
                                .external_paths_for_dragged_selection(selection, cx)
                                .map(ExternalDragPayload::Files)
                        }
                    })
                    .on_drop(cx.listener(
                        move |this, selections: &DraggedSelection, window, cx| {
                            this.clear_drag_state(cx);
                            if folded_directory_drag_target.is_some() {
                                cx.stop_propagation();
                                return;
                            }
                            this.drag_onto(selections, entry_id, kind.is_file(), window, cx);
                            cx.stop_propagation();
                        },
                    ))
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.mouse_down = true;
                    cx.propagate();
                }),
            )
            .on_click(
                cx.listener(move |project_panel, event: &gpui::ClickEvent, window, cx| {
                    if event.is_right_click() || show_editor {
                        return;
                    }
                    if event.standard_click() {
                        project_panel.mouse_down = false;
                    }
                    cx.stop_propagation();

                    if let Some(selection) =
                        project_panel.selection.filter(|_| event.modifiers().shift)
                    {
                        let current_selection = project_panel.index_for_selection(selection);
                        let clicked_entry = SelectedEntry {
                            entry_id,
                            worktree_id,
                        };
                        let target_selection = project_panel.index_for_selection(clicked_entry);
                        if let Some(((_, _, source_index), (_, _, target_index))) =
                            current_selection.zip(target_selection)
                        {
                            let range_start = source_index.min(target_index);
                            let range_end = source_index.max(target_index) + 1;
                            if range_end - range_start > MAX_PROJECT_PANEL_SELECTION_RANGE_ENTRIES {
                                project_panel_cap_hit(
                                    "shift-selection-range",
                                    MAX_PROJECT_PANEL_SELECTION_RANGE_ENTRIES,
                                );
                                return;
                            }
                            let mut new_selections = Vec::new();
                            project_panel.for_each_visible_entry(
                                range_start..range_end,
                                window,
                                cx,
                                &mut |entry_id, details, _, _| {
                                    new_selections.push(SelectedEntry {
                                        entry_id,
                                        worktree_id: details.worktree_id,
                                    });
                                },
                            );

                            for new_selection in &new_selections {
                                if !project_panel.marked_entries.contains(new_selection) {
                                    project_panel.marked_entries.push(*new_selection);
                                }

                                let is_intermediate_entry = new_selection.entry_id
                                    != selection.entry_id
                                    && new_selection.entry_id != clicked_entry.entry_id;

                                if is_intermediate_entry {
                                    project_panel
                                        .select_outermost_folded_ancestor(new_selection.entry_id);
                                }
                            }

                            project_panel.selection = Some(clicked_entry);
                            if !project_panel.marked_entries.contains(&clicked_entry) {
                                project_panel.marked_entries.push(clicked_entry);
                            }
                        }
                    } else if event.modifiers().secondary(cx) {
                        if event.click_count() > 1 {
                            project_panel.split_entry(entry_id, false, None, cx);
                        } else {
                            project_panel.selection = Some(selection);
                            if let Some(position) = project_panel
                                .marked_entries
                                .iter()
                                .position(|e| *e == selection)
                            {
                                project_panel.marked_entries.remove(position);
                            } else {
                                project_panel.marked_entries.push(selection);
                            }
                        }
                    } else if kind.is_dir() {
                        project_panel.marked_entries.clear();
                        if is_sticky
                            && let Some((_, _, index)) =
                                project_panel.index_for_entry(entry_id, worktree_id)
                        {
                            project_panel
                                .scroll_handle
                                .scroll_to_item_strict_with_offset(
                                    index,
                                    ScrollStrategy::Top,
                                    sticky_index.unwrap_or(0),
                                );
                            cx.notify();
                            // move down by 1px so that clicked item
                            // don't count as sticky anymore
                            cx.on_next_frame(window, |_, window, cx| {
                                cx.on_next_frame(window, |this, _, cx| {
                                    let mut offset = this.scroll_handle.offset();
                                    offset.y += px(1.);
                                    this.scroll_handle.set_offset(offset);
                                    cx.notify();
                                });
                            });
                            return;
                        }
                        if event.modifiers().alt {
                            project_panel.toggle_expand_all(entry_id, window, cx);
                        } else {
                            project_panel.toggle_expanded(entry_id, window, cx);
                        }
                    } else {
                        let preview_tabs_enabled =
                            PreviewTabsSettings::get_global(cx).enable_preview_from_project_panel;
                        let click_count = event.click_count();
                        let focus_opened_item = click_count > 1;
                        let allow_preview = preview_tabs_enabled && click_count == 1;
                        project_panel.open_entry(entry_id, focus_opened_item, allow_preview, cx);
                    }
                }),
            )
            .on_aux_click(
                cx.listener(move |project_panel, event: &gpui::ClickEvent, _, cx| {
                    if !event.is_middle_click() || show_editor || !kind.is_file() {
                        return;
                    }

                    project_panel.open_entry(entry_id, true, false, cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                ListItem::new(id)
                    .indent_level(depth)
                    .indent_step_size(px(indent_size))
                    .spacing(match entry_spacing {
                        ProjectPanelEntrySpacing::Comfortable => ListItemSpacing::Dense,
                        ProjectPanelEntrySpacing::Standard => ListItemSpacing::ExtraDense,
                    })
                    .selectable(false)
                    .end_slot::<AnyElement>(
                        h_flex()
                            .gap_0p5()
                            .flex_none()
                            .ml_auto()
                            .pr_0p5()
                            .justify_end()
                            .when_some(diagnostic_count, |this, count| {
                                this.when(count.error_count > 0, |this| {
                                    this.child(
                                        Label::new(count.capped_error_count())
                                            .size(LabelSize::Small)
                                            .color(Color::Error),
                                    )
                                })
                                .when(
                                    count.warning_count > 0,
                                    |this| {
                                        this.child(
                                            Label::new(count.capped_warning_count())
                                                .size(LabelSize::Small)
                                                .color(Color::Warning),
                                        )
                                    },
                                )
                            })
                            .when_some(git_indicator, |this, (label, color)| {
                                let git_indicator = if kind.is_dir() {
                                    Indicator::dot()
                                        .color(Color::Custom(color.color(cx).opacity(0.5)))
                                        .into_any_element()
                                } else {
                                    Label::new(label)
                                        .size(LabelSize::Small)
                                        .color(color)
                                        .into_any_element()
                                };

                                this.child(git_indicator)
                            })
                            .when_some(canonical_path, |this, path| {
                                this.child(
                                    div()
                                        .id("symlink_icon")
                                        .tooltip(move |_window, cx| {
                                            Tooltip::with_meta(
                                                path.clone(),
                                                None,
                                                "Symbolic Link",
                                                cx,
                                            )
                                        })
                                        .child(
                                            Icon::new(IconName::ArrowUpRight)
                                                .size(IconSize::Indicator)
                                                .color(filename_text_color),
                                        ),
                                )
                            })
                            .child(hover_badge)
                            .into_any_element(),
                    )
                    .map(|this| {
                        let decoration_color =
                            entry_diagnostic_aware_icon_decoration_and_color(diagnostic_severity)
                                .map(|(_, color)| color);
                        let decorated = |glyph: SharedString,
                                         decoration_kind: IconDecorationKind,
                                         color: Color| {
                            DecoratedIcon::new(
                                Icon::from_path(glyph).color(Color::Muted),
                                Some(
                                    IconDecoration::new(decoration_kind, bg_color, cx)
                                        .group_name(Some(GROUP_NAME.into()))
                                        .knockout_hover_color(bg_hover_color)
                                        .color(color.color(cx))
                                        .position(Point {
                                            x: px(-2.),
                                            y: px(-2.),
                                        }),
                                ),
                            )
                            .into_any_element()
                        };

                        let icon_slot = if let Some(icon) = &icon {
                            Some(match diagnostic_mark.zip(decoration_color) {
                                Some((DiagnosticMark::OnIcon(decoration_kind), color)) => {
                                    div().child(decorated(icon.clone(), decoration_kind, color))
                                }
                                _ => h_flex()
                                    .child(Icon::from_path(icon.to_string()).color(Color::Muted)),
                            })
                        } else if let Some(DiagnosticMark::Standalone(icon_name)) = diagnostic_mark
                        {
                            let color =
                                entry_diagnostic_aware_icon_name_and_color(diagnostic_severity)
                                    .map_or(Color::Error, |(_, color)| color);
                            Some(
                                h_flex()
                                    .size(IconSize::default().rems())
                                    .child(Icon::new(icon_name).color(color).size(IconSize::Small)),
                            )
                        } else if chevron.is_some() {
                            // The chevron already fills this slot; a spacer would double its width.
                            None
                        } else {
                            Some(
                                h_flex()
                                    .size(IconSize::default().rems())
                                    .invisible()
                                    .flex_none(),
                            )
                        };

                        let chevron =
                            chevron.map(|chevron| match diagnostic_mark.zip(decoration_color) {
                                Some((DiagnosticMark::OnChevron(decoration_kind), color)) => {
                                    decorated(chevron, decoration_kind, color)
                                }
                                _ => Icon::from_path(chevron)
                                    .color(Color::Muted)
                                    .into_any_element(),
                            });

                        match (chevron, icon_slot) {
                            (Some(chevron), Some(icon_slot)) => {
                                this.child(h_flex().gap_0p5().child(chevron).child(icon_slot))
                            }
                            (Some(chevron), None) => this.child(h_flex().child(chevron)),
                            (None, Some(icon_slot)) if reserves_chevron_slot => this.child(
                                h_flex()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .size(IconSize::default().rems())
                                            .invisible()
                                            .flex_none(),
                                    )
                                    .child(icon_slot),
                            ),
                            (None, Some(icon_slot)) => this.child(icon_slot),
                            (None, None) => this,
                        }
                    })
                    .child(if show_editor {
                        h_flex()
                            .h_6()
                            .w_full()
                            .min_w_0()
                            .child(self.filename_editor.clone())
                    } else {
                        h_flex().h_6().w_full().min_w_0().map(|this| {
                            match self.state.ancestors.get(&entry_id) {
                                Some(folded_ancestors) => {
                                    this.children(self.render_folder_elements(
                                        folded_ancestors,
                                        entry_id,
                                        file_name,
                                        path_style,
                                        is_sticky,
                                        kind.is_file(),
                                        is_active || is_marked,
                                        drag_and_drop,
                                        bold_folder_labels,
                                        item_colors.drag_over,
                                        folded_directory_drag_target,
                                        filename_text_color,
                                        cx,
                                    ))
                                }

                                None => this.child(self.render_entry_label(
                                    file_name,
                                    kind,
                                    filename_text_color,
                                    bold_folder_labels && kind.is_dir(),
                                )),
                            }
                        })
                    })
                    .on_secondary_mouse_down(cx.listener(
                        move |this, event: &MouseDownEvent, window, cx| {
                            // Stop propagation to prevent the catch-all context menu for the project
                            // panel from being deployed.
                            cx.stop_propagation();
                            // Some context menu actions apply to all marked entries. If the user
                            // right-clicks on an entry that is not marked, they may not realize the
                            // action applies to multiple entries. To avoid inadvertent changes, all
                            // entries are unmarked.
                            if !this.marked_entries.contains(&selection) {
                                this.marked_entries.clear();
                            }
                            this.deploy_context_menu(
                                ContextMenuPlacement::AtMouse(event.position),
                                entry_id,
                                window,
                                cx,
                            );
                        },
                    )),
            )
            .when_some(validation_color_and_message, |this, (color, message)| {
                this.relative().child(deferred(
                    div()
                        .occlude()
                        .absolute()
                        .top_full()
                        .left(px(-1.)) // Used px over rem so that it doesn't change with font size
                        .right(px(-0.5))
                        .py_1()
                        .px_2()
                        .border_1()
                        .border_color(color)
                        .bg(cx.theme().colors().background)
                        .child(
                            Label::new(message)
                                .color(Color::from(color))
                                .size(LabelSize::Small),
                        ),
                ))
            })
    }

    fn render_folder_elements(
        &self,
        folded_ancestors: &FoldedAncestors,
        entry_id: ProjectEntryId,
        file_name: String,
        path_style: PathStyle,
        is_sticky: bool,
        is_file: bool,
        is_active_or_marked: bool,
        drag_and_drop_enabled: bool,
        bold_folder_labels: bool,
        drag_over_color: Hsla,
        folded_directory_drag_target: Option<FoldedDirectoryDragTarget>,
        filename_text_color: Color,
        cx: &Context<Self>,
    ) -> impl Iterator<Item = AnyElement> {
        let components = Path::new(&file_name)
            .components()
            .map(|comp| comp.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let active_index = folded_ancestors.active_index();
        let components_len = components.len();
        let delimiter = SharedString::new(path_style.primary_separator());

        let path_component_elements =
            components
                .into_iter()
                .enumerate()
                .map(move |(index, component)| {
                    div()
                        .id(SharedString::from(format!(
                            "project_panel_path_component_{}_{index}",
                            entry_id.to_usize()
                        )))
                        .when(index == 0, |this| this.ml_neg_0p5())
                        .px_0p5()
                        .rounded_xs()
                        .hover(|style| style.bg(cx.theme().colors().element_active))
                        .when(!is_sticky, |div| {
                            div.when(index != components_len - 1, |div| {
                                let target_entry_id = folded_ancestors
                                    .ancestors
                                    .get(components_len - 1 - index)
                                    .cloned();
                                let drag_target = FoldedDirectoryDragTarget {
                                    entry_id,
                                    index,
                                    is_delimiter_target: false,
                                };
                                div.when(drag_and_drop_enabled, |div| {
                                    div.on_drag_move(cx.listener(
                                        move |this,
                                              event: &DragMoveEvent<DraggedSelection>,
                                              _,
                                              _| {
                                            this.update_folded_directory_drag_target(
                                                event.bounds.contains(&event.event.position),
                                                drag_target,
                                            );
                                        },
                                    ))
                                    .on_drop(cx.listener(
                                        move |this, selections: &DraggedSelection, window, cx| {
                                            this.clear_drag_state(cx);
                                            if let Some(target_entry_id) = target_entry_id {
                                                this.drag_onto(
                                                    selections,
                                                    target_entry_id,
                                                    is_file,
                                                    window,
                                                    cx,
                                                );
                                            }
                                            cx.stop_propagation();
                                        },
                                    ))
                                    .on_drag_move(cx.listener(
                                        move |this, event: &DragMoveEvent<ExternalPaths>, _, _| {
                                            this.update_folded_directory_drag_target(
                                                event.bounds.contains(&event.event.position),
                                                drag_target,
                                            );
                                        },
                                    ))
                                    .on_drop(cx.listener(
                                        move |this, external_paths: &ExternalPaths, window, cx| {
                                            this.clear_drag_state(cx);
                                            if let Some(target_entry_id) = target_entry_id {
                                                this.drop_external_files(
                                                    external_paths.paths(),
                                                    target_entry_id,
                                                    window,
                                                    cx,
                                                );
                                            }
                                        },
                                    ))
                                    .when(
                                        folded_directory_drag_target.is_some_and(|target| {
                                            target.entry_id == entry_id && target.index == index
                                        }),
                                        |this| this.bg(drag_over_color),
                                    )
                                })
                            })
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(folds) = this.state.ancestors.get_mut(&entry_id) {
                                    if folds.set_active_index(index) {
                                        cx.notify();
                                    }
                                }
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(folds) = this.state.ancestors.get_mut(&entry_id) {
                                    if folds.set_active_index(index) {
                                        cx.notify();
                                    }
                                }
                            }),
                        )
                        .debug_selector(|| format!("project_panel_path_component_{component}"))
                        .child(
                            Label::new(component)
                                .single_line()
                                .truncate()
                                .color(filename_text_color)
                                .when(bold_folder_labels && !is_file, |this| {
                                    this.weight(FontWeight::SEMIBOLD)
                                })
                                .when(index == active_index && is_active_or_marked, |this| {
                                    this.underline()
                                }),
                        )
                        .into_any()
                });

        let mut separator_index = 0;
        itertools::intersperse_with(path_component_elements, move || {
            separator_index += 1;
            self.render_entry_path_separator(
                entry_id,
                separator_index,
                components_len,
                is_sticky,
                is_file,
                drag_and_drop_enabled,
                filename_text_color,
                &delimiter,
                folded_ancestors,
                cx,
            )
            .into_any()
        })
    }

    fn render_entry_path_separator(
        &self,
        entry_id: ProjectEntryId,
        index: usize,
        components_len: usize,
        is_sticky: bool,
        is_file: bool,
        drag_and_drop_enabled: bool,
        filename_text_color: Color,
        delimiter: &SharedString,
        folded_ancestors: &FoldedAncestors,
        cx: &Context<Self>,
    ) -> Div {
        let delimiter_target_index = index - 1;
        let target_entry_id = folded_ancestors
            .ancestors
            .get(components_len - 1 - delimiter_target_index)
            .cloned();
        let drag_target = FoldedDirectoryDragTarget {
            entry_id,
            index: delimiter_target_index,
            is_delimiter_target: true,
        };
        div()
            .when(!is_sticky, |div| {
                div.when(drag_and_drop_enabled, |div| {
                    div.on_drop(cx.listener(
                        move |this, selections: &DraggedSelection, window, cx| {
                            this.clear_drag_state(cx);
                            if let Some(target_entry_id) = target_entry_id {
                                this.drag_onto(selections, target_entry_id, is_file, window, cx);
                            }
                            cx.stop_propagation();
                        },
                    ))
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedSelection>, _, _| {
                            this.update_folded_directory_drag_target(
                                event.bounds.contains(&event.event.position),
                                drag_target,
                            );
                        },
                    ))
                    .on_drop(cx.listener(
                        move |this, external_paths: &ExternalPaths, window, cx| {
                            this.clear_drag_state(cx);
                            if let Some(target_entry_id) = target_entry_id {
                                this.drop_external_files(
                                    external_paths.paths(),
                                    target_entry_id,
                                    window,
                                    cx,
                                );
                            }
                        },
                    ))
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<ExternalPaths>, _, _| {
                            this.update_folded_directory_drag_target(
                                event.bounds.contains(&event.event.position),
                                drag_target,
                            );
                        },
                    ))
                })
            })
            .child(
                Label::new(delimiter.clone())
                    .single_line()
                    .color(filename_text_color),
            )
    }

    fn cached_folder_media_preview(
        &self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
    ) -> Option<media_preview::FolderMediaPreview> {
        let cache_key = (worktree_id, entry_id);
        self.folder_media_previews
            .borrow()
            .get(&cache_key)
            .cloned()
            .flatten()
    }

    fn cached_folder_storage_summary(
        &self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
    ) -> Option<storage::FolderStorageSummary> {
        let cache_key = (worktree_id, entry_id);
        self.folder_storage_summaries
            .borrow()
            .get(&cache_key)
            .cloned()
    }

    fn active_media_folder_for_selection(&self, cx: &App) -> Option<ActiveMediaFolder> {
        let selection = self.selection?;
        let resolved_entry_id = self.resolve_entry(selection.entry_id);
        let project = self.project.read(cx);
        let worktree = project.worktree_for_id(selection.worktree_id, cx)?;
        let worktree = worktree.read(cx);
        let mut entry = worktree.entry_for_id(resolved_entry_id)?;
        let selected_media_entry_id = (entry.is_file()
            && media_preview::is_media_path(entry.path.as_std_path()))
        .then_some(entry.id);

        if entry.is_file() {
            let parent_path = entry.path.parent()?;
            entry = worktree.entry_for_path(parent_path)?;
        }

        if !entry.is_dir() {
            return None;
        }

        Some(ActiveMediaFolder {
            worktree_id: selection.worktree_id,
            entry_id: entry.id,
            selected_media_entry_id,
        })
    }

    fn active_folder_media_preview(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<(ActiveMediaFolder, media_preview::FolderMediaPreview)> {
        let active_media_folder = self.active_media_folder_for_selection(cx)?;

        if !self
            .state
            .expanded_dir_ids
            .get(&active_media_folder.worktree_id)
            .is_some_and(|ids| ids.binary_search(&active_media_folder.entry_id).is_ok())
        {
            return None;
        }

        let preview = self.cached_folder_media_preview(
            active_media_folder.worktree_id,
            active_media_folder.entry_id,
        )?;

        self.ensure_generated_media_metadata(
            active_media_folder.worktree_id,
            active_media_folder.entry_id,
            &preview,
            cx,
        );

        Some((active_media_folder, preview))
    }

    fn top_folder_media_preview(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<(ActiveMediaFolder, media_preview::FolderMediaPreview)> {
        if let Some(active_preview) = self.active_folder_media_preview(cx) {
            return Some(active_preview);
        }

        for visible_worktree in &self.state.visible_entries {
            let Some(expanded_dir_ids) = self
                .state
                .expanded_dir_ids
                .get(&visible_worktree.worktree_id)
            else {
                continue;
            };

            for entry in &visible_worktree.entries {
                if !entry.kind.is_dir() || expanded_dir_ids.binary_search(&entry.id).is_err() {
                    continue;
                }

                let Some(preview) =
                    self.cached_folder_media_preview(visible_worktree.worktree_id, entry.id)
                else {
                    continue;
                };

                let media_folder = ActiveMediaFolder {
                    worktree_id: visible_worktree.worktree_id,
                    entry_id: entry.id,
                    selected_media_entry_id: None,
                };
                self.ensure_generated_media_metadata(
                    media_folder.worktree_id,
                    media_folder.entry_id,
                    &preview,
                    cx,
                );
                return Some((media_folder, preview));
            }
        }

        None
    }

    fn ensure_generated_media_metadata(
        &self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
        preview: &media_preview::FolderMediaPreview,
        cx: &mut Context<Self>,
    ) {
        let cache_key = (worktree_id, entry_id);
        if self
            .generated_media_metadata
            .borrow()
            .contains_key(&cache_key)
            || self
                .media_metadata_generation_tasks
                .borrow()
                .contains_key(&cache_key)
        {
            return;
        }

        if self.project.read(cx).is_remote() {
            return;
        }

        let Some(batch) = media_preview::build_generated_media_metadata_job_batch(&preview.items)
        else {
            return;
        };

        let media_preview_cache_generation = self.media_preview_cache_generation.get();
        let task = cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let generated_metadata = cx
                .background_spawn(async move {
                    media_preview::collect_generated_media_metadata(batch, executor).await
                })
                .await;

            this.update_in(cx, |this, window, cx| {
                this.media_metadata_generation_tasks
                    .borrow_mut()
                    .remove(&cache_key);
                if this.media_preview_cache_generation.get() != media_preview_cache_generation {
                    return;
                }
                let generated_metadata_has_records = !generated_metadata.is_empty();
                if !generated_metadata_has_records {
                    return;
                }
                this.generated_media_metadata
                    .borrow_mut()
                    .insert(cache_key, generated_metadata);
                this.folder_media_previews.borrow_mut().remove(&cache_key);
                this.update_visible_entries(None, false, false, window, cx);
                cx.notify();
            })
            .ok();
        });

        self.media_metadata_generation_tasks
            .borrow_mut()
            .insert(cache_key, task);
    }

    fn select_media_shelf_entry(
        &mut self,
        direction: MediaShelfNavigationDirection,
        extend_selection: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(selection) = self.selection else {
            return false;
        };
        let Some((active_media_folder, preview)) = self.active_folder_media_preview(cx) else {
            return false;
        };

        let selected_media_entry_id = active_media_folder.selected_media_entry_id;
        let selected_is_media_folder = selection.worktree_id == active_media_folder.worktree_id
            && selection.entry_id == active_media_folder.entry_id;
        if selected_media_entry_id.is_none() && !selected_is_media_folder {
            return false;
        }

        let target_item_ix = match (direction, selected_media_entry_id) {
            (MediaShelfNavigationDirection::Next, None) => Some(0),
            (MediaShelfNavigationDirection::Previous, None) => return false,
            (MediaShelfNavigationDirection::Next, Some(selected_media_entry_id)) => {
                match preview
                    .items
                    .iter()
                    .position(|item| item.entry_id == selected_media_entry_id)
                {
                    Some(ix) if ix + 1 < preview.items.len() => Some(ix + 1),
                    Some(_) | None => return true,
                }
            }
            (MediaShelfNavigationDirection::Previous, Some(selected_media_entry_id)) => {
                match preview
                    .items
                    .iter()
                    .position(|item| item.entry_id == selected_media_entry_id)
                {
                    Some(0) => {
                        let selection = SelectedEntry {
                            worktree_id: active_media_folder.worktree_id,
                            entry_id: active_media_folder.entry_id,
                        };
                        self.selection = Some(selection);
                        if extend_selection && !self.marked_entries.contains(&selection) {
                            self.marked_entries.push(selection);
                        }
                        cx.notify();
                        return true;
                    }
                    Some(ix) => Some(ix - 1),
                    None => return true,
                }
            }
        };

        let Some(item) = target_item_ix.and_then(|ix| preview.items.get(ix)) else {
            return false;
        };
        let selection = SelectedEntry {
            worktree_id: active_media_folder.worktree_id,
            entry_id: item.entry_id,
        };
        self.selection = Some(selection);
        if extend_selection && !self.marked_entries.contains(&selection) {
            self.marked_entries.push(selection);
        }
        cx.notify();
        true
    }

    /// Upstream's shared icon resolver (#65259/#65266 move the icon lookup out
    /// of `render_entry` so the drop and selection paths can reuse it). Kept as
    /// its own fn because two call sites below now use it.
    fn entry_icons(
        entry: &Entry,
        is_expanded: bool,
        cx: &App,
    ) -> (Option<SharedString>, Option<SharedString>) {
        let settings = ProjectPanelSettings::get_global(cx);
        match entry.kind {
            EntryKind::File => {
                let icon = if settings.file_icons {
                    FileIcons::get_icon(entry.path.as_std_path(), cx)
                } else {
                    None
                };
                (None, icon)
            }
            _ => {
                let indicator = FileIcons::get_folder_indicators(
                    settings.folder_indicator,
                    is_expanded,
                    entry.path.as_std_path(),
                    cx,
                );
                (indicator.chevron, indicator.icon)
            }
        }
    }

    fn details_for_entry(
        &self,
        entry: &Entry,
        worktree_id: WorktreeId,
        root_name: &RelPath,
        entries_paths: &HashSet<Arc<RelPath>>,
        git_status: GitSummary,
        sticky: Option<StickyDetails>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EntryDetails {
        let folder_indicator = ProjectPanelSettings::get_global(cx).folder_indicator;

        let expanded_entry_ids = self
            .state
            .expanded_dir_ids
            .get(&worktree_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let is_expanded = expanded_entry_ids.binary_search(&entry.id).is_ok();

        let (chevron, icon) = Self::entry_icons(entry, is_expanded, cx);
        // Without a folder icon, the chevron is all that tells a folder from a file.
        let hide_chevron =
            folder_indicator.shows_icon() && self.state.empty_dir_ids.contains(&entry.id);
        let chevron = if hide_chevron { None } else { chevron };

        let path_style = self.project.read(cx).path_style(cx);
        let (depth, difference) =
            ProjectPanel::calculate_depth_and_difference(entry, entries_paths);

        let filename = if difference > 1 {
            entry
                .path
                .last_n_components(difference)
                .map_or(String::new(), |suffix| {
                    suffix.display(path_style).to_string()
                })
        } else {
            entry_file_name(entry, root_name).to_string()
        };
        let filename = utils::bounded_project_panel_label(filename);

        let selection = SelectedEntry {
            worktree_id,
            entry_id: entry.id,
        };
        let is_marked = self.marked_entries.contains(&selection);
        let is_selected = self.selection == Some(selection);

        let diagnostic_severity = self
            .diagnostics
            .get(&(worktree_id, entry.path.clone()))
            .cloned();

        let diagnostic_count = self
            .diagnostic_counts
            .get(&(worktree_id, entry.path.clone()))
            .copied();

        let diagnostic_mark = if icon.is_some() || chevron.is_some() {
            entry_diagnostic_aware_icon_decoration_and_color(diagnostic_severity).map(
                |(kind, _)| {
                    let kind = if entry.kind.is_file() {
                        kind
                    } else {
                        IconDecorationKind::Dot
                    };
                    if icon.is_some() {
                        DiagnosticMark::OnIcon(kind)
                    } else {
                        DiagnosticMark::OnChevron(kind)
                    }
                },
            )
        } else {
            entry_diagnostic_aware_icon_name_and_color(diagnostic_severity)
                .map(|(name, _)| DiagnosticMark::Standalone(name))
        };

        // Only `both` makes a directory two glyphs wide, leaving file icons under the
        // folder chevrons unless files hold that width open too.
        let reserves_chevron_slot =
            chevron.is_none() && folder_indicator.shows_chevron() && folder_indicator.shows_icon();

        let filename_text_color =
            entry_git_aware_label_color(git_status, entry.is_ignored, is_marked);

        let is_cut = self
            .clipboard
            .as_ref()
            .is_some_and(|e| e.is_cut() && e.items().contains(&selection));
        let absolute_path = entry
            .canonical_path
            .as_ref()
            .map(|path| path.to_path_buf())
            .unwrap_or_else(|| {
                self.project
                    .read(cx)
                    .worktree_for_id(worktree_id, cx)
                    .map(|worktree| worktree.read(cx).absolutize(&entry.path))
                    .unwrap_or_default()
            });
        let folder_storage_summary = if self.storage_details_visible && entry.kind.is_dir() {
            self.cached_folder_storage_summary(worktree_id, entry.id)
        } else {
            None
        };
        let media_preview = if entry.kind.is_dir() && is_expanded {
            self.cached_folder_media_preview(worktree_id, entry.id)
        } else {
            None
        };

        EntryDetails {
            filename,
            size: entry.size,
            folder_storage_summary,
            media_preview,
            chevron,
            icon,
            path: entry.path.clone(),
            absolute_path,
            depth,
            kind: entry.kind,
            is_ignored: entry.is_ignored,
            is_expanded,
            is_selected,
            is_marked,
            is_editing: false,
            is_processing: false,
            is_cut,
            sticky,
            filename_text_color,
            diagnostic_severity,
            diagnostic_mark,
            reserves_chevron_slot,
            diagnostic_count,
            git_status,
            is_private: entry.is_private,
            worktree_id,
            canonical_path: entry.canonical_path.clone(),
        }
    }

    fn dispatch_context(&self, window: &Window, cx: &Context<Self>) -> KeyContext {
        let mut dispatch_context = KeyContext::new_with_defaults(cx.platform_info().os);
        dispatch_context.add("ProjectPanel");
        dispatch_context.add("menu");

        let identifier = if self.filename_editor.focus_handle(cx).is_focused(window) {
            "editing"
        } else {
            "not_editing"
        };

        dispatch_context.add(identifier);
        dispatch_context
    }

    fn reveal_entry(
        &mut self,
        project: Entity<Project>,
        entry_id: ProjectEntryId,
        skip_ignored: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let worktree = project
            .read(cx)
            .worktree_for_entry(entry_id, cx)
            .context("can't reveal a non-existent entry in the project panel")?;
        let worktree = worktree.read(cx);
        let worktree_id = worktree.id();
        let is_ignored = worktree
            .entry_for_id(entry_id)
            .is_none_or(|entry| entry.is_ignored && !entry.is_always_included);
        if skip_ignored && is_ignored {
            if self.index_for_entry(entry_id, worktree_id).is_none() {
                anyhow::bail!("can't reveal an ignored entry in the project panel");
            }

            self.selection = Some(SelectedEntry {
                worktree_id,
                entry_id,
            });
            self.marked_entries.clear();
            self.marked_entries.push(SelectedEntry {
                worktree_id,
                entry_id,
            });
            self.autoscroll(cx);
            cx.notify();
            return Ok(());
        }
        let is_active_item_file_diff_view = self
            .workspace
            .upgrade()
            .and_then(|ws| ws.read(cx).active_item(cx))
            .map(|item| item.act_as_type(TypeId::of::<FileDiffView>(), cx).is_some())
            .unwrap_or(false);
        if is_active_item_file_diff_view {
            return Ok(());
        }

        self.expand_entry(worktree_id, entry_id, cx);
        self.update_visible_entries(Some((worktree_id, entry_id)), false, true, window, cx);
        self.marked_entries.clear();
        self.marked_entries.push(SelectedEntry {
            worktree_id,
            entry_id,
        });
        cx.notify();
        Ok(())
    }

    fn find_active_indent_guide(
        &self,
        indent_guides: &[IndentGuideLayout],
        cx: &App,
    ) -> Option<usize> {
        let (worktree, entry) = self.selected_entry(cx)?;

        // Find the parent entry of the indent guide, this will either be the
        // expanded folder we have selected, or the parent of the currently
        // selected file/collapsed directory
        let mut entry = entry;
        loop {
            let is_expanded_dir = entry.is_dir()
                && self
                    .state
                    .expanded_dir_ids
                    .get(&worktree.id())
                    .map(|ids| ids.binary_search(&entry.id).is_ok())
                    .unwrap_or(false);
            if is_expanded_dir {
                break;
            }
            entry = worktree.entry_for_path(&entry.path.parent()?)?;
        }

        let (active_indent_range, depth) = {
            let (worktree_ix, child_offset, ix) = self.index_for_entry(entry.id, worktree.id())?;
            let visible_worktree = self.state.visible_entries.get(worktree_ix)?;
            let child_paths = &visible_worktree.entries;
            let mut child_count = 0;
            let depth = entry.path.ancestors().count();
            while let Some(entry) = child_paths.get(child_offset + child_count + 1) {
                if entry.path.ancestors().count() <= depth {
                    break;
                }
                child_count += 1;
            }

            let start = ix + 1;
            let end = start + child_count;

            let visible_worktree_entries = visible_worktree.index.get_or_init(|| {
                visible_worktree
                    .entries
                    .iter()
                    .map(|e| e.path.clone())
                    .collect()
            });

            // Calculate the actual depth of the entry, taking into account that directories can be auto-folded.
            let (depth, _) = Self::calculate_depth_and_difference(entry, visible_worktree_entries);
            (start..end, depth)
        };

        let candidates = indent_guides
            .iter()
            .enumerate()
            .filter(|(_, indent_guide)| indent_guide.offset.x == depth);

        for (i, indent) in candidates {
            // Find matches that are either an exact match, partially on screen, or inside the enclosing indent
            if active_indent_range.start <= indent.offset.y + indent.length
                && indent.offset.y <= active_indent_range.end
            {
                return Some(i);
            }
        }
        None
    }

    fn render_sticky_entries(
        &self,
        child: StickyProjectPanelCandidate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SmallVec<[AnyElement; 8]> {
        let project = self.project.read(cx);

        let Some((worktree_id, entry_ref)) = self.entry_at_index(child.index) else {
            return SmallVec::new();
        };

        let Some(visible) = self
            .state
            .visible_entries
            .iter()
            .find(|worktree| worktree.worktree_id == worktree_id)
        else {
            return SmallVec::new();
        };

        let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
            return SmallVec::new();
        };
        let worktree = worktree.read(cx).snapshot();

        let paths = visible
            .index
            .get_or_init(|| visible.entries.iter().map(|e| e.path.clone()).collect());

        let mut sticky_parents = Vec::new();
        let mut current_path = entry_ref.path.clone();

        'outer: loop {
            if let Some(parent_path) = current_path.parent() {
                for ancestor_path in parent_path.ancestors() {
                    if paths.contains(ancestor_path)
                        && let Some(parent_entry) = worktree.entry_for_path(ancestor_path)
                    {
                        if sticky_parents.len() >= MAX_PROJECT_PANEL_STICKY_PARENTS {
                            project_panel_cap_hit(
                                "sticky-parent-rows",
                                MAX_PROJECT_PANEL_STICKY_PARENTS,
                            );
                            break 'outer;
                        }
                        sticky_parents.push(parent_entry.clone());
                        current_path = parent_entry.path.clone();
                        continue 'outer;
                    }
                }
            }
            break 'outer;
        }

        if sticky_parents.is_empty() {
            return SmallVec::new();
        }

        sticky_parents.reverse();

        let panel_settings = ProjectPanelSettings::get_global(cx);
        let git_status_enabled = panel_settings.git_status;
        let root_name = worktree.root_name();

        let git_summaries_by_id = if git_status_enabled {
            visible
                .entries
                .iter()
                .map(|e| (e.id, e.git_summary))
                .collect::<HashMap<_, _>>()
        } else {
            Default::default()
        };

        // already checked if non empty above
        let last_item_index = sticky_parents.len() - 1;
        sticky_parents
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let git_status = git_summaries_by_id
                    .get(&entry.id)
                    .copied()
                    .unwrap_or_default();
                let sticky_details = Some(StickyDetails {
                    sticky_index: index,
                });
                let details = self.details_for_entry(
                    entry,
                    worktree_id,
                    root_name,
                    paths,
                    git_status,
                    sticky_details,
                    window,
                    cx,
                );
                self.render_entry(entry.id, details, window, cx)
                    .when(index == last_item_index, |this| {
                        let shadow_color_top = hsla(0.0, 0.0, 0.0, 0.1);
                        let shadow_color_bottom = hsla(0.0, 0.0, 0.0, 0.);
                        let sticky_shadow = div()
                            .absolute()
                            .left_0()
                            .bottom_neg_1p5()
                            .h_1p5()
                            .w_full()
                            .bg(linear_gradient(
                                0.,
                                linear_color_stop(shadow_color_top, 1.),
                                linear_color_stop(shadow_color_bottom, 0.),
                            ));
                        this.child(sticky_shadow)
                    })
                    .into_any()
            })
            .collect()
    }
}

#[derive(Clone)]
struct StickyProjectPanelCandidate {
    index: usize,
    depth: usize,
}

impl StickyCandidate for StickyProjectPanelCandidate {
    fn depth(&self) -> usize {
        self.depth
    }
}

/// A single-file worktree's root entry has an empty path, so its name is the worktree's root name.
fn entry_file_name<'a>(entry: &'a Entry, root_name: &'a RelPath) -> &'a str {
    entry
        .path
        .file_name()
        .unwrap_or_else(|| root_name.as_unix_str())
}

fn is_entry_shown(entry: &Entry, hide_gitignore: bool, hide_hidden: bool) -> bool {
    (!hide_gitignore || !entry.is_ignored) && (!hide_hidden || !entry.is_hidden)
}

fn item_width_estimate(depth: usize, item_text_chars: usize, is_symlink: bool) -> usize {
    const ICON_SIZE_FACTOR: usize = 2;
    let mut item_width = depth * ICON_SIZE_FACTOR + item_text_chars;
    if is_symlink {
        item_width += ICON_SIZE_FACTOR;
    }
    item_width
}

fn render_file_label(file_name: String, color: Color) -> AnyElement {
    Label::new(file_name)
        .single_line()
        .truncate()
        .color(color)
        .into_any_element()
}

fn render_dx_explorer_storage_heat_indicator(heat_level: u8) -> AnyElement {
    div()
        .w(dx_explorer_storage_heat_indicator_width(heat_level))
        .flex_none()
        .child(Indicator::bar().color(dx_explorer_storage_heat_color(heat_level)))
        .into_any_element()
}

fn dx_explorer_storage_heat_indicator_width(heat_level: u8) -> Pixels {
    px(12. + f32::from(heat_level.max(1)) * 8.)
}

fn dx_explorer_storage_heat_color(heat_level: u8) -> Color {
    match heat_level {
        4 => Color::Warning,
        3 => Color::Accent,
        2 => Color::Info,
        _ => Color::Muted,
    }
}

fn project_panel_marquee_bounds(selection: &ProjectPanelMarqueeSelection) -> Bounds<Pixels> {
    let upper_left = selection.anchor.min(&selection.current);
    let bottom_right = selection.anchor.max(&selection.current);
    Bounds::from_corners(upper_left, bottom_right)
}

fn project_panel_marquee_entry_range(
    selection: &ProjectPanelMarqueeSelection,
    layout: &ProjectPanelMarqueeLayout,
) -> Option<Range<usize>> {
    if layout.item_height <= px(0.) || layout.item_count == 0 {
        return None;
    }

    debug_assert!(layout.visible_range.end <= layout.item_count);

    let marquee_bounds = project_panel_marquee_bounds(selection);
    let clipped_bounds = marquee_bounds.intersect(&layout.bounds);
    if clipped_bounds.size.width <= px(0.) || marquee_bounds.size.height <= px(0.) {
        return None;
    }

    let content_top = layout.bounds.origin.y;
    let first = ((marquee_bounds.top() - content_top) / layout.item_height)
        .floor()
        .max(0.) as usize;
    let last = ((marquee_bounds.bottom() - content_top) / layout.item_height)
        .ceil()
        .max(0.) as usize;
    let start = first.min(layout.item_count);
    let end = last.min(layout.item_count);

    (start < end).then_some(start..end)
}

fn project_panel_marquee_autoscroll_adjustment(
    position: Point<Pixels>,
    layout: &ProjectPanelMarqueeLayout,
) -> Option<Point<Pixels>> {
    if layout.bounds.size.height <= px(0.) {
        return None;
    }

    let event_offset = position.y - layout.bounds.origin.y;
    let hovered_region_offset = (event_offset / layout.bounds.size.height).clamp(0., 1.);
    let vertical_scroll_offset =
        if hovered_region_offset <= PROJECT_PANEL_MARQUEE_AUTOSCROLL_FAST_EDGE {
            8.
        } else if hovered_region_offset <= PROJECT_PANEL_MARQUEE_AUTOSCROLL_SLOW_EDGE {
            5.
        } else if hovered_region_offset >= 1. - PROJECT_PANEL_MARQUEE_AUTOSCROLL_FAST_EDGE {
            -8.
        } else if hovered_region_offset >= 1. - PROJECT_PANEL_MARQUEE_AUTOSCROLL_SLOW_EDGE {
            -5.
        } else {
            return None;
        };

    Some(point(px(0.), px(vertical_scroll_offset)))
}

impl UniformListDecoration for ProjectPanelMarqueeDecoration {
    fn compute(
        &self,
        visible_range: Range<usize>,
        bounds: Bounds<Pixels>,
        _scroll_offset: Point<Pixels>,
        item_height: Pixels,
        item_count: usize,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.layout.replace(Some(ProjectPanelMarqueeLayout {
            visible_range,
            bounds,
            item_height,
            item_count,
        }));

        let Some(selection) = self.selection.as_ref().filter(|selection| selection.active) else {
            return div().into_any_element();
        };

        let marquee_bounds = project_panel_marquee_bounds(selection).intersect(&bounds);
        if marquee_bounds.size.width <= px(0.) || marquee_bounds.size.height <= px(0.) {
            return div().into_any_element();
        }

        let colors = cx.theme().colors();
        div()
            .size_full()
            .relative()
            .child(
                div()
                    .id("project-panel-marquee-selection")
                    .absolute()
                    .left(marquee_bounds.left() - bounds.left())
                    .top(marquee_bounds.top() - bounds.top())
                    .w(marquee_bounds.size.width)
                    .h(marquee_bounds.size.height)
                    .rounded_sm()
                    .border_1()
                    .border_color(colors.border_focused.opacity(0.72))
                    .bg(colors.element_selected.opacity(0.18)),
            )
            .into_any_element()
    }
}

impl Render for ProjectPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.clear_drag_state(cx);
        }

        let has_worktree = !self.state.visible_entries.is_empty();
        let selected_entry_count = self.selected_entries_count(cx);
        let (
            is_read_only,
            is_remote,
            is_local_or_wsl,
            is_via_remote_server,
            dx_explorer_source_kind,
        ) = {
            let project = self.project.read(cx);
            let dx_explorer_source_kind = DxExplorerSourceKind::from_project(&project, cx);
            (
                project.is_read_only(cx),
                project.is_remote(),
                project.is_local() || project.is_via_wsl_with_host_interop(cx),
                project.is_via_remote_server(),
                dx_explorer_source_kind,
            )
        };
        let dx_explorer_summary = self.dx_explorer_summary(dx_explorer_source_kind);
        let selected_entries_toolbar = (selected_entry_count > 0
            && self.state.edit_state.is_none())
        .then(|| self.render_selected_entries_toolbar(is_read_only, is_remote, cx));
        let _active_media_preview = (has_worktree && is_local_or_wsl)
            .then(|| self.top_folder_media_preview(cx))
            .flatten();
        let (indent_size, show_indent_guides, sticky_scroll, drag_and_drop) = {
            let panel_settings = ProjectPanelSettings::get_global(cx);
            let _horizontal_scroll_setting = panel_settings.scrollbar.horizontal_scroll;
            (
                panel_settings.indent_size,
                panel_settings.indent_guides.show == ShowIndentGuides::Always,
                panel_settings.sticky_scroll,
                panel_settings.drag_and_drop,
            )
        };
        let horizontal_scroll = false;
        let show_sticky_entries = {
            if sticky_scroll {
                let is_scrollable = self.scroll_handle.is_scrollable();
                let is_scrolled = self.scroll_handle.offset().y < px(0.);
                is_scrollable && is_scrolled
            } else {
                false
            }
        };
        let _show_active_media_preview = self.scroll_handle.offset().y >= px(0.);

        // Trashing, undo, and redo rely on the `TrashProjectEntry` and
        // `RestoreProjectEntry` messages, which older collab hosts can't
        // decode, with the operation silently never completing. As such, we
        // keep all three disabled for collab guests. Trashing is already
        // disabled in collab today, so existing users will not lose any
        // functionality and the plan is to eventually remove this check, once a
        // considerable portion of collab hosts had the chance to upgrade to a
        // version that understands these messages.
        let is_collab = self.project.read(cx).is_via_collab();
        let is_local = self.project.read(cx).is_local();

        if has_worktree {
            let item_count = self
                .state
                .visible_entries
                .iter()
                .map(|worktree| worktree.entries.len())
                .sum();

            fn handle_drag_move<T: 'static>(
                this: &mut ProjectPanel,
                e: &DragMoveEvent<T>,
                window: &mut Window,
                cx: &mut Context<ProjectPanel>,
            ) {
                if let Some(previous_position) = this.previous_drag_position {
                    // Refresh cursor only when an actual drag happens,
                    // because modifiers are not updated when the cursor is not moved.
                    if e.event.position != previous_position {
                        this.refresh_drag_cursor_style(&e.event.modifiers, window, cx);
                    }
                }
                this.previous_drag_position = Some(e.event.position);

                if !e.bounds.contains(&e.event.position) {
                    this.clear_drag_state(cx);
                    return;
                }
                this.hover_scroll_task.take();
                let panel_height = e.bounds.size.height;
                if panel_height <= px(0.) {
                    return;
                }

                let event_offset = e.event.position.y - e.bounds.origin.y;
                // How far along in the project panel is our cursor? (0. is the top of a list, 1. is the bottom)
                let hovered_region_offset = event_offset / panel_height;

                // We want the scrolling to be a bit faster when the cursor is closer to the edge of a list.
                // These pixels offsets were picked arbitrarily.
                let vertical_scroll_offset = if hovered_region_offset <= 0.05 {
                    8.
                } else if hovered_region_offset <= 0.15 {
                    5.
                } else if hovered_region_offset >= 0.95 {
                    -8.
                } else if hovered_region_offset >= 0.85 {
                    -5.
                } else {
                    return;
                };
                let adjustment = point(px(0.), px(vertical_scroll_offset));
                this.hover_scroll_task = Some(cx.spawn_in(window, async move |this, cx| {
                    loop {
                        let should_stop_scrolling = this
                            .update(cx, |this, cx| {
                                this.hover_scroll_task.as_ref()?;
                                let handle = this.scroll_handle.0.borrow_mut();
                                let offset = handle.base_handle.offset();

                                handle.base_handle.set_offset(offset + adjustment);
                                cx.notify();
                                Some(())
                            })
                            .ok()
                            .flatten()
                            .is_some();
                        if should_stop_scrolling {
                            return;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(16))
                            .await;
                    }
                }));
            }
            h_flex()
                .id("project-panel")
                .group("project-panel")
                .when(drag_and_drop, |this| {
                    this.on_drag_move(cx.listener(handle_drag_move::<ExternalPaths>))
                        .on_drag_move(cx.listener(handle_drag_move::<DraggedSelection>))
                        .on_mouse_exit(cx.listener(|this, _: &MouseExitEvent, window, cx| {
                            cx.stop_active_drag(window);
                            this.clear_drag_state(cx);
                        }))
                        .on_file_drop_exit(cx.listener(|this, _: &FileDropEvent, _window, cx| {
                            this.clear_drag_state(cx);
                        }))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(Self::start_marquee_selection),
                )
                .on_mouse_move(cx.listener(Self::update_marquee_selection))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(Self::finish_marquee_selection),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(Self::finish_marquee_selection),
                )
                .size_full()
                .relative()
                .on_modifiers_changed(cx.listener(
                    |this, event: &ModifiersChangedEvent, window, cx| {
                        this.refresh_drag_cursor_style(&event.modifiers, window, cx);
                    },
                ))
                .key_context(self.dispatch_context(window, cx))
                .on_action(cx.listener(Self::scroll_up))
                .on_action(cx.listener(Self::scroll_down))
                .on_action(cx.listener(Self::scroll_cursor_center))
                .on_action(cx.listener(Self::scroll_cursor_top))
                .on_action(cx.listener(Self::scroll_cursor_bottom))
                .on_action(cx.listener(Self::select_next))
                .on_action(cx.listener(Self::select_previous))
                .on_action(cx.listener(Self::select_first))
                .on_action(cx.listener(Self::select_last))
                .on_action(cx.listener(Self::select_parent))
                .on_action(cx.listener(Self::select_next_git_entry))
                .on_action(cx.listener(Self::select_prev_git_entry))
                .on_action(cx.listener(Self::select_next_diagnostic))
                .on_action(cx.listener(Self::select_prev_diagnostic))
                .on_action(cx.listener(Self::select_next_directory))
                .on_action(cx.listener(Self::select_prev_directory))
                .on_action(cx.listener(Self::expand_selected_entry))
                .on_action(cx.listener(Self::collapse_selected_entry))
                .on_action(cx.listener(Self::collapse_all_entries))
                .on_action(cx.listener(Self::expand_all_entries))
                .on_action(cx.listener(Self::collapse_selected_entry_and_children))
                .on_action(cx.listener(Self::expand_selected_entry_and_children))
                .on_action(cx.listener(Self::open))
                .on_action(cx.listener(Self::open_permanent))
                .on_action(cx.listener(Self::open_split_vertical))
                .on_action(cx.listener(Self::open_split_horizontal))
                .on_action(cx.listener(Self::open_markdown_preview))
                .on_action(cx.listener(Self::open_svg_preview))
                .on_action(cx.listener(Self::confirm))
                .on_action(cx.listener(Self::cancel))
                .on_action(cx.listener(Self::copy_path))
                .on_action(cx.listener(Self::copy_relative_path))
                .on_action(cx.listener(Self::open_file_permalink))
                .on_action(cx.listener(Self::copy_file_permalink))
                .on_action(cx.listener(Self::new_search_in_directory))
                .on_action(cx.listener(Self::unfold_directory))
                .on_action(cx.listener(Self::fold_directory))
                .on_action(cx.listener(Self::remove_from_project))
                .on_action(cx.listener(Self::compare_marked_files))
                .on_action(cx.listener(Self::open_context_menu))
                .when(!is_read_only, |el| {
                    el.on_action(cx.listener(Self::new_file))
                        .on_action(cx.listener(Self::new_directory))
                        .on_action(cx.listener(Self::rename))
                        .on_action(cx.listener(Self::delete))
                        .on_action(cx.listener(Self::cut))
                        .on_action(cx.listener(Self::copy))
                        .on_action(cx.listener(Self::paste))
                        .on_action(cx.listener(Self::duplicate))
                        .on_action(cx.listener(Self::restore_file))
                        .on_action(cx.listener(Self::add_to_gitignore))
                        .on_action(cx.listener(Self::add_to_git_info_exclude))
                        .when(!is_collab, |el| el.on_action(cx.listener(Self::trash)))
                        .when(!is_collab, |el| {
                            el.on_action(cx.listener(Self::undo))
                                .on_action(cx.listener(Self::redo))
                        })
                })
                .when(is_local_or_wsl, |el| {
                    el.on_action(cx.listener(Self::reveal_in_finder))
                        .on_action(cx.listener(Self::open_system))
                        .on_action(cx.listener(Self::open_in_terminal))
                })
                .when(is_via_remote_server, |el| {
                    el.on_action(cx.listener(Self::open_in_terminal))
                        .on_action(cx.listener(Self::download_from_remote))
                })
                .track_focus(&self.focus_handle(cx))
                // The treemap's keys, only while it is the visible surface, so the
                // Project Panel's own bindings are untouched otherwise.
                .on_key_down(cx.listener(
                    |this, event: &gpui::KeyDownEvent, window, cx| {
                        this.disk_tree_key(&event.keystroke, window, cx);
                    },
                ))
                .on_action(cx.listener(Self::toggle_disk_tree))
                .on_action(cx.listener(Self::toggle_storage_details))
                .child(
                    v_flex()
                        .child(self.render_dx_explorer_header(
                            dx_explorer_summary,
                            has_worktree,
                            is_read_only,
                            selected_entry_count,
                            selected_entries_toolbar,
                            cx,
                        ))
                        .when_some(
                            self.render_dx_explorer_storage_root_strip(cx),
                            |this, root_strip| this.child(root_strip),
                        )
                        .when_some(
                            self.render_disk_tree(window, cx),
                            |this, treemap| this.child(treemap),
                        )
                        .when_some(
                            self.render_dx_explorer_storage_drilldown(cx),
                            |this, drilldown| this.child(drilldown),
                        )
                        // The treemap replaces the entry list entirely rather than
                        // sitting above it: the two answer the same question, and
                        // a mosaic above a file tree in a 300 px panel leaves the
                        // tree too short to be useful.
                        .when(
                            !self.storage_surface().is_some_and(|s| {
                                s == StorageSurface::Treemap
                            }),
                            |this| {
                                this.child(uniform_list("entries", item_count, {
                                    cx.processor(|this, range: Range<usize>, window, cx| {
                                        this.rendered_entries_len = range.end - range.start;
                                        let mut items = Vec::with_capacity(this.rendered_entries_len);
                                        this.for_each_visible_entry(
                                            range,
                                            window,
                                            cx,
                                            &mut |id, details, window, cx| {
                                                items.push(this.render_entry(id, details, window, cx));
                                            },
                                        );
                                        items
                                    })
                                })
                                .when(show_indent_guides, |list| {
                                    list.with_decoration(
                                        ui::indent_guides(
                                            px(indent_size),
                                            IndentGuideColors::panel(cx),
                                        )
                                        .with_compute_indents_fn(
                                            cx.entity(),
                                            |this, range, window, cx| {
                                                let mut items =
                                                    SmallVec::with_capacity(range.end - range.start);
                                                this.iter_visible_entries(
                                                    range,
                                                    window,
                                                    cx,
                                                    &mut |entry, _, entries, _, _| {
                                                        let (depth, _) =
                                                            Self::calculate_depth_and_difference(
                                                                entry, entries,
                                                            );
                                                        items.push(depth);
                                                    },
                                                );
                                                items
                                            },
                                        )
                                        .on_click(cx.listener(
                                            |this,
                                             active_indent_guide: &IndentGuideLayout,
                                             window,
                                             cx| {
                                                if window.modifiers().secondary(cx) {
                                                    let ix = active_indent_guide.offset.y;
                                                    let Some((target_entry, worktree)) = maybe!({
                                                        let (worktree_id, entry) =
                                                            this.entry_at_index(ix)?;
                                                        let worktree = this
                                                            .project
                                                            .read(cx)
                                                            .worktree_for_id(worktree_id, cx)?;
                                                        let target_entry = worktree
                                                            .read(cx)
                                                            .entry_for_path(&entry.path.parent()?)?;
                                                        Some((target_entry, worktree))
                                                    }) else {
                                                        return;
                                                    };

                                                    this.collapse_entry(
                                                        target_entry.clone(),
                                                        worktree,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            },
                                        ))
                                        .with_render_fn(
                                            cx.entity(),
                                            move |this, params, _, cx| {
                                                const LEFT_OFFSET: Pixels =
                                                    ui::LIST_ITEM_INDENT_GUIDE_LEFT_OFFSET;
                                                const PADDING_Y: Pixels = px(4.);
                                                const HITBOX_OVERDRAW: Pixels = px(3.);

                                                let active_indent_guide_index = this
                                                    .find_active_indent_guide(
                                                        &params.indent_guides,
                                                        cx,
                                                    );

                                                let indent_size = params.indent_size;
                                                let item_height = params.item_height;

                                                params
                                                    .indent_guides
                                                    .into_iter()
                                                    .enumerate()
                                                    .map(|(idx, layout)| {
                                                        let offset = if layout.continues_offscreen {
                                                            px(0.)
                                                        } else {
                                                            PADDING_Y
                                                        };
                                                        let bounds = Bounds::new(
                                                            point(
                                                                layout.offset.x * indent_size
                                                                    + LEFT_OFFSET,
                                                                layout.offset.y * item_height + offset,
                                                            ),
                                                            size(
                                                                px(1.),
                                                                layout.length * item_height
                                                                    - offset * 2.,
                                                            ),
                                                        );
                                                        ui::RenderedIndentGuide {
                                                            bounds,
                                                            layout,
                                                            is_active: Some(idx)
                                                                == active_indent_guide_index,
                                                            hitbox: Some(Bounds::new(
                                                                point(
                                                                    bounds.origin.x - HITBOX_OVERDRAW,
                                                                    bounds.origin.y,
                                                                ),
                                                                size(
                                                                    bounds.size.width
                                                                        + HITBOX_OVERDRAW * 2.,
                                                                    bounds.size.height,
                                                                ),
                                                            )),
                                                        }
                                                    })
                                                    .collect()
                                            },
                                        ),
                                    )
                                })
                                .when(show_sticky_entries, |list| {
                                    let sticky_items = ui::sticky_items(
                                        cx.entity(),
                                        |this, range, window, cx| {
                                            let mut items =
                                                SmallVec::with_capacity(range.end - range.start);
                                            this.iter_visible_entries(
                                                range,
                                                window,
                                                cx,
                                                &mut |entry, index, entries, _, _| {
                                                    let (depth, _) =
                                                        Self::calculate_depth_and_difference(
                                                            entry, entries,
                                                        );
                                                    let candidate =
                                                        StickyProjectPanelCandidate { index, depth };
                                                    items.push(candidate);
                                                },
                                            );
                                            items
                                        },
                                        |this, marker_entry, window, cx| {
                                            let sticky_entries =
                                                this.render_sticky_entries(marker_entry, window, cx);
                                            this.sticky_items_count = sticky_entries.len();
                                            sticky_entries
                                        },
                                    );
                                    list.with_decoration(if show_indent_guides {
                                        sticky_items.with_decoration(
                                            ui::indent_guides(
                                                px(indent_size),
                                                IndentGuideColors::panel(cx),
                                            )
                                            .with_render_fn(
                                                cx.entity(),
                                                move |_, params, _, _| {
                                                    const LEFT_OFFSET: Pixels =
                                                        ui::LIST_ITEM_INDENT_GUIDE_LEFT_OFFSET;

                                                    let indent_size = params.indent_size;
                                                    let item_height = params.item_height;

                                                    params
                                                        .indent_guides
                                                        .into_iter()
                                                        .map(|layout| {
                                                            let bounds = Bounds::new(
                                                                point(
                                                                    layout.offset.x * indent_size
                                                                        + LEFT_OFFSET,
                                                                    layout.offset.y * item_height,
                                                                ),
                                                                size(
                                                                    px(1.),
                                                                    layout.length * item_height,
                                                                ),
                                                            );
                                                            ui::RenderedIndentGuide {
                                                                bounds,
                                                                layout,
                                                                is_active: false,
                                                                hitbox: None,
                                                            }
                                                        })
                                                        .collect()
                                                },
                                            ),
                                        )
                                    } else {
                                        sticky_items
                                    })
                                })
                                .with_decoration(ProjectPanelMarqueeDecoration {
                                    layout: self.marquee_layout.clone(),
                                    selection: self.marquee_selection.clone(),
                                })
                                .with_sizing_behavior(ListSizingBehavior::Infer)
                                .with_horizontal_sizing_behavior(if horizontal_scroll {
                                    ListHorizontalSizingBehavior::Unconstrained
                                } else {
                                    ListHorizontalSizingBehavior::FitList
                                })
    .when(horizontal_scroll, |list| {
                                            list.with_width_from_item(self.state.max_width_item_index)
                                        })
                                        .track_scroll(&self.scroll_handle),
                                )
                            },
                        )
                        // Media accordion at the most bottom (after file tree list)
                        .when_some(
                            (has_worktree && is_local_or_wsl)
                                .then(|| self.top_folder_media_preview(cx))
                                .flatten(),
                            |this, mp| {
                                let (active_media_folder, media_preview) = mp;
                                // No header of our own: render_folder_media_shelf
                                // already renders the shared ListHeader ("Media"
                                // + count). A second header here doubled the
                                // chrome and nested the shelf in a lookalike
                                // container.
                                //
                                // The accordion's expanded state and its toggle
                                // live on the panel; the shelf is a pure function
                                // of them. This is a workspace panel, not a dock
                                // panel, so it has no serialized open state to
                                // persist - the flag lives for the session.
                                let media_expanded = self.media_expanded;
                                let media_scroll_handle = self.media_scroll_handle.clone();
                                let panel_entity = cx.entity();
                                this.child(
                                    v_flex()
                                        .w_full()
                                        .border_t_1()
                                        .border_color(cx.theme().colors().border.opacity(0.5))
                                        .child(media_preview::render_folder_media_shelf(
                                            &media_preview,
                                            media_expanded,
                                            Some(std::sync::Arc::new(
                                                move |_, _, cx: &mut App| {
                                                    panel_entity.update(cx, |panel, cx| {
                                                        panel.toggle_media_expanded(cx);
                                                    });
                                                },
                                            )),
                                            active_media_folder.worktree_id,
                                            active_media_folder.selected_media_entry_id,
                                            self.focus_handle(cx),
                                            media_scroll_handle,
                                            None,
                                            window,
                                            cx,
                                        )),
                                )
                            },
                        )
                        .child(
                            div()
                                .id("project-panel-blank-area")
                                .block_mouse_except_scroll()
                                // `block_mouse_except_scroll` prevents the dock's own
                                // focus-follows-mouse hover handler from seeing this area,
                                // so handle it here directly.
                                .focus_follows_mouse(
                                    WorkspaceSettings::get_global(cx).focus_follows_mouse,
                                    cx,
                                )
                                .flex_grow_1()
                                // Clicking empty space clears the selection: nothing is
                                // under the cursor, so keeping a stale highlight
                                // is the "hard to unselect" complaint.
                                .on_click(cx.listener(
                                    move |panel, event: &gpui::ClickEvent, _, cx| {
                                        if event.is_right_click() {
                                            return;
                                        }
                                        if panel.selection.is_some()
                                            || !panel.marked_entries.is_empty()
                                        {
                                            panel.selection = None;
                                            panel.marked_entries.clear();
                                            cx.notify();
                                        }
                                    },
                                ))
                                .on_scroll({
                                    let scroll_handle = self.scroll_handle.clone();
                                    let entity_id = cx.entity().entity_id();
                                    move |event, window, cx| {
                                        let state = scroll_handle.0.borrow();
                                        let base_handle = &state.base_handle;
                                        let current_offset = base_handle.offset();
                                        let max_offset = base_handle.max_offset();
                                        let delta = event.delta.pixel_delta(window.line_height());
                                        let new_offset = (current_offset + delta)
                                            .clamp(&max_offset.neg(), &Point::default());

                                        if new_offset != current_offset {
                                            base_handle.set_offset(new_offset);
                                            cx.notify(entity_id);
                                        }
                                    }
                                })
                                .when(
                                    self.drag_target_entry.as_ref().is_some_and(
                                        |entry| match entry {
                                            DragTarget::Background => true,
                                            DragTarget::Entry {
                                                highlight_entry_id, ..
                                            } => self.state.last_worktree_root_id.is_some_and(
                                                |root_id| *highlight_entry_id == root_id,
                                            ),
                                        },
                                    ),
                                    |div| div.bg(cx.theme().colors().drop_target_background),
                                )
                                .on_drag_move::<ExternalPaths>(cx.listener(
                                    move |this, event: &DragMoveEvent<ExternalPaths>, _, _| {
                                        let Some(_last_root_id) = this.state.last_worktree_root_id
                                        else {
                                            return;
                                        };
                                        if event.bounds.contains(&event.event.position) {
                                            this.drag_target_entry = Some(DragTarget::Background);
                                        } else {
                                            if this.drag_target_entry.as_ref().is_some_and(|e| {
                                                matches!(e, DragTarget::Background)
                                            }) {
                                                this.drag_target_entry = None;
                                            }
                                        }
                                    },
                                ))
                                .on_drag_move::<DraggedSelection>(cx.listener(
                                    move |this, event: &DragMoveEvent<DraggedSelection>, _, cx| {
                                        let Some(last_root_id) = this.state.last_worktree_root_id
                                        else {
                                            return;
                                        };
                                        if event.bounds.contains(&event.event.position) {
                                            let drag_state = event.drag(cx);
                                            if this.should_highlight_background_for_selection_drag(
                                                &drag_state,
                                                last_root_id,
                                                cx,
                                            ) {
                                                this.drag_target_entry =
                                                    Some(DragTarget::Background);
                                            }
                                        } else {
                                            if this.drag_target_entry.as_ref().is_some_and(|e| {
                                                matches!(e, DragTarget::Background)
                                            }) {
                                                this.drag_target_entry = None;
                                            }
                                        }
                                    },
                                ))
                                .on_drop(cx.listener(
                                    move |this, external_paths: &ExternalPaths, window, cx| {
                                        this.clear_drag_state(cx);
                                        if let Some(entry_id) = this.state.last_worktree_root_id {
                                            this.drop_external_files(
                                                external_paths.paths(),
                                                entry_id,
                                                window,
                                                cx,
                                            );
                                        }
                                        cx.stop_propagation();
                                    },
                                ))
                                .on_drop(cx.listener(
                                    move |this, selections: &DraggedSelection, window, cx| {
                                        this.clear_drag_state(cx);
                                        if let Some(entry_id) = this.state.last_worktree_root_id {
                                            this.drag_onto(selections, entry_id, false, window, cx);
                                        }
                                        cx.stop_propagation();
                                    },
                                ))
                                .on_click(cx.listener(|this, event, window, cx| {
                                    if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                                        return;
                                    }
                                    cx.stop_propagation();
                                    this.selection = None;
                                    this.marked_entries.clear();
                                    this.focus_handle(cx).focus(window, cx);
                                }))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                        // When deploying the context menu anywhere below the last project entry,
                                        // act as if the user clicked the root of the last worktree.
                                        if let Some(entry_id) = this.state.last_worktree_root_id {
                                            this.deploy_context_menu(
                                                ContextMenuPlacement::AtMouse(event.position),
                                                entry_id,
                                                window,
                                                cx,
                                            );
                                        }
                                    }),
                                )
                                .when(!is_read_only, |el| {
                                    el.on_click(cx.listener(
                                        |this, event: &gpui::ClickEvent, window, cx| {
                                            if event.click_count() > 1
                                                && let Some(entry_id) =
                                                    this.state.last_worktree_root_id
                                            {
                                                let project = this.project.read(cx);

                                                let worktree_id = if let Some(worktree) =
                                                    project.worktree_for_entry(entry_id, cx)
                                                {
                                                    worktree.read(cx).id()
                                                } else {
                                                    return;
                                                };

                                                this.selection = Some(SelectedEntry {
                                                    worktree_id,
                                                    entry_id,
                                                });

                                                this.new_file(&NewFile, window, cx);
                                            }
                                        },
                                    ))
                                }),
                        )
                        .size_full(),
                )
                .custom_scrollbars(
                    {
                        let mut scrollbars =
                            Scrollbars::for_settings::<ProjectPanelScrollbarProxy>()
                                .tracked_scroll_handle(&self.scroll_handle);
                        if horizontal_scroll {
                            scrollbars = scrollbars.with_track_along(
                                ScrollAxes::Horizontal,
                                cx.theme().colors().panel_background,
                            );
                        }
                        scrollbars.notify_content()
                    },
                    window,
                    cx,
                )
                .children(self.context_menu.as_ref().map(|context_menu| {
                    deferred(
                        anchored()
                            .position(context_menu.position)
                            .when_some(context_menu.anchor, |anchored, anchor| {
                                anchored.anchor(anchor)
                            })
                            .child(context_menu.menu.clone()),
                    )
                    .with_priority(3)
                }))
        } else {
            let focus_handle = self.focus_handle(cx);
            let workspace = self.workspace.clone();
            let workspace_clone = self.workspace.clone();

            v_flex()
                .id("empty-project_panel-wrapper")
                .size_full()
                .when_some(
                    self.render_dx_explorer_storage_root_strip(cx),
                    |this, root_strip| this.child(root_strip),
                )
                .child(
                    ProjectEmptyState::new(
                        "Project Panel",
                        focus_handle.clone(),
                        KeyBinding::for_action_in(&workspace::Open::default(), &focus_handle, cx),
                    )
                    .on_open_project(move |_, window, cx| {
                        telemetry::event!("Project Panel Add Project Clicked");
                        workspace
                            .update(cx, |_, cx| {
                                window
                                    .dispatch_action(workspace::Open::default().boxed_clone(), cx);
                            })
                            .log_err();
                    })
                    .on_clone_repo(move |_, window, cx| {
                        telemetry::event!("Project Panel Clone Repo Clicked");
                        workspace_clone
                            .update(cx, |_, cx| {
                                window.dispatch_action(git::Clone.boxed_clone(), cx);
                            })
                            .log_err();
                    }),
                )
                .when(is_local, |div| {
                    div.when(drag_and_drop, |div| {
                        div.drag_over::<ExternalPaths>(|style, _, _, cx| {
                            style.bg(cx.theme().colors().drop_target_background)
                        })
                        .on_drop(cx.listener(
                            move |this, external_paths: &ExternalPaths, window, cx| {
                                this.clear_drag_state(cx);
                                if let Some(task) = this
                                    .workspace
                                    .update(cx, |workspace, cx| {
                                        workspace.open_workspace_for_paths(
                                            OpenMode::Activate,
                                            external_paths.paths().to_owned(),
                                            window,
                                            cx,
                                        )
                                    })
                                    .log_err()
                                {
                                    task.detach_and_log_err(cx);
                                }
                                cx.stop_propagation();
                            },
                        ))
                    })
                })
        }
    }
}

impl Render for DraggedProjectEntryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font = ThemeSettings::get_global(cx).ui_font.clone();
        h_flex()
            .font(ui_font)
            .pl(self.click_offset.x + px(12.))
            .pt(self.click_offset.y + px(12.))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .items_center()
                    .py_1()
                    .px_2()
                    .rounded_lg()
                    .bg(cx.theme().colors().background)
                    .map(|this| {
                        if self.selections.len() > 1 && self.selections.contains(&self.selection) {
                            this.child(Label::new(format!("{} entries", self.selections.len())))
                        } else {
                            this.child(
                                h_flex()
                                    .gap_0p5()
                                    .when_some(self.chevron.clone(), |this, chevron| {
                                        this.child(Icon::from_path(chevron))
                                    })
                                    .when_some(self.icon.clone(), |this, icon| {
                                        this.child(Icon::from_path(icon))
                                    }),
                            )
                            .child(Label::new(self.filename.clone()))
                        }
                    }),
            )
    }
}

impl EventEmitter<Event> for ProjectPanel {}

impl EventEmitter<PanelEvent> for ProjectPanel {}

impl Panel for ProjectPanel {
    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match ProjectPanelSettings::get_global(cx).dock {
            DockSide::Left => DockPosition::Left,
            DockSide::Right => DockPosition::Right,
        }
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            let dock = match position {
                DockPosition::Left | DockPosition::Bottom => DockSide::Left,
                DockPosition::Right => DockSide::Right,
            };
            settings.project_panel.get_or_insert_default().dock = Some(dock);
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        ProjectPanelSettings::get_global(cx).default_width
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        ProjectPanelSettings::get_global(cx)
            .button
            .then_some(dx_icon(DxUiIcon::Project))
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("Project Panel")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn persistent_name() -> &'static str {
        "Project Panel"
    }

    fn panel_key() -> &'static str {
        PROJECT_PANEL_KEY
    }

    fn starts_open(&self, _: &Window, cx: &App) -> bool {
        if !ProjectPanelSettings::get_global(cx).starts_open {
            return false;
        }

        let project = &self.project.read(cx);
        project.visible_worktrees(cx).any(|tree| {
            tree.read(cx)
                .root_entry()
                .is_some_and(|entry| entry.is_dir())
        })
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if active {
            cx.defer_in(window, |panel, window, cx| {
                panel.preload_initial_entry_icons(window, cx);
            });
        }
    }

    fn activation_priority(&self) -> u32 {
        1
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.project_panel.get_or_insert_default().button = Some(false);
        }))
    }
}

impl ProjectPanel {
    /// The disk tree, if it has been built.
    ///
    /// Built lazily on first use rather than in `new`: the initial scan walks a
    /// volume, and a user who never opens the treemap should never pay for it.
    pub(crate) fn disk_tree(&self) -> Option<&disk_tree::model::DiskTree> {
        self.disk_tree.as_ref()
    }

    pub(crate) fn disk_tree_mut(&mut self) -> &mut disk_tree::model::DiskTree {
        // `expect` rather than a lazy build: every caller is reached through
        // `ensure_disk_tree`, which is the only thing that constructs one.
        self.disk_tree
            .as_mut()
            .expect("disk_tree accessed before it was built")
    }

    /// Build the disk tree on first use, and return it.
    fn ensure_disk_tree(&mut self, cx: &mut Context<Self>) -> &mut disk_tree::model::DiskTree {
        if self.disk_tree.is_none() {
            let root = self.disk_tree_root(cx);
            let mut tree = disk_tree::model::DiskTree::new(Some(cx.entity()), root);
            // Settings are read once, here. A change to any of them is picked up
            // the next time the treemap is built rather than pushed into a scan
            // that is already running.
            let settings = ProjectPanelSettings::get_global(cx).disk_tree;
            tree.include_hidden = settings.include_hidden;
            tree.on_disk_size = settings.on_disk_size;
            tree.follow_links = settings.follow_links;
            tree.one_filesystem = settings.one_filesystem;
            tree.max_depth = settings.depth;
            self.disk_tree = Some(tree);
        }
        self.disk_tree.as_mut().expect("just built")
    }

    /// The interface's rem, for the layout's header bands.
    ///
    /// Read from the window rather than hardcoded, so the treemap's bands track
    /// the editor's interface zoom (`ctrl =` / `ctrl -`) the way every other
    /// dimension in this panel does.
    pub fn disk_tree_rem(&self, window: &Window) -> f32 {
        window.rem_size().as_f32()
    }

    /// Where the treemap is rooted.
    ///
    /// The first worktree root, so the treemap opens on what the user is actually
    /// working in rather than on a whole drive. The Storage strip can retarget it
    /// at a volume.
    fn disk_tree_root(&mut self, cx: &App) -> disk_tree::model::Root {
        // The first visible worktree, so the treemap opens on what the user is
        // actually working in rather than on a whole drive. The Storage strip can
        // retarget it at a volume.
        //
        // Read through `Worktree` rather than a `Project` convenience, because
        // `abs_path` is a worktree property and it is the same lookup the panel
        // already does everywhere else (e.g. `project_panel.rs:1963`).
        let path = self
            .state
            .visible_entries
            .first()
            .map(|worktree| worktree.worktree_id)
            .and_then(|worktree_id| self.project.read(cx).worktree_for_id(worktree_id, cx))
            // `Worktree::abs_path` returns an `Arc<Path>` already, so there is
            // no Option to flatten - just copy the path out.
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
        disk_tree::model::Root {
            path: path.unwrap_or_else(std::env::temp_dir),
            shortcut_id: None,
        }
    }

    /// The treemap, or nothing when the storage surfaces are hidden.
    ///
    /// Starts the first scan here rather than in `toggle_disk_tree_visible`, so
    /// that by the time the user sees the panel the scan is already running and
    /// showing progress.
    pub fn render_disk_tree(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.storage_surface() != Some(StorageSurface::Treemap) {
            return None;
        }
        let screen = self.ensure_disk_tree(cx).screen;
        let tokens = disk_tree::theme::DiskTreeTokens::resolve(cx);

        // The review screen replaces the treemap entirely rather than drawing
        // over it: a list of paths the user is about to lose must not share
        // space with the mosaic they came from.
        match screen {
            disk_tree::model::Screen::Review | disk_tree::model::Screen::Removing => {
                let tree = self.disk_tree().expect("just ensured");
                return Some(disk_tree::review::render(tree, tokens, cx).into_any_element());
            }
            disk_tree::model::Screen::Explore | disk_tree::model::Screen::Running => {}
        }

        let tree = self.ensure_disk_tree(cx);
        if !tree.scan.is_running() && tree.tree().is_none() {
            // The first scan, or one after a rescan was asked for. Started once
            // per emptiness, so a render cannot restart a scan.
            disk_tree::scan::start_scan(self, cx);
            disk_tree::scan::start_space_ticker(self, window, cx);
        }

        // The canvas writes the measured size and its on-screen origin back
        // through these cells, so they must be the *same* cells the tree holds -
        // not copies made per render. The origin is what turns a mouse position
        // into a canvas-local one, so a canvas that painted at its own cell's
        // zero would make every click land on the tile at 0, 0.
        let measured = self.disk_tree().map(|tree| tree.viewport.size.clone())?;
        let origin = self.disk_tree().map(|tree| tree.viewport.origin.clone())?;
        // Labels are shaped here rather than composed as elements so they can
        // clip to their own tile, which means picking a font family explicitly
        // rather than inheriting one from a wrapping div.
        let font = theme_settings::ThemeSettings::get_global(cx)
            .ui_font
            .family
            .clone();
        let area = measured.get();
        let rem = self.disk_tree_rem(window);
        // Layout needs `&mut` (it owns the cache) and `prepare` needs `&`, so
        // the two borrows cannot overlap.
        let tiles = disk_tree::navigation::layout(self.disk_tree_mut(), area, rem);
        let mosaic = match self.disk_tree() {
            Some(tree) => disk_tree::navigation::prepare(tree, tiles, area),
            // `ensure_disk_tree` above guarantees one exists; this arm only
            // satisfies the borrow checker without a panic path.
            None => return None,
        };

        Some(
            disk_tree::canvas::render(
                mosaic,
                tokens,
                font,
                rem,
                &self.focus_handle(cx),
                origin,
                measured,
                cx,
            )
            .into_any_element(),
        )
    }

    /// The palette/keymap entry point for the treemap.
    ///
    /// Registered as an action rather than handled inline, so it appears in the
    /// command palette with a description and can be bound to a key. Registered
    /// with `on_action`, not `register_action`, because the action belongs to the
    /// focused panel rather than to the workspace - the same split the file
    /// tree's own actions use.
    fn toggle_disk_tree(
        &mut self,
        _: &ToggleDiskTree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_disk_tree_visible(window, cx);
    }

    fn toggle_storage_details(
        &mut self,
        _: &ToggleStorageDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_storage_details_visible(window, cx);
    }

    /// The treemap's keyboard contract.
    ///
    /// Ported from `disktree-app/src/state.rs:2524-2779`, and the **ladder is the
    /// behaviour** - upstream's dispatch order is a priority list, not a flat
    /// match, and flattening it changes what a key does when two screens both
    /// want it:
    ///
    /// 1. the find field, when it is open
    /// 2. the screen
    /// 3. the help overlay
    /// 4. the breadcrumb menu
    /// 5. **the platform modifier passthrough** - `cmd`/`super` returns here, so
    ///    the treemap never steals the window's own chords
    /// 6. history
    ///
    /// Called only when the treemap is the visible surface, so the Project
    /// Panel's own bindings are untouched while the file tree is showing.
    pub fn disk_tree_key(
        &mut self,
        key: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.storage_surface() != Some(StorageSurface::Treemap) {
            return;
        }
        let screen = self.ensure_disk_tree(cx).screen;
        // Ladder step 5: hand the platform modifier back to the window.
        if key.modifiers.platform {
            return;
        }

        // The review and removal screens own every key while they are up. They
        // are above the find field and the treemap's own bindings because a
        // screen that can lose data must not also have `r` meaning "rescan".
        match screen {
            disk_tree::model::Screen::Review => {
                match key.key.as_str() {
                    "escape" => disk_tree::review::cancel(self, cx),
                    "enter" => disk_tree::review::confirm(self, cx),
                    // `t` picks the recoverable mode; `d` the permanent one.
                    "t" => disk_tree::review::set_mode(
                        self,
                        disk_tree_core::removal::RemovalMode::Trash,
                        cx,
                    ),
                    "d" => disk_tree::review::set_mode(
                        self,
                        disk_tree_core::removal::RemovalMode::Permanent,
                        cx,
                    ),
                    "r" => disk_tree::review::start_removal(self, cx),
                    _ => return,
                }
                return;
            }
            disk_tree::model::Screen::Removing => {
                // Only cancellation is available; everything else would be a
                // second gesture at a screen that is already acting.
                match key.key.as_str() {
                    "escape" | "q" => disk_tree::review::cancel_running(self, cx),
                    _ => return,
                }
                return;
            }
            disk_tree::model::Screen::Explore | disk_tree::model::Screen::Running => {}
        }

        // Ladder step 1: an open find field owns every key it can use.
        let tree = self.ensure_disk_tree(cx);
        if let Some(needle) = tree.find.clone() {
            match key.key.as_str() {
                "escape" => {
                    tree.find = None;
                    tree.filter = None;
                    tree.filter_epoch += 1;
                    tree.cache = None;
                }
                "enter" => {
                    let tree = self.ensure_disk_tree(cx);
                    if let Some(crumbs) = disk_tree::moves::find_by_name(tree, &needle) {
                        tree.selected = Some(crumbs);
                    }
                }
                "backspace" => {
                    let mut needle = needle;
                    needle.pop();
                    if needle.is_empty() {
                        tree.find = None;
                        tree.filter = None;
                        tree.filter_epoch += 1;
                        tree.cache = None;
                    } else {
                        let tree = self.ensure_disk_tree(cx);
                        disk_tree::moves::start_find(tree, needle, cx);
                    }
                }
                // One printable character extends the needle.
                other if key.key_char.is_some() && !other.chars().any(char::is_whitespace) => {
                    disk_tree::moves::start_find(
                        self.ensure_disk_tree(cx),
                        format!("{needle}{other}"),
                        cx,
                    );
                }
                _ => return,
            }
            cx.notify();
            return;
        }

        // Ladder step 2 and below: the treemap's own keys.
        let area = self
            .disk_tree()
            .map(|tree| tree.viewport.size.get())
            .unwrap_or(gpui::Size {
                width: px(0.),
                height: px(0.),
            });
        let rem = self.disk_tree_rem(window);
        let scrolling = key.modifiers.shift || area.width <= px(0.);

        match key.key.as_str() {
            // Navigation. These never change depth - that is `enter` and
            // `backspace` - because a jump that changes depth has no geometric
            // meaning to the user.
            "up" | "k" => disk_tree::mouse::move_selection(self, Direction::Up, window, cx),
            "down" | "j" => disk_tree::mouse::move_selection(self, Direction::Down, window, cx),
            "left" | "h" => disk_tree::mouse::move_selection(self, Direction::Left, window, cx),
            "right" | "l" => disk_tree::mouse::move_selection(self, Direction::Right, window, cx),
            "enter" => {
                if scrolling {
                    return;
                }
                let Some(area) = (area.width > px(0.)).then_some(area) else {
                    return;
                };
                let tree = self.ensure_disk_tree(cx);
                if let Some(crumbs) = tree.selected.clone() {
                    let descendable = tree
                        .node(&crumbs)
                        .map(|node| node.is_dir() && !node.children.is_empty())
                        .unwrap_or(false);
                    if descendable {
                        disk_tree::moves::descend(tree, crumbs, area, rem);
                        cx.notify();
                    }
                }
            }
            "backspace" | "u" => {
                let Some(area) = (area.width > px(0.)).then_some(area) else {
                    return;
                };
                let tree = self.ensure_disk_tree(cx);
                if !tree.crumbs.is_empty() {
                    disk_tree::moves::ascend(tree, area, rem);
                    cx.notify();
                }
            }
            // Siblings.
            "tab" => {
                disk_tree::moves::cycle_sibling(self.ensure_disk_tree(cx), 1);
                cx.notify();
            }
            "shift-tab" => {
                disk_tree::moves::cycle_sibling(self.ensure_disk_tree(cx), -1);
                cx.notify();
            }
            // Marking.
            "space" | "x" => {
                let tree = self.ensure_disk_tree(cx);
                tree.adopt_pointer_target();
                let Some(crumbs) = tree.action_target().map(<[usize]>::to_vec) else {
                    return;
                };
                let Some(path) = tree.path_of_any(&crumbs) else {
                    return;
                };
                tree.marks.toggle(path);
                cx.notify();
            }
            // Depth.
            "[" => disk_tree::moves::adjust_depth(self.ensure_disk_tree(cx), -1),
            "]" => disk_tree::moves::adjust_depth(self.ensure_disk_tree(cx), 1),
            // Zoom.
            "-" => {
                let Some(area) = (area.width > px(0.)).then_some(area) else {
                    return;
                };
                disk_tree::moves::reset_view(self.ensure_disk_tree(cx), area);
                cx.notify();
            }
            "=" | "+" => {
                let Some(area) = (area.width > px(0.)).then_some(area) else {
                    return;
                };
                let center = (area.width.as_f32() / 2.0, area.height.as_f32() / 2.0);
                let tree = self.ensure_disk_tree(cx);
                let (bx, by) = tree.view.unproject(center.0, center.1);
                disk_tree::moves::zoom_at(tree, bx, by, 1.25, area);
                cx.notify();
            }
            "0" => {
                let Some(area) = (area.width > px(0.)).then_some(area) else {
                    return;
                };
                disk_tree::moves::reset_view(self.ensure_disk_tree(cx), area);
                cx.notify();
            }
            // Cycle Size -> Files -> Age.
            "t" => {
                let next = self.ensure_disk_tree(cx).mode.next();
                disk_tree::moves::set_mode(self.ensure_disk_tree(cx), next);
                cx.notify();
            }
            // Scan controls.
            "r" => disk_tree::scan::rescan(self, cx),
            // Review the marked paths. Nothing is removed by this key: it opens
            // the screen, and the screen is what requires a confirmed mode.
            "m" => disk_tree::review::open(self, cx),
            // Cancel a scan in flight. `escape` is here rather than in the find
            // arm above because find claims the key only while a field is open,
            // and cancelling is what escape should otherwise do.
            "escape" | "q" => {
                let running = self
                    .disk_tree()
                    .map(|tree| tree.scan.handle.is_some())
                    .unwrap_or(false);
                if running {
                    disk_tree::scan::cancel_scan(self, cx);
                }
            }
            // Go to the scanned root.
            "g" => {
                let Some(area) = (area.width > px(0.)).then_some(area) else {
                    return;
                };
                disk_tree::moves::descend(self.ensure_disk_tree(cx), Vec::new(), area, rem);
                cx.notify();
            }
            // Find.
            "/" | "s" => {
                self.ensure_disk_tree(cx).find = Some(String::new());
                cx.notify();
            }
            // Reveal.
            "o" => {
                let project = self.project.clone();
                let tree = self.ensure_disk_tree(cx);
                disk_tree::moves::reveal(tree, &project, cx);
            }
            _ => return,
        }
    }

    /// Re-read whatever the treemap's header shows. A no-op hook kept so the
    /// history actions have one place to land if the header ever grows state.
    pub fn refresh_disk_tree_header(&mut self, _window: &mut Window) {}

    /// Which storage surface the header's storage area is showing.
    ///
    /// **One user-visible choice, expressed as two fields.** The
    /// `storage_details_visible` field and its default are pinned by
    /// `script/dx-project-panel-source.test.ts:891-908`, so it stays a `bool`
    /// with that name; `disk_tree_visible` is the sibling. Mutually exclusive by
    /// construction, because every read goes through here.
    pub fn storage_surface(&self) -> Option<StorageSurface> {
        if self.disk_tree_visible {
            Some(StorageSurface::Treemap)
        } else if self.storage_details_visible {
            Some(StorageSurface::Details)
        } else {
            None
        }
    }

    pub fn select_path_for_test(&mut self, project_path: ProjectPath, cx: &App) {
        let Some(worktree) = self
            .project
            .read(cx)
            .worktree_for_id(project_path.worktree_id, cx)
        else {
            return;
        };
        let Some(entry) = worktree.read(cx).entry_for_path(project_path.path.as_ref()) else {
            return;
        };
        self.selection = Some(SelectedEntry {
            worktree_id: project_path.worktree_id,
            entry_id: entry.id,
        });
    }
}

impl Focusable for ProjectPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ClipboardEntry {
    fn is_cut(&self) -> bool {
        matches!(self, Self::Cut(_))
    }

    fn items(&self) -> &BTreeSet<SelectedEntry> {
        match self {
            ClipboardEntry::Copied(entries) | ClipboardEntry::Cut(entries) => entries,
        }
    }
}

#[inline]
fn cmp_worktree_entries(
    a: &Entry,
    b: &Entry,
    mode: &settings::ProjectPanelSortMode,
    order: &settings::ProjectPanelSortOrder,
) -> cmp::Ordering {
    let a = (&*a.path, a.is_file());
    let b = (&*b.path, b.is_file());
    util::paths::compare_rel_paths_by(a, b, (*mode).into(), (*order).into())
}

pub fn sort_worktree_entries(
    entries: &mut [impl AsRef<Entry>],
    mode: settings::ProjectPanelSortMode,
    order: settings::ProjectPanelSortOrder,
) {
    entries.sort_by(|lhs, rhs| cmp_worktree_entries(lhs.as_ref(), rhs.as_ref(), &mode, &order));
}

pub fn par_sort_worktree_entries(
    entries: &mut Vec<GitEntry>,
    mode: settings::ProjectPanelSortMode,
    order: settings::ProjectPanelSortOrder,
) {
    entries.par_sort_by(|lhs, rhs| cmp_worktree_entries(lhs, rhs, &mode, &order));
}

fn git_status_indicator(git_status: GitSummary) -> Option<(&'static str, Color)> {
    if git_status.conflict > 0 {
        return Some(("!", Color::Conflict));
    }
    if git_status.untracked > 0 {
        return Some(("U", Color::Created));
    }
    if git_status.worktree.deleted > 0 {
        return Some(("D", Color::Deleted));
    }
    if git_status.worktree.modified > 0 {
        return Some(("M", Color::Modified));
    }
    if git_status.index.deleted > 0 {
        return Some(("D", Color::Deleted));
    }
    if git_status.index.modified > 0 {
        return Some(("M", Color::Modified));
    }
    if git_status.index.added > 0 {
        return Some(("A", Color::Created));
    }
    None
}

fn explain_move_error(err: anyhow::Error, names: Option<&(String, String)>) -> anyhow::Error {
    match names {
        Some((from, to)) if already_exists_error(&err) => err.context(format!(
            "Failed to move `{from}` to `{to}`. A file or folder already exists there."
        )),
        _ => err,
    }
}

#[cfg(test)]
mod project_panel_tests;
mod tests;

// Sumon
