mod application_menu;
pub mod collab;
mod onboarding_banner;
mod plan_chip;
mod update_version;

use crate::application_menu::ApplicationMenu;
use crate::plan_chip::PlanChip;
use agent_settings::{AgentSettings, WindowLayout};
use path::PathStyle;
pub use platform_title_bar::{
    self, DraggedWindowTab, MergeAllWindows, MoveTabToNewWindow, PlatformTitleBar,
    ShowNextWindowTab, ShowPreviousWindowTab,
};
use platform_title_bar::{SystemWindowTabs, TitleBarSettings};
use project::{
    WorktreePaths, delta_checkout_short_name, linked_worktree_short_name, repo_identity_path,
};

#[cfg(not(target_os = "macos"))]
use crate::application_menu::{
    ActivateDirection, ActivateMenuLeft, ActivateMenuRight, OpenApplicationMenu,
};

use auto_update::AutoUpdateStatus;
use call::ActiveCall;
use client::{Client, UserStore, zed_urls};
use command_palette_hooks::CommandPaletteFilter;

use gpui::{
    Action, Anchor, Animation, AnimationExt, AnyElement, AnyView, App, Context, Element, Entity,
    Focusable, InteractiveElement, IntoElement, MouseButton, ParentElement, Render,
    StatefulInteractiveElement, Styled, Subscription, TaskExt, WeakEntity, Window, actions, div,
    pulsating_between,
};
use onboarding_banner::OnboardingBanner;
use project::{Project, git_store::GitStoreEvent, trusted_worktrees::TrustedWorktrees};
use remote::RemoteConnectionOptions;
use settings::{Settings as _, SettingsStore};

use std::any::TypeId;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use theme::ActiveTheme;
use ui::{
    Avatar, ButtonLike, ButtonSize, ContextMenu, ContextMenuEntry, DxUiIcon, IconWithIndicator,
    Indicator, PopoverMenu, PopoverMenuHandle, TintColor, Tooltip, dx_icon, prelude::*,
};
use update_version::UpdateVersion;
use util::ResultExt;
use workspace::dock::DockPosition;
use workspace::{
    GoBack, GoForward, MultiWorkspace, NewCenterTerminal, NewFile, NewWebPreview, OpenLog,
    ToggleFileFinder, ToggleProjectSymbols, ToggleWorktreeSecurity, Workspace,
    item::{ItemHandle, WorkspaceScreenKind},
    notifications::{NotifyResultExt, NotifyTaskExt as _},
};

use zed_actions::OpenRemote;

pub use onboarding_banner::restore_banner;

const MAX_PROJECT_NAME_LENGTH: usize = 40;
const MAX_BRANCH_NAME_LENGTH: usize = 40;
const MAX_SHORT_SHA_LENGTH: usize = 8;

struct ActivePaneScreenEntry {
    item: Box<dyn ItemHandle>,
    kind: WorkspaceScreenKind,
    title: SharedString,
    icon: IconName,
    selected: bool,
}
actions!(
    collab,
    [
        /// A debug action to simulate an update being available to test the update banner UI.
        SimulateUpdateAvailable
    ]
);

actions!(
    workspace,
    [
        /// Switches to the classic, editor-focused panel layout.
        UseClassicLayout,
        /// Switches to the agentic panel layout.
        UseAgenticLayout,
    ]
);

pub fn init(cx: &mut App) {
    platform_title_bar::PlatformTitleBar::init(cx);

    update_layout_action_filter(cx);

    cx.observe_global::<SettingsStore>(update_layout_action_filter)
        .detach();

    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let window_tabs = cx.new(|_| SystemWindowTabs::new());
        workspace.set_window_tabs_item(AnyView::from(window_tabs), cx);
        apply_title_bar_visibility(workspace, window, cx);

        cx.observe_global_in::<SettingsStore>(window, apply_title_bar_visibility)
            .detach();
        cx.observe_window_bounds(window, apply_title_bar_visibility)
            .detach();

        workspace.register_action(|_workspace, _: &UseClassicLayout, _window, cx| {
            set_window_layout(WindowLayout::Editor(None), cx);
        });

        workspace.register_action(|_workspace, _: &UseAgenticLayout, _window, cx| {
            set_window_layout(WindowLayout::Agent(None), cx);
        });

        workspace.register_action(|workspace, _: &SimulateUpdateAvailable, _window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    titlebar.toggle_update_simulation(cx);
                });
            }
        });

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, action: &OpenApplicationMenu, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| menu.open_menu(action, window, cx));
                    }
                });
            }
        });

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, _: &ActivateMenuRight, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| {
                            menu.navigate_menus_in_direction(ActivateDirection::Right, window, cx)
                        });
                    }
                });
            }
        });

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, _: &ActivateMenuLeft, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| {
                            menu.navigate_menus_in_direction(ActivateDirection::Left, window, cx)
                        });
                    }
                });
            }
        });
    })
    .detach();
}

fn apply_title_bar_visibility(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let visible = TitleBarSettings::is_title_bar_visible(window, cx);

    if !visible {
        workspace.clear_titlebar_item(window, cx);
    } else if workspace.titlebar_item().is_none() {
        let multi_workspace = workspace.multi_workspace().cloned();
        let item = cx.new(|cx| TitleBar::new("title-bar", workspace, multi_workspace, window, cx));
        workspace.set_titlebar_item(AnyView::from(item), window, cx);
    }

    #[cfg(target_os = "macos")]
    window.set_native_titlebar_visibility(visible);
}

/// Hides or shows the panel layout actions in the command palette based on
/// whether AI is currently disabled.
fn update_layout_action_filter(cx: &mut App) {
    let disable_ai = project::DisableAiSettings::get_global(cx).disable_ai;
    let layout_actions = [
        TypeId::of::<UseClassicLayout>(),
        TypeId::of::<UseAgenticLayout>(),
    ];
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if disable_ai {
            filter.hide_action_types(&layout_actions);
        } else {
            filter.show_action_types(layout_actions.iter());
        }
    });
}

fn set_window_layout(layout: WindowLayout, cx: &App) {
    let fs = <dyn fs::Fs>::global(cx);
    drop(AgentSettings::set_layout(layout, fs, cx));
}

#[derive(Clone)]
struct DraggedScreenKind(workspace::WorkspaceScreenKind);

pub struct TitleBar {
    platform_titlebar: Entity<PlatformTitleBar>,
    project: Entity<Project>,
    user_store: Entity<UserStore>,
    client: Arc<Client>,
    workspace: WeakEntity<Workspace>,
    multi_workspace: Option<WeakEntity<MultiWorkspace>>,
    application_menu: Option<Entity<ApplicationMenu>>,
    _subscriptions: Vec<Subscription>,
    banner: Option<Entity<OnboardingBanner>>,
    update_version: Entity<UpdateVersion>,
    screen_share_popover_handle: PopoverMenuHandle<ContextMenu>,
    _diagnostics_subscription: Option<gpui::Subscription>,
    screen_order: Vec<workspace::WorkspaceScreenKind>,
}

