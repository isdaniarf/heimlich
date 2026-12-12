use std::collections::{HashMap, HashSet};
use std::rc::Rc;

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
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString,
    Styled as _, Subscription, Window, div, px,
};

use crate::actions::key_hint;
use crate::db::{Namespace, ObjectKind};
use crate::model::{ConnectionConfig, DbKind, GroupBy};
use crate::state::{AppEvent, AppState, ConnectionFolder, Status};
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
    MoveToFolder(String),
    RenameFolder(Vec<String>),
    Delete(String),
}

struct Group {
    key: String,
    folder: Option<Vec<String>>,
    connections: Vec<String>,
}

#[derive(Clone)]
enum Node {
    Group(Rc<Group>),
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

struct ConnectionInView {
    conn_id: String,
    was_connected: bool,
}

pub struct Sidebar {
    app: Entity<AppState>,
    tree: Entity<TreeState>,
    nodes: HashMap<SharedString, Node>,
    expanded: HashSet<SharedString>,
    open_connections: HashSet<String>,
    connection_in_view: Option<ConnectionInView>,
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

fn hidden_schema(kind: DbKind, namespaces: &[Namespace]) -> Option<&Namespace> {
    match namespaces {
        [only] if kind == DbKind::Postgres && only.name == "public" => Some(only),
        _ => None,
    }
}

fn object_items(
    conn_id: &str,
    parent: &SharedString,
    is_expanded: bool,
    namespace: &Namespace,
    nodes: &mut HashMap<SharedString, Node>,
    pending_loads: &mut Vec<(String, String)>,
) -> Vec<TreeItem> {
    match &namespace.objects {
        None => {
            if is_expanded {
                pending_loads.push((conn_id.to_string(), namespace.name.clone()));
            }
            vec![placeholder(parent, "Loading…", nodes)]
        }
        Some(objects) if objects.is_empty() => vec![placeholder(parent, "Empty", nodes)],
        Some(objects) => objects
            .iter()
            .map(|object| {
                let object_node = node_id("o", &[conn_id, &namespace.name, &object.name]);
                nodes.insert(
                    object_node.clone(),
                    Node::Object {
                        conn_id: conn_id.to_string(),
                        namespace: namespace.name.clone(),
                        name: object.name.clone(),
                        kind: object.kind,
                    },
                );
                TreeItem::new(object_node, object.name.clone())
            })
            .collect(),
    }
}

struct TreeBuilder<'a> {
    app: &'a AppState,
    nodes: &'a mut HashMap<SharedString, Node>,
    expanded: &'a mut HashSet<SharedString>,
    open_connections: &'a mut HashSet<String>,
    pending_loads: &'a mut Vec<(String, String)>,
}

impl TreeBuilder<'_> {
    fn children(&mut self, folder: &ConnectionFolder) -> Vec<TreeItem> {
        let mut items: Vec<TreeItem> = folder
            .folders
            .iter()
            .map(|child| self.folder_item(child))
            .collect();
        items.extend(folder.connections.iter().map(|config| self.connection_item(config)));
        items
    }

    fn folder_item(&mut self, folder: &ConnectionFolder) -> TreeItem {
        let id = node_id("g", &[&folder.key]);
        self.nodes.insert(
            id.clone(),
            Node::Group(Rc::new(Group {
                key: folder.key.clone(),
                folder: folder.path.clone(),
                connections: folder.connection_ids(),
            })),
        );
        TreeItem::new(id, folder.name.clone())
            .expanded(!self.app.is_group_closed(&folder.key))
            .children(self.children(folder))
    }

