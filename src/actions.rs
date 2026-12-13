use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, ShowCompletions, Undo};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::{
    Action, App, Global, KeyBinding, KeyBindingContextPredicate, Keystroke, Menu, MenuItem, actions,
};
use serde::Deserialize;

pub const QUERY_CONTEXT: &str = "QueryTab";
pub const TREE_CONTEXT: &str = "DocTree";
const QUERY_INPUT_CONTEXT: &str = "QueryTab > Input";

actions!(
    heimlich,
    [
        NewConnection,
        NewQueryTab,
        CloseTab,
        NextTab,
        PreviousTab,
        ToggleSidebar,
        ToggleGrouping,
        RunQuery,
        CancelQuery,
        CopyRow,
        CopySidebarName,
        SelectAllRows,
        ExtendSelectionUp,
        ExtendSelectionDown,
        EditRecord,
        SaveRecord,
        ToggleQueryMode,
        ToggleResultView,
        ExpandAll,
        CollapseAll,
        ShowCollectionInfo,
        RefreshConnection,
        DisconnectConnection,
        ImportConnections,
        ExportConnections,
        ExportConnectionsWithPasswords,
        ShowShortcuts,
        OpenSettings,
        QuickOpen,
        GoToConnection,
        Minimize,
        Hide,
        HideOthers,
        Quit
    ]
);

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = heimlich, no_json)]
pub struct SelectTab(pub usize);

const TAB_KEYS: [&str; 9] = [
    "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9",
];

pub type KeyOverrides = BTreeMap<String, Option<String>>;

const EVERYWHERE: &[Option<&str>] = &[None];
const WITH_QUERY_INPUT: &[Option<&str>] = &[None, Some(QUERY_INPUT_CONTEXT)];
const QUERY_ONLY: &[Option<&str>] = &[Some(QUERY_CONTEXT)];
const RESULT_ROWS: &[Option<&str>] = &[Some("QueryTab > DataTable"), Some("QueryTab > DocTree")];

pub struct Command {
    pub id: &'static str,
    pub label: &'static str,
    pub section: &'static str,
    pub default_keys: &'static [&'static str],
    contexts: &'static [Option<&'static str>],
    action: fn() -> Box<dyn Action>,
}

macro_rules! command {
    ($id:literal, $section:literal, $label:literal, $keys:expr, $contexts:expr, $action:ident) => {
        Command {
            id: $id,
            label: $label,
            section: $section,
            default_keys: $keys,
            contexts: $contexts,
            action: || Box::new($action),
        }
    };
}

