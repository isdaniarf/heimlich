pub mod collection_tab;
pub mod connection_form;
pub mod connection_picker;
pub mod doc_tree;
pub mod edit;
pub mod folder_dialog;
pub mod mongo_complete;
pub mod path_input;
pub mod query_tab;
pub mod quick_open;
pub mod result_table;
pub mod settings_tab;
pub mod sidebar;
pub mod table_tab;
pub mod workspace;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, Div, Hsla, SharedString, Styled as _, div, px};

use crate::state::Status;

pub fn status_color(status: &Status, cx: &App) -> Hsla {
    match status {
        Status::Connected => cx.theme().success,
        Status::Connecting | Status::Reconnecting { .. } => cx.theme().warning,
        Status::Failed(_) => cx.theme().danger,
        Status::Disconnected => cx.theme().muted_foreground.opacity(0.5),
    }
}

pub fn status_label(status: &Status) -> SharedString {
    match status {
        Status::Connected => "Connected".into(),
        Status::Connecting => "Connecting…".into(),
        Status::Reconnecting { attempt, .. } if *attempt == 0 => "Connection lost".into(),
        Status::Reconnecting { attempt, .. } => {
            format!("Connection lost. Reconnect attempt {attempt}…").into()
        }
        Status::Failed(_) => "Connection failed".into(),
        Status::Disconnected => "Not connected".into(),
    }
}

pub fn status_dot(status: &Status, cx: &App) -> Div {
    div()
        .size(px(8.))
        .flex_shrink_0()
        .rounded_full()
        .bg(status_color(status, cx))
}
