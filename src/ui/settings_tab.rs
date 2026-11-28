use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::setting::{
    NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage, Settings,
};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, Keystroke, ParentElement as _, Render, SharedString, Styled as _, Subscription,
    WeakEntity, Window, div, px,
};

use crate::actions::{COMMANDS, Command, conflict, keys_text, parse_keys, sections};
use crate::prefs::{
    DEFAULT_FIND_LIMIT, MAX_FIND_LIMIT, MIN_FIND_LIMIT, MongoQueryMode, Preferences, ResultView,
    ThemeChoice,
};
use crate::state::AppState;

const MODIFIER_KEYS: [&str; 8] = [
    "shift", "control", "ctrl", "alt", "cmd", "platform", "function", "fn",
];

pub struct SettingsTab {
    app: Entity<AppState>,
    recording: Option<&'static str>,
    message: Option<(SharedString, bool)>,
    focus_handle: FocusHandle,
    interceptor: Option<Subscription>,
    _subscription: Subscription,
}

fn options<T: Copy>(all: &[T], key: fn(T) -> &'static str, label: fn(T) -> &'static str) -> Vec<(SharedString, SharedString)> {
    all.iter()
        .map(|item| (key(*item).into(), label(*item).into()))
        .collect()
}

fn keys_label(keys: &str, cx: &App) -> String {
    parse_keys(keys, cx)
        .map(|keystroke| Kbd::format(&keystroke))
        .unwrap_or_else(|| keys.to_string())
}

