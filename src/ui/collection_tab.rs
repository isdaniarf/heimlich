use std::future::Future;
use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::form::{Field, Form};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, div, px,
};
use mongodb::bson::{Bson, Document};

use crate::db::mongo::{
    CollectionDetails, IndexChange, IndexDetails, MongoSession, compact_json, default_index_name,
    index_options, keys_label, number, plan_index_change, pretty_document,
};
use crate::db::shell_json::parse_document;
use crate::db::{DbError, Session};
use crate::state::{AppEvent, AppState, Status, run_db};

const ID_INDEX: &str = "_id_";
const VALIDATION_LEVELS: [&str; 3] = ["strict", "moderate", "off"];
const VALIDATION_ACTIONS: [&str; 2] = ["error", "warn"];

pub enum CollectionTabEvent {
    OpenDocuments,
}

enum LoadState {
    Loading,
    Ready(Box<CollectionDetails>),
    Failed(SharedString),
}

pub struct CollectionTab {
    app: Entity<AppState>,
    conn_id: String,
    database: String,
    collection: String,
    state: LoadState,
    busy: bool,
    validator: Entity<EditorState>,
    validation_level: &'static str,
    validation_action: &'static str,
    focus_handle: FocusHandle,
    task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CollectionTabEvent> for CollectionTab {}

pub fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 4] = ["kB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.;
    let mut unit = 0;
    while value >= 1000. && unit + 1 < UNITS.len() {
        value /= 1000.;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn format_count(count: i64) -> String {
    let digits = count.unsigned_abs().to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    if count < 0 {
        text.insert(0, '-');
    }
    text
}

pub fn index_properties(spec: &Document) -> Vec<String> {
    let mut properties = Vec::new();
    let flag = |name: &str| spec.get_bool(name).unwrap_or(false);
    if flag("unique") {
        properties.push("unique".to_string());
    }
    if flag("sparse") {
        properties.push("sparse".to_string());
    }
    if let Some(seconds) = number(spec.get("expireAfterSeconds")) {
        properties.push(format!("TTL {seconds} s"));
    }
    if spec.contains_key("partialFilterExpression") {
        properties.push("partial".to_string());
    }
    if spec.contains_key("collation") {
        properties.push("collation".to_string());
    }
    if flag("hidden") {
        properties.push("hidden".to_string());
    }
    properties
}

pub fn stat_tile(label: &'static str, value: Option<String>, cx: &App) -> gpui_kit::Div {
    v_flex()
        .px_3()
        .py_2()
        .min_w(px(132.))
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(div().text_base().child(value.unwrap_or_else(|| "—".into())))
}

pub fn property_tag(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .px_1p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub fn section_title(title: &'static str, note: Option<&'static str>, cx: &App) -> gpui_kit::Div {
    h_flex()
        .gap_3()
        .items_end()
        .child(
            div()
                .text_sm()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(note.map(|note| {
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(note)
        }))
}

fn pick(options: &[&'static str], value: Option<&str>) -> &'static str {
    value
        .and_then(|value| options.iter().find(|option| **option == value))
        .copied()
        .unwrap_or(options[0])
}

fn other_options(options: &Document) -> Document {
    options
        .iter()
        .filter(|(name, _)| {
            !matches!(name.as_str(), "validator" | "validationLevel" | "validationAction")
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

impl CollectionTab {
    pub fn new(
        app: Entity<AppState>,
        conn_id: String,
        database: String,
        collection: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let validator = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(false)
                .soft_wrap(true)
                .placeholder("{ $jsonSchema: { required: [\"status\"] } }")
        });
        let subscriptions = vec![cx.subscribe_in(&app, window, Self::on_app_event)];
        let mut this = Self {
            app,
            conn_id,
            database,
            collection,
            state: LoadState::Loading,
            busy: false,
            validator,
            validation_level: VALIDATION_LEVELS[0],
            validation_action: VALIDATION_ACTIONS[0],
            focus_handle: cx.focus_handle(),
            task: None,
            _subscriptions: subscriptions,
        };
        this.reload(window, cx);
        this
    }

    pub fn conn_id(&self) -> &str {
        &self.conn_id
    }

    pub fn title(&self) -> SharedString {
        format!("{} (info)", self.collection).into()
    }

    pub fn shows(&self, database: &str, collection: &str) -> bool {
        self.database == database && self.collection == collection
    }

    pub fn target(&self) -> (&str, &str) {
        (&self.database, &self.collection)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    fn session(&self, cx: &App) -> Option<Arc<Session>> {
        self.app.read(cx).session(&self.conn_id)
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else {
            let status = self.app.read(cx).status(&self.conn_id);
            if matches!(status, Status::Disconnected | Status::Failed(_)) {
                let conn_id = self.conn_id.clone();
                self.app.update(cx, |app, cx| app.connect(&conn_id, cx));
            }
            self.state = LoadState::Loading;
            self.task = None;
            cx.notify();
            return;
        };
        let (database, collection) = (self.database.clone(), self.collection.clone());
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = run_db(async move {
                session
                    .as_mongo()?
                    .collection_details(&database, &collection)
                    .await
            })
            .await;
            this.update_in(cx, |this, window, cx| this.finish_load(result, window, cx))
                .ok();
        }));
        cx.notify();
    }

    fn finish_load(
        &mut self,
        result: Result<CollectionDetails, DbError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.task = None;
        self.busy = false;
        match result {
            Ok(details) => {
                let validator = details
                    .options
                    .get_document("validator")
                    .map(|validator| pretty_document(validator.clone()))
                    .unwrap_or_default();
                self.validator
                    .update(cx, |editor, cx| editor.set_value(validator, window, cx));
                self.validation_level =
                    pick(&VALIDATION_LEVELS, details.options.get_str("validationLevel").ok());
                self.validation_action =
                    pick(&VALIDATION_ACTIONS, details.options.get_str("validationAction").ok());
                self.state = LoadState::Ready(Box::new(details));
            }
            Err(error) => {
                self.state = LoadState::Failed(error.message.clone().into());
                let conn_id = self.conn_id.clone();
                self.app
                    .update(cx, |app, cx| app.report_error(&conn_id, &error, cx));
            }
        }
        cx.notify();
    }

    fn on_app_event(
        &mut self,
        app: &Entity<AppState>,
        event: &AppEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let AppEvent::SessionChanged(id) = event
            && *id == self.conn_id
        {
            let connected = app.read(cx).status(&self.conn_id) == Status::Connected;
            let waiting = self.task.is_none() && !matches!(self.state, LoadState::Ready(_));
            if connected && waiting {
                self.reload(window, cx);
            }
            cx.notify();
        }
    }

    fn notice(&self, text: impl Into<SharedString>, error: bool, cx: &mut Context<Self>) {
        self.app.update(cx, |app, cx| app.notice(text, error, cx));
    }

    fn operate<F>(
        &mut self,
        done: String,
        work: impl FnOnce(Arc<Session>, String, String) -> F,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: Future<Output = Result<(), DbError>> + Send + 'static,
    {
        if self.busy {
            return;
        }
        let Some(session) = self.session(cx) else {
            self.notice("The connection is not open.", true, cx);
            return;
        };
        self.busy = true;
        let work = work(session, self.database.clone(), self.collection.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = run_db(work).await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => this.notice(done, false, cx),
                    Err(error) => {
                        this.notice(error.message.clone(), true, cx);
                        let conn_id = this.conn_id.clone();
                        this.app
                            .update(cx, |app, cx| app.report_error(&conn_id, &error, cx));
                    }
                }
                this.reload(window, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn set_hidden(&mut self, name: String, hidden: bool, window: &mut Window, cx: &mut Context<Self>) {
        let done = if hidden {
            format!("The index {name} is hidden now.")
        } else {
            format!("The index {name} is visible now.")
        };
        self.operate(
            done,
            move |session, database, collection| async move {
                let mut change = Document::new();
                change.insert("hidden", hidden);
                session
                    .as_mongo()?
                    .modify_index(&database, &collection, &name, change)
                    .await
            },
            window,
            cx,
        );
    }

    fn confirm_drop(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let namespace = format!("{}.{}", self.database, self.collection);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let name = name.clone();
            alert
                .title(format!("Drop the index “{name}”?"))
                .description(format!(
                    "MongoDB removes the index from {namespace}. Queries that use the index can become slow."
                ))
                .confirm()
                .ok_text("Drop")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let name = name.clone();
                    let _ = view.update(cx, |this, cx| {
                        this.operate(
                            format!("Dropped the index {name}."),
                            move |session, database, collection| async move {
                                session
                                    .as_mongo()?
                                    .drop_index(&database, &collection, &name)
                                    .await
                            },
                            window,
                            cx,
                        )
                    });
                    true
                })
        });
    }

    fn save_validation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let validator = match parse_document(&self.validator.read(cx).value()) {
            Ok(validator) => validator,
            Err(error) => {
                self.notice(format!("Validator: {error}"), true, cx);
                return;
            }
        };
        let (level, action) = (self.validation_level, self.validation_action);
        self.operate(
            "Saved the validation rules.".to_string(),
            move |session, database, collection| async move {
                session
                    .as_mongo()?
                    .set_validation(&database, &collection, validator, level, action)
                    .await
            },
            window,
            cx,
        );
    }

    fn render_stats(&self, details: &CollectionDetails, cx: &App) -> AnyElement {
        let stat = |label: &'static str, value: Option<String>| stat_tile(label, value, cx);
        let stats = &details.stats;
        let count = |name: &str| number(stats.get(name)).map(format_count);
        let bytes = |name: &str| number(stats.get(name)).map(format_bytes);
        h_flex()
            .gap_3()
            .flex_wrap()
            .child(stat("Documents", count("count")))
            .child(stat("Average document", bytes("avgObjSize")))
            .child(stat("Data size", bytes("size")))
            .child(stat("Storage size", bytes("storageSize")))
            .child(stat("Indexes", Some(format_count(details.indexes.len() as i64))))
            .child(stat("Index size", bytes("totalIndexSize")))
            .into_any_element()
    }

    fn render_index(&self, position: usize, index: &IndexDetails, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let hidden = index.spec.get_bool("hidden").unwrap_or(false);
        let is_id = index.name == ID_INDEX;
        let keys = index
            .spec
            .get_document("key")
            .map(keys_label)
            .unwrap_or_default();
        let tags: Vec<gpui_kit::Div> = index_properties(&index.spec)
            .into_iter()
            .map(|text| property_tag(text, cx))
            .collect();
        let name = index.name.clone();
        let edited = index.clone();
        let hide_name = index.name.clone();
        let drop_name = index.name.clone();
        h_flex()
            .w_full()
            .min_h_9()
            .px_3()
            .gap_3()
            .text_sm()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .w(px(220.))
                    .flex_shrink_0()
                    .truncate()
                    .when(hidden, |this| this.text_color(muted))
                    .child(name),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .child(keys),
            )
            .child(
                h_flex()
                    .w(px(210.))
                    .flex_shrink_0()
                    .gap_1()
                    .flex_wrap()
                    .children(tags),
            )
            .child(
                div()
                    .w(px(76.))
                    .flex_shrink_0()
                    .text_right()
                    .text_color(muted)
                    .child(index.size.map(format_bytes).unwrap_or_else(|| "—".into())),
            )
            .child(
                div()
                    .w(px(64.))
                    .flex_shrink_0()
                    .text_right()
                    .text_color(muted)
                    .child(index.uses.map(format_count).unwrap_or_else(|| "—".into())),
            )
            .child(
                h_flex()
                    .w(px(96.))
                    .flex_shrink_0()
                    .gap_1()
                    .justify_end()
                    .when(!is_id, |this| {
                        this.child(
                            Button::new(("edit-index", position))
                                .ghost()
                                .xsmall()
                                .icon(Lucide::Pencil)
                                .tooltip("Edit the index")
                                .disabled(self.busy)
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    IndexForm::open(cx.entity(), Some(edited.clone()), window, cx);
                                })),
                        )
                        .child(
                            Button::new(("hide-index", position))
                                .ghost()
                                .xsmall()
                                .icon(if hidden { Lucide::Eye } else { Lucide::EyeOff })
                                .tooltip(if hidden {
                                    "Show the index to the query planner"
                                } else {
                                    "Hide the index from the query planner"
                                })
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.set_hidden(hide_name.clone(), !hidden, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("drop-index", position))
                                .ghost()
                                .xsmall()
                                .icon(Lucide::Trash)
                                .tooltip("Drop the index")
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_drop(drop_name.clone(), window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_indexes(&self, details: &CollectionDetails, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let head = |label: &'static str| div().text_xs().text_color(muted).child(label);
        let header = h_flex()
            .w_full()
            .h_8()
            .px_3()
            .gap_3()
            .child(head("Name").w(px(220.)).flex_shrink_0())
            .child(head("Keys").flex_1().min_w_0())
            .child(head("Properties").w(px(210.)).flex_shrink_0())
            .child(head("Size").w(px(76.)).flex_shrink_0().text_right())
            .child(head("Uses").w(px(64.)).flex_shrink_0().text_right())
            .child(div().w(px(96.)).flex_shrink_0());
        let rows: Vec<AnyElement> = details
            .indexes
            .iter()
            .enumerate()
            .map(|(position, index)| self.render_index(position, index, cx))
            .collect();
        v_flex()
            .w_full()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(header)
            .children(rows)
            .into_any_element()
    }

    fn render_choice(
        &self,
        id: &'static str,
        options: &'static [&'static str],
        current: &'static str,
        set: fn(&mut Self, &'static str),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap_1()
            .children(options.iter().enumerate().map(|(position, option)| {
                let option = *option;
                Button::new((id, position))
                    .xsmall()
                    .outline()
                    .label(option)
                    .selected(option == current)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        set(this, option);
                        cx.notify();
                    }))
            }))
            .into_any_element()
    }

    fn render_validation(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let label = |text: &'static str| div().text_xs().text_color(muted).child(text);
        v_flex()
            .gap_2()
            .child(
                div()
                    .h(px(150.))
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .child(
                        Editor::new(&self.validator)
                            .appearance(false)
                            .bordered(false)
                            .size_full(),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(label("Level"))
                    .child(self.render_choice(
                        "validation-level",
                        &VALIDATION_LEVELS,
                        self.validation_level,
                        |this, value| this.validation_level = value,
                        cx,
                    ))
                    .child(label("Action"))
                    .child(self.render_choice(
                        "validation-action",
                        &VALIDATION_ACTIONS,
                        self.validation_action,
                        |this, value| this.validation_action = value,
                        cx,
                    ))
                    .child(div().flex_1())
                    .child(
                        Button::new("save-validation")
                            .small()
                            .outline()
                            .label("Save Validation")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.save_validation(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_details(&self, details: &CollectionDetails, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut sections = Vec::new();
        let options = other_options(&details.options);
        let options_block = (!options.is_empty()).then(|| {
            v_flex()
                .gap_2()
                .child(section_title("Options", None, cx))
                .child(
                    div()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .whitespace_normal()
                        .child(pretty_document(options)),
                )
                .into_any_element()
        });
        if details.kind == "view" {
            sections.push(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("This object is a view. A view has no indexes and no validation rules.")
                    .into_any_element(),
            );
            sections.extend(options_block);
            return sections;
        }
        sections.push(self.render_stats(details, cx));
        sections.push(
            v_flex()
                .gap_2()
                .child(
                    section_title(
                        "Indexes",
                        Some("The Uses column shows the operations since the last server start."),
                        cx,
                    )
                    .child(
                        Button::new("new-index")
                            .small()
                            .outline()
                            .icon(IconName::Plus)
                            .label("New Index")
                            .disabled(self.busy)
                            .on_click(cx.listener(|_, _, window, cx| {
                                IndexForm::open(cx.entity(), None, window, cx);
                            })),
                    ),
                )
                .child(self.render_indexes(details, cx))
                .into_any_element(),
        );
        sections.push(
            v_flex()
                .gap_2()
                .child(section_title(
                    "Validation",
                    Some("MongoDB checks each insert and each update against these rules."),
                    cx,
                ))
                .child(self.render_validation(cx))
                .into_any_element(),
        );
        sections.extend(options_block);
        sections
    }
}

impl Focusable for CollectionTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CollectionTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let loading = self.task.is_some() || self.busy;
        let kind = match &self.state {
            LoadState::Ready(details) => Some(details.kind.clone()),
            _ => None,
        };
        let header = h_flex()
            .gap_2()
            .child(Icon::new(Lucide::Table).text_color(muted))
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(format!("{}.{}", self.database, self.collection)),
            )
            .children(kind.map(|kind| div().text_xs().text_color(muted).child(kind)))
            .when(loading, |this| this.child(Spinner::new().small()))
            .child(div().flex_1())
            .child(
                Button::new("open-documents")
                    .small()
                    .outline()
                    .label("Open Documents")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CollectionTabEvent::OpenDocuments))),
            )
            .child(
                Button::new("reload-collection")
                    .small()
                    .outline()
                    .icon(Lucide::RefreshCw)
                    .tooltip("Load the information again")
                    .disabled(loading)
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
            );
        let body: Vec<AnyElement> = match &self.state {
            LoadState::Loading => vec![
                div()
                    .text_sm()
                    .text_color(muted)
                    .child("Heimlich loads the collection information…")
                    .into_any_element(),
            ],
            LoadState::Failed(message) => vec![
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(message.clone())
                    .into_any_element(),
            ],
            LoadState::Ready(details) => {
                let details = details.clone();
                self.render_details(&details, cx)
            }
        };
        v_flex()
            .id(("collection-tab", cx.entity_id()))
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_5()
            .child(header)
            .children(body)
    }
}

pub struct IndexForm {
    tab: WeakEntity<CollectionTab>,
    existing: Option<IndexDetails>,
    keys: Entity<InputState>,
    name: Entity<InputState>,
    ttl: Entity<InputState>,
    partial: Entity<InputState>,
    extra: Entity<InputState>,
    unique: bool,
    sparse: bool,
    hidden: bool,
    error: Option<SharedString>,
    task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

struct IndexDraft {
    keys: Document,
    options: Document,
}

async fn apply_index(
    mongo: &MongoSession,
    database: &str,
    collection: &str,
    existing: Option<IndexDetails>,
    draft: IndexDraft,
) -> Result<String, DbError> {
    let Some(existing) = existing else {
        let name = mongo
            .create_index(database, collection, draft.keys, draft.options)
            .await?;
        return Ok(format!("Created the index {name}."));
    };
    match plan_index_change(&existing.spec, &draft.keys, &draft.options) {
        IndexChange::Nothing => Ok("The index did not change.".to_string()),
        IndexChange::Modify(change) => {
            mongo
                .modify_index(database, collection, &existing.name, change)
                .await?;
            Ok(format!("Changed the index {}.", existing.name))
        }
        IndexChange::Recreate => {
            let name = mongo
                .replace_index(database, collection, &existing.spec, draft.keys, draft.options)
                .await?;
            Ok(format!("Created the index {name} again with the new settings."))
        }
    }
}

impl IndexForm {
    pub fn open(
        tab: Entity<CollectionTab>,
        existing: Option<IndexDetails>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = match &existing {
            Some(index) => format!("Edit Index “{}”", index.name),
            None => "New Index".to_string(),
        };
        let save_label = if existing.is_some() { "Save" } else { "Create" };
        let form = cx.new(|cx| IndexForm::new(tab.downgrade(), existing, window, cx));
        let focus_target = form.read(cx).keys.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let save_form = form.clone();
            dialog
                .title(title.clone())
                .w(px(600.))
                .overlay_closable(false)
                .child(form.clone())
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            Button::new("cancel-index")
                                .outline()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("save-index")
                                .primary()
                                .label(save_label)
                                .on_click(move |_, window, cx| {
                                    save_form.update(cx, |form, cx| form.save(window, cx));
                                }),
                        ),
                )
        });
        focus_target.update(cx, |input, cx| input.focus(window, cx));
    }

    fn new(
        tab: WeakEntity<CollectionTab>,
        existing: Option<IndexDetails>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let spec = existing.as_ref().map(|index| index.spec.clone()).unwrap_or_default();
        let flag = |name: &str| spec.get_bool(name).unwrap_or(false);
        let keys_text = spec.get_document("key").map(compact_json).unwrap_or_default();
        let default_name = spec.get_document("key").map(default_index_name).ok();
        let name_text = spec
            .get_str("name")
            .ok()
            .filter(|name| default_name.as_deref() != Some(*name))
            .unwrap_or_default()
            .to_string();
        let ttl_text = number(spec.get("expireAfterSeconds"))
            .map(|seconds| seconds.to_string())
            .unwrap_or_default();
        let partial_text = spec
            .get_document("partialFilterExpression")
            .map(compact_json)
            .unwrap_or_default();
        let shown = ["unique", "sparse", "hidden", "expireAfterSeconds", "partialFilterExpression"];
        let extra: Document = index_options(&spec)
            .into_iter()
            .filter(|(name, _)| !shown.contains(&name.as_str()))
            .collect();
        let extra_text = if extra.is_empty() {
            String::new()
        } else {
            compact_json(&extra)
        };
        let mut input = |placeholder: &'static str, value: String| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let keys = input("{ status: 1, createdAt: -1 }", keys_text);
        let name = input("Optional. The default comes from the keys.", name_text);
        let ttl = input("Optional. Seconds before MongoDB deletes a document.", ttl_text);
        let partial = input("Optional. For example: { status: \"ACTIVE\" }", partial_text);
        let extra = input("Optional. For example: { collation: { locale: \"en\" } }", extra_text);
        let subscriptions = [&keys, &name, &ttl, &partial, &extra]
            .into_iter()
            .map(|input| cx.subscribe_in(input, window, Self::on_input_event))
            .collect();
        Self {
            tab,
            existing,
            keys,
            name,
            ttl,
            partial,
            extra,
            unique: flag("unique"),
            sparse: flag("sparse"),
            hidden: flag("hidden"),
            error: None,
            task: None,
            _subscriptions: subscriptions,
        }
    }

    fn on_input_event(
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
            InputEvent::PressEnter { .. } => self.save(window, cx),
            _ => {}
        }
    }

    fn draft(&self, cx: &App) -> Result<IndexDraft, String> {
        let keys = parse_document(&self.keys.read(cx).value()).map_err(|error| format!("Keys: {error}"))?;
        if keys.is_empty() {
            return Err("Keys: enter a minimum of one field, for example { status: 1 }.".into());
        }
        let mut options = parse_document(&self.extra.read(cx).value())
            .map_err(|error| format!("More options: {error}"))?;
        for (name, enabled) in [("unique", self.unique), ("sparse", self.sparse), ("hidden", self.hidden)] {
            if enabled {
                options.insert(name, true);
            }
        }
        let ttl = self.ttl.read(cx).value();
        if !ttl.trim().is_empty() {
            let seconds = ttl
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|seconds| *seconds >= 0)
                .ok_or("TTL: enter a number of seconds that is not negative.")?;
            options.insert("expireAfterSeconds", seconds);
        }
        let partial = self.partial.read(cx).value();
        if !partial.trim().is_empty() {
            let filter = parse_document(&partial).map_err(|error| format!("Partial filter: {error}"))?;
            options.insert("partialFilterExpression", Bson::Document(filter));
        }
        let name = self.name.read(cx).value();
        if !name.trim().is_empty() {
            options.insert("name", name.trim());
        }
        Ok(IndexDraft { keys, options })
    }

    fn plan(&self, cx: &App) -> Option<IndexChange> {
        let existing = self.existing.as_ref()?;
        let draft = self.draft(cx).ok()?;
        Some(plan_index_change(&existing.spec, &draft.keys, &draft.options))
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.task.is_some() {
            return;
        }
        let draft = match self.draft(cx) {
            Ok(draft) => draft,
            Err(message) => {
                self.error = Some(message.into());
                cx.notify();
                return;
            }
        };
        let target = self.tab.upgrade().and_then(|tab| {
            let tab = tab.read(cx);
            Some((tab.session(cx)?, tab.database.clone(), tab.collection.clone()))
        });
        let Some((session, database, collection)) = target else {
            self.error = Some("The connection is not open.".into());
            cx.notify();
            return;
        };
        let existing = self.existing.clone();
        let tab = self.tab.clone();
        self.error = None;
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = run_db(async move {
                apply_index(session.as_mongo()?, &database, &collection, existing, draft).await
            })
            .await;
            this.update_in(cx, |this, window, cx| {
                this.task = None;
                match result {
                    Ok(message) => {
                        window.close_dialog(cx);
                        let _ = tab.update(cx, |tab, cx| {
                            tab.notice(message, false, cx);
                            tab.reload(window, cx);
                        });
                    }
                    Err(error) => {
                        this.error = Some(error.message.into());
                        let _ = tab.update(cx, |tab, cx| tab.reload(window, cx));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn render_flag(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        set: fn(&mut Self, bool),
        cx: &mut Context<Self>,
    ) -> Checkbox {
        let view = cx.entity().downgrade();
        Checkbox::new(id)
            .label(label)
            .checked(checked)
            .on_click(move |checked, _, cx| {
                let checked = *checked;
                let _ = view.update(cx, |this, cx| {
                    set(this, checked);
                    this.error = None;
                    cx.notify();
                });
            })
    }
}

impl Render for IndexForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let default_name = parse_document(&self.keys.read(cx).value())
            .ok()
            .filter(|keys| !keys.is_empty())
            .map(|keys| default_index_name(&keys));
        let name_note = match default_name {
            Some(name) => format!("The default name is {name}."),
            None => "The default name comes from the keys.".to_string(),
        };
        let feedback = if let Some(error) = &self.error {
            Some(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone())
                    .into_any_element(),
            )
        } else if self.task.is_some() {
            Some(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(muted)
                    .child(Spinner::new().small())
                    .child("MongoDB builds the index…")
                    .into_any_element(),
            )
        } else {
            match self.plan(cx) {
                Some(IndexChange::Recreate) => Some(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child("For this change, Heimlich drops the index and creates it again. Queries cannot use the index during that time.")
                        .into_any_element(),
                ),
                Some(IndexChange::Modify(_)) => Some(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("MongoDB can apply this change without a new index build.")
                        .into_any_element(),
                ),
                _ => None,
            }
        };
        v_flex()
            .gap_3()
            .child(
                Form::new()
                    .child(
                        Field::new()
                            .label("Keys")
                            .description("Use 1 for ascending and -1 for descending. Other types: \"text\", \"2dsphere\", \"hashed\".")
                            .child(Input::new(&self.keys)),
                    )
                    .child(
                        Field::new()
                            .label("Name")
                            .description(name_note)
                            .child(Input::new(&self.name)),
                    )
                    .child(
                        Field::new().label("Properties").child(
                            h_flex()
                                .gap_5()
                                .child(self.render_flag("index-unique", "Unique", self.unique, |this, on| this.unique = on, cx))
                                .child(self.render_flag("index-sparse", "Sparse", self.sparse, |this, on| this.sparse = on, cx))
                                .child(self.render_flag("index-hidden", "Hidden", self.hidden, |this, on| this.hidden = on, cx)),
                        ),
                    )
                    .child(Field::new().label("TTL").child(Input::new(&self.ttl)))
                    .child(
                        Field::new()
                            .label("Partial filter")
                            .child(Input::new(&self.partial)),
                    )
                    .child(
                        Field::new()
                            .label("More options")
                            .child(Input::new(&self.extra)),
                    ),
            )
            .children(feedback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    #[test]
    fn formats_sizes_and_counts() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1_000), "1.0 kB");
        assert_eq!(format_bytes(36_864), "36.9 kB");
        assert_eq!(format_bytes(5_260_000), "5.3 MB");
        assert_eq!(format_bytes(7_000_000_000), "7.0 GB");
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1,000");
        assert_eq!(format_count(1_234_567), "1,234,567");
        assert_eq!(format_count(-12_345), "-12,345");
    }

    #[test]
    fn lists_the_index_properties() {
        let spec = doc! {
            "v": 2,
            "key": { "createdAt": 1 },
            "name": "createdAt_1",
            "unique": true,
            "expireAfterSeconds": 3600,
            "partialFilterExpression": { "status": "DONE" },
            "hidden": true,
        };
        assert_eq!(index_properties(&spec), ["unique", "TTL 3600 s", "partial", "hidden"]);
        assert!(index_properties(&doc! { "key": { "_id": 1 }, "name": "_id_" }).is_empty());
    }

    #[test]
    fn separates_the_validation_options() {
        let options = doc! {
            "validator": { "a": 1 },
            "validationLevel": "moderate",
            "validationAction": "warn",
            "capped": true,
        };
        assert_eq!(other_options(&options), doc! { "capped": true });
        assert_eq!(pick(&VALIDATION_LEVELS, Some("moderate")), "moderate");
        assert_eq!(pick(&VALIDATION_LEVELS, Some("unknown")), "strict");
        assert_eq!(pick(&VALIDATION_ACTIONS, None), "error");
    }
}