pub const COMMANDS: &[Command] = &[
    command!("new_connection", "General", "New connection", &["cmd-n"], EVERYWHERE, NewConnection),
    command!("go_to_connection", "General", "Go to a connection", &["cmd-k"], EVERYWHERE, GoToConnection),
    command!("quick_open", "General", "Go to a collection or a table", &["cmd-p"], EVERYWHERE, QuickOpen),
    command!("open_settings", "General", "Open the settings", &["cmd-,"], EVERYWHERE, OpenSettings),
    command!("show_shortcuts", "General", "Show keyboard shortcuts", &["cmd-/"], EVERYWHERE, ShowShortcuts),
    command!("toggle_sidebar", "General", "Show or hide the sidebar", &["cmd-b"], EVERYWHERE, ToggleSidebar),
    command!("toggle_grouping", "General", "Change the grouping", &["cmd-shift-g"], EVERYWHERE, ToggleGrouping),
    command!("import_connections", "General", "Import connections", &["cmd-shift-i"], EVERYWHERE, ImportConnections),
    command!("export_connections", "General", "Export connections", &["cmd-shift-e"], EVERYWHERE, ExportConnections),
    command!("new_query_tab", "Tabs", "New query tab", &["cmd-t"], EVERYWHERE, NewQueryTab),
    command!("close_tab", "Tabs", "Close tab", &["cmd-w"], EVERYWHERE, CloseTab),
    command!("next_tab", "Tabs", "Next tab", &["cmd-}", "alt-cmd-right", "ctrl-tab"], EVERYWHERE, NextTab),
    command!(
        "previous_tab",
        "Tabs",
        "Previous tab",
        &["cmd-{", "alt-cmd-left", "ctrl-shift-tab"],
        EVERYWHERE,
        PreviousTab
    ),
    command!("run_query", "Query", "Run query", &["cmd-enter"], WITH_QUERY_INPUT, RunQuery),
    command!("cancel_query", "Query", "Stop query", &["cmd-."], WITH_QUERY_INPUT, CancelQuery),
    command!(
        "toggle_query_mode",
        "Query",
        "Show or hide the MongoDB filter bar",
        &["alt-cmd-m"],
        EVERYWHERE,
        ToggleQueryMode
    ),
    command!(
        "toggle_result_view",
        "Results",
        "Change the result view (table, tree, or JSON)",
        &["alt-cmd-t"],
        EVERYWHERE,
        ToggleResultView
    ),
    command!("expand_all", "Results", "Expand all documents", &["alt-cmd-]"], EVERYWHERE, ExpandAll),
    command!("collapse_all", "Results", "Collapse all documents", &["alt-cmd-["], EVERYWHERE, CollapseAll),
    command!("copy_rows", "Results", "Copy the selected rows as JSON", &["cmd-c"], QUERY_ONLY, CopyRow),
    command!("select_all_rows", "Results", "Select all rows", &["cmd-a"], QUERY_ONLY, SelectAllRows),
    command!(
        "extend_selection_up",
        "Results",
        "Extend the selection up",
        &["shift-up"],
        RESULT_ROWS,
        ExtendSelectionUp
    ),
    command!(
        "extend_selection_down",
        "Results",
        "Extend the selection down",
        &["shift-down"],
        RESULT_ROWS,
        ExtendSelectionDown
    ),
    command!(
        "edit_record",
        "Results",
        "Edit the selected document or row",
        &["enter", "cmd-e"],
        RESULT_ROWS,
        EditRecord
    ),
    command!(
        "save_record",
        "Results",
        "Save the changes of the document or row",
        &["cmd-s"],
        QUERY_ONLY,
        SaveRecord
    ),
    command!(
        "collection_info",
        "Connection",
        "Show the collection or table information",
        &["cmd-i"],
        EVERYWHERE,
        ShowCollectionInfo
    ),
    command!("refresh_connection", "Connection", "Refresh the schema", &["cmd-r"], EVERYWHERE, RefreshConnection),
    command!("disconnect", "Connection", "Disconnect", &["cmd-shift-d"], EVERYWHERE, DisconnectConnection),
];

pub const FIXED_SHORTCUTS: &[(&str, &str)] = &[
    ("cmd-1", "Go to tab 1 (to 9)"),
    ("ctrl-space", "Show suggestions in the MongoDB editor"),
    ("cmd-c", "Copy the name of the selected sidebar element"),
];

impl Command {
    pub fn find(id: &str) -> Option<&'static Command> {
        COMMANDS.iter().find(|command| command.id == id)
    }

    pub fn keys(&self, overrides: &KeyOverrides) -> Vec<String> {
        match overrides.get(self.id) {
            Some(Some(keys)) => vec![keys.clone()],
            Some(None) => Vec::new(),
            None => self.default_keys.iter().map(|keys| keys.to_string()).collect(),
        }
    }

    pub fn is_changed(&self, overrides: &KeyOverrides) -> bool {
        overrides.contains_key(self.id)
    }
}

pub fn sections() -> Vec<&'static str> {
    let mut sections: Vec<&'static str> = Vec::new();
    for command in COMMANDS {
        if !sections.contains(&command.section) {
            sections.push(command.section);
        }
    }
    sections
}

pub fn parse_keys(keys: &str, cx: &App) -> Option<Keystroke> {
    Keystroke::parse_with_os(keys, cx.platform_info().os).ok()
}

pub fn keys_text(keystroke: &Keystroke, cx: &App) -> String {
    keystroke.unparse(cx.platform_info().os)
}

pub fn first_keys(id: &str, overrides: &KeyOverrides, cx: &App) -> Option<Keystroke> {
    let command = Command::find(id)?;
    command
        .keys(overrides)
        .first()
        .and_then(|keys| parse_keys(keys, cx))
}

pub fn key_hint(id: &str, overrides: &KeyOverrides, cx: &App) -> String {
    first_keys(id, overrides, cx)
        .map(|keystroke| format!(" ({})", Kbd::format(&keystroke)))
        .unwrap_or_default()
}

fn same_keys(left: &str, right: &str, cx: &App) -> bool {
    match (parse_keys(left, cx), parse_keys(right, cx)) {
        (Some(left), Some(right)) => left.modifiers == right.modifiers && left.key == right.key,
        _ => false,
    }
}

pub fn conflict(id: &str, keys: &str, overrides: &KeyOverrides, cx: &App) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| {
        command.id != id
            && command
                .keys(overrides)
                .iter()
                .any(|other| same_keys(other, keys, cx))
    })
}