impl SettingsTab {
    pub fn new(app: Entity<AppState>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&app, |_, _, cx| cx.notify());
        Self {
            app,
            recording: None,
            message: None,
            focus_handle: cx.focus_handle(),
            interceptor: None,
            _subscription: subscription,
        }
    }

    pub fn title(&self) -> SharedString {
        "Settings".into()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    pub fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.recording = None;
        self.interceptor = None;
        cx.notify();
    }

    fn start_recording(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        self.recording = Some(id);
        self.message = None;
        self.interceptor = Some(cx.intercept_keystrokes(move |event, _, cx| {
            let keystroke = event.keystroke.clone();
            let handled = weak
                .update(cx, |this, cx| this.record(&keystroke, cx))
                .unwrap_or(false);
            if handled {
                cx.stop_propagation();
            }
        }));
        cx.notify();
    }

    fn record(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.recording else {
            return false;
        };
        let key = keystroke.key.as_str();
        if key.is_empty() || MODIFIER_KEYS.contains(&key) {
            return true;
        }
        let modifiers = keystroke.modifiers;
        if key == "escape" && !modifiers.modified() {
            self.stop_recording(cx);
            return true;
        }
        let is_function_key = key.len() > 1 && key.starts_with('f') && key[1..].parse::<u8>().is_ok();
        if !(modifiers.platform || modifiers.control || modifiers.alt || is_function_key) {
            self.message = Some(("Use a minimum of one of these keys: ⌘, ⌃, or ⌥.".into(), true));
            cx.notify();
            return true;
        }
        let keys = keys_text(keystroke, cx);
        let overrides = self.app.read(cx).prefs().keybindings.clone();
        if let Some(other) = conflict(id, &keys, &overrides, cx) {
            self.message = Some((
                format!("{} is already the shortcut of “{}”.", keys_label(&keys, cx), other.label).into(),
                true,
            ));
            cx.notify();
            return true;
        }
        let is_default = Command::find(id).is_some_and(|command| {
            command.default_keys.len() == 1
                && parse_keys(command.default_keys[0], cx)
                    .is_some_and(|default| default.modifiers == modifiers && default.key == keystroke.key)
        });
        self.app.update(cx, |app, cx| {
            app.update_prefs(
                |prefs| {
                    if is_default {
                        prefs.keybindings.remove(id);
                    } else {
                        prefs.keybindings.insert(id.to_string(), Some(keys));
                    }
                },
                cx,
            )
        });
        self.message = None;
        self.stop_recording(cx);
        true
    }

    fn remove(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.stop_recording(cx);
        self.message = None;
        self.app.update(cx, |app, cx| {
            app.update_prefs(
                |prefs| {
                    prefs.keybindings.insert(id.to_string(), None);
                },
                cx,
            )
        });
    }

    fn reset(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.stop_recording(cx);
        let Some(command) = Command::find(id) else {
            return;
        };
        let mut overrides = self.app.read(cx).prefs().keybindings.clone();
        overrides.remove(id);
        let taken = command
            .default_keys
            .iter()
            .find_map(|keys| conflict(id, keys, &overrides, cx).map(|other| (*keys, other)));
        if let Some((keys, other)) = taken {
            self.message = Some((
                format!(
                    "{} is now the shortcut of “{}”. Change that shortcut first.",
                    keys_label(keys, cx),
                    other.label
                )
                .into(),
                true,
            ));
            cx.notify();
            return;
        }
        self.message = None;
        self.app.update(cx, |app, cx| {
            app.update_prefs(
                |prefs| {
                    prefs.keybindings.remove(id);
                },
                cx,
            )
        });
    }

    fn reset_all(&mut self, cx: &mut Context<Self>) {
        self.stop_recording(cx);
        self.message = None;
        self.app
            .update(cx, |app, cx| app.update_prefs(|prefs| prefs.keybindings.clear(), cx));
    }

    fn general_page(&self) -> SettingPage {
        let read = |app: &Entity<AppState>, get: fn(&Preferences) -> &'static str| {
            let app = app.clone();
            move |cx: &App| SharedString::from(get(app.read(cx).prefs()))
        };
        let write = |app: &Entity<AppState>, set: fn(&mut Preferences, &str)| {
            let app = app.clone();
            move |value: SharedString, cx: &mut App| {
                app.update(cx, |app, cx| app.update_prefs(|prefs| set(prefs, &value), cx));
            }
        };
        let limit_app = self.app.clone();
        let limit_writer = self.app.clone();
        SettingPage::new("General")
            .default_open(true)
            .group(
                SettingGroup::new().title("Appearance").item(
                    SettingItem::new(
                        "Theme",
                        SettingField::dropdown(
                            options(&ThemeChoice::ALL, ThemeChoice::key, ThemeChoice::label),
                            read(&self.app, |prefs| prefs.theme.key()),
                            write(&self.app, |prefs, value| {
                                prefs.theme = ThemeChoice::from_key(value).unwrap_or_default();
                            }),
                        )
                        .default_value(ThemeChoice::default().key()),
                    )
                    .description("Heimlich can use the macOS appearance, or a fixed theme."),
                ),
            )
            .group(
                SettingGroup::new()
                    .title("MongoDB")
                    .item(
                        SettingItem::new(
                            "Query mode",
                            SettingField::dropdown(
                                options(&MongoQueryMode::ALL, MongoQueryMode::key, MongoQueryMode::label),
                                read(&self.app, |prefs| prefs.mongo_query_mode.key()),
                                write(&self.app, |prefs, value| {
                                    prefs.mongo_query_mode =
                                        MongoQueryMode::from_key(value).unwrap_or_default();
                                }),
                            )
                            .default_value(MongoQueryMode::default().key()),
                        )
                        .description("A new MongoDB tab starts in this mode. Each tab can change its mode."),
                    )
                    .item(
                        SettingItem::new(
                            "Result view",
                            SettingField::dropdown(
                                options(&ResultView::ALL, ResultView::key, ResultView::label),
                                read(&self.app, |prefs| prefs.mongo_result_view.key()),
                                write(&self.app, |prefs, value| {
                                    prefs.mongo_result_view = ResultView::from_key(value).unwrap_or_default();
                                }),
                            )
                            .default_value(ResultView::default().key()),
                        )
                        .description("A new MongoDB tab shows its documents in this view."),
                    )
                    .item(
                        SettingItem::new(
                            "Documents for each page",
                            SettingField::number_input(
                                NumberFieldOptions {
                                    min: MIN_FIND_LIMIT as f64,
                                    max: MAX_FIND_LIMIT as f64,
                                    step: 10.0,
                                },
                                move |cx: &App| limit_app.read(cx).prefs().find_limit as f64,
                                move |value: f64, cx: &mut App| {
                                    limit_writer.update(cx, |app, cx| {
                                        app.update_prefs(|prefs| prefs.find_limit = value as i64, cx)
                                    });
                                },
                            )
                            .default_value(DEFAULT_FIND_LIMIT as f64),
                        )
                        .description("Heimlich uses this limit when a query gives no limit."),
                    ),
            )
    }

    fn shortcut_row(
        view: &WeakEntity<Self>,
        command: &'static Command,
        _: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement + use<> {
        let Some(this) = view.upgrade() else {
            return div().into_any_element();
        };
        let state = this.read(cx);
        let overrides = &state.app.read(cx).prefs().keybindings;
        let keys = command.keys(overrides);
        let changed = command.is_changed(overrides);
        let recording = state.recording == Some(command.id);
        let muted = cx.theme().muted_foreground;
        let id = command.id;
        let listener = |action: fn(&mut Self, &'static str, &mut Context<Self>)| {
            let view = view.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = view.update(cx, |this, cx| action(this, id, cx));
            }
        };
        h_flex()
            .w_full()
            .gap_2()
            .py_1()
            .text_sm()
            .child(div().flex_1().min_w_0().child(command.label))
            .map(|row| {
                if recording {
                    row.child(div().text_xs().text_color(cx.theme().warning).child("Press the new keys. Esc cancels."))
                } else if keys.is_empty() {
                    row.child(div().text_xs().text_color(muted).child("No shortcut"))
                } else {
                    row.children(
                        keys.iter()
                            .filter_map(|keys| parse_keys(keys, cx))
                            .map(|keystroke| Kbd::new(keystroke).into_any_element()),
                    )
                }
            })
            .child(
                Button::new(SharedString::from(format!("change-{id}")))
                    .xsmall()
                    .outline()
                    .label(if recording { "Cancel" } else { "Change" })
                    .on_click({
                        let view = view.clone();
                        move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if this.recording == Some(id) {
                                    this.stop_recording(cx);
                                } else {
                                    this.start_recording(id, cx);
                                }
                            });
                        }
                    }),
            )
            .child(
                Button::new(SharedString::from(format!("remove-{id}")))
                    .xsmall()
                    .ghost()
                    .icon(IconName::Close)
                    .tooltip("Remove the shortcut")
                    .on_click(listener(Self::remove)),
            )
            .child(
                div().w(px(52.)).flex_shrink_0().when(changed, |cell| {
                    cell.child(
                        Button::new(SharedString::from(format!("reset-{id}")))
                            .xsmall()
                            .ghost()
                            .label("Reset")
                            .tooltip("Use the default shortcut")
                            .on_click(listener(Self::reset)),
                    )
                }),
            )
            .into_any_element()
    }

    fn shortcuts_page(&self, cx: &mut Context<Self>) -> SettingPage {
        let view = cx.entity().downgrade();
        let message_view = view.clone();
        let reset_view = view.clone();
        let header = SettingGroup::new().item(SettingItem::render(move |_, _, cx| {
            let message = message_view
                .upgrade()
                .and_then(|this| this.read(cx).message.clone());
            let reset_view = reset_view.clone();
            let (text, color) = match message {
                Some((text, true)) => (text, cx.theme().danger),
                Some((text, false)) => (text, cx.theme().muted_foreground),
                None => (
                    "Click Change, then press the new keys. Text fields keep their own editing keys.".into(),
                    cx.theme().muted_foreground,
                ),
            };
            h_flex()
                .w_full()
                .gap_2()
                .text_xs()
                .child(div().id("shortcut-message").flex_1().min_w_0().text_color(color).child(text))
                .child(
                    Button::new("reset-all-shortcuts")
                        .xsmall()
                        .outline()
                        .label("Reset all")
                        .on_click(move |_, _, cx| {
                            let _ = reset_view.update(cx, |this, cx| this.reset_all(cx));
                        }),
                )
        }));
        let groups = sections().into_iter().map(|section| {
            let items = COMMANDS
                .iter()
                .filter(move |command| command.section == section)
                .map(|command| {
                    let view = view.clone();
                    SettingItem::render(move |_, window, cx| Self::shortcut_row(&view, command, window, cx))
                        .keywords([command.label, section])
                });
            SettingGroup::new().title(section).items(items)
        });
        SettingPage::new("Keyboard Shortcuts")
            .group(header)
            .groups(groups)
    }
}

impl Focusable for SettingsTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = [self.general_page(), self.shortcuts_page(cx)];
        v_flex()
            .id("settings-tab")
            .track_focus(&self.focus_handle)
            .size_full()
            .child(Settings::new("settings").sidebar_width(px(220.)).pages(pages))
    }
}
