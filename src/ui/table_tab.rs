use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::Button;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};

use crate::db::postgres::{
    RelationKind, TableColumn, TableDetails, TableIndex, column_properties, index_keys,
    table_index_properties,
};
use crate::db::{DbError, Session};
use crate::state::{AppEvent, AppState, Status, run_db};
use crate::ui::collection_tab::{format_bytes, format_count, property_tag, section_title, stat_tile};

const NAME_WIDTH: f32 = 240.;
const TYPE_WIDTH: f32 = 220.;
const PROPERTIES_WIDTH: f32 = 220.;
const SIZE_WIDTH: f32 = 76.;
const SCANS_WIDTH: f32 = 64.;

pub enum TableTabEvent {
    OpenRows,
}

enum LoadState {
    Loading,
    Ready(Box<TableDetails>),
    Failed(SharedString),
}

pub struct TableTab {
    app: Entity<AppState>,
    conn_id: String,
    schema: Option<String>,
    name: String,
    state: LoadState,
    focus_handle: FocusHandle,
    task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TableTabEvent> for TableTab {}

impl TableTab {
    pub fn new(
        app: Entity<AppState>,
        conn_id: String,
        schema: Option<String>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![cx.subscribe_in(&app, window, Self::on_app_event)];
        let mut this = Self {
            app,
            conn_id,
            schema,
            name,
            state: LoadState::Loading,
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
        format!("{} (info)", self.name).into()
    }

    pub fn shows(&self, schema: Option<&str>, name: &str) -> bool {
        self.schema.as_deref() == schema && self.name == name
    }

    pub fn target(&self) -> Option<(&str, &str)> {
        Some((self.schema.as_deref()?, &self.name))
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
        let (schema, name) = (self.schema.clone(), self.name.clone());
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = run_db(async move { session.table_details(schema.as_deref(), &name).await }).await;
            this.update(cx, |this, cx| this.finish_load(result, cx)).ok();
        }));
        cx.notify();
    }

    fn finish_load(&mut self, result: Result<TableDetails, DbError>, cx: &mut Context<Self>) {
        self.task = None;
        match result {
            Ok(details) => {
                self.schema = Some(details.schema.clone());
                self.name = details.name.clone();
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

    fn render_stats(details: &TableDetails, cx: &App) -> AnyElement {
        let count = |count: usize| Some(format_count(count as i64));
        h_flex()
            .gap_3()
            .flex_wrap()
            .child(stat_tile("Rows (estimate)", details.rows.map(format_count), cx))
            .child(stat_tile("Table size", details.table_size.map(format_bytes), cx))
            .child(stat_tile("Index size", details.index_size.map(format_bytes), cx))
            .child(stat_tile("Total size", details.total_size.map(format_bytes), cx))
            .child(stat_tile("Columns", count(details.columns.len()), cx))
            .child(stat_tile("Indexes", count(details.indexes.len()), cx))
            .into_any_element()
    }

    fn head(label: &'static str, cx: &App) -> gpui_kit::Div {
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(label)
    }

    fn row(cx: &App) -> gpui_kit::Div {
        h_flex()
            .w_full()
            .min_h_9()
            .px_3()
            .py_1p5()
            .gap_3()
            .text_sm()
            .border_t_1()
            .border_color(cx.theme().border)
    }

    fn code(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
        div()
            .min_w_0()
            .overflow_hidden()
            .whitespace_normal()
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .child(text.into())
    }

    fn name_cell(name: &str) -> gpui_kit::Div {
        div()
            .w(px(NAME_WIDTH))
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_normal()
            .child(name.to_string())
    }

    fn tags(properties: Vec<SharedString>, cx: &App) -> gpui_kit::Div {
        h_flex()
            .w(px(PROPERTIES_WIDTH))
            .flex_shrink_0()
            .gap_1()
            .flex_wrap()
            .children(properties.into_iter().map(|text| property_tag(text, cx)))
    }

    fn list(header: gpui_kit::Div, rows: Vec<AnyElement>, empty: &'static str, cx: &App) -> AnyElement {
        let empty_row = rows.is_empty().then(|| {
            Self::row(cx)
                .text_color(cx.theme().muted_foreground)
                .child(empty)
        });
        v_flex()
            .w_full()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(header.w_full().h_8().px_3().gap_3())
            .children(rows)
            .children(empty_row)
            .into_any_element()
    }

    fn render_column(column: &TableColumn, cx: &App) -> AnyElement {
        let properties = column_properties(column)
            .into_iter()
            .map(SharedString::from)
            .collect();
        let comment = column.comment.clone().map(|comment| {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(comment)
        });
        Self::row(cx)
            .child(Self::name_cell(&column.name).children(comment))
            .child(
                Self::code(column.data_type.clone(), cx)
                    .w(px(TYPE_WIDTH))
                    .flex_shrink_0(),
            )
            .child(Self::tags(properties, cx))
            .child(Self::code(column.default.clone().unwrap_or_default(), cx).flex_1())
            .into_any_element()
    }

    fn render_columns(details: &TableDetails, cx: &App) -> AnyElement {
        let header = h_flex()
            .child(Self::head("Name", cx).w(px(NAME_WIDTH)).flex_shrink_0())
            .child(Self::head("Type", cx).w(px(TYPE_WIDTH)).flex_shrink_0())
            .child(Self::head("Properties", cx).w(px(PROPERTIES_WIDTH)).flex_shrink_0())
            .child(Self::head("Default", cx).flex_1().min_w_0());
        let rows = details
            .columns
            .iter()
            .map(|column| Self::render_column(column, cx))
            .collect();
        Self::list(header, rows, "The object has no columns.", cx)
    }

    fn render_index(index: &TableIndex, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let properties = table_index_properties(index)
            .into_iter()
            .map(SharedString::from)
            .collect();
        let number = |width: f32, text: Option<String>| {
            div()
                .w(px(width))
                .flex_shrink_0()
                .text_right()
                .text_color(muted)
                .child(text.unwrap_or_else(|| "—".into()))
        };
        Self::row(cx)
            .child(Self::name_cell(&index.name).when(!index.valid, |this| this.text_color(muted)))
            .child(Self::code(index_keys(&index.definition).to_string(), cx).flex_1())
            .child(Self::tags(properties, cx))
            .child(number(SIZE_WIDTH, index.size.map(format_bytes)))
            .child(number(SCANS_WIDTH, index.scans.map(format_count)))
            .into_any_element()
    }

    fn render_indexes(details: &TableDetails, cx: &App) -> AnyElement {
        let header = h_flex()
            .child(Self::head("Name", cx).w(px(NAME_WIDTH)).flex_shrink_0())
            .child(Self::head("Keys", cx).flex_1().min_w_0())
            .child(Self::head("Properties", cx).w(px(PROPERTIES_WIDTH)).flex_shrink_0())
            .child(Self::head("Size", cx).w(px(SIZE_WIDTH)).flex_shrink_0().text_right())
            .child(Self::head("Scans", cx).w(px(SCANS_WIDTH)).flex_shrink_0().text_right());
        let rows = details
            .indexes
            .iter()
            .map(|index| Self::render_index(index, cx))
            .collect();
        Self::list(header, rows, "The table has no indexes.", cx)
    }

    fn render_constraints(details: &TableDetails, cx: &App) -> AnyElement {
        let header = h_flex()
            .child(Self::head("Name", cx).w(px(NAME_WIDTH)).flex_shrink_0())
            .child(Self::head("Definition", cx).flex_1().min_w_0());
        let rows = details
            .constraints
            .iter()
            .map(|constraint| {
                Self::row(cx)
                    .child(Self::name_cell(&constraint.name))
                    .child(Self::code(constraint.definition.clone(), cx).flex_1())
                    .into_any_element()
            })
            .collect();
        Self::list(header, rows, "The table has no constraints.", cx)
    }

    fn render_references(details: &TableDetails, cx: &App) -> AnyElement {
        let header = h_flex()
            .child(Self::head("Name", cx).w(px(NAME_WIDTH)).flex_shrink_0())
            .child(Self::head("Table", cx).w(px(TYPE_WIDTH)).flex_shrink_0())
            .child(Self::head("Definition", cx).flex_1().min_w_0());
        let rows = details
            .references
            .iter()
            .map(|reference| {
                Self::row(cx)
                    .child(Self::name_cell(&reference.name))
                    .child(
                        div()
                            .w(px(TYPE_WIDTH))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_normal()
                            .child(reference.table.clone()),
                    )
                    .child(Self::code(reference.definition.clone(), cx).flex_1())
                    .into_any_element()
            })
            .collect();
        Self::list(header, rows, "No foreign key refers to this table.", cx)
    }

    fn render_details(details: &TableDetails, cx: &App) -> Vec<AnyElement> {
        let section = |title: &'static str, note: Option<&'static str>, body: AnyElement| {
            v_flex()
                .gap_2()
                .child(section_title(title, note, cx))
                .child(body)
                .into_any_element()
        };
        let mut sections = Vec::new();
        if let Some(comment) = &details.comment {
            sections.push(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .whitespace_normal()
                    .child(comment.clone())
                    .into_any_element(),
            );
        }
        if details.kind != RelationKind::View {
            sections.push(Self::render_stats(details, cx));
        }
        sections.push(section("Columns", None, Self::render_columns(details, cx)));
        if details.kind.has_indexes() {
            sections.push(section(
                "Indexes",
                Some("The Scans column shows the index scans since the last statistics reset."),
                Self::render_indexes(details, cx),
            ));
        }
        if details.kind.has_constraints() {
            sections.push(section("Constraints", None, Self::render_constraints(details, cx)));
        }
        if !details.references.is_empty() {
            sections.push(section(
                "Referenced by",
                Some("These foreign keys of other tables refer to this table."),
                Self::render_references(details, cx),
            ));
        }
        if let Some(definition) = &details.definition {
            let block = div()
                .p_3()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .child(Self::code(definition.clone(), cx));
            sections.push(section("Definition", None, block.into_any_element()));
        }
        sections
    }
}

impl Focusable for TableTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TableTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let loading = self.task.is_some();
        let kind = match &self.state {
            LoadState::Ready(details) => Some(details.kind),
            _ => None,
        };
        let is_view = matches!(kind, Some(RelationKind::View | RelationKind::Materialized));
        let label = match &self.schema {
            Some(schema) => format!("{schema}.{}", self.name),
            None => self.name.clone(),
        };
        let header = h_flex()
            .gap_2()
            .child(Icon::new(if is_view { Lucide::Eye } else { Lucide::Table }).text_color(muted))
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(label),
            )
            .children(kind.map(|kind| div().text_xs().text_color(muted).child(kind.label())))
            .when(loading, |this| this.child(Spinner::new().small()))
            .child(div().flex_1())
            .child(
                Button::new("open-rows")
                    .small()
                    .outline()
                    .label("Open Rows")
                    .disabled(self.schema.is_none())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(TableTabEvent::OpenRows))),
            )
            .child(
                Button::new("reload-table")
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
                    .child("Heimlich loads the table information…")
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
            LoadState::Ready(details) => Self::render_details(details, cx),
        };
        v_flex()
            .id(("table-tab", cx.entity_id()))
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_5()
            .child(header)
            .children(body)
    }
}
