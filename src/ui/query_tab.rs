use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use tokio::task::{AbortHandle, JoinError};

use crate::actions::{CancelQuery, CopyRow, QUERY_CONTEXT, RunQuery};
use crate::db::mongo::MAX_FIND_LIMIT;
use crate::db::postgres::browse_sql;
use crate::db::shell_json::parse_document;
use crate::db::{self, DbError, FindRequest, QueryOutput, Session};
use crate::model::DbKind;
use crate::state::{AppEvent, AppState, Status};
use crate::ui::result_table::ResultDelegate;
use crate::ui::{status_dot, status_label};

const BROWSE_LIMIT: usize = 200;
const DEFAULT_FIND_LIMIT: i64 = 50;

pub enum TabTarget {
    Blank,
    Object { namespace: String, name: String },
}

enum Mode {
    Sql {
        editor: Entity<EditorState>,
    },
    Mongo {
        namespace: Entity<InputState>,
        filter: Entity<InputState>,
        sort: Entity<InputState>,
        limit: Entity<InputState>,
        skip: u64,
        page_size: u64,
    },
}

enum Request {
    Sql(String),
    Find(FindRequest),
}

enum Run {
    Idle,
    Running {
        abort: AbortHandle,
        session: Arc<Session>,
        _task: Task<()>,
    },
    Done {
        summary: SharedString,
        elapsed: Duration,
        rows: usize,
    },
    Failed(SharedString),
}

pub struct QueryTab {
    app: Entity<AppState>,
    conn_id: String,
    mode: Mode,
    table: Entity<TableState<ResultDelegate>>,
    detail: Entity<EditorState>,
    detail_visible: bool,
    run: Run,
    title: SharedString,
    pending_run: bool,
    has_run: bool,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl QueryTab {
    pub fn new(
        app: Entity<AppState>,
        conn_id: String,
        kind: DbKind,
        target: TabTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let table = cx.new(|cx| TableState::new(ResultDelegate::default(), window, cx));
        subscriptions.push(cx.subscribe_in(&table, window, Self::on_table_event));
        subscriptions.push(cx.subscribe_in(&app, window, Self::on_app_event));
        let detail = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(false)
                .soft_wrap(true)
        });