impl Render for TitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.multi_workspace.is_none() {
            if let Some(mw) = self
                .workspace
                .upgrade()
                .and_then(|ws| ws.read(cx).multi_workspace().cloned())
            {
                self.multi_workspace = Some(mw.clone());
                self.platform_titlebar.update(cx, |titlebar, _cx| {
                    titlebar.set_multi_workspace(mw);
                });
            }
        }

        let title_bar_settings = *TitleBarSettings::get_global(cx);
        let button_layout = title_bar_settings.button_layout;

        let mut project_name = None;
        let mut repository = None;
        let mut linked_worktree_name = None;
        if let Some(worktree) = self.effective_active_worktree(cx) {
            let path_style = worktree.read(cx).path_style();
            repository = self.get_repository_for_worktree(&worktree, path_style, cx);
            let worktree_abs_path = worktree.read(cx).abs_path();
            project_name = worktree
                .read(cx)
                .root_name()
                .file_name()
                .map(SharedString::from);
            linked_worktree_name = repository.as_ref().and_then(|repo| {
                let repo = repo.read(cx);
                let worktree_paths = self.project.read(cx).worktree_paths(cx);
                let delta_checkout =
                    delta_checkout_identity(&worktree_paths, &worktree_abs_path, path_style);
                let identity = match &delta_checkout {
                    Some((source_path, _)) => source_path,
                    None => repo_identity_path(&repo.common_dir_abs_path, path_style),
                };
                let linked_name = delta_checkout
                    .as_ref()
                    .map(|(_, worktree_name)| worktree_name.clone())
                    .or_else(|| {
                        linked_worktree_short_name(
                            repo.linked_worktree_anchor_path(),
                            repo.work_directory_abs_path.as_ref(),
                            path_style,
                        )
                    })
                    .or_else(|| {
                        repo.is_linked_worktree()
                            .then_some(project_name.clone())
                            .flatten()
                    });

                let display_name =
                    if path_style.extension(identity) == Some(std::ffi::OsStr::new("git")) {
                        path_style.file_stem(identity)
                    } else {
                        path_style.file_name(identity)
                    };

                if let Some(repo_name) = display_name.and_then(|n| n.to_str()) {
                    let visible_worktrees_in_repo =
                        self.visible_worktrees_in_repository(repo, path_style, cx);
                    let name = if visible_worktrees_in_repo == 1 {
                        if let Ok(relative) = path_style
                            .strip_prefix(&worktree_abs_path, &*repo.work_directory_abs_path)
                        {
                            if relative.as_os_str().is_empty() {
                                repo_name.to_string()
                            } else {
                                format!(
                                    "{}{}{}",
                                    repo_name,
                                    path_style.primary_separator(),
                                    relative.display()
                                )
                            }
                        } else {
                            repo_name.to_string()
                        }
                    } else {
                        repo_name.to_string()
                    };
                    project_name = Some(SharedString::from(name));
                }

                linked_name.filter(|name| Some(name) != project_name.as_ref())
            });
        }

        let left_content = h_flex()
            .h_full()
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .gap_1()
            .items_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .map(|title_bar| {
                title_bar
                    // UNSURFACED (upstream/main). Theirs wrapped this closure in project-item
                    // gating and added an accessible-mode escape:
                    //
                    //     let mut render_project_items = title_bar_settings.show_branch_name
                    //         || title_bar_settings.show_project_items;
                    //     ...
                    //         .when_some(
                    //             self.application_menu.clone().filter(|_| !show_menus),
                    //             |title_bar, menu| {
                    //                 // Hide the project/branch items to make room when the
                    //                 // menu bar is expanded -- except in accessible mode,
                    //                 // where the menu bar is always expanded but those
                    //                 // controls must still remain reachable.
                    //                 render_project_items &= !menu
                    //                     .update(cx, |menu, cx| menu.all_menus_shown(cx))
                    //                     || cx.accessible_mode();
                    //                 title_bar.child(menu)
                    //             },
                    //         )
                    //
                    // No surface here: we moved the project name and the worktree/branch
                    // segment into the centre screen dock, and our title bar never hides
                    // them, so the reachability invariant theirs' fix protects holds by
                    // construction. `show_menus` is gone from our design as well (we always
                    // render the app menu in the left cluster), so `.filter(|_| !show_menus)`
                    // cannot be restored verbatim.
                    .when_some(self.application_menu.clone(), |title_bar, menu| {
                        title_bar.child(menu)
                    })
                    .children(self.render_restricted_mode(cx))
                    .children(self.render_project_host(cx))
                    .child(self.render_collaborator_list(window, cx))
                    .when(
                        title_bar_settings.show_onboarding_banner && self.banner.is_some(),
                        |title_bar| {
                            title_bar.child(
                                self.banner
                                    .clone()
                                    .expect("banner presence checked")
                                    .into_any_element(),
                            )
                        },
                    )
            });

        let status = self.client.status();
        let status = &*status.borrow();
        let user = self.user_store.read(cx).current_user();
        let is_signing_in = user.is_none()
            && matches!(
                status,
                client::Status::Authenticating
                    | client::Status::Authenticated
                    | client::Status::Connecting
            );
        let is_signed_out_or_auth_error = user.is_none()
            && matches!(
                status,
                client::Status::SignedOut | client::Status::AuthenticationError
            );

        // The three values below are not used again after the dock renders.
        let center_dock =
            self.render_screen_dock(project_name, repository, linked_worktree_name, window, cx);

        let right_content = h_flex()
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .justify_end()
            .pr_1()
            .gap_1()
            .items_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(self.render_hidden_feature_buttons(cx))
            .child(self.render_call_controls(window, cx))
            .children(self.render_connection_status(status, cx))
            .child(self.update_version.clone())
            .when(
                user.is_none()
                    && is_signed_out_or_auth_error
                    && TitleBarSettings::get_global(cx).show_sign_in,
                |this| this.child(self.render_sign_in_button(cx)),
            )
            .when(is_signing_in, |this| {
                this.child(
                    Label::new("Signing in…")
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .with_animation(
                            "signing-in",
                            Animation::new(Duration::from_secs(2))
                                .repeat()
                                .with_easing(pulsating_between(0.4, 0.8)),
                            |label, delta| label.alpha(delta),
                        ),
                )
            })
            .when(TitleBarSettings::get_global(cx).show_user_menu, |this| {
                this.child(self.render_user_menu_button(cx))
            });

        let _active_screen_kind = self.active_screen_kind(cx);
        // TODO(dx-titlebar): Commented out 9-icon web tools dock strip
        // The 9 DX web tool icons now live in the sidebar bottom 12-cell grid.
        // let web_tools_dock = if active_screen_kind == WorkspaceScreenKind::Browser {
        //     Some(self.render_web_tools_dock(window, cx))
        // } else {
        //     None
        // };
        let web_tools_dock: Option<AnyElement> = None;

        let content_row = h_flex()
            .w_full()
            .h_full()
            .items_center()
            .gap_1()
            .child(left_content)
            // The screen dock is placed inside the flex_1 "remaining space" between the left
            // and right clusters and explicitly centered within that space (justify_center on
            // the middle flex area). This puts the dock (AI/Code/Browser/Terminal + add/list)
            // in the center of the topbar's remaining space.
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(center_dock)
                    .children(web_tools_dock),
            )
            .child(right_content)
            .into_any_element();

        self.platform_titlebar.update(cx, |this, _| {
            this.set_button_layout(button_layout);
            this.set_children([content_row]);
        });
        self.platform_titlebar.clone().into_any_element()
    }
}

impl TitleBar {
    pub fn new(
        id: impl Into<ElementId>,
        workspace: &Workspace,
        multi_workspace: Option<WeakEntity<MultiWorkspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let project = workspace.project().clone();
        let git_store = project.read(cx).git_store().clone();
        let user_store = workspace.app_state().user_store.clone();
        let client = workspace.app_state().client.clone();
        let active_call = ActiveCall::global(cx);

        let platform_style = PlatformStyle::platform();
        let application_menu = match platform_style {
            PlatformStyle::Mac => {
                if option_env!("ZED_USE_CROSS_PLATFORM_MENU").is_some() {
                    Some(cx.new(|cx| ApplicationMenu::new(window, cx)))
                } else {
                    None
                }
            }
            PlatformStyle::Linux | PlatformStyle::Windows => {
                Some(cx.new(|cx| ApplicationMenu::new(window, cx)))
            }
        };

        let mut subscriptions = Vec::new();
        subscriptions.push(
            cx.observe(&workspace.weak_handle().upgrade().unwrap(), |_, _, cx| {
                cx.notify()
            }),
        );

        subscriptions.push(cx.observe(&active_call, |this, _, cx| this.active_call_changed(cx)));
        subscriptions.push(
            cx.subscribe(&git_store, move |_, _, event, cx| match event {
                GitStoreEvent::ActiveRepositoryChanged(_)
                | GitStoreEvent::RepositoryUpdated(_, _, true) => {
                    cx.notify();
                }
                _ => {}
            }),
        );
        subscriptions.push(cx.observe(&user_store, |_a, _, cx| cx.notify()));
        subscriptions.push(cx.observe_button_layout_changed(window, |_, _, cx| cx.notify()));
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            subscriptions.push(cx.subscribe(&trusted_worktrees, |_, _, _, cx| {
                cx.notify();
            }));
        }

        let update_version = cx.new(|cx| UpdateVersion::new(cx));
        let platform_titlebar = cx.new(|cx| {
            let mut titlebar = PlatformTitleBar::new(id, cx).without_system_window_tabs();
            if let Some(mw) = multi_workspace.clone() {
                titlebar = titlebar.with_multi_workspace(mw);
            }
            titlebar
        });

        let banner = None;

        let mut this = Self {
            platform_titlebar,
            application_menu,
            workspace: workspace.weak_handle(),
            multi_workspace,
            project,
            user_store,
            client,
            _subscriptions: subscriptions,
            banner,
            update_version,
            screen_share_popover_handle: PopoverMenuHandle::default(),
            _diagnostics_subscription: None,
            screen_order: vec![
                workspace::WorkspaceScreenKind::Agent,
                workspace::WorkspaceScreenKind::Editor,
                workspace::WorkspaceScreenKind::Browser,
                workspace::WorkspaceScreenKind::Terminal,
            ],
        };

        this.observe_diagnostics(cx);

