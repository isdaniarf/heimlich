use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::{Action, App, KeyBinding, Menu, MenuItem, actions};
use serde::Deserialize;

pub const QUERY_CONTEXT: &str = "QueryTab";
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
        RefreshConnection,
        DisconnectConnection,
        ImportConnections,
        ExportConnections,
        ExportConnectionsWithPasswords,
        ShowShortcuts,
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

pub struct Shortcut {
    pub keys: &'static str,
    pub label: &'static str,
}

pub const SHORTCUTS: &[Shortcut] = &[
    Shortcut { keys: "cmd-n", label: "New connection" },
    Shortcut { keys: "cmd-t", label: "New query tab" },
    Shortcut { keys: "cmd-w", label: "Close tab" },
    Shortcut { keys: "cmd-enter", label: "Run query" },
    Shortcut { keys: "cmd-.", label: "Stop query" },
    Shortcut { keys: "cmd-}", label: "Next tab" },
    Shortcut { keys: "cmd-{", label: "Previous tab" },
    Shortcut { keys: "cmd-1", label: "Go to tab 1 (to 9)" },
    Shortcut { keys: "cmd-b", label: "Show or hide the sidebar" },
    Shortcut { keys: "cmd-shift-g", label: "Change the grouping" },
    Shortcut { keys: "cmd-r", label: "Refresh the schema" },
    Shortcut { keys: "cmd-shift-d", label: "Disconnect" },
    Shortcut { keys: "cmd-shift-i", label: "Import connections" },
    Shortcut { keys: "cmd-shift-e", label: "Export connections" },
    Shortcut { keys: "cmd-c", label: "Copy the selected row as JSON" },
    Shortcut { keys: "cmd-/", label: "Show keyboard shortcuts" },
];

pub fn init(cx: &mut App) {
    let mut bindings = vec![
        KeyBinding::new("cmd-n", NewConnection, None),
        KeyBinding::new("cmd-t", NewQueryTab, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("cmd-}", NextTab, None),
        KeyBinding::new("cmd-{", PreviousTab, None),
        KeyBinding::new("alt-cmd-right", NextTab, None),
        KeyBinding::new("alt-cmd-left", PreviousTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("cmd-shift-g", ToggleGrouping, None),
        KeyBinding::new("cmd-enter", RunQuery, None),
        KeyBinding::new("cmd-enter", RunQuery, Some(QUERY_INPUT_CONTEXT)),
        KeyBinding::new("cmd-.", CancelQuery, None),
        KeyBinding::new("cmd-.", CancelQuery, Some(QUERY_INPUT_CONTEXT)),
        KeyBinding::new("cmd-c", CopyRow, Some(QUERY_CONTEXT)),
        KeyBinding::new("cmd-r", RefreshConnection, None),
        KeyBinding::new("cmd-shift-d", DisconnectConnection, None),
        KeyBinding::new("cmd-shift-i", ImportConnections, None),
        KeyBinding::new("cmd-shift-e", ExportConnections, None),
        KeyBinding::new("cmd-/", ShowShortcuts, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
    ];
    for (index, keys) in TAB_KEYS.iter().enumerate() {
        bindings.push(KeyBinding::new(keys, SelectTab(index), None));
    }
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
            ],
        ),
        menu(
            "Connection",
            vec![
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
