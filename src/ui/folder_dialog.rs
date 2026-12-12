use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, div, px,
};

use crate::model::FOLDER_SEPARATOR;
use crate::state::AppState;
use crate::ui::path_input::{PathInput, PathInputEvent};

fn footer(
    label: &'static str,
    save: impl Fn(&mut App) -> bool + 'static,
) -> DialogFooter {
    DialogFooter::new()
        .gap_2()
        .child(div().flex_1())
        .child(
            Button::new("cancel")
                .outline()
                .label("Cancel")
                .on_click(|_, window, cx| window.close_dialog(cx)),
        )
        .child(
            Button::new("save-folder")
                .primary()
                .label(label)
                .on_click(move |_, window, cx| {
                    if save(cx) {
                        window.close_dialog(cx);
                    }
                }),
        )
}

fn body(help: &'static str, field: impl IntoElement, error: Option<SharedString>, cx: &App) -> impl IntoElement {
    v_flex()
        .gap_3()
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(help),
        )
        .child(field)
        .children(error.map(|error| div().text_sm().text_color(cx.theme().danger).child(error)))
}

pub struct MoveToFolder {
    app: Entity<AppState>,
    conn_id: String,
    path: Entity<PathInput>,
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl MoveToFolder {
    pub fn open(app: Entity<AppState>, conn_id: &str, window: &mut Window, cx: &mut App) {
        let Some(config) = app.read(cx).connection(conn_id).cloned() else {
            return;
        };
        let title = format!("Move “{}”", config.name);
        let view = cx.new(|cx| {
            let path = cx.new(|cx| PathInput::new(config.folder_path(), window, cx));
            let subscription = cx.subscribe_in(&path, window, Self::on_path_event);
            MoveToFolder {
                app,
                conn_id: config.id.clone(),
                path,
                error: None,
                _subscription: subscription,
            }
        });
        let path = view.read(cx).path.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let save_view = view.clone();
            dialog
                .title(title.clone())
                .w(px(520.))
                .on_ok(|_, _, _| false)
                .child(view.clone())
                .footer(footer("Move", move |cx| {
                    save_view.update(cx, |view, cx| view.save(cx))
                }))
        });
        path.update(cx, |path, cx| path.focus(window, cx));
    }

    fn on_path_event(
        &mut self,
        _: &Entity<PathInput>,
        event: &PathInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PathInputEvent::Changed => {
                self.error = None;
                cx.notify();
            }
            PathInputEvent::Submit => {
                if self.save(cx) {
                    window.close_dialog(cx);
                }
            }
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) -> bool {
        let path = self.path.read(cx).path(cx);
        let conn_id = self.conn_id.clone();
        let result = self
            .app
            .update(cx, |app, cx| app.move_connection(&conn_id, &path, cx));
        match result {
            Ok(()) => true,
            Err(error) => {
                self.error = Some(format!("The connection did not move. {error:#}").into());
                cx.notify();
                false
            }
        }
    }
}

impl Render for MoveToFolder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        body(
            "Each part is one folder level. Remove all parts to put the connection in no folder.",
            self.path.clone(),
            self.error.clone(),
            cx,
        )
    }
}

pub struct RenameFolder {
    app: Entity<AppState>,
    path: Vec<String>,
    name: Entity<InputState>,
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl RenameFolder {
    pub fn open(app: Entity<AppState>, path: &[String], window: &mut Window, cx: &mut App) {
        let Some(current) = path.last().cloned() else {
            return;
        };
        let title = format!("Rename “{current}”");
        let path = path.to_vec();
        let view = cx.new(|cx| {
            let name = cx.new(|cx| InputState::new(window, cx).default_value(current));
            let subscription = cx.subscribe_in(&name, window, Self::on_name_event);
            RenameFolder {
                app,
                path,
                name,
                error: None,
                _subscription: subscription,
            }
        });
        let name = view.read(cx).name.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let save_view = view.clone();
            dialog
                .title(title.clone())
                .w(px(420.))
                .on_ok(|_, _, _| false)
                .child(view.clone())
                .footer(footer("Rename", move |cx| {
                    save_view.update(cx, |view, cx| view.save(cx))
                }))
        });
        name.update(cx, |name, cx| name.focus(window, cx));
    }

    fn on_name_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if self.save(cx) {
                    window.close_dialog(cx);
                }
            }
            InputEvent::Focus | InputEvent::Blur => {}
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) -> bool {
        let name = self.name.read(cx).value().trim().to_string();
        let problem = if name.is_empty() {
            Some("Enter a folder name.".to_string())
        } else if name.contains(FOLDER_SEPARATOR) {
            Some(format!("A folder name cannot contain “{FOLDER_SEPARATOR}”."))
        } else {
            let path = self.path.clone();
            self.app
                .update(cx, |app, cx| app.rename_folder(&path, &name, cx))
                .err()
                .map(|error| format!("The folder name did not change. {error:#}"))
        };
        match problem {
            None => true,
            Some(problem) => {
                self.error = Some(problem.into());
                cx.notify();
                false
            }
        }
    }
}

impl Render for RenameFolder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        body(
            "The connections and the sub-folders stay in the folder.",
            Input::new(&self.name),
            self.error.clone(),
            cx,
        )
    }
}