        this
    }

    // TODO(dx-titlebar): Commented out 9-icon web tools dock strip entirely.
    // The 9 DX web tool icons now live in the sidebar bottom 12-cell grid.
    // fn render_web_tools_dock(
    //     &self,
    //     window: &mut Window,
    //     cx: &mut Context<Self>,
    // ) -> AnyElement {
    //     // The previous body built a 9-icon strip (Design, Graphics, Presentations, ... Shader)
    //     // plus a DX Web entry. The 9 icons now live in the sidebar bottom 12-cell grid.
    //     Empty.into_any()
    // }

    fn render_screen_dock(
        &self,
        project_name: Option<SharedString>,
        repository: Option<Entity<project::git_store::Repository>>,
        linked_worktree_name: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let navigation_segment = self.render_screen_dock_navigation(window, cx);
        let project_segment = Some(
            self.render_project_name(project_name, window, cx)
                .into_any_element(),
        );
        let branch_segment = repository.and_then(|repository| {
            self.render_worktree_and_branch(repository, linked_worktree_name, cx)
                .map(IntoElement::into_any_element)
        });
        let active_screen_kind = self.active_screen_kind(cx);
        let agent_screen_is_active = self.agent_screen_is_active(cx);
        let has_screen_entries = self.workspace.upgrade().is_some();

        let has_project_segment = project_segment.is_some() || branch_segment.is_some();
        let has_left_segment = navigation_segment.is_some() || has_project_segment;
        let border_color = cx.theme().colors().border;

        let dock_body = h_flex()
            .id("screen-dock-body")
            .flex_none()
            .h(px(31.))
            .items_center()
            .gap_0p5()
            .px_1p5()
            .rounded(px(3.))
            .bg(cx.theme().colors().elevated_surface_background)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(has_left_segment, |dock| {
                dock.child(
                    h_flex()
                        .items_center()
                        .gap_0p5()
                        .children(navigation_segment)
                        .children(project_segment)
                        .children(branch_segment),
                )
            })
            .when(has_left_segment, |dock| {
                dock.child(self.render_screen_dock_divider(cx))
            })
            .child(
                h_flex().items_center().gap_0p5().children(
                    self.screen_order
                        .clone()
                        .into_iter()
                        .enumerate()
                        .map(|(ix, kind)| {
                            let is_active = if kind == WorkspaceScreenKind::Agent {
                                agent_screen_is_active
                            } else {
                                !agent_screen_is_active && active_screen_kind == kind
                            };

                            let button = if kind == WorkspaceScreenKind::Agent {
                                self.render_agent_screen_button(is_active, cx)
                                    .into_any_element()
                            } else {
                                self.render_screen_kind_button(kind, is_active, cx)
                                    .into_any_element()
                            };

                            div()
                                .id(format!("screen-kind-{ix}"))
                                .on_drag(DraggedScreenKind(kind), |_, _, _, cx| {
                                    cx.new(|_| gpui::Empty)
                                })
                                .on_drop(cx.listener(
                                    move |this, dragged: &DraggedScreenKind, _window, cx| {
                                        let old_ix = this
                                            .screen_order
                                            .iter()
                                            .position(|k| *k == dragged.0)
                                            .unwrap();
                                        this.screen_order.remove(old_ix);
                                        this.screen_order.insert(ix, dragged.0);
                                        cx.notify();
                                    },
                                ))
                                .child(button)
                        }),
                ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_0p5()
                    .child(self.render_screen_dock_divider(cx))
                    .child(self.render_screen_dock_add_menu(active_screen_kind, cx))
                    .child(self.render_screen_dock_list_menu(has_screen_entries, cx)),
            );

        div()
            .id("screen-dock")
            .flex_none()
            .rounded(px(5.))
            .border_1()
            .border_color(border_color)
            .child(dock_body.into_any_element())
            .shadow_sm()
            .into_any_element()
    }

    fn render_screen_dock_navigation(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let workspace = self.workspace.upgrade()?;
        let active_pane = workspace.read(cx).active_pane().clone();
        let can_navigate_backward = active_pane.read(cx).can_navigate_backward();
        let can_navigate_forward = active_pane.read(cx).can_navigate_forward();

        Some(
            h_flex()
                .items_center()
                .gap_0p5()
                .child(
                    IconButton::new("screen-dock-navigate-backward", IconName::ArrowLeft)
                        .size(ButtonSize::Default)
                        .icon_size(IconSize::Medium)
                        .disabled(!can_navigate_backward)
                        .tooltip(Tooltip::text("Go Back"))
                        .on_click({
                            let workspace = self.workspace.clone();
                            move |_, window, cx| {
                                let Some(workspace) = workspace.upgrade() else {
                                    return;
                                };
                                let focus_handle =
                                    workspace.read(cx).active_pane().focus_handle(cx);
                                focus_handle.dispatch_action(&GoBack, window, cx);
                            }
                        }),
                )
                .child(
                    IconButton::new("screen-dock-navigate-forward", IconName::ArrowRight)
                        .size(ButtonSize::Default)
                        .icon_size(IconSize::Medium)
                        .disabled(!can_navigate_forward)
                        .tooltip(Tooltip::text("Go Forward"))
                        .on_click({
                            let workspace = self.workspace.clone();
                            move |_, window, cx| {
                                let Some(workspace) = workspace.upgrade() else {
                                    return;
                                };
                                let focus_handle =
                                    workspace.read(cx).active_pane().focus_handle(cx);
                                focus_handle.dispatch_action(&GoForward, window, cx);
                            }
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_screen_dock_divider(&self, cx: &App) -> AnyElement {
        div()
            .flex_none()
            .w(px(1.))
            .h(px(16.))
            .bg(cx.theme().colors().border_variant)
            .into_any_element()
    }

    fn render_screen_kind_button(
        &self,
        kind: WorkspaceScreenKind,
        selected: bool,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace = self.workspace.clone();
        IconButton::new(
            format!(
                "screen-dock-kind-{}",
                Self::screen_kind_label(kind).to_lowercase()
            ),
            Self::screen_kind_icon(kind),
        )
        .size(ButtonSize::Default)
        .icon_size(IconSize::Medium)
        .toggle_state(selected)
        .tooltip(Tooltip::text(Self::screen_kind_label(kind)))
        .on_click(move |_, window, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };

            workspace.update(cx, |workspace, cx| {
                workspace.activate_screen_kind(kind, window, cx);
            });
        })
        .into_any_element()
    }

    fn render_agent_screen_button(&self, selected: bool, _cx: &mut Context<Self>) -> AnyElement {
        let workspace = self.workspace.clone();
        IconButton::new("screen-dock-agent", dx_icon(DxUiIcon::Agent))
            .size(ButtonSize::Default)
            .icon_size(IconSize::Medium)
            .toggle_state(selected)
            .tooltip(Tooltip::text("AI"))
            .on_click(move |_, window, cx| {
                let Some(workspace) = workspace.upgrade() else {
                    return;
                };

                workspace.update(cx, |workspace, cx| {
                    workspace.activate_screen_kind(WorkspaceScreenKind::Agent, window, cx);
                });
            })
            .into_any_element()
    }

    fn agent_screen_is_active(&self, cx: &App) -> bool {
        self.active_screen_kind(cx) == WorkspaceScreenKind::Agent
    }

    fn render_screen_dock_add_menu(
        &self,
        active_screen_kind: WorkspaceScreenKind,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        // Always a plus: the button sits immediately left of Show Screens and
        // must read as "new screen" at a glance. The per-screen glyph (code,
        // browser, terminal icons) made it look like another screen switcher.
        let icon = IconName::Plus;

        IconButton::new("screen-dock-add-trigger", icon)
            .size(ButtonSize::Default)
            .icon_size(IconSize::Medium)
            .tooltip(Tooltip::text(Self::screen_kind_create_label(
                active_screen_kind,
            )))
            .on_click(move |_, window, cx| {
                Self::dispatch_new_screen_action(active_screen_kind, window, cx);
            })
            .into_any_element()
    }

    fn render_screen_dock_list_menu(
        &self,
        has_entries: bool,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace_handle = self.workspace.clone();

        PopoverMenu::new("screen-dock-list-menu")
            .trigger_with_tooltip(
                IconButton::new("screen-dock-list-trigger", IconName::ListTree)
                    .size(ButtonSize::Default)
                    .icon_size(IconSize::Medium)
                    .disabled(!has_entries),
                Tooltip::text("Show Screens"),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| {
                let Some(workspace) = workspace_handle.upgrade() else {
                    return Some(ContextMenu::build(window, cx, |menu, _, _| {
                        menu.item(
                            ContextMenuEntry::new("No active workspace")
                                .icon(IconName::ListTree)
                                .disabled(true),
                        )
                    }));
                };

                let entries = Self::collect_workspace_screen_entries(&workspace, cx);

                Some(ContextMenu::build(window, cx, {
                    let workspace_handle = workspace_handle.clone();
                    move |mut menu, _, _| {
                        if entries.is_empty() {
                            return menu.item(
                                ContextMenuEntry::new("No screens in the workspace")
                                    .icon(IconName::ListTree)
                                    .disabled(true),
                            );
                        }

                        for entry in entries {
                            let kind = entry.kind;
                            let label =
                                format!("{}: {}", Self::screen_kind_label(kind), entry.title);
                            let item = entry.item;
                            let label = if entry.selected {
                                format!("Current {}", label)
                            } else {
                                label
                            };
                            menu =
                                menu.item(ContextMenuEntry::new(label).icon(entry.icon).handler({
                                    let workspace_handle = workspace_handle.clone();
                                    move |window, cx| {
                                        let Some(workspace) = workspace_handle.upgrade() else {
                                            return;
                                        };
                                        let _ = workspace.update(cx, |workspace, cx| {
                                            if !workspace.activate_screen_kind(kind, window, cx) {
                                                workspace
                                                    .activate_item(&*item, true, true, window, cx);
                                            }
                                        });
                                    }
                                }));
                        }
                        menu
                    }
                }))
            })
            .into_any_element()
    }

    fn collect_workspace_screen_entries(
        workspace: &Entity<Workspace>,
        cx: &App,
    ) -> Vec<ActivePaneScreenEntry> {
        let screen_host_pane = workspace.read(cx).screen_host_pane();
        let active_item_id = screen_host_pane
            .read(cx)
            .active_item()
            .or_else(|| workspace.read(cx).active_item(cx))
            .map(|item| item.item_id());
        let mut entries: Vec<ActivePaneScreenEntry> = Vec::new();

        for item in screen_host_pane.read(cx).items() {
            let kind = item.screen_kind(cx);
            let selected = Some(item.item_id()) == active_item_id;
            if let Some(existing_ix) = entries.iter().position(|existing| existing.kind == kind) {
                if !selected {
                    continue;
                }

                entries[existing_ix] = Self::screen_entry_from_item(kind, selected, &**item, cx);
            } else {
                entries.push(Self::screen_entry_from_item(kind, selected, &**item, cx));
            }
        }

        entries
    }

    fn screen_entry_from_item(
        kind: WorkspaceScreenKind,
        selected: bool,
        item: &dyn ItemHandle,
        cx: &App,
    ) -> ActivePaneScreenEntry {
        let title = item.tab_content_text(0, cx);
        let title = if title.is_empty() {
            SharedString::from(Self::screen_kind_label(kind))
        } else {
            title
        };

        ActivePaneScreenEntry {
            selected,
            icon: Self::screen_kind_icon(kind),
            kind,
            title,
            item: item.boxed_clone(),
        }
    }

    fn active_screen_kind(&self, cx: &App) -> WorkspaceScreenKind {
        let Some(workspace) = self.workspace.upgrade() else {
            return WorkspaceScreenKind::Agent;
        };

        let (zoomed_is_agent_panel, screen_host_pane) = {
            let workspace = workspace.read(cx);
            (
                workspace.zoomed_is_agent_panel(),
                workspace.screen_host_pane(),
            )
        };

        if zoomed_is_agent_panel {
            return WorkspaceScreenKind::Agent;
        }

        screen_host_pane
            .read(cx)
            .active_item()
            .or_else(|| workspace.read(cx).active_item(cx))
            .map(|item| item.screen_kind(cx))
            .unwrap_or(WorkspaceScreenKind::Agent)
    }

    fn dispatch_new_screen_action(kind: WorkspaceScreenKind, window: &mut Window, cx: &mut App) {
        match kind {
            WorkspaceScreenKind::Agent => {
                window.dispatch_action(
                    zed_actions::assistant::FocusAgentFullscreen.boxed_clone(),
                    cx,
                );
            }
            WorkspaceScreenKind::Automations => {
                window.dispatch_action(zed_actions::assistant::OpenAutomations.boxed_clone(), cx);
            }
            WorkspaceScreenKind::Connections => {
                window.dispatch_action(zed_actions::assistant::OpenConnections.boxed_clone(), cx);
            }
            WorkspaceScreenKind::Tools => {
                window.dispatch_action(zed_actions::assistant::OpenTools.boxed_clone(), cx);
            }
            WorkspaceScreenKind::Editor => window.dispatch_action(NewFile.boxed_clone(), cx),
            WorkspaceScreenKind::Browser => {
                window.dispatch_action(NewWebPreview.boxed_clone(), cx);
            }
            WorkspaceScreenKind::Terminal => {
                window.dispatch_action(NewCenterTerminal::default().boxed_clone(), cx);
            }
            WorkspaceScreenKind::Onboarding => {
                // TODO(dx-onboarding): Re-enable after the fullscreen WebPreview
                // completion path is safe on Windows.
            }
            WorkspaceScreenKind::Other => window.dispatch_action(NewFile.boxed_clone(), cx),
        }
    }

    fn screen_kind_label(kind: WorkspaceScreenKind) -> &'static str {
        match kind {
            WorkspaceScreenKind::Agent => "AI",
            WorkspaceScreenKind::Automations => "Automations",
            WorkspaceScreenKind::Connections => "Connections",
            WorkspaceScreenKind::Tools => "Plugins",
            WorkspaceScreenKind::Editor => "Code",
            WorkspaceScreenKind::Browser => "Browser",
            WorkspaceScreenKind::Terminal => "Terminal",
            WorkspaceScreenKind::Onboarding => "Onboarding Disabled",
            WorkspaceScreenKind::Other => "Screen",
        }
    }

    fn screen_kind_create_label(kind: WorkspaceScreenKind) -> &'static str {
        match kind {
            WorkspaceScreenKind::Agent => "Open AI Screen",
            WorkspaceScreenKind::Automations => "Open Automations",
            WorkspaceScreenKind::Connections => "Open Connections",
            WorkspaceScreenKind::Tools => "Open Plugins",
            WorkspaceScreenKind::Editor => "New Untitled File",
            WorkspaceScreenKind::Browser => "New Browser Tab",
            WorkspaceScreenKind::Terminal => "New Terminal",
            WorkspaceScreenKind::Onboarding => "Onboarding Disabled",
            WorkspaceScreenKind::Other => "New Item",
        }
    }

    fn screen_kind_icon(kind: WorkspaceScreenKind) -> IconName {
        match kind {
            WorkspaceScreenKind::Agent => dx_icon(DxUiIcon::Agent),
            WorkspaceScreenKind::Automations => dx_icon(DxUiIcon::Automations),
            WorkspaceScreenKind::Connections => dx_icon(DxUiIcon::Connections),
            WorkspaceScreenKind::Tools => dx_icon(DxUiIcon::Plugins),
            WorkspaceScreenKind::Editor => IconName::Code,
            WorkspaceScreenKind::Browser => dx_icon(DxUiIcon::Browser),
            WorkspaceScreenKind::Terminal => dx_icon(DxUiIcon::Commands),
            WorkspaceScreenKind::Onboarding => dx_icon(DxUiIcon::Ai),
            WorkspaceScreenKind::Other => IconName::Circle,
        }
    }

    fn render_hidden_feature_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let active_right_panel = self.active_right_panel_name(cx);
        vec![
            self.render_title_right_panel_button(
                "titlebar-icon-picker",
                dx_icon(DxUiIcon::Icons),
                "Icons",
                icon_picker::ToggleFocus.boxed_clone(),
                active_right_panel == Some("Icon Picker"),
            ),
            self.render_title_right_panel_button(
                "titlebar-font-panel",
                dx_icon(DxUiIcon::Fonts),
                "Fonts",
                font_panel::ToggleFocus.boxed_clone(),
                active_right_panel == Some("Font Panel"),
            ),
            // self.render_title_right_panel_button(
            //     "titlebar-dx-forge-panel",
            //     dx_icon(DxUiIcon::Forge),
            //     "Forge",
            //     zed_actions::dx_forge::TogglePanel.boxed_clone(),
            //     active_right_panel == Some("Forge"),
            // ), // commented out per request
            // self.render_title_right_panel_button(
            //     "titlebar-media-panel",
            //     dx_icon(DxUiIcon::Media),
            //     "Media",
            //     media_panel::ToggleFocus.boxed_clone(),
            //     active_right_panel == Some("Media"),
            // ),
            self.render_title_right_panel_button(
                "titlebar-shadcn-ui-panel",
                dx_icon(DxUiIcon::Ui),
                "UI",
                shadcn_ui_panel::ToggleFocus.boxed_clone(),
                active_right_panel == Some("UI"),
            ),
            // TODO(dx-style-panel): Re-enable the Style panel button when its Web Preview
            // workflow graduates from parked implementation to production UI.
            // self.render_title_right_panel_button(
            //     "titlebar-dx-check-panel",
            //     dx_icon(DxUiIcon::Check),
            //     "Check",
            //     zed_actions::dx_check_panel::ToggleFocus.boxed_clone(),
            //     active_right_panel == Some("Check"),
            // ),
            // self.render_title_right_panel_button(
            //     "titlebar-dx-skill-panel",
            //     dx_icon(DxUiIcon::Automations),
            //     "Skill",
            //     zed_actions::dx_skill_panel::ToggleFocus.boxed_clone(),
            //     active_right_panel == Some("Skill"),
            // ),
            self.render_hidden_feature_menu(cx),
        ]
    }

    fn active_right_panel_name(&self, cx: &App) -> Option<&'static str> {
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let dock = workspace.dock_at_position(DockPosition::Right).read(cx);
        dock.visible_panel().map(|panel| panel.persistent_name())
    }

    fn render_title_right_panel_button(
        &self,
        id: &'static str,
        icon: IconName,
        tooltip: &'static str,
        action: Box<dyn Action>,
        selected: bool,
    ) -> AnyElement {
        let workspace = self.workspace.clone();
        IconButton::new(id, icon)
            .icon_size(IconSize::Small)
            .style(ButtonStyle::Subtle)
            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
            .toggle_state(selected)
            .tooltip(Tooltip::text(tooltip))
            .on_click(move |_, window, cx| {
                if selected && let Some(workspace) = workspace.upgrade() {
                    let right_dock = workspace
                        .read(cx)
                        .dock_at_position(DockPosition::Right)
                        .clone();
                    let panel_id = right_dock
                        .read(cx)
                        .active_panel()
                        .map(|panel| panel.panel_id());
                    if let Some(panel_id) = panel_id {
                        workspace.update(cx, |workspace, cx| {
                            workspace.close_side_panel_by_id(panel_id, window, cx);
                        });
                    }
                } else {
                    // Dispatch on the window, not the workspace focus handle:
                    // FocusHandle::dispatch_action silently drops when its node
                    // is absent from the rendered frame, which is exactly the
                    // agent-fullscreen state this button must work in. Window
                    // dispatch routes through the focused chain and reaches the
                    // workspace-registered toggle like menu items do.
                    window.dispatch_action(action.boxed_clone(), cx);
                }
            })
            .into_any_element()
    }

    fn render_hidden_feature_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let is_remote = self.project.read(cx).is_via_remote_server();
        PopoverMenu::new("titlebar-hidden-feature-menu")
            .anchor(Anchor::TopRight)
            .trigger_with_tooltip(
                IconButton::new("titlebar-hidden-feature-trigger", IconName::Ellipsis)
                    .icon_size(IconSize::Small)
                    .style(ButtonStyle::Subtle),
                Tooltip::text("More"),
            )
            .menu(move |window, cx| {
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    let menu = menu
                        // Graphical Settings as a workspace tab (never OpenSettingsFile / settings.json).
                        .action("Settings", zed_actions::OpenSettings.boxed_clone())
                        // .action("Keymap", zed_actions::OpenKeymap.boxed_clone())
                        // .action(
                        //     "Extensions",
                        //     zed_actions::Extensions::default().boxed_clone(),
                        // )
                        .action("File Finder", ToggleFileFinder::default().boxed_clone())
                        .action("Project Symbols", ToggleProjectSymbols.boxed_clone())
                        .action(
                            "Default Keymap",
                            zed_actions::OpenDefaultKeymap.boxed_clone(),
                        )
                        .action("Activity Log", OpenLog.boxed_clone())
                        .action(
                            "Skills",
                            zed_actions::assistant::ManageSkills::default().boxed_clone(),
                        )
                        // .action("ACP Registry", zed_actions::AcpRegistry.boxed_clone())
                        // .action(
                        //     "Agent Panel",
                        //     zed_actions::assistant::ToggleFocus.boxed_clone(),
                        // )
                        // .action(
                        //     "Check Panel",
                        //     zed_actions::dx_check_panel::ToggleFocus.boxed_clone(),
                        // )
                        .action("Documentation", zed_actions::OpenDocs.boxed_clone())
                        .action(
                            "Dependency Licenses",
                            zed_actions::OpenLicenses.boxed_clone(),
                        )
                        .action("Telemetry Log", zed_actions::OpenTelemetryLog.boxed_clone())
                        .action(
                            "Performance Profiler",
                            zed_actions::OpenPerformanceProfiler.boxed_clone(),
                        )
                        .action(
                            "Account Settings",
                            zed_actions::OpenAccountSettings.boxed_clone(),
                        );

                    if is_remote {
                        menu.action(
                            "Server Settings",
                            zed_actions::OpenServerSettings.boxed_clone(),
                        )
                    } else {
                        menu
                    }
                }))
            })
            .into_any_element()
    }

    fn worktree_count(&self, cx: &App) -> usize {
        self.project.read(cx).visible_worktrees(cx).count()
    }

    fn toggle_update_simulation(&mut self, cx: &mut Context<Self>) {
        self.update_version
            .update(cx, |banner, cx| banner.update_simulation(cx));
        cx.notify();
    }

    /// Returns the worktree to display in the title bar.
    /// - Prefer the worktree owning the project's active repository
    /// - Fall back to the first visible worktree
    pub fn effective_active_worktree(&self, cx: &App) -> Option<Entity<project::Worktree>> {
        let project = self.project.read(cx);

        if let Some(repo) = project.active_repository(cx) {
            let repo = repo.read(cx);
            let repo_path = &repo.work_directory_abs_path;

            for worktree in project.visible_worktrees(cx) {
                let worktree_path = worktree.read(cx).abs_path();
                if worktree_path == *repo_path || worktree_path.starts_with(repo_path.as_ref()) {
                    return Some(worktree);
                }
            }
        }

        project.visible_worktrees(cx).next()
    }

    fn get_repository_for_worktree(
        &self,
        worktree: &Entity<project::Worktree>,
        path_style: PathStyle,
        cx: &App,
    ) -> Option<Entity<project::git_store::Repository>> {
        let project = self.project.read(cx);
        let git_store = project.git_store().read(cx);
        let worktree_path = worktree.read(cx).abs_path();

        git_store
            .repositories()
            .values()
            .filter(|repo| {
                let repo_path = &repo.read(cx).work_directory_abs_path;
                worktree_path == *repo_path
                    || path_style.starts_with(&worktree_path, repo_path.as_ref())
            })
            .max_by_key(|repo| repo.read(cx).work_directory_abs_path.as_os_str().len())
            .cloned()
    }

    fn visible_worktrees_in_repository(
        &self,
        repository: &project::git_store::Repository,
        path_style: PathStyle,
        cx: &App,
    ) -> usize {
        let repo_path = &repository.work_directory_abs_path;
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .filter(|worktree| {
                let worktree_path = worktree.read(cx).abs_path();
                worktree_path == *repo_path
                    || path_style.starts_with(&worktree_path, repo_path.as_ref())
            })
            .count()
    }

    fn render_remote_project_connection(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspace = self.workspace.clone();

        let options = self.project.read(cx).remote_connection_options(cx)?;
        let host: SharedString = options.display_name().into();

        let (nickname, tooltip_title, icon) = match options {
            RemoteConnectionOptions::Ssh(options) => (
                options.nickname.clone().map(|nick| nick.into()),
                "Remote Project",
                IconName::Server,
            ),
            RemoteConnectionOptions::Wsl(_) => (None, "Remote Project", IconName::Linux),
            RemoteConnectionOptions::Docker(_dev_container_connection) => {
                (None, "Dev Container", IconName::Box)
            }
            #[cfg(any(test, feature = "test-support"))]
            RemoteConnectionOptions::Mock(_) => (None, "Mock Remote Project", IconName::Server),
            // Feature unification can enable `remote/test-support` (which adds
            // the `Mock` enum variant) without enabling `title_bar/test-support`
            // (which gates the arm above) - then this wildcard is the only arm
            // covering Mock. In builds where both agree, this arm is unreachable
            // by construction; the allow keeps that configuration warning-free.
            #[allow(unreachable_patterns)]
            _ => (None, "Remote Project", IconName::Server),
        };

        let nickname = nickname.unwrap_or_else(|| host.clone());

        let (indicator_color, meta) = match self.project.read(cx).remote_connection_state(cx)? {
            remote::ConnectionState::Connecting => (Color::Info, format!("Connecting to: {host}")),
            remote::ConnectionState::Connected => (Color::Success, format!("Connected to: {host}")),
            remote::ConnectionState::HeartbeatMissed => (
                Color::Warning,
                format!("Connection attempt to {host} missed. Retrying..."),
            ),
            remote::ConnectionState::Reconnecting => (
                Color::Warning,
                format!("Lost connection to {host}. Reconnecting..."),
            ),
            remote::ConnectionState::Disconnected => {
                (Color::Error, format!("Disconnected from {host}"))
            }
        };

        let icon_color = match self.project.read(cx).remote_connection_state(cx)? {
            remote::ConnectionState::Connecting => Color::Info,
            remote::ConnectionState::Connected => Color::Default,
            remote::ConnectionState::HeartbeatMissed => Color::Warning,
            remote::ConnectionState::Reconnecting => Color::Warning,
            remote::ConnectionState::Disconnected => Color::Error,
        };

        let meta = SharedString::from(meta);

        Some(
            PopoverMenu::new("remote-project-menu")
                .menu(move |window, cx| {
                    let workspace_entity = workspace.upgrade()?;
                    let fs = workspace_entity.read(cx).project().read(cx).fs().clone();
                    Some(recent_projects::RemoteServerProjects::popover(
                        fs,
                        workspace.clone(),
                        None,
                        window,
                        cx,
                    ))
                })
                .trigger_with_tooltip(
                    ButtonLike::new("remote_project")
                        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                        .child(
                            h_flex()
                                .gap_2()
                                .max_w_32()
                                .child(
                                    IconWithIndicator::new(
                                        Icon::new(icon).size(IconSize::Small).color(icon_color),
                                        Some(Indicator::dot().color(indicator_color)),
                                    )
                                    .indicator_border_color(Some(
                                        cx.theme().colors().title_bar_background,
                                    ))
                                    .into_any_element(),
                                )
                                .child(Label::new(nickname).size(LabelSize::Small).truncate()),
                        ),
                    move |_window, cx| {
                        Tooltip::with_meta(
                            tooltip_title,
                            Some(&OpenRemote::default()),
                            meta.clone(),
                            cx,
                        )
                    },
                )
                .anchor(gpui::Anchor::TopLeft)
                .into_any_element(),
        )
    }

    pub fn render_restricted_mode(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has_restricted_worktrees =
            TrustedWorktrees::has_restricted_worktrees(&self.project.read(cx).worktree_store(), cx);
        if !has_restricted_worktrees {
            return None;
        }

        let button = Button::new("restricted_mode_trigger", "Restricted Mode")
            .style(ButtonStyle::Tinted(TintColor::Warning))
            .label_size(LabelSize::Small)
            .color(Color::Warning)
            .start_icon(
                Icon::new(IconName::Warning)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .tooltip(|_, cx| {
                Tooltip::with_meta(
                    "You're in Restricted Mode",
                    Some(&ToggleWorktreeSecurity),
                    "Mark this project as trusted and unlock all features",
                    cx,
                )
            })
            .on_click({
                cx.listener(move |this, _, window, cx| {
                    this.workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_worktree_trust_security_modal(true, window, cx)
                        })
                        .log_err();
                })
            });

        if ui::utils::MACOS_SDK_26_OR_LATER {
            // Make up for Tahoe's traffic light buttons having less spacing around them
            Some(div().child(button).ml_0p5().into_any_element())
        } else {
            Some(button.into_any_element())
        }
    }

    pub fn render_project_host(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.project.read(cx).is_via_remote_server() {
            return self.render_remote_project_connection(cx);
        }

        if self.project.read(cx).is_disconnected(cx) {
            return Some(
                Button::new("disconnected", "Disconnected")
                    .disabled(true)
                    .color(Color::Disabled)
                    .label_size(LabelSize::Small)
                    .into_any_element(),
            );
        }

        let host = self.project.read(cx).host()?;
        let host_user = self.user_store.read(cx).get_cached_user(host.user_id)?;
        let participant_index = self
            .user_store
            .read(cx)
            .participant_indices()
            .get(&host_user.legacy_id)?;

        Some(
            Button::new("project_owner_trigger", host_user.username.clone())
                .color(Color::Player(participant_index.0))
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .tooltip(move |_, cx| {
                    let tooltip_title = format!(
                        "{} is sharing this project. Click to follow.",
                        host_user.username
                    );

                    Tooltip::with_meta(tooltip_title, None, "Click to Follow", cx)
                })
                .on_click({
                    let host_peer_id = host.peer_id;
                    cx.listener(move |this, _, window, cx| {
                        this.workspace
                            .update(cx, |workspace, cx| {
                                workspace.follow(host_peer_id, window, cx);
                            })
                            .log_err();
                    })
                })
                .into_any_element(),
        )
    }

    fn render_project_name(
        &self,
        name: Option<SharedString>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let workspace = self.workspace.clone();

        let is_project_selected = name.is_some();

        let display_name = if let Some(ref name) = name {
            util::truncate_and_trailoff(name, MAX_PROJECT_NAME_LENGTH)
        } else {
            "Open Recent Project".to_string()
        };

        let is_sidebar_open = self
            .multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| mw.read(cx).sidebar_open())
            .unwrap_or(false)
            && PlatformTitleBar::is_multi_workspace_enabled(cx);

        let is_threads_list_view_active = self
            .multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| mw.read(cx).is_threads_list_view_active(cx))
            .unwrap_or(false);

        if is_sidebar_open && is_threads_list_view_active {
            return self
                .render_recent_projects_popover(display_name, is_project_selected, cx)
                .into_any_element();
        }

        let focus_handle = workspace
            .upgrade()
            .map(|w| w.read(cx).focus_handle(cx))
            .unwrap_or_else(|| cx.focus_handle());

        let window_project_groups: Vec<_> = self
            .multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| mw.read(cx).project_group_keys())
            .unwrap_or_default();

        PopoverMenu::new("recent-projects-menu")
            .menu(move |window, cx| {
                Some(recent_projects::RecentProjects::popover(
                    workspace.clone(),
                    window_project_groups.clone(),
                    None,
                    focus_handle.clone(),
                    window,
                    cx,
                ))
            })
            .trigger_with_tooltip(
                Button::new("project_name_trigger", display_name)
                    .size(ButtonSize::Compact)
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .when(self.worktree_count(cx) > 1, |this| {
                        this.end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .when(!is_project_selected, |s| s.color(Color::Muted)),
                move |_window, cx| {
                    Tooltip::for_action("Recent Projects", &zed_actions::OpenRecent::default(), cx)
                },
            )
            .anchor(gpui::Anchor::TopLeft)
            .into_any_element()
    }

    fn render_recent_projects_popover(
        &self,
        display_name: String,
        is_project_selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let workspace = self.workspace.clone();

        let focus_handle = workspace
            .upgrade()
            .map(|w| w.read(cx).focus_handle(cx))
            .unwrap_or_else(|| cx.focus_handle());

        let window_project_groups: Vec<_> = self
            .multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| mw.read(cx).project_group_keys())
            .unwrap_or_default();

        PopoverMenu::new("sidebar-title-recent-projects-menu")
            .menu(move |window, cx| {
                Some(recent_projects::RecentProjects::popover(
                    workspace.clone(),
                    window_project_groups.clone(),
                    None,
                    focus_handle.clone(),
                    window,
                    cx,
                ))
            })
            .trigger_with_tooltip(
                Button::new("project_name_trigger", display_name)
                    .size(ButtonSize::Compact)
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .when(self.worktree_count(cx) > 1, |this| {
                        this.end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .when(!is_project_selected, |s| s.color(Color::Muted)),
                move |_window, cx| {
                    Tooltip::for_action("Recent Projects", &zed_actions::OpenRecent::default(), cx)
                },
            )
            .anchor(gpui::Anchor::TopLeft)
    }

    fn render_worktree_and_branch(
        &self,
        repository: Entity<project::git_store::Repository>,
        linked_worktree_name: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let workspace = self.workspace.upgrade()?;

        let (branch_name, icon_info) = {
            let repo = repository.read(cx);

            let branch_name = repo
                .branch
                .as_ref()
                .map(|branch| branch.name())
                .map(|name| util::truncate_and_trailoff(name, MAX_BRANCH_NAME_LENGTH))
                .or_else(|| {
                    repo.head_commit.as_ref().map(|commit| {
                        commit
                            .sha
                            .chars()
                            .take(MAX_SHORT_SHA_LENGTH)
                            .collect::<String>()
                    })
                });

            let status = repo.status_summary();
            let tracked = status.index + status.worktree;
            let icon_info = if status.conflict > 0 {
                (IconName::Warning, Color::VersionControlConflict)
            } else if tracked.modified > 0 {
                (IconName::SquareDot, Color::VersionControlModified)
            } else if tracked.added > 0 || status.untracked > 0 {
                (IconName::SquarePlus, Color::VersionControlAdded)
            } else if tracked.deleted > 0 {
                (IconName::SquareMinus, Color::VersionControlDeleted)
            } else {
                (IconName::GitBranch, Color::Muted)
            };

            (branch_name, icon_info)
        };
        let branch_name = branch_name?;

        let settings = TitleBarSettings::get_global(cx);
        let effective_repository = Some(repository);

        // UNSURFACED (upstream/main). Theirs kept a separate worktree-picker button next to
        // the branch picker and refined both:
        //   * `settings.show_worktree_name.then(|| ...)` gating the worktree button;
        //   * `if worktree_button.is_none() && branch_picker.is_none() { return None; }`
        //     plus `let show_separator = worktree_button.is_some() && branch_picker.is_some();`;
        //   * `settings.show_branch_name.then(|| ...)` gating the branch picker;
        //   * `git_ui_core::build_branch_picker(...)` as the branch menu body.
        // Our title bar collapses both entry points into the single "Git Switcher" button
        // below, whose `git_ui::git_picker::popover(..., GitPickerTab::Branches, ...)` already
        // covers worktrees and stashes through its tabs -- so the worktree button has no
        // surface here. Restoring it also needs `use git_ui_core::worktree_picker::WorktreePicker;`
        // back. `git_ui_core::build_branch_picker` stays in the tree, compiled, just unreferenced.

        Some(
            PopoverMenu::new("branch-menu")
                .menu(move |window, cx| {
                    Some(git_ui::git_picker::popover(
                        workspace.downgrade(),
                        effective_repository.clone(),
                        git_ui::git_picker::GitPickerTab::Branches,
                        gpui::rems(34.),
                        window,
                        cx,
                    ))
                })
                .trigger_with_tooltip(
                    ButtonLike::new("project_branch_trigger")
                        .size(ButtonSize::Compact)
                        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                        .tab_index(0isize)
                        .child(
                            h_flex()
                                .gap_0p5()
                                .when(settings.show_branch_status_icon, |this| {
                                    let (icon, icon_color) = icon_info;
                                    this.child(
                                        Icon::new(icon).size(IconSize::Small).color(icon_color),
                                    )
                                })
                                .when_some(linked_worktree_name.as_ref(), |this, worktree_name| {
                                    this.child(
                                        Label::new(worktree_name)
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    )
                                    .child(
                                        Label::new("/").size(LabelSize::Small).color(
                                            Color::Custom(
                                                cx.theme().colors().text_muted.opacity(0.4),
                                            ),
                                        ),
                                    )
                                })
                                .child(
                                    Label::new(branch_name)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                        ),
                    move |_window, cx| {
                        Tooltip::with_meta(
                            "Git Switcher",
                            Some(&zed_actions::git::Branch),
                            "Worktrees, Branches, and Stashes",
                            cx,
                        )
                    },
                )
                .anchor(gpui::Anchor::TopLeft),
        )
    }

    fn active_call_changed(&mut self, cx: &mut Context<Self>) {
        self.observe_diagnostics(cx);
        cx.notify();
    }

    fn observe_diagnostics(&mut self, cx: &mut Context<Self>) {
        let diagnostics = ActiveCall::global(cx)
            .read(cx)
            .room()
            .and_then(|room| room.read(cx).diagnostics().cloned());

        if let Some(diagnostics) = diagnostics {
            self._diagnostics_subscription = Some(cx.observe(&diagnostics, |_, _, cx| cx.notify()));
        } else {
            self._diagnostics_subscription = None;
        }
    }

    fn share_project(&mut self, cx: &mut Context<Self>) {
        let active_call = ActiveCall::global(cx);
        let project = self.project.clone();
        active_call
            .update(cx, |call, cx| call.share_project(project, cx))
            .detach_and_log_err(cx);
    }

    fn unshare_project(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let active_call = ActiveCall::global(cx);
        let project = self.project.clone();
        active_call
            .update(cx, |call, cx| call.unshare_project(project, cx))
            .log_err();
    }

    fn render_connection_status(
        &self,
        status: &client::Status,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match status {
            client::Status::ConnectionError
            | client::Status::ConnectionLost
            | client::Status::Reauthenticating
            | client::Status::Reconnecting
            | client::Status::ReconnectionError { .. } => Some(
                div()
                    .id("disconnected")
                    .child(Icon::new(IconName::Disconnected).size(IconSize::Small))
                    .tooltip(Tooltip::text("Disconnected"))
                    .into_any_element(),
            ),
            client::Status::UpgradeRequired => {
                let auto_updater = auto_update::AutoUpdater::get(cx);
                let label = match auto_updater.map(|auto_update| auto_update.read(cx).status()) {
                    Some(AutoUpdateStatus::Updated { .. }) => "Please restart Zed to Collaborate",
                    Some(AutoUpdateStatus::Installing { .. })
                    | Some(AutoUpdateStatus::Downloading { .. })
                    | Some(AutoUpdateStatus::Checking) => "Updating...",
                    Some(AutoUpdateStatus::Idle)
                    | Some(AutoUpdateStatus::Errored { .. })
                    | None => "Please update Zed to Collaborate",
                };

                Some(
                    Button::new("connection-status", label)
                        .label_size(LabelSize::Small)
                        .on_click(|_, window, cx| {
                            if let Some(auto_updater) = auto_update::AutoUpdater::get(cx)
                                && auto_updater.read(cx).status().is_updated()
                            {
                                workspace::reload(cx);
                                return;
                            }
                            auto_update::check(&Default::default(), window, cx);
                        })
                        .into_any_element(),
                )
            }
            _ => None,
        }
    }

    pub fn render_sign_in_button(&mut self, _: &mut Context<Self>) -> Button {
        let client = self.client.clone();
        let workspace = self.workspace.clone();
        Button::new("sign_in", "Sign In")
            .label_size(LabelSize::Small)
            .tab_index(0isize)
            .on_click(move |_, window, cx| {
                let client = client.clone();
                let workspace = workspace.clone();
                window
                    .spawn(cx, async move |mut cx| {
                        client
                            .sign_in_with_optional_connect(true, cx)
                            .await
                            .notify_workspace_async_err(workspace, &mut cx);
                    })
                    .detach();
            })
    }

    pub fn render_user_menu_button(&mut self, cx: &mut Context<Self>) -> impl Element {
        let show_update_button = self.update_version.read(cx).show_update_in_menu_bar();

        let user_store = self.user_store.clone();
        let workspace = self.workspace.clone();
        let user = user_store.read(cx).current_user();

        let user_avatar = user.as_ref().map(|u| u.avatar_uri.clone());
        let username = user.as_ref().map(|u| u.username.clone());

        let is_signed_in = user.is_some();

        let current_organization = user_store.read(cx).current_organization();
        let business_organization = current_organization
            .as_ref()
            .filter(|organization| !organization.is_personal);
        let organizations: Vec<_> = user_store
            .read(cx)
            .organizations()
            .iter()
            .map(|organization| {
                let plan = user_store.read(cx).plan_for_organization(&organization.id);
                (organization.clone(), plan)
            })
            .collect();

        let show_user_picture = TitleBarSettings::get_global(cx).show_user_picture;

        let trigger = if is_signed_in && show_user_picture {
            let avatar = user_avatar.map(|avatar| Avatar::new(avatar)).map(|avatar| {
                if show_update_button {
                    avatar.indicator(
                        div()
                            .absolute()
                            .bottom_0()
                            .right_0()
                            .child(Indicator::dot().color(Color::Accent)),
                    )
                } else {
                    avatar
                }
            });

            ButtonLike::new("user-menu")
                .aria_label("User menu")
                .tab_index(0isize)
                .child(
                    h_flex()
                        .when_some(business_organization, |this, organization| {
                            this.gap_2()
                                .child(Label::new(&organization.name).size(LabelSize::Small))
                        })
                        .children(avatar),
                )
        } else {
            ButtonLike::new("user-menu")
                .aria_label("User menu")
                .tab_index(0isize)
                .child(Icon::new(IconName::ChevronDown).size(IconSize::Small))
        };

        PopoverMenu::new("user-menu")
            .trigger(trigger)
            .menu(move |window, cx| {
                let username = username.clone();
                let current_organization = current_organization.clone();
                let organizations = organizations.clone();
                let user_store = user_store.clone();
                let workspace = workspace.clone();

                let _ai_enabled = !project::DisableAiSettings::get_global(cx).disable_ai;
                let current_layout = AgentSettings::get_layout(cx);
                let _is_editor = matches!(current_layout, WindowLayout::Editor(_));
                let _is_agent = matches!(current_layout, WindowLayout::Agent(_));
                let _is_custom = matches!(current_layout, WindowLayout::Custom(_));

                ContextMenu::build(window, cx, |menu, _, _cx| {
                    menu.when(is_signed_in, |this| {
                        let username = username.clone();
                        this.custom_entry(
                            move |_window, _cx| {
                                let username = username.clone().unwrap_or_default();

                                h_flex()
                                    .w_full()
                                    .justify_between()
                                    .child(Label::new(username))
                                    .into_any_element()
                            },
                            move |_, cx| {
                                cx.open_url(&zed_urls::account_url(cx));
                            },
                        )
                        .separator()
                    })
                    .when(show_update_button, |this| {
                        this.custom_entry(
                            move |_window, _cx| {
                                h_flex()
                                    .w_full()
                                    .gap_1()
                                    .justify_between()
                                    .child(Label::new("Restart to update Zed").color(Color::Accent))
                                    .child(
                                        Icon::new(IconName::Download)
                                            .size(IconSize::Small)
                                            .color(Color::Accent),
                                    )
                                    .into_any_element()
                            },
                            move |_, cx| {
                                workspace::reload(cx);
                            },
                        )
                        .separator()
                    })
                    .when(is_signed_in, |this| {
                        let mut this = this.header("Organization");

                        for (organization, plan) in &organizations {
                            let organization = organization.clone();
                            let plan = *plan;

                            let is_current =
                                current_organization
                                    .as_ref()
                                    .is_some_and(|current_organization| {
                                        current_organization.id == organization.id
                                    });

                            this = this.custom_entry(
                                {
                                    let organization = organization.clone();
                                    move |_window, _cx| {
                                        h_flex()
                                            .w_full()
                                            .gap_4()
                                            .justify_between()
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .child(Label::new(&organization.name))
                                                    .when(is_current, |this| {
                                                        this.child(
                                                            Icon::new(IconName::Check)
                                                                .color(Color::Accent),
                                                        )
                                                    }),
                                            )
                                            .children(plan.map(|plan| PlanChip::new(plan)))
                                            .into_any_element()
                                    }
                                },
                                {
                                    let user_store = user_store.clone();
                                    let workspace = workspace.clone();
                                    move |window, cx| {
                                        let task = user_store.update(cx, |user_store, cx| {
                                            user_store
                                                .set_current_organization(organization.clone(), cx)
                                        });
                                        task.detach_and_notify_err(workspace.clone(), window, cx);
                                    }
                                },
                            );
                        }

                        this.separator()
                    })
                    .action("Keymap", Box::new(zed_actions::OpenKeymap))
                    .action(
                        "Themes…",
                        zed_actions::theme_selector::Toggle::default().boxed_clone(),
                    )
                    .action(
                        "Icon Themes…",
                        zed_actions::icon_theme_selector::Toggle::default().boxed_clone(),
                    )
                    .action(
                        "Extensions",
                        zed_actions::Extensions::default().boxed_clone(),
                    )
                    // .when(ai_enabled, |menu| {
                    //     menu.separator()
                    //         .submenu("Panel Layout", move |menu, _window, _cx| {
                    //             menu.toggleable_entry(
                    //                 "Classic",
                    //                 is_editor,
                    //                 IconPosition::Start,
                    //                 Some(UseClassicLayout.boxed_clone()),
                    //                 move |window, cx| {
                    //                     window.dispatch_action(UseClassicLayout.boxed_clone(), cx);
                    //                 },
                    //             )
                    //             .toggleable_entry(
                    //                 "Agentic",
                    //                 is_agent,
                    //                 IconPosition::Start,
                    //                 Some(UseAgenticLayout.boxed_clone()),
                    //                 move |window, cx| {
                    //                     window.dispatch_action(UseAgenticLayout.boxed_clone(), cx);
                    //                 },
                    //             )
                    //             .when(is_custom, |menu| {
                    //                 menu.item(
                    //                     ContextMenuEntry::new("Custom")
                    //                         .toggleable(IconPosition::Start, true)
                    //                         .disabled(true),
                    //                 )
                    //             })
                    //         })
                    // })
                    .when(is_signed_in, |this| {
                        this.separator()
                            .action("Sign Out", client::SignOut.boxed_clone())
                    })
                })
                .into()
            })
            .anchor(Anchor::TopRight)
    }
}

fn delta_checkout_identity<'a>(
    worktree_paths: &'a WorktreePaths,
    folder_path: &Path,
    path_style: PathStyle,
) -> Option<(&'a Path, SharedString)> {
    let clone = worktree_paths.delta_clone(folder_path)?;
    let worktree_name = delta_checkout_short_name(clone, folder_path, path_style)?;
    let (source_path, _) = worktree_paths
        .ordered_pairs()
        .find(|(_, folder)| folder.as_path() == folder_path)?;
    Some((source_path, worktree_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::Fs as _;
    use gpui::{
        AnyWindowHandle, Empty, EntityId, SystemWindowTab, SystemWindowTabController,
        TestAppContext, VisualTestContext,
    };
    use platform_title_bar::SidebarWindowControls;
    use settings::{SidebarSide, TitleBarVisibility};

    #[gpui::test]
    async fn test_title_bar_visibility(cx: &mut TestAppContext) {
        let (workspace, cx) = init_test(TitleBarVisibility::Never, cx).await;
        assert_eq!(chrome(&workspace, cx), Chrome::HIDDEN);

        set_visibility(Some(TitleBarVisibility::Always), cx);
        assert_eq!(chrome(&workspace, cx), Chrome::SHOWN);
        let title_bar = title_bar_id(&workspace, cx);

        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.title_bar.get_or_insert_default().show_menus = Some(true);
            });
        });
        cx.run_until_parked();
        assert_eq!(title_bar_id(&workspace, cx), title_bar);

        toggle_fullscreen(&workspace, cx);
        assert_eq!(
            chrome(&workspace, cx),
            Chrome {
                title_bar: true,
                ..Chrome::HIDDEN
            }
        );

        set_visibility(Some(TitleBarVisibility::HideInFullScreen), cx);
        assert_eq!(chrome(&workspace, cx), Chrome::HIDDEN);

        toggle_fullscreen(&workspace, cx);
        assert_eq!(chrome(&workspace, cx), Chrome::SHOWN);

        toggle_fullscreen(&workspace, cx);
        assert_eq!(chrome(&workspace, cx), Chrome::HIDDEN);

        toggle_fullscreen(&workspace, cx);
        set_visibility(Some(TitleBarVisibility::Never), cx);
        assert_eq!(chrome(&workspace, cx), Chrome::HIDDEN);

        set_visibility(None, cx);
        assert_eq!(chrome(&workspace, cx), Chrome::SHOWN);
    }

    #[gpui::test]
    async fn test_window_tabs_stay_mounted_without_title_bar(cx: &mut TestAppContext) {
        let other_window = cx.add_window(|_, _| Empty);
        let (workspace, cx) = init_test(TitleBarVisibility::Never, cx).await;
        workspace.update_in(cx, |_, window, cx| {
            let workspace_window = window.window_handle();
            SystemWindowTabController::add_tab(
                cx,
                workspace_window.window_id(),
                Vec::from([
                    SystemWindowTab::new(SharedString::from("workspace"), workspace_window),
                    SystemWindowTab::new(
                        SharedString::from("other"),
                        AnyWindowHandle::from(other_window),
                    ),
                ]),
            );
            SystemWindowTabController::set_visible(cx, true);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(chrome(&workspace, cx), Chrome::HIDDEN);
        assert!(window_tabs_mounted(cx));

        set_visibility(Some(TitleBarVisibility::HideInFullScreen), cx);
        assert_eq!(chrome(&workspace, cx), Chrome::SHOWN);
        assert!(window_tabs_mounted(cx));

        toggle_fullscreen(&workspace, cx);
        assert_eq!(chrome(&workspace, cx), Chrome::HIDDEN);
        assert!(window_tabs_mounted(cx));
    }

    #[derive(Debug, PartialEq)]
    struct Chrome {
        title_bar: bool,
        left_sidebar: SidebarWindowControls,
        right_sidebar: SidebarWindowControls,
    }

    impl Chrome {
        const SHOWN: Self = Self {
            title_bar: true,
            left_sidebar: SidebarWindowControls {
                traffic_lights: cfg!(target_os = "macos"),
                left: !cfg!(target_os = "macos"),
                right: false,
            },
            right_sidebar: SidebarWindowControls {
                traffic_lights: false,
                left: false,
                right: !cfg!(target_os = "macos"),
            },
        };
        const HIDDEN: Self = Self {
            title_bar: false,
            left_sidebar: NO_WINDOW_CONTROLS,
            right_sidebar: NO_WINDOW_CONTROLS,
        };
    }

    const NO_WINDOW_CONTROLS: SidebarWindowControls = SidebarWindowControls {
        traffic_lights: false,
        left: false,
        right: false,
    };

    #[gpui::test]
    async fn test_delta_checkout_identity(cx: &mut TestAppContext) {
        let (_workspace, cx) = init_test(TitleBarVisibility::Always, cx).await;
        let fs = fs::FakeFs::new(cx.executor());
        let source = Path::new(util::path!("/repo"));
        let clone = Path::new(util::path!("/store/clones/thread-alpha/repo.git"));
        let checkout = Path::new(util::path!("/store/worktrees/thread-alpha/repo"));
        let source_objects = source.join(".git").join("objects");
        for directory in [
            source_objects.clone(),
            clone.join("delta"),
            clone.join("objects").join("info"),
            checkout.to_path_buf(),
        ] {
            fs.create_dir(&directory).await.unwrap();
        }
        for (file, content) in [
            (
                source.join(".git").join("HEAD"),
                "ref: refs/heads/main\n".to_string(),
            ),
            (clone.join("HEAD"), "ref: refs/heads/feature\n".to_string()),
            (clone.join("delta").join("copy-baseline"), String::new()),
            (
                clone.join("objects").join("info").join("alternates"),
                format!("{}\n", source_objects.display()),
            ),
            (
                checkout.join(".git"),
                format!("gitdir: {}\n", clone.display()),
            ),
        ] {
            fs.insert_file(file, content.into_bytes()).await;
        }
        let project = Project::test(fs, [source, checkout], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;

        let identities = project.read_with(cx, |project, cx| {
            let worktree_paths = project.worktree_paths(cx);
            [source, checkout].map(|folder_path| {
                delta_checkout_identity(&worktree_paths, folder_path, PathStyle::local())
                    .map(|(source_path, worktree_name)| (source_path.to_path_buf(), worktree_name))
            })
        });
        assert_eq!(
            identities,
            [
                None,
                Some((source.to_path_buf(), SharedString::from("thread-alpha")))
            ]
        );
    }

    async fn init_test(
        visibility: TitleBarVisibility,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, &mut VisualTestContext) {
        cx.update(|cx| {
            let mut settings = SettingsStore::test(cx);
            settings.update_user_settings(cx, |settings| {
                settings.title_bar.get_or_insert_default().show = Some(visibility);
            });
            cx.set_global(settings);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            command_palette_hooks::init(cx);
        });
        let project = Project::test(fs::FakeFs::new(cx.executor()), [], cx).await;
        cx.update(|cx| {
            let project = project.read(cx);
            call::init(project.client(), project.user_store(), cx);
            init(cx);
        });
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        cx.run_until_parked();
        (workspace, cx)
    }

    fn set_visibility(visibility: Option<TitleBarVisibility>, cx: &mut VisualTestContext) {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.title_bar.get_or_insert_default().show = visibility;
            });
        });
        cx.run_until_parked();
    }

    fn toggle_fullscreen(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        workspace.update_in(cx, |_, window, _| window.toggle_fullscreen());
        cx.run_until_parked();
    }

    fn chrome(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Chrome {
        workspace.update_in(cx, |workspace, window, cx| Chrome {
            title_bar: workspace.titlebar_item().is_some(),
            left_sidebar: SidebarWindowControls::new(SidebarSide::Left, window, cx),
            right_sidebar: SidebarWindowControls::new(SidebarSide::Right, window, cx),
        })
    }

    fn title_bar_id(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<EntityId> {
        workspace.read_with(cx, |workspace, _| {
            workspace.titlebar_item().map(|item| item.entity_id())
        })
    }

    fn window_tabs_mounted(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.debug_bounds("system-window-tabs")
            .is_some_and(|bounds| bounds.size.height > px(0.))
    }
}
