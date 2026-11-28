use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tree::{TreeEntry, TreeEvent, TreeItem, TreeState, tree};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, div, px,
};

use crate::actions::key_hint;
use crate::db::ObjectKind;
use crate::model::{DbKind, GroupBy};
use crate::state::{AppEvent, AppState, Status};
use crate::ui::status_dot;

const SEPARATOR: char = '\u{1f}';

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    NewConnection,
    OpenConnection(String),
    NewQueryTab(String),
    OpenObject {
        conn_id: String,
        namespace: String,
        name: String,
    },
    CollectionInfo {
        conn_id: String,
        namespace: String,
        name: String,
    },
    Edit(String),
    Delete(String),
}

#[derive(Clone)]
enum Node {
    Group,
    Connection(String),
    Namespace {
        conn_id: String,
        name: String,
    },
    Object {
        conn_id: String,
        namespace: String,
        name: String,
        kind: ObjectKind,
    },
    Placeholder,
}

pub struct Sidebar {
    app: Entity<AppState>,
    tree: Entity<TreeState>,
    nodes: HashMap<SharedString, Node>,
    expanded: HashSet<SharedString>,
    collapsed_groups: HashSet<SharedString>,
    open_connections: HashSet<String>,
    focus_handle: FocusHandle,
    copy_armed: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

fn node_id(prefix: &str, parts: &[&str]) -> SharedString {
    let mut id = String::from(prefix);
    for part in parts {
        id.push(SEPARATOR);
        id.push_str(part);
    }
    id.into()
}

fn placeholder(parent: &SharedString, label: &'static str, nodes: &mut HashMap<SharedString, Node>) -> TreeItem {
    let id = node_id("p", &[parent.as_ref()]);
    nodes.insert(id.clone(), Node::Placeholder);
    TreeItem::new(id, label).disabled(true)
}

impl Sidebar {
    pub fn new(app: Entity<AppState>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        let subscriptions = vec![
            cx.subscribe(&app, Self::on_app_event),
            cx.subscribe(&tree, Self::on_tree_event),
        ];
        let mut this = Self {
            app,
            tree,
            nodes: HashMap::new(),
            expanded: HashSet::new(),
            collapsed_groups: HashSet::new(),
            open_connections: HashSet::new(),
            focus_handle: cx.focus_handle(),
            copy_armed: false,
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this
    }

    pub fn selected_connection(&self, cx: &gpui_kit::App) -> Option<String> {
        let id = self.tree.read(cx).selected_item()?.id.clone();
        match self.nodes.get(&id)? {
            Node::Connection(conn_id)
            | Node::Namespace { conn_id, .. }
            | Node::Object { conn_id, .. } => Some(conn_id.clone()),
            Node::Group | Node::Placeholder => None,
        }
    }

    pub fn selected_object(&self, cx: &gpui_kit::App) -> Option<(String, String, String)> {
        let id = self.tree.read(cx).selected_item()?.id.clone();
        match self.nodes.get(&id)? {
            Node::Object {
                conn_id,
                namespace,
                name,
                ..
            } => Some((conn_id.clone(), namespace.clone(), name.clone())),
            _ => None,
        }
    }

    pub fn disarm_copy(&mut self) {
        self.copy_armed = false;
    }

    pub fn name_to_copy(&self, window: &Window, cx: &gpui_kit::App) -> Option<SharedString> {
        if !(self.copy_armed || self.focus_handle.contains_focused(window, cx)) {
            return None;
        }
        let item = self.tree.read(cx).selected_item()?;
        Some(item.label.clone())
    }

    fn on_app_event(&mut self, _: Entity<AppState>, event: &AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::ConnectionsChanged | AppEvent::SessionChanged(_) => self.rebuild(cx),
            AppEvent::KeymapChanged => cx.notify(),
            AppEvent::ConnectionLost(_)
            | AppEvent::Reconnected(_)
            | AppEvent::PreferencesChanged
            | AppEvent::Notice { .. } => {}
        }
    }