        let (title, auto_run) = match &target {
            TabTarget::Blank => (SharedString::from("Query"), false),
            TabTarget::Object { name, .. } => (SharedString::from(name.clone()), true),
        };
        let mode = match kind {
            DbKind::Postgres => {
                let sql = match &target {
                    TabTarget::Blank => String::new(),
                    TabTarget::Object { namespace, name } => {
                        browse_sql(namespace, name, BROWSE_LIMIT)
                    }
                };
                let editor = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language("sql")
                        .line_number(true)
                        .soft_wrap(false)
                        .placeholder("SELECT …")
                        .default_value(sql)
                });
                Mode::Sql { editor }
            }
            DbKind::Mongodb => {
                let namespace_text = match &target {
                    TabTarget::Blank => String::new(),
                    TabTarget::Object { namespace, name } => format!("{namespace}.{name}"),
                };
                let namespace = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("database.collection")
                        .default_value(namespace_text)
                });
                let filter = cx.new(|cx| {
                    InputState::new(window, cx).placeholder("{ status: \"ACTIVE\" }")
                });
                let sort = cx.new(|cx| InputState::new(window, cx).placeholder("{ _id: -1 }"));
                let limit = cx.new(|cx| {
                    InputState::new(window, cx).default_value(DEFAULT_FIND_LIMIT.to_string())
                });
                for input in [&namespace, &filter, &sort, &limit] {
                    subscriptions.push(cx.subscribe_in(input, window, Self::on_input_event));
                }
                Mode::Mongo {
                    namespace,
                    filter,
                    sort,
                    limit,
                    skip: 0,
                    page_size: DEFAULT_FIND_LIMIT as u64,
                }
            }
        };

        if auto_run {
            cx.defer_in(window, |this, window, cx| this.run(window, cx));
        }

        Self {
            app,
            conn_id,
            mode,
            table,
            detail,
            detail_visible: false,
            run: Run::Idle,
            title,
            pending_run: false,
            has_run: false,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    pub fn conn_id(&self) -> &str {
        &self.conn_id
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    pub fn is_running(&self) -> bool {
        matches!(self.run, Run::Running { .. })
    }

    pub fn is_pristine(&self, cx: &App) -> bool {
        if self.has_run || self.pending_run || self.is_running() {
            return false;
        }
        match &self.mode {
            Mode::Sql { editor } => editor.read(cx).value().trim().is_empty(),
            Mode::Mongo { namespace, .. } => namespace.read(cx).value().trim().is_empty(),
        }
    }

    pub fn shows_object(&self, namespace: &str, name: &str, cx: &App) -> bool {
        match &self.mode {
            Mode::Sql { editor } => {
                editor.read(cx).value().trim() == browse_sql(namespace, name, BROWSE_LIMIT)
            }
            Mode::Mongo { namespace: input, .. } => {
                input.read(cx).value().trim() == format!("{namespace}.{name}")
            }
        }
    }

    pub fn open_object(&mut self, namespace: &str, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        match &self.mode {
            Mode::Sql { editor } => {
                let sql = browse_sql(namespace, name, BROWSE_LIMIT);
                editor.update(cx, |editor, cx| editor.set_value(sql, window, cx));
            }
            Mode::Mongo { namespace: input, .. } => {
                let text = format!("{namespace}.{name}");
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
        self.title = name.to_string().into();
        self.run(window, cx);
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.mode {
            Mode::Sql { editor } => editor.update(cx, |editor, cx| editor.focus(window, cx)),
            Mode::Mongo { namespace, filter, .. } => {
                let target = if namespace.read(cx).value().trim().is_empty() {
                    namespace
                } else {
                    filter
                };
                target.update(cx, |input, cx| input.focus(window, cx));
            }
        }
    }

    fn build_request(&self, cx: &App) -> Result<Request, String> {
        match &self.mode {
            Mode::Sql { editor } => {
                let editor = editor.read(cx);
                let selected = editor.selected_value();
                let sql = if selected.trim().is_empty() {
                    editor.value()
                } else {
                    selected
                };
                if sql.trim().is_empty() {
                    return Err("Enter a SQL statement.".into());
                }
                Ok(Request::Sql(sql.to_string()))
            }
            Mode::Mongo {
                namespace,
                filter,
                sort,
                limit,
                skip,
                ..
            } => {
                let namespace = namespace.read(cx).value();
                let (database, collection) = namespace
                    .trim()
                    .split_once('.')
                    .filter(|(database, collection)| !database.is_empty() && !collection.is_empty())
                    .ok_or("Enter the namespace as database.collection, or select a collection in the sidebar.")?;
                let filter = parse_document(&filter.read(cx).value())
                    .map_err(|error| format!("Filter: {error}"))?;
                let sort = parse_document(&sort.read(cx).value())
                    .map_err(|error| format!("Sort: {error}"))?;
                let limit = Self::parse_limit(&limit.read(cx).value())?;
                Ok(Request::Find(FindRequest {
                    database: database.to_string(),
                    collection: collection.to_string(),
                    filter,
                    sort: (!sort.is_empty()).then_some(sort),
                    skip: *skip,
                    limit,
                }))
            }
        }
    }

    fn parse_limit(text: &str) -> Result<i64, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(DEFAULT_FIND_LIMIT);
        }
        match text.parse::<i64>() {
            Ok(limit) if (1..=MAX_FIND_LIMIT).contains(&limit) => Ok(limit),
            _ => Err(format!("Limit: enter a number from 1 to {MAX_FIND_LIMIT}.")),
        }
    }

    pub fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Mode::Mongo { skip, .. } = &mut self.mode {
            *skip = 0;
        }
        self.execute(window, cx);
    }

    fn page(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Mode::Mongo { skip, page_size, .. } = &mut self.mode {
            *skip = if forward {
                skip.saturating_add(*page_size)
            } else {
                skip.saturating_sub(*page_size)
            };
        }
        self.execute(window, cx);
    }

    fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let request = match self.build_request(cx) {
            Ok(request) => request,
            Err(message) => {
                self.run = Run::Failed(message.into());
                cx.notify();
                return;
            }
        };
        let Some(session) = self.app.read(cx).session(&self.conn_id) else {
            self.wait_for_connection(cx);
            return;
        };
        if let (Mode::Mongo { page_size, .. }, Request::Find(find)) = (&mut self.mode, &request) {
            *page_size = find.limit as u64;
        }
        self.pending_run = false;
        self.has_run = true;
        let started = Instant::now();
        let worker = session.clone();
        let handle = db::runtime().spawn(async move {
            match request {
                Request::Sql(sql) => worker.run_sql(&sql).await,
                Request::Find(find) => worker.find(find).await,
            }
        });
        let abort = handle.abort_handle();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            this.update_in(cx, |this, _, cx| this.finish(result, started.elapsed(), cx))
                .ok();
        });
        self.run = Run::Running {
            abort,
            session,
            _task: task,
        };
        cx.notify();
    }

    fn wait_for_connection(&mut self, cx: &mut Context<Self>) {
        let status = self.app.read(cx).status(&self.conn_id);
        match status {
            Status::Disconnected | Status::Failed(_) => {
                self.pending_run = true;
                self.run = Run::Idle;
                let conn_id = self.conn_id.clone();
                self.app.update(cx, |app, cx| app.connect(&conn_id, cx));
            }
            Status::Connecting => {
                self.pending_run = true;
                self.run = Run::Idle;
            }
            Status::Reconnecting { .. } | Status::Connected => {
                self.run = Run::Failed(
                    "The connection is lost. Heimlich tries to reconnect. Run the query again after the reconnection."
                        .into(),
                );
            }
        }
        cx.notify();
    }

    fn finish(
        &mut self,
        result: Result<Result<QueryOutput, DbError>, JoinError>,
        elapsed: Duration,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Ok(output)) => {
                let summary = SharedString::from(output.summary.clone());
                let rows = output.rows.len();
                self.table.update(cx, |table, cx| {
                    table.delegate_mut().set_output(output);
                    table.clear_selection(cx);
                    table.refresh(cx);
                });
                self.detail_visible = false;
                self.run = Run::Done {
                    summary,
                    elapsed,
                    rows,
                };
            }
            Ok(Err(error)) => {
                self.run = Run::Failed(error.message.clone().into());
                let conn_id = self.conn_id.clone();
                self.app
                    .update(cx, |app, cx| app.report_error(&conn_id, &error, cx));
            }
            Err(_) => self.run = Run::Failed("The query was stopped.".into()),
        }
        cx.notify();
    }

    fn stop(&mut self, message: &'static str, cancel_on_server: bool, cx: &mut Context<Self>) {
        if !self.is_running() {
            return;
        }
        if let Run::Running { abort, session, .. } =
            std::mem::replace(&mut self.run, Run::Failed(message.into()))
        {
            abort.abort();
            if cancel_on_server {
                db::runtime().spawn(async move { session.cancel().await });
            }
        }
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.pending_run = false;
        self.stop("The query was stopped.", true, cx);
    }

    fn copy_row(&mut self, cx: &mut Context<Self>) {
        let table = self.table.read(cx);
        let json = table
            .selected_row()
            .and_then(|row| table.delegate().row_json(row));
        if let Some(json) = json {
            cx.write_to_clipboard(ClipboardItem::new_string(json));
        } else {
            cx.propagate();
        }
    }

    fn on_table_event(
        &mut self,
        table: &Entity<TableState<ResultDelegate>>,
        event: &TableEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = match event {
            TableEvent::SelectRow(row) | TableEvent::DoubleClickedRow(row) => *row,
            _ => return,
        };
        let Some(json) = table.read(cx).delegate().row_json(row) else {
            return;
        };
        self.detail
            .update(cx, |detail, cx| detail.set_value(json, window, cx));
        self.detail_visible = true;
        cx.notify();
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::PressEnter { secondary: false, .. } = event {
            self.run(window, cx);
        }
    }

    fn on_app_event(
        &mut self,
        app: &Entity<AppState>,
        event: &AppEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AppEvent::ConnectionLost(id) if *id == self.conn_id => {
                self.stop(
                    "The connection closed while the query was running. The server can still complete the statement.",
                    false,
                    cx,
                );
            }
            AppEvent::SessionChanged(id) if *id == self.conn_id => {
                if self.pending_run {
                    match app.read(cx).status(&self.conn_id) {
                        Status::Connected => self.execute(window, cx),
                        Status::Failed(_) | Status::Disconnected => self.pending_run = false,
                        Status::Connecting | Status::Reconnecting { .. } => {}
                    }
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn render_run_button(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.is_running() {
            Button::new("stop")
                .danger()
                .small()
                .icon(IconName::Square)
                .label("Stop")
                .tooltip("Stop the query (⌘.)")
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
                .into_any_element()
        } else {
            Button::new("run")
                .primary()
                .small()
                .icon(IconName::Play)
                .label("Run")
                .loading(self.pending_run)
                .tooltip("Run the query (⌘↵)")
                .on_click(cx.listener(|this, _, window, cx| this.run(window, cx)))
                .into_any_element()
        }
    }

    fn render_field(label: &'static str, input: &Entity<InputState>, cx: &App) -> Input {
        Input::new(input).small().prefix(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
    }

    fn render_query(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.mode {
            Mode::Sql { editor } => v_flex()
                .size_full()
                .child(
                    h_flex()
                        .h_9()
                        .px_2()
                        .gap_2()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(self.render_run_button(cx))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Select text to run only the selection."),
                        ),
                )
                .child(
                    div().flex_1().min_h_0().child(
                        Editor::new(editor)
                            .appearance(false)
                            .bordered(false)
                            .size_full(),
                    ),
                )
                .into_any_element(),
            Mode::Mongo {
                namespace,
                filter,
                sort,
                limit,
                ..
            } => h_flex()
                .w_full()
                .p_2()
                .gap_2()
                .flex_shrink_0()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(div().w(px(220.)).child(Input::new(namespace).small()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Self::render_field("Filter", filter, cx)),
                )
                .child(div().w(px(200.)).child(Self::render_field("Sort", sort, cx)))
                .child(div().w(px(96.)).child(Self::render_field("Limit", limit, cx)))
                .child(self.render_run_button(cx))
                .into_any_element(),
        }
    }

    fn render_message(&self, text: impl Into<SharedString>, error: bool, cx: &App) -> AnyElement {
        let color = if error {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };
        div()
            .id("result-message")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .text_sm()
            .text_color(color)
            .when(error, |this| this.font_family(cx.theme().mono_font_family.clone()))
            .child(text.into())
            .into_any_element()
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_table = !self.table.read(cx).delegate().is_empty();
        match &self.run {
            Run::Failed(message) => return self.render_message(message.clone(), true, cx),
            Run::Running { .. } if !has_table => {
                return h_flex()
                    .size_full()
                    .justify_center()
                    .gap_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(Spinner::new())
                    .child("Running…")
                    .into_any_element();
            }
            Run::Idle if self.pending_run => {
                return self.render_message("Heimlich connects, then runs the query.", false, cx);
            }
            Run::Idle => {
                let hint = match &self.mode {
                    Mode::Sql { .. } => "Enter a SQL statement, then press ⌘↵.",
                    Mode::Mongo { .. } => {
                        "Select a collection in the sidebar, or enter a namespace and press ↵."
                    }
                };
                return self.render_message(hint, false, cx);
            }
            Run::Done { summary, .. } if !has_table => {
                return self.render_message(summary.clone(), false, cx);
            }
            _ => {}
        }

        let table = DataTable::new(&self.table)
            .small()
            .stripe(true)
            .bordered(false);
        if !self.detail_visible {
            return div().size_full().child(table).into_any_element();
        }
        let detail = v_flex()
            .size_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .h_8()
                    .px_2()
                    .flex_shrink_0()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Selected row")
                    .child(
                        Button::new("close-detail")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("Close")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.detail_visible = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.detail)
                        .appearance(false)
                        .bordered(false)
                        .readonly(true)
                        .size_full(),
                ),
            );
        h_resizable("results")
            .child(resizable_panel().child(div().size_full().child(table)))
            .child(
                resizable_panel()
                    .size(px(380.))
                    .size_range(px(220.)..px(1200.))
                    .child(detail),
            )
            .into_any_element()
    }

    fn render_banner(&self, status: &Status, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, color, action): (SharedString, _, Option<&'static str>) = match status {
            Status::Connected | Status::Connecting => return None,
            Status::Disconnected => (
                "This connection is closed.".into(),
                cx.theme().muted_foreground,
                Some("Connect"),
            ),
            Status::Failed(message) => (
                format!("The connection failed. {message}").into(),
                cx.theme().danger,
                Some("Try again"),
            ),
            Status::Reconnecting { attempt, error } => {
                let progress = if *attempt == 0 {
                    String::new()
                } else {
                    format!(" (attempt {attempt})")
                };
                (
                    format!("The connection is lost. Heimlich tries to reconnect{progress}. {error}")
                        .into(),
                    cx.theme().warning,
                    Some("Try now"),
                )
            }
        };
        let reconnecting = matches!(status, Status::Reconnecting { .. });
        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_3()
                .flex_shrink_0()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(color.opacity(0.12))
                .text_xs()
                .child(Lucide::TriangleAlert)
                .child(div().flex_1().min_w_0().child(text))
                .children(action.map(|label| {
                    Button::new("banner-retry")
                        .xsmall()
                        .outline()
                        .label(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let conn_id = this.conn_id.clone();
                            this.app.update(cx, |app, cx| app.retry_now(&conn_id, cx));
                        }))
                }))
                .when(reconnecting, |this| {
                    this.child(
                        Button::new("banner-disconnect")
                            .xsmall()
                            .ghost()
                            .label("Disconnect")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let conn_id = this.conn_id.clone();
                                this.app.update(cx, |app, cx| app.disconnect(&conn_id, cx));
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_status(&self, status: &Status, cx: &mut Context<Self>) -> AnyElement {
        let name = self
            .app
            .read(cx)
            .connection(&self.conn_id)
            .map(|config| SharedString::from(config.name.clone()))
            .unwrap_or_else(|| "Deleted connection".into());
        let result = match &self.run {
            Run::Done {
                summary, elapsed, ..
            } => Some(SharedString::from(format!(
                "{summary} · {} ms",
                elapsed.as_millis()
            ))),
            Run::Running { .. } => Some("Running…".into()),
            _ => None,
        };
        let pager = match (&self.mode, &self.run) {
            (Mode::Mongo { skip, page_size, .. }, Run::Done { rows, .. }) => {
                Some((*skip > 0, *rows as u64 >= *page_size))
            }
            _ => None,
        };
        h_flex()
            .h_7()
            .px_2()
            .gap_2()
            .flex_shrink_0()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(status_dot(status, cx))
            .child(name)
            .child(status_label(status))
            .child(div().flex_1())
            .children(result)
            .children(pager.map(|(has_previous, has_next)| {
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("previous-page")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronLeft)
                            .tooltip("Previous page")
                            .disabled(!has_previous)
                            .on_click(cx.listener(|this, _, window, cx| this.page(false, window, cx))),
                    )
                    .child(
                        Button::new("next-page")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronRight)
                            .tooltip("Next page")
                            .disabled(!has_next)
                            .on_click(cx.listener(|this, _, window, cx| this.page(true, window, cx))),
                    )
            }))
            .into_any_element()
    }
}

impl Focusable for QueryTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for QueryTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.app.read(cx).status(&self.conn_id);
        let body = match &self.mode {
            Mode::Sql { .. } => v_resizable("query-split")
                .child(
                    resizable_panel()
                        .size(px(220.))
                        .size_range(px(90.)..px(2000.))
                        .child(self.render_query(cx)),
                )
                .child(resizable_panel().child(self.render_results(cx)))
                .into_any_element(),
            Mode::Mongo { .. } => v_flex()
                .size_full()
                .child(self.render_query(cx))
                .child(div().flex_1().min_h_0().child(self.render_results(cx)))
                .into_any_element(),
        };
        v_flex()
            .id(("query-tab", cx.entity_id()))
            .key_context(QUERY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &RunQuery, window, cx| this.run(window, cx)))
            .on_action(cx.listener(|this, _: &CancelQuery, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &CopyRow, _, cx| this.copy_row(cx)))
            .size_full()
            .children(self.render_banner(&status, cx))
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_status(&status, cx))
    }
}
