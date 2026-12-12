use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::form::{Field, Form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Task, Window, div, px,
};

use crate::db::Session;
use crate::model::{
    ConnectionConfig, ConnectionDraft, DbKind, category_of, split_uri, strip_password, with_password,
};
use crate::state::{AppState, PasswordChange, run_db};
use crate::ui::path_input::{PathInput, PathInputEvent};

enum TestState {
    Idle,
    Running(#[allow(dead_code)] Task<()>),
    Passed,
    Failed(SharedString),
}

pub struct ConnectionForm {
    app: Entity<AppState>,
    editing: Option<String>,
    name: Entity<InputState>,
    category: Entity<PathInput>,
    uri: Entity<InputState>,
    password: Entity<InputState>,
    password_touched: bool,
    error: Option<SharedString>,
    test: TestState,
    _subscriptions: Vec<Subscription>,
}

impl ConnectionForm {
    pub fn open(app: Entity<AppState>, editing: Option<String>, window: &mut Window, cx: &mut App) {
        let config = editing.and_then(|id| app.read(cx).connection(&id).cloned());
        let title = if config.is_some() {
            "Edit Connection"
        } else {
            "New Connection"
        };
        let form = cx.new(|cx| ConnectionForm::new(app, config, window, cx));
        let focus_target = form.read(cx).uri.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let test_form = form.clone();
            let save_form = form.clone();
            dialog
                .title(title)
                .w(px(580.))
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                .child(form.clone())
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            Button::new("test-connection")
                                .outline()
                                .label("Test")
                                .on_click(move |_, _, cx| {
                                    test_form.update(cx, |form, cx| form.test(cx));
                                }),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("cancel")
                                .outline()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("save-connection")
                                .primary()
                                .label("Save")
                                .on_click(move |_, window, cx| {
                                    if save_form.update(cx, |form, cx| form.save(cx)) {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
        focus_target.update(cx, |input, cx| input.focus(window, cx));
    }

    fn new(
        app: Entity<AppState>,
        config: Option<ConnectionConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_text = config.as_ref().map(|config| config.name.clone()).unwrap_or_default();
        let folder_path = config
            .as_ref()
            .map(|config| config.folder_path())
            .unwrap_or_default();
        let uri_text = config.as_ref().map(|config| config.uri.clone()).unwrap_or_default();
        let password_placeholder = if config.is_some() {
            "Not changed"
        } else {
            "Optional"
        };

        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional. The default is the host name.")
                .default_value(name_text)
        });
        let category = cx.new(|cx| PathInput::new(folder_path, window, cx));
        let uri = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("mongodb://… or postgres://…")
                .default_value(uri_text)
        });
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(password_placeholder)
        });

        let subscriptions = vec![
            cx.subscribe_in(&uri, window, Self::on_uri_event),
            cx.subscribe_in(&password, window, Self::on_password_event),
            cx.subscribe_in(&name, window, Self::on_plain_event),
            cx.subscribe_in(&category, window, Self::on_category_event),
        ];

        Self {
            app,
            editing: config.map(|config| config.id),
            name,
            category,
            uri,
            password,
            password_touched: false,
            error: None,
            test: TestState::Idle,
            _subscriptions: subscriptions,
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save(cx) {
            window.close_dialog(cx);
        }
    }

    fn on_plain_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::PressEnter { .. } = event {
            self.submit(window, cx);
        }
    }

    fn on_category_event(
        &mut self,
        _: &Entity<PathInput>,
        event: &PathInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let PathInputEvent::Submit = event {
            self.submit(window, cx);
        }
    }

    fn on_password_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.password_touched = true;
                self.test = TestState::Idle;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.submit(window, cx),
            _ => {}
        }
    }

    fn on_uri_event(
        &mut self,
        uri: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let text = uri.read(cx).value();
                let has_password = split_uri(&text).is_some_and(|parts| parts.password.is_some());
                if has_password {
                    let (stripped, password) = strip_password(&text);
                    uri.update(cx, |uri, cx| uri.set_value(stripped, window, cx));
                    self.password.update(cx, |input, cx| {
                        input.set_value(password.unwrap_or_default(), window, cx)
                    });
                    self.password_touched = true;
                }
                self.error = None;
                self.test = TestState::Idle;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.submit(window, cx),
            _ => {}
        }
    }

    fn draft(&self, cx: &App) -> Result<ConnectionDraft, String> {
        let category = category_of(&self.category.read(cx).path(cx));
        ConnectionDraft::parse(
            &self.name.read(cx).value(),
            category.as_deref(),
            &self.uri.read(cx).value(),
        )
    }

    fn password_change(&self, cx: &App) -> PasswordChange {
        let typed = self.password.read(cx).value().to_string();
        if self.editing.is_some() && !self.password_touched {
            PasswordChange::Keep
        } else {
            PasswordChange::Set((!typed.is_empty()).then_some(typed))
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) -> bool {
        let draft = match self.draft(cx) {
            Ok(draft) => draft,
            Err(message) => {
                self.error = Some(message.into());
                cx.notify();
                return false;
            }
        };
        let password = self.password_change(cx);
        let editing = self.editing.clone();
        let result = self.app.update(cx, |app, cx| {
            app.save_connection(editing.as_deref(), draft, password, cx)
        });
        match result {
            Ok(_) => true,
            Err(error) => {
                self.error = Some(format!("The connection was not saved. {error:#}").into());
                cx.notify();
                false
            }
        }
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let draft = match self.draft(cx) {
            Ok(draft) => draft,
            Err(message) => {
                self.error = Some(message.into());
                cx.notify();
                return;
            }
        };
        self.error = None;
        let password = match self.password_change(cx) {
            PasswordChange::Set(password) => Ok(password),
            PasswordChange::Keep => match &self.editing {
                Some(id) => self.app.read(cx).password(id),
                None => Ok(None),
            },
        };
        let password = match password {
            Ok(password) => password,
            Err(error) => {
                self.test = TestState::Failed(format!("The password is not available. {error:#}").into());
                cx.notify();
                return;
            }
        };
        let kind = draft.kind;
        let uri = with_password(&draft.uri, password.as_deref());
        let task = cx.spawn(async move |this, cx| {
            let result = run_db(async move {
                let session = Session::connect(kind, &uri).await?;
                session.ping().await
            })
            .await;
            this.update(cx, |this, cx| {
                this.test = match result {
                    Ok(()) => TestState::Passed,
                    Err(error) => TestState::Failed(error.message.into()),
                };
                cx.notify();
            })
            .ok();
        });
        self.test = TestState::Running(task);
        cx.notify();
    }
}