struct BaseKeymap(Vec<KeyBinding>);

impl Global for BaseKeymap {}

pub fn init(cx: &mut App) {
    let base: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
    cx.set_global(BaseKeymap(base));
    apply_keymap(&KeyOverrides::new(), cx);
}

pub fn apply_keymap(overrides: &KeyOverrides, cx: &mut App) {
    let Some(base) = cx.try_global::<BaseKeymap>().map(|base| base.0.clone()) else {
        return;
    };
    let mut bindings = Vec::new();
    for command in COMMANDS {
        for keys in command.keys(overrides) {
            for context in command.contexts {
                let predicate = context
                    .and_then(|context| KeyBindingContextPredicate::parse(context).ok())
                    .map(Rc::new);
                if let Ok(binding) =
                    KeyBinding::load(&keys, (command.action)(), predicate, false, None, cx)
                {
                    bindings.push(binding);
                }
            }
        }
    }
    bindings.extend([
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("ctrl-space", ShowCompletions, Some("Input")),
        KeyBinding::new("cmd-c", CopySidebarName, None),
    ]);
    for (index, keys) in TAB_KEYS.iter().enumerate() {
        bindings.push(KeyBinding::new(keys, SelectTab(index), None));
    }
    cx.clear_key_bindings();
    cx.bind_keys(base);
    cx.bind_keys(bindings);
    cx.set_menus(menus());
}

fn menu(name: &'static str, items: Vec<MenuItem>) -> Menu {
    Menu {
        name: name.into(),
        items,
        disabled: false,
    }
}

fn menus() -> Vec<Menu> {
    vec![
        menu(
            "Heimlich",
            vec![
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Hide Heimlich", Hide),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::separator(),
                MenuItem::action("Quit Heimlich", Quit),
            ],
        ),
        menu(
            "File",
            vec![
                MenuItem::action("New Connection…", NewConnection),
                MenuItem::action("New Query Tab", NewQueryTab),
                MenuItem::action("Go to Connection…", GoToConnection),
                MenuItem::action("Go to Collection or Table…", QuickOpen),
                MenuItem::separator(),
                MenuItem::action("Import Connections…", ImportConnections),
                MenuItem::action("Export Connections…", ExportConnections),
                MenuItem::action(
                    "Export Connections with Passwords…",
                    ExportConnectionsWithPasswords,
                ),
                MenuItem::separator(),
                MenuItem::action("Close Tab", CloseTab),
            ],
        ),
        menu(
            "Edit",
            vec![
                MenuItem::action("Undo", Undo),
                MenuItem::action("Redo", Redo),
                MenuItem::separator(),
                MenuItem::action("Cut", Cut),
                MenuItem::action("Copy", Copy),
                MenuItem::action("Paste", Paste),
                MenuItem::separator(),
                MenuItem::action("Select All", SelectAll),
            ],
        ),
        menu(
            "Query",
            vec![
                MenuItem::action("Run", RunQuery),
                MenuItem::action("Stop", CancelQuery),
                MenuItem::separator(),
                MenuItem::action("Show or Hide MongoDB Filter Bar", ToggleQueryMode),
                MenuItem::action("Change Result View", ToggleResultView),
                MenuItem::separator(),
                MenuItem::action("Expand All Documents", ExpandAll),
                MenuItem::action("Collapse All Documents", CollapseAll),
                MenuItem::separator(),
                MenuItem::action("Select All Rows", SelectAllRows),
                MenuItem::action("Copy Selected Rows as JSON", CopyRow),
                MenuItem::separator(),
                MenuItem::action("Edit Selected Document or Row", EditRecord),
                MenuItem::action("Save Changes", SaveRecord),
            ],
        ),
        menu(
            "Connection",
            vec![
                MenuItem::action("Collection or Table Information", ShowCollectionInfo),
                MenuItem::separator(),
                MenuItem::action("Refresh Schema", RefreshConnection),
                MenuItem::action("Disconnect", DisconnectConnection),
            ],
        ),
        menu(
            "View",
            vec![
                MenuItem::action("Show or Hide Sidebar", ToggleSidebar),
                MenuItem::action("Change Grouping", ToggleGrouping),
                MenuItem::separator(),
                MenuItem::action("Next Tab", NextTab),
                MenuItem::action("Previous Tab", PreviousTab),
            ],
        ),
        menu("Window", vec![MenuItem::action("Minimize", Minimize)]),
        menu(
            "Help",
            vec![MenuItem::action("Keyboard Shortcuts", ShowShortcuts)],
        ),
    ]
}
