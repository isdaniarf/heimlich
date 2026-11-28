use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, TitleBar, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    Action, Anchor, AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, Keystroke, ParentElement as _,
    PathPromptOptions, Render, SharedString, Styled as _, Subscription, WeakEntity, Window, div, px,
};

use crate::actions::{
    CancelQuery, CloseTab, DisconnectConnection, ExportConnections, ExportConnectionsWithPasswords,
    Hide, HideOthers, ImportConnections, Minimize, NewConnection, NewQueryTab, NextTab,
    PreviousTab, Quit, RefreshConnection, RunQuery, SHORTCUTS, SelectTab, ShowShortcuts,
    ToggleGrouping, ToggleSidebar,
};
use crate::model::GroupBy;
use crate::state::{AppEvent, AppState, Status};
use crate::store::Store;
use crate::ui::connection_form::ConnectionForm;
use crate::ui::query_tab::{QueryTab, TabTarget};
use crate::ui::sidebar::{Sidebar, SidebarEvent};

const EXPORT_FILE_NAME: &str = "heimlich-connections.json";

struct TabEntry {
    id: usize,
    view: Entity<QueryTab>,
}

pub struct Workspace {
    app: Entity<AppState>,
    sidebar: Entity<Sidebar>,
    tabs: Vec<TabEntry>,
    active: usize,
    next_tab_id: usize,
    sidebar_visible: bool,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

fn show_notification(note: Notification, window: &mut Window, cx: &mut App) {
    window.push_notification(note.placement(Anchor::BottomRight), cx);
}

fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn write_export(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
}

impl Workspace {
    pub fn new(store: Store, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app = cx.new(|cx| AppState::new(store, cx));
        let sidebar = cx.new(|cx| Sidebar::new(app.clone(), window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&sidebar, window, Self::on_sidebar_event),
            cx.subscribe_in(&app, window, Self::on_app_event),
        ];
        if let Some(error) = app.read(cx).load_error() {
            show_notification(Notification::error(error), window, cx);
        }
        Self {
            app,
            sidebar,
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 0,
            sidebar_visible: true,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    pub fn register_actions(window: AnyWindowHandle, workspace: &Entity<Self>, cx: &mut App) {
        fn bind<A: Action + Clone>(
            cx: &mut App,
            window: AnyWindowHandle,
            workspace: WeakEntity<Workspace>,
            handler: fn(&mut Workspace, &A, &mut Window, &mut Context<Workspace>),
        ) {
            cx.on_action(move |action: &A, cx| {
                let workspace = workspace.clone();
                let action = action.clone();
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| {
                            handler(workspace, &action, window, cx)
                        });
                    });
                });
            });
        }
        let weak = workspace.downgrade();
        bind(cx, window, weak.clone(), Self::new_connection);
        bind(cx, window, weak.clone(), Self::new_query_tab);
        bind(cx, window, weak.clone(), Self::close_active_tab);
        bind(cx, window, weak.clone(), Self::next_tab);
        bind(cx, window, weak.clone(), Self::previous_tab);
        bind(cx, window, weak.clone(), Self::select_tab);
        bind(cx, window, weak.clone(), Self::toggle_sidebar);
        bind(cx, window, weak.clone(), Self::toggle_grouping);
        bind(cx, window, weak.clone(), Self::run_query);
        bind(cx, window, weak.clone(), Self::cancel_query);
        bind(cx, window, weak.clone(), Self::refresh_connection);
        bind(cx, window, weak.clone(), Self::disconnect_connection);
        bind(cx, window, weak.clone(), Self::import_connections);
        bind(cx, window, weak.clone(), Self::export_connections);
        bind(cx, window, weak.clone(), Self::export_connections_with_passwords);
        bind(cx, window, weak.clone(), Self::show_shortcuts);
        bind(cx, window, weak, Self::minimize);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    }

    fn notify_user(&self, text: impl Into<SharedString>, error: bool, window: &mut Window, cx: &mut App) {
        let text = text.into();
        let note = if error {
            Notification::error(text)
        } else {
            Notification::success(text)
        };
        show_notification(note, window, cx);
    }

    fn connection_name(&self, conn_id: &str, cx: &App) -> SharedString {
        self.app
            .read(cx)
            .connection(conn_id)
            .map(|config| SharedString::from(config.name.clone()))
            .unwrap_or_else(|| "the database".into())
    }

    fn active_connection(&self, cx: &App) -> Option<String> {
        match self.tabs.get(self.active) {
            Some(tab) => Some(tab.view.read(cx).conn_id().to_string()),
            None => self.sidebar.read(cx).selected_connection(cx),
        }
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.active = index;
        self.tabs[index]
            .view
            .update(cx, |tab, cx| tab.focus_input(window, cx));
        cx.notify();
    }

    fn open_tab(&mut self, conn_id: &str, target: TabTarget, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.app.read(cx).connection(conn_id).map(|config| config.kind) else {
            return;
        };
        let app = self.app.clone();
        let conn_id = conn_id.to_string();
        let view = cx.new(|cx| QueryTab::new(app, conn_id, kind, target, window, cx));
        self.tabs.push(TabEntry {
            id: self.next_tab_id,
            view,
        });
        self.next_tab_id += 1;
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        tab.view.update(cx, |tab, cx| tab.cancel(cx));
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if self.tabs.is_empty() {
            self.focus_handle.focus(window, cx);
        } else {
            self.activate(self.active, window, cx);
        }
        cx.notify();
    }

    fn open_object(
        &mut self,
        conn_id: &str,
        namespace: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.tabs.iter().position(|tab| {
            let tab = tab.view.read(cx);
            tab.conn_id() == conn_id && tab.shows_object(namespace, name, cx)
        });
        if let Some(index) = existing {
            self.activate(index, window, cx);
            return;
        }
        let reusable = self.tabs.get(self.active).filter(|tab| {
            let tab = tab.view.read(cx);
            tab.conn_id() == conn_id && tab.is_pristine(cx)
        });
        if let Some(tab) = reusable {
            tab.view
                .update(cx, |tab, cx| tab.open_object(namespace, name, window, cx));
            cx.notify();
            return;
        }
        let target = TabTarget::Object {
            namespace: namespace.to_string(),
            name: name.to_string(),
        };
        self.open_tab(conn_id, target, window, cx);
    }

    fn on_sidebar_event(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::NewConnection => ConnectionForm::open(self.app.clone(), None, window, cx),
            SidebarEvent::OpenConnection(conn_id) => {
                self.app.update(cx, |app, cx| app.connect(conn_id, cx));
                let belongs = |tab: &TabEntry| tab.view.read(cx).conn_id() == conn_id;
                if self.tabs.get(self.active).is_some_and(belongs) {
                    return;
                }
                match self.tabs.iter().position(belongs) {
                    Some(index) => self.activate(index, window, cx),
                    None => self.open_tab(conn_id, TabTarget::Blank, window, cx),
                }
            }
            SidebarEvent::NewQueryTab(conn_id) => {
                self.app.update(cx, |app, cx| app.connect(conn_id, cx));
                self.open_tab(conn_id, TabTarget::Blank, window, cx);
            }
            SidebarEvent::OpenObject {
                conn_id,
                namespace,
                name,
            } => self.open_object(conn_id, namespace, name, window, cx),
            SidebarEvent::Edit(conn_id) => {
                ConnectionForm::open(self.app.clone(), Some(conn_id.clone()), window, cx)
            }
            SidebarEvent::Delete(conn_id) => self.confirm_delete(conn_id, window, cx),
        }
    }

    fn confirm_delete(&mut self, conn_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.connection_name(conn_id, cx);
        let app = self.app.clone();
        let conn_id = conn_id.to_string();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let app = app.clone();
            let conn_id = conn_id.clone();
            alert
                .title(format!("Delete “{name}”?"))
                .description("Heimlich removes the connection and its stored password. The database does not change.")
                .confirm()
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    app.update(cx, |app, cx| app.delete_connection(&conn_id, cx));
                    true
                })
        });
    }

    fn on_app_event(
        &mut self,
        app: &Entity<AppState>,
        event: &AppEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AppEvent::Notice { text, error } => self.notify_user(text.clone(), *error, window, cx),
            AppEvent::ConnectionLost(conn_id) => {
                if matches!(app.read(cx).status(conn_id), Status::Reconnecting { .. }) {
                    let name = self.connection_name(conn_id, cx);
                    show_notification(
                        Notification::warning(format!(
                            "The connection to {name} is lost. Heimlich tries to reconnect."
                        )),
                        window,
                        cx,
                    );
                }
            }
            AppEvent::Reconnected(conn_id) => {
                let name = self.connection_name(conn_id, cx);
                self.notify_user(format!("The connection to {name} is open again."), false, window, cx);
            }
            AppEvent::ConnectionsChanged => {
                let app = app.read(cx);
                let mut index = 0;
                let mut removed = false;
                while index < self.tabs.len() {
                    let conn_id = self.tabs[index].view.read(cx).conn_id().to_string();
                    if app.connection(&conn_id).is_none() {
                        self.tabs.remove(index);
                        removed = true;
                        if self.active > index {
                            self.active -= 1;
                        }
                    } else {
                        index += 1;
                    }
                }
                if removed {
                    self.active = self.active.min(self.tabs.len().saturating_sub(1));
                }
            }
            AppEvent::SessionChanged(_) => {}
        }
        cx.notify();
    }

    fn new_connection(&mut self, _: &NewConnection, window: &mut Window, cx: &mut Context<Self>) {
        ConnectionForm::open(self.app.clone(), None, window, cx);
    }

    fn new_query_tab(&mut self, _: &NewQueryTab, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_connection(cx) {
            Some(conn_id) => {
                self.app.update(cx, |app, cx| app.connect(&conn_id, cx));
                self.open_tab(&conn_id, TabTarget::Blank, window, cx);
            }
            None => self.notify_user("Select a connection in the sidebar first.", true, window, cx),
        }
    }

    fn close_active_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            window.close_dialog(cx);
            return;
        }
        if self.tabs.is_empty() {
            window.remove_window();
            return;
        }
        self.close_tab(self.active, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate((self.active + 1) % self.tabs.len(), window, cx);
        }
    }

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            let count = self.tabs.len();
            self.activate((self.active + count - 1) % count, window, cx);
        }
    }

    fn select_tab(&mut self, action: &SelectTab, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(action.0, window, cx);
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
    }

    fn toggle_grouping(&mut self, _: &ToggleGrouping, _: &mut Window, cx: &mut Context<Self>) {
        self.app.update(cx, |app, cx| {
            let next = match app.group_by() {
                GroupBy::Kind => GroupBy::Category,
                GroupBy::Category => GroupBy::Kind,
            };
            app.set_group_by(next, cx);
        });
    }

    fn run_query(&mut self, _: &RunQuery, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active) {
            tab.view.update(cx, |tab, cx| tab.run(window, cx));
        }
    }

    fn cancel_query(&mut self, _: &CancelQuery, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active) {
            tab.view.update(cx, |tab, cx| tab.cancel(cx));
        }
    }

    fn refresh_connection(&mut self, _: &RefreshConnection, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(conn_id) = self.active_connection(cx) {
            self.app
                .update(cx, |app, cx| app.refresh_namespaces(&conn_id, cx));
        }
    }

    fn disconnect_connection(
        &mut self,
        _: &DisconnectConnection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(conn_id) = self.active_connection(cx) {
            self.app.update(cx, |app, cx| app.disconnect(&conn_id, cx));
        }
    }

    fn minimize(&mut self, _: &Minimize, window: &mut Window, _: &mut Context<Self>) {
        window.minimize_window();
    }

    fn import_connections(&mut self, _: &ImportConnections, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.import_file(path, window, cx))
                .ok();
        })
        .detach();
    }

    pub fn import_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let text = cx
                .background_spawn(async move { std::fs::read_to_string(&path) })
                .await;
            this.update_in(cx, |this, window, cx| {
                let result = match text {
                    Ok(text) => this.app.update(cx, |app, cx| app.import(&text, cx)),
                    Err(error) => Err(error.into()),
                };
                match result {
                    Ok(summary) => {
                        let mut text = format!("Imported {}.", counted(summary.imported, "connection"));
                        if summary.skipped > 0 {
                            text.push_str(&format!(" Skipped {}.", counted(summary.skipped, "duplicate")));
                        }
                        this.notify_user(text, false, window, cx);
                    }
                    Err(error) => {
                        this.notify_user(format!("The import failed. {error:#}"), true, window, cx)
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn export_connections(&mut self, _: &ExportConnections, window: &mut Window, cx: &mut Context<Self>) {
        self.export(false, window, cx);
    }

    fn export_connections_with_passwords(
        &mut self,
        _: &ExportConnectionsWithPasswords,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let workspace = workspace.clone();
            alert
                .title("Export passwords as plain text?")
                .description("The export file will contain each password in a form that any person can read. Keep the file in a safe location.")
                .confirm()
                .ok_text("Export")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| workspace.export(true, window, cx));
                    true
                })
        });
    }

    fn export(&mut self, include_passwords: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.read(cx).connections().is_empty() {
            self.notify_user("There are no connections to export.", true, window, cx);
            return;
        }
        let directory = dirs::document_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        let path = cx.prompt_for_new_path(&directory, Some(EXPORT_FILE_NAME));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.export_file(&path, include_passwords, window, cx)
            })
            .ok();
        })
        .detach();
    }

    pub fn export_file(
        &mut self,
        path: &Path,
        include_passwords: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self
            .app
            .read(cx)
            .export(include_passwords)
            .and_then(|text| Ok(write_export(path, &text)?));
        match result {
            Ok(()) => {
                let count = self.app.read(cx).connections().len();
                let file = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let text = format!("Exported {} to {file}.", counted(count, "connection"));
                self.notify_user(text, false, window, cx);
            }
            Err(error) => self.notify_user(format!("The export failed. {error:#}"), true, window, cx),
        }
    }

    fn show_shortcuts(&mut self, _: &ShowShortcuts, window: &mut Window, cx: &mut Context<Self>) {
        window.open_dialog(cx, |dialog, _, cx| {
            let border = cx.theme().border;
            dialog.title("Keyboard Shortcuts").w(px(420.)).child(
                v_flex().children(SHORTCUTS.iter().map(|shortcut| {
                    h_flex()
                        .justify_between()
                        .py_1p5()
                        .border_b_1()
                        .border_color(border)
                        .text_sm()
                        .child(shortcut.label)
                        .children(Keystroke::parse(shortcut.keys).ok().map(Kbd::new))
                })),
            )
        });
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let app = self.app.read(cx);
        let tabs: Vec<Tab> = self
            .tabs
            .iter()
            .map(|entry| {
                let view = entry.view.read(cx);
                let connection = app
                    .connection(view.conn_id())
                    .map(|config| config.name.clone())
                    .unwrap_or_default();
                let tab_id = entry.id;
                Tab::new()
                    .label(format!("{} · {connection}", view.title()))
                    .suffix(
                        Button::new(("close-tab", tab_id))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(index) = this.tabs.iter().position(|tab| tab.id == tab_id) {
                                    this.close_tab(index, window, cx);
                                }
                            })),
                    )
            })
            .collect();
        TabBar::new("tabs")
            .w_full()
            .selected_index(self.active)
            .on_click(cx.listener(|this, index: &usize, window, cx| {
                this.activate(*index, window, cx);
            }))
            .children(tabs)
            .into_any_element()
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let hint = |keys: &'static str, label: &'static str| {
            h_flex()
                .gap_3()
                .justify_between()
                .w(px(280.))
                .child(label)
                .children(Keystroke::parse(keys).ok().map(Kbd::new))
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(
                div()
                    .text_xl()
                    .pb_2()
                    .text_color(cx.theme().foreground)
                    .child("Heimlich"),
            )
            .child(div().pb_2().child("Select a connection in the sidebar to open it."))
            .child(hint("cmd-n", "New connection"))
            .child(hint("cmd-t", "New query tab"))
            .child(hint("cmd-b", "Show or hide the sidebar"))
            .child(hint("cmd-/", "All keyboard shortcuts"))
            .into_any_element()
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = match self.tabs.get(self.active) {
            Some(tab) => v_flex()
                .size_full()
                .child(self.render_tabs(cx))
                .child(div().flex_1().min_h_0().child(tab.view.clone()))
                .into_any_element(),
            None => self.render_empty(cx),
        };
        let content = if self.sidebar_visible {
            h_resizable("workspace")
                .child(
                    resizable_panel()
                        .size(px(264.))
                        .size_range(px(180.)..px(560.))
                        .child(self.sidebar.clone()),
                )
                .child(resizable_panel().child(main))
                .into_any_element()
        } else {
            main
        };
        v_flex()
            .id("workspace")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new().child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("toggle-sidebar")
                                .ghost()
                                .xsmall()
                                .icon(Lucide::PanelLeft)
                                .tooltip("Show or hide the sidebar (⌘B)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sidebar_visible = !this.sidebar_visible;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child("Heimlich"),
                        ),
                ),
            )
            .child(div().flex_1().min_h_0().child(content))
    }
}