    fn connection_item(&mut self, config: &ConnectionConfig) -> TreeItem {
        let conn_node = node_id("c", &[&config.id]);
        self.nodes
            .insert(conn_node.clone(), Node::Connection(config.id.clone()));
        let mut conn_item = TreeItem::new(conn_node.clone(), config.name.clone());
        if self.app.status(&config.id).is_open() {
            if self.open_connections.insert(config.id.clone()) {
                self.expanded.insert(conn_node.clone());
            }
            let namespaces = self.app.namespaces(&config.id);
            if !self.app.namespaces_loaded(&config.id) {
                conn_item = conn_item.child(placeholder(&conn_node, "Loading…", self.nodes));
            } else if namespaces.is_empty() {
                conn_item = conn_item.child(placeholder(&conn_node, "Empty", self.nodes));
            }
            if let Some(schema) = hidden_schema(config.kind, namespaces) {
                self.expanded
                    .insert(node_id("n", &[&config.id, &schema.name]));
                conn_item = conn_item.children(object_items(
                    &config.id,
                    &conn_node,
                    self.expanded.contains(&conn_node),
                    schema,
                    self.nodes,
                    self.pending_loads,
                ));
            } else {
                for namespace in namespaces {
                    let namespace_node = node_id("n", &[&config.id, &namespace.name]);
                    self.nodes.insert(
                        namespace_node.clone(),
                        Node::Namespace {
                            conn_id: config.id.clone(),
                            name: namespace.name.clone(),
                        },
                    );
                    let is_expanded = self.expanded.contains(&namespace_node);
                    let namespace_item = TreeItem::new(namespace_node.clone(), namespace.name.clone())
                        .expanded(is_expanded)
                        .children(object_items(
                            &config.id,
                            &namespace_node,
                            is_expanded,
                            namespace,
                            self.nodes,
                            self.pending_loads,
                        ));
                    conn_item = conn_item.child(namespace_item);
                }
            }
        } else {
            self.open_connections.remove(&config.id);
        }
        conn_item.expanded(self.expanded.contains(&conn_node))
    }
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
            open_connections: HashSet::new(),
            connection_in_view: None,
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
            Node::Group(_) | Node::Placeholder => None,
        }
    }

    pub fn select_connection(&mut self, conn_id: &str, cx: &mut Context<Self>) {
        let keys = self.app.read(cx).tree().keys_to(conn_id).unwrap_or_default();
        let closed: Vec<String> = keys
            .into_iter()
            .filter(|key| self.app.read(cx).is_group_closed(key))
            .collect();
        if !closed.is_empty() {
            self.app.update(cx, |app, cx| {
                for key in &closed {
                    app.set_group_closed(key, false, cx);
                }
            });
            self.rebuild(cx);
        }
        let conn_node = node_id("c", &[conn_id]);
        self.tree.update(cx, |tree, cx| {
            let index = tree.index_of(&conn_node);
            tree.set_selected_index(index, cx);
        });
        self.connection_in_view = Some(ConnectionInView {
            conn_id: conn_id.to_string(),
            was_connected: false,
        });
        self.keep_connection_in_view(cx);
    }

    fn keep_connection_in_view(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.connection_in_view.as_mut() else {
            return;
        };
        let app = self.app.read(cx);
        let waits_for_content = match app.status(&target.conn_id) {
            Status::Connected => {
                !app.namespaces_loaded(&target.conn_id)
                    && !std::mem::replace(&mut target.was_connected, true)
            }
            status => status.is_busy(),
        };
        let conn_node = node_id("c", &[&target.conn_id]);
        if !waits_for_content {
            self.connection_in_view = None;
        }
        self.tree.update(cx, |tree, _| {
            if let Some(index) = tree.index_of(&conn_node) {
                tree.scroll_handle()
                    .scroll_to_item_strict(index, ScrollStrategy::Center);
            }
        });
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
            AppEvent::ConnectionsChanged => self.rebuild(cx),
            AppEvent::SessionChanged(conn_id) => {
                self.rebuild(cx);
                let is_in_view = self
                    .connection_in_view
                    .as_ref()
                    .is_some_and(|target| &target.conn_id == conn_id);
                if is_in_view {
                    self.keep_connection_in_view(cx);
                }
            }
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
                Some(Node::Group(group)) => {
                    let key = group.key.clone();
                    self.app
                        .update(cx, |app, cx| app.set_group_closed(&key, false, cx));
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
                Some(Node::Group(group)) => {
                    let key = group.key.clone();
                    self.app
                        .update(cx, |app, cx| app.set_group_closed(&key, true, cx));
                }
                _ => {
                    self.expanded.remove(id);
                }
            },
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let mut nodes = HashMap::new();
        let mut pending_loads = Vec::new();
        let items = {
            let app = self.app.read(cx);
            let mut builder = TreeBuilder {
                app,
                nodes: &mut nodes,
                expanded: &mut self.expanded,
                open_connections: &mut self.open_connections,
                pending_loads: &mut pending_loads,
            };
            builder.children(&app.tree())
        };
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
        self.connection_in_view = None;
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
            Node::Group(_) | Node::Namespace { .. } | Node::Placeholder => {}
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
            Node::Group(group) => {
                let app = self.app.read(cx);
                let is_open = entry.is_expanded();
                let hides_open_connection =
                    !is_open && group.connections.iter().any(|id| app.status(id).is_open());
                let name = if group.folder.is_some() {
                    let icon = if is_open {
                        Lucide::FolderOpen
                    } else {
                        Lucide::Folder
                    };
                    row.child(Icon::new(icon).small().text_color(muted))
                        .child(text)
                } else {
                    row.child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(label),
                    )
                };
                name.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .child(group.connections.len().to_string()),
                )
                .child(
                    div()
                        .size(px(8.))
                        .flex_shrink_0()
                        .rounded_full()
                        .when(hides_open_connection, |dot| dot.bg(cx.theme().success)),
                )
            }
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
            Some(Node::Group(group)) => match &group.folder {
                Some(path) => menu
                    .item(item("Rename…", SidebarEvent::RenameFolder(path.clone())))
                    .item(copy_name),
                None => menu,
            },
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
                .item(item("Move to Folder…", SidebarEvent::MoveToFolder(conn_id.clone())))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DbObject;

    fn schema(name: &str, tables: Option<&[&str]>) -> Namespace {
        Namespace {
            name: name.to_string(),
            objects: tables.map(|tables| {
                tables
                    .iter()
                    .map(|table| DbObject {
                        name: table.to_string(),
                        kind: ObjectKind::Table,
                    })
                    .collect()
            }),
        }
    }

    #[test]
    fn hides_the_schema_level_for_a_lone_public_schema() {
        let lone = [schema("public", Some(&["orders"]))];
        assert_eq!(hidden_schema(DbKind::Postgres, &lone), Some(&lone[0]));
    }

    #[test]
    fn keeps_the_schema_level_in_all_other_cases() {
        let two = [schema("audit", Some(&[])), schema("public", Some(&["orders"]))];
        assert_eq!(hidden_schema(DbKind::Postgres, &two), None);
        assert_eq!(hidden_schema(DbKind::Postgres, &[schema("audit", Some(&["log"]))]), None);
        assert_eq!(hidden_schema(DbKind::Mongodb, &[schema("public", Some(&["orders"]))]), None);
        assert_eq!(hidden_schema(DbKind::Postgres, &[]), None);
    }

    #[test]
    fn gives_the_objects_the_same_identifiers_below_each_parent() {
        let namespace = schema("public", Some(&["orders", "users"]));
        let mut nodes = HashMap::new();
        let mut pending_loads = Vec::new();
        let parent = node_id("c", &["conn"]);
        let items = object_items("conn", &parent, true, &namespace, &mut nodes, &mut pending_loads);
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_ref()).collect();
        assert_eq!(labels, ["orders", "users"]);
        assert_eq!(items[0].id, node_id("o", &["conn", "public", "orders"]));
        assert!(matches!(
            nodes.get(&items[1].id),
            Some(Node::Object { namespace, name, .. }) if namespace == "public" && name == "users"
        ));
        assert!(pending_loads.is_empty());
    }

    #[test]
    fn shows_a_placeholder_for_an_empty_or_a_pending_namespace() {
        let mut nodes = HashMap::new();
        let mut pending_loads = Vec::new();
        let parent = node_id("c", &["conn"]);
        let empty = object_items("conn", &parent, true, &schema("public", Some(&[])), &mut nodes, &mut pending_loads);
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].label.as_ref(), "Empty");
        assert!(pending_loads.is_empty());
        let pending = object_items("conn", &parent, true, &schema("shop", None), &mut nodes, &mut pending_loads);
        assert_eq!(pending[0].label.as_ref(), "Loading…");
        assert_eq!(pending_loads, [("conn".to_string(), "shop".to_string())]);
        let collapsed = object_items("conn", &parent, false, &schema("logs", None), &mut nodes, &mut pending_loads);
        assert_eq!(collapsed.len(), 1);
        assert_eq!(pending_loads.len(), 1);
    }
}