impl Render for ConnectionForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = DbKind::from_uri(&self.uri.read(cx).value());
        let kind_label = match kind {
            Some(kind) => kind.label(),
            None => "The URI sets the database type.",
        };
        let feedback = if let Some(error) = &self.error {
            Some(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone())
                    .into_any_element(),
            )
        } else {
            match &self.test {
                TestState::Idle => None,
                TestState::Running(_) => Some(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().small())
                        .child("Heimlich tests the connection…")
                        .into_any_element(),
                ),
                TestState::Passed => Some(
                    div()
                        .text_sm()
                        .text_color(cx.theme().success)
                        .child("The connection works.")
                        .into_any_element(),
                ),
                TestState::Failed(message) => Some(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(message.clone())
                        .into_any_element(),
                ),
            }
        };
        v_flex()
            .gap_3()
            .child(
                Form::new()
                    .child(
                        Field::new()
                            .label("URI")
                            .description(kind_label)
                            .child(Input::new(&self.uri)),
                    )
                    .child(
                        Field::new()
                            .label("Password")
                            .description("Heimlich keeps the password out of the connection file.")
                            .child(Input::new(&self.password).mask_toggle()),
                    )
                    .child(Field::new().label("Name").child(Input::new(&self.name)))
                    .child(
                        Field::new()
                            .label("Category")
                            .description("Optional. Each part is one folder level in the sidebar.")
                            .child(self.category.clone()),
                    ),
            )
            .children(feedback)
    }
}