    fn on_tree_event(&mut self, _: Entity<TreeState>, event: &TreeEvent, cx: &mut Context<Self>) {
        match event {
            TreeEvent::Expanded(id) => match self.nodes.get(id) {
                Some(Node::Group) => {
                    self.collapsed_groups.remove(id);
                }
                Some(Node::Namespace { conn_id, name }) => {
                    self.expanded.insert(id.clone());
                    let (conn_id, name) = (conn_id.clone(), name.clone());
                    self.app
                        .update(cx, |app, cx| app.load_objects(&conn_id, &name, false, cx));
                }
                _ => {
                    self.expanded.insert(id.clone());
                }
            },
            TreeEvent::Collapsed(id) => match self.nodes.get(id) {
                Some(Node::Group) => {
                    self.collapsed_groups.insert(id.clone());
                }
                _ => {
                    self.expanded.remove(id);
                }
            },
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let mut nodes = HashMap::new();
        let mut items = Vec::new();
        let mut pending_loads = Vec::new();
        {
            let app = self.app.read(cx);
            for group in app.groups() {
                let group_id = node_id("g", &[&group.label]);
                nodes.insert(group_id.clone(), Node::Group);
                let mut group_item = TreeItem::new(group_id.clone(), group.label.clone())
                    .expanded(!self.collapsed_groups.contains(&group_id));
                for config in &group.connections {
                    let conn_node = node_id("c", &[&config.id]);
                    nodes.insert(conn_node.clone(), Node::Connection(config.id.clone()));
                    let mut conn_item = TreeItem::new(conn_node.clone(), config.name.clone());
                    if app.status(&config.id).is_open() {
                        if self.open_connections.insert(config.id.clone()) {
                            self.expanded.insert(conn_node.clone());
                        }
                        if !app.namespaces_loaded(&config.id) {
                            conn_item = conn_item.child(placeholder(&conn_node, "Loading…", &mut nodes));
                        } else if app.namespaces(&config.id).is_empty() {
                            conn_item = conn_item.child(placeholder(&conn_node, "Empty", &mut nodes));
                        }
                        for namespace in app.namespaces(&config.id) {
                            let namespace_node = node_id("n", &[&config.id, &namespace.name]);
                            nodes.insert(
                                namespace_node.clone(),
                                Node::Namespace {
                                    conn_id: config.id.clone(),
                                    name: namespace.name.clone(),
                                },
                            );
                            let is_expanded = self.expanded.contains(&namespace_node);
                            let mut namespace_item =
                                TreeItem::new(namespace_node.clone(), namespace.name.clone())
                                    .expanded(is_expanded);
                            match &namespace.objects {
                                None => {
                                    if is_expanded {
                                        pending_loads.push((config.id.clone(), namespace.name.clone()));
                                    }
                                    namespace_item = namespace_item
                                        .child(placeholder(&namespace_node, "Loading…", &mut nodes));
                                }
                                Some(objects) if objects.is_empty() => {
                                    namespace_item = namespace_item
                                        .child(placeholder(&namespace_node, "Empty", &mut nodes));
                                }
                                Some(objects) => {
                                    for object in objects {
                                        let object_node = node_id(
                                            "o",
                                            &[&config.id, &namespace.name, &object.name],
                                        );
                                        nodes.insert(
                                            object_node.clone(),
                                            Node::Object {
                                                conn_id: config.id.clone(),
                                                namespace: namespace.name.clone(),
                                                name: object.name.clone(),
                                                kind: object.kind,
                                            },
                                        );
                                        namespace_item = namespace_item
                                            .child(TreeItem::new(object_node, object.name.clone()));
                                    }
                                }
                            }
                            conn_item = conn_item.child(namespace_item);
                        }
                    } else {
                        self.open_connections.remove(&config.id);
                    }
                    conn_item = conn_item.expanded(self.expanded.contains(&conn_node));
                    group_item = group_item.child(conn_item);
                }
                items.push(group_item);
            }
        }
        self.nodes = nodes;
        self.tree.update(cx, |tree, cx| {
            let selected = tree.selected_item().map(|item| item.id.clone());
            tree.set_items(items, cx);
            if let Some(index) = selected.and_then(|id| tree.index_of(&id)) {
                tree.set_selected_index(Some(index), cx);
            }
        });
        for (conn_id, namespace) in pending_loads {
            self.app
                .update(cx, |app, cx| app.load_objects(&conn_id, &namespace, false, cx));
        }
        cx.notify();
    }

    fn on_row_click(&mut self, node: &Node, cx: &mut Context<Self>) {
        self.copy_armed = true;
        match node {
            Node::Connection(conn_id) => cx.emit(SidebarEvent::OpenConnection(conn_id.clone())),
            Node::Object {
                conn_id,
                namespace,
                name,
                ..
            } => cx.emit(SidebarEvent::OpenObject {
                conn_id: conn_id.clone(),
                namespace: namespace.clone(),
                name: name.clone(),
            }),
            Node::Group | Node::Namespace { .. } | Node::Placeholder => {}
        }
    }

    fn render_row(&mut self, ix: usize, entry: &TreeEntry, cx: &mut Context<Self>) -> ListItem {
        let label = entry.item().label.clone();
        let node = self
            .nodes
            .get(&entry.item().id)
            .cloned()
            .unwrap_or(Node::Placeholder);
        let chevron = entry.is_folder().then(|| {
            if entry.is_expanded() {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            }
        });
        let muted = cx.theme().muted_foreground;
        let row = h_flex()
            .w_full()
            .gap_1p5()
            .text_sm()
            .child(
                div()
                    .w_3()
                    .flex_shrink_0()
                    .text_color(muted)
                    .children(chevron.map(|icon| Icon::new(icon).xsmall())),
            );
        let text = div().flex_1().min_w_0().truncate().child(label.clone());
        let row = match &node {
            Node::Group => row.child(
                div()
                    .flex_1()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(label),
            ),
            Node::Connection(conn_id) => {
                let app = self.app.read(cx);
                let status = app.status(conn_id);
                let kind = app.connection(conn_id).map(|config| config.kind);
                let (icon, color) = match kind {
                    Some(DbKind::Mongodb) => (Lucide::Leaf, cx.theme().green),
                    _ => (Lucide::Database, cx.theme().blue),
                };
                row.child(Icon::new(icon).small().text_color(color))
                    .child(text)
                    .map(|row| {
                        if status.is_busy() {
                            row.child(Spinner::new().xsmall().color(cx.theme().warning))
                        } else {
                            row.child(status_dot(&status, cx))
                        }
                    })
            }
            Node::Namespace { .. } => row
                .child(Icon::new(Lucide::Layers).small().text_color(muted))
                .child(text),
            Node::Object { kind, .. } => {
                let icon = match kind {
                    ObjectKind::View => Lucide::Eye,
                    ObjectKind::Table | ObjectKind::Collection => Lucide::Table,
                };
                row.child(Icon::new(icon).small().text_color(muted)).child(text)
            }
            Node::Placeholder => row.child(text.text_xs().text_color(muted)),
        };
        ListItem::new(ix)
            .w_full()
            .py_0p5()
            .pr_2()
            .pl(px(6.) + px(14.) * entry.depth() as f32)
            .child(row)
            .on_click(cx.listener(move |this, _, _, cx| this.on_row_click(&node, cx)))
    }

    fn build_menu(&self, entry: &TreeEntry, menu: PopupMenu, cx: &gpui_kit::App, view: &Entity<Self>) -> PopupMenu {
        let item = |label: &'static str, event: SidebarEvent| {
            let view = view.clone();
            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                view.update(cx, |_, cx| cx.emit(event.clone()));
            })
        };
        let act = |label: &'static str, conn_id: &str, action: fn(&mut AppState, &str, &mut Context<AppState>)| {
            let app = self.app.clone();
            let conn_id = conn_id.to_string();
            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                app.update(cx, |app, cx| action(app, &conn_id, cx));
            })
        };
        let copy_name = {
            let label = entry.item().label.clone();
            PopupMenuItem::new("Copy Name").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(label.to_string()));
            })
        };
        match self.nodes.get(&entry.item().id) {
            Some(Node::Connection(conn_id)) => {
                let status = self.app.read(cx).status(conn_id);
                let duplicate = {
                    let app = self.app.clone();
                    let conn_id = conn_id.clone();
                    PopupMenuItem::new("Duplicate").on_click(move |_, _, cx| {
                        app.update(cx, |app, cx| {
                            let _ = app.duplicate_connection(&conn_id, cx);
                        });
                    })
                };
                menu.map(|menu| match status {
                    Status::Disconnected | Status::Failed(_) => {
                        menu.item(item("Connect", SidebarEvent::OpenConnection(conn_id.clone())))
                    }
                    _ => menu.item(act("Disconnect", conn_id, |app, id, cx| app.disconnect(id, cx))),
                })
                .item(item("New Query Tab", SidebarEvent::NewQueryTab(conn_id.clone())))
                .item(act("Refresh Schema", conn_id, |app, id, cx| {
                    app.refresh_namespaces(id, cx)
                }))
                .item(copy_name)
                .separator()
                .item(item("Edit…", SidebarEvent::Edit(conn_id.clone())))
                .item(duplicate)
                .separator()
                .item(item("Delete…", SidebarEvent::Delete(conn_id.clone())))
            }
            Some(Node::Namespace { conn_id, .. }) => menu
                .item(item("New Query Tab", SidebarEvent::NewQueryTab(conn_id.clone())))
                .item(act("Refresh Schema", conn_id, |app, id, cx| {
                    app.refresh_namespaces(id, cx)
                }))
                .item(copy_name),
            Some(Node::Object {
                conn_id,
                namespace,
                name,
                ..
            }) => {
                let is_mongo = self
                    .app
                    .read(cx)
                    .connection(conn_id)
                    .is_some_and(|config| config.kind == DbKind::Mongodb);
                menu.item(item(
                    "Open",
                    SidebarEvent::OpenObject {
                        conn_id: conn_id.clone(),
                        namespace: namespace.clone(),
                        name: name.clone(),
                    },
                ))
                .when(is_mongo, |menu| {
                    menu.item(item(
                        "Indexes and Collection Information",
                        SidebarEvent::CollectionInfo {
                            conn_id: conn_id.clone(),
                            namespace: namespace.clone(),
                            name: name.clone(),
                        },
                    ))
                })
                .item(copy_name)
            }
            _ => menu,
        }
    }

    fn toggle_grouping(&mut self, cx: &mut Context<Self>) {
        self.app.update(cx, |app, cx| {
            let next = match app.group_by() {
                GroupBy::Kind => GroupBy::Category,
                GroupBy::Category => GroupBy::Kind,
            };
            app.set_group_by(next, cx);
        });
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let group_by = self.app.read(cx).group_by();
        let is_empty = self.app.read(cx).connections().is_empty();
        let overrides = &self.app.read(cx).prefs().keybindings;
        let grouping_keys = key_hint("toggle_grouping", overrides, cx);
        let new_connection_tooltip =
            format!("New connection{}", key_hint("new_connection", overrides, cx));
        let grouping_tooltip = match group_by {
            GroupBy::Kind => {
                format!("Grouped by database type. Click to group by category{grouping_keys}")
            }
            GroupBy::Category => {
                format!("Grouped by category. Click to group by database type{grouping_keys}")
            }
        };
        let header = h_flex()
            .h_9()
            .pl_3()
            .pr_2()
            .flex_shrink_0()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground)
                    .child("CONNECTIONS"),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("toggle-grouping")
                            .ghost()
                            .xsmall()
                            .icon(match group_by {
                                GroupBy::Kind => Lucide::Database,
                                GroupBy::Category => Lucide::Tag,
                            })
                            .tooltip(grouping_tooltip)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_grouping(cx))),
                    )
                    .child(
                        Button::new("new-connection")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip(new_connection_tooltip)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::NewConnection))),
                    ),
            );

        let body = if is_empty {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("No connections")
                .child(
                    Button::new("first-connection")
                        .small()
                        .outline()
                        .label("New Connection")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::NewConnection))),
                )
                .into_any_element()
        } else {
            let menu_view = view.clone();
            div()
                .flex_1()
                .min_h_0()
                .child(
                    tree(&self.tree, {
                        let view = view.clone();
                        move |ix, entry, _, _, cx| view.update(cx, |this, cx| this.render_row(ix, entry, cx))
                    })
                    .context_menu(move |_, entry, menu, _, cx| {
                        menu_view.read(cx).build_menu(entry, menu, cx, &menu_view)
                    })
                    .px_1(),
                )
                .into_any_element()
        };

        v_flex()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(header)
            .child(body)
    }
}
