use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::TextSelection;
use gpui_kit::base::actions::{SelectDown, SelectUp};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    px,
};
use mongodb::bson::{Bson, Document};
use tokio::task::{AbortHandle, JoinError};

use crate::actions::{
    CancelQuery, CopyRow, EditRecord, ExtendSelectionDown, ExtendSelectionUp, QUERY_CONTEXT,
    RunQuery, SaveRecord, SelectAllRows, key_hint,
};
use crate::db::edit::{ID_FIELD, single_table};
use crate::db::mongo::{MAX_FIND_LIMIT, Page, writes_collection};
use crate::db::mongo_shell::{
    Statement, aggregate_pipeline, aggregate_statement, fields_pipeline, find_fields, find_statement,
    parse_script, parse_statement, statement_at, statements_at,
};
use crate::db::postgres::browse_sql;
use crate::db::shell_json::{parse_document, parse_pipeline};
use crate::db::{self, AggregateRequest, DbError, FindRequest, QueryOutput, Session};
use crate::model::{DbKind, database_in_uri};
use crate::prefs::{MongoQueryMode, ResultView};
use crate::state::{AppEvent, AppState, Status};
use crate::ui::doc_tree::DocTree;
use crate::ui::edit::{EditEvent, EditState, EditTarget, Record, SavePlan};
use crate::ui::mongo_complete::{MongoCompletion, highlight_match};
use crate::ui::result_table::ResultDelegate;
use crate::ui::{status_dot, status_label};

const BROWSE_LIMIT: usize = 200;
const EDIT_ERROR_MAX_HEIGHT: f32 = 96.;

pub enum TabTarget {
    Blank,
    Object { namespace: String, name: String },
}

pub enum QueryTabEvent {
    CollectionInfo { database: String, collection: String },
}

struct MongoInputs {
    namespace: Entity<InputState>,
    filter: Entity<InputState>,
    sort: Entity<InputState>,
    limit: Entity<InputState>,
    database: Entity<InputState>,
    shell: Entity<EditorState>,
    pipeline: Entity<EditorState>,
    query_mode: MongoQueryMode,
    generated: String,
    generated_pipeline: String,
    ran_shell: Option<String>,
    skip: u64,
    page_size: u64,
    pageable: bool,
}

enum Mode {
    Sql { editor: Entity<EditorState> },
    Mongo(MongoInputs),
}

enum Request {
    Sql(String),
    Find(FindRequest),
    Aggregate(AggregateRequest),
    Shell {
        text: String,
        statements: Vec<Statement>,
        database: String,
        page: Page,
    },
}

struct Outcome {
    output: QueryOutput,
    database: Option<String>,
    schema_changed: bool,
    edit: Option<EditTarget>,
}

impl From<QueryOutput> for Outcome {
    fn from(output: QueryOutput) -> Self {
        Self {
            output,
            database: None,
            schema_changed: false,
            edit: None,
        }
    }
}

enum Saved {
    Document(Document),
    Row(Vec<Option<String>>),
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
    tree: Entity<DocTree>,
    json: Entity<EditorState>,
    json_stale: bool,
    view: ResultView,
    detail: Entity<EditorState>,
    detail_visible: bool,
    edit: Entity<EditState>,
    save_task: Option<Task<()>>,
    run: Run,
    title: SharedString,
    pending_run: bool,
    has_run: bool,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<QueryTabEvent> for QueryTab {}

fn split_namespace(namespace: &str) -> Option<(&str, &str)> {
    namespace
        .trim()
        .split_once('.')
        .filter(|(database, collection)| !database.is_empty() && !collection.is_empty())
}

impl MongoInputs {
    fn shell_is_generated(&self, cx: &App) -> bool {
        let current = self.shell.read(cx).value();
        current.trim().is_empty() || current.as_ref() == self.generated.as_str()
    }

    fn pipeline_is_generated(&self, cx: &App) -> bool {
        let current = self.pipeline.read(cx).value();
        current.trim().is_empty() || current.as_ref() == self.generated_pipeline.as_str()
    }

    fn set_shell(&mut self, database: &str, statement: String, window: &mut Window, cx: &mut App) {
        self.database
            .update(cx, |input, cx| input.set_value(database.to_string(), window, cx));
        self.shell
            .update(cx, |editor, cx| editor.set_value(statement.clone(), window, cx));
        self.generated = statement;
    }

    fn set_pipeline(&mut self, text: String, window: &mut Window, cx: &mut App) {
        self.pipeline
            .update(cx, |editor, cx| editor.set_value(text.clone(), window, cx));
        self.generated_pipeline = text;
    }

    fn write_find_statement(&mut self, default_limit: &str, window: &mut Window, cx: &mut App) {
        let namespace = self.namespace.read(cx).value().to_string();
        let Some((database, collection)) = split_namespace(&namespace) else {
            return;
        };
        if !self.shell_is_generated(cx) {
            return;
        }
        let limit = self.limit.read(cx).value().trim().to_string();
        let limit = if limit == default_limit { String::new() } else { limit };
        let statement = find_statement(
            collection,
            &self.filter.read(cx).value(),
            &self.sort.read(cx).value(),
            &limit,
        );
        self.set_shell(database, statement, window, cx);
    }

    fn write_aggregate_statement(&mut self, window: &mut Window, cx: &mut App) {
        let namespace = self.namespace.read(cx).value().to_string();
        let Some((database, collection)) = split_namespace(&namespace) else {
            return;
        };
        if !self.shell_is_generated(cx) {
            return;
        }
        let statement = aggregate_statement(collection, &self.pipeline.read(cx).value());
        self.set_shell(database, statement, window, cx);
    }

    fn single_statement(&self, cx: &App) -> Option<(String, Statement)> {
        let mut statements = parse_script(&self.shell.read(cx).value()).ok()?;
        if statements.len() != 1 {
            return None;
        }
        let statement = statements.remove(0);
        let (database, collection) = statement.target()?;
        let database = database.map_or_else(
            || self.database.read(cx).value().trim().to_string(),
            str::to_string,
        );
        if database.is_empty() {
            return None;
        }
        Some((format!("{database}.{collection}"), statement))
    }

    fn read_find_statement(&mut self, default_limit: String, window: &mut Window, cx: &mut App) {
        let Some((namespace, statement)) = self.single_statement(cx) else {
            return;
        };
        let Some((filter, sort, limit)) = find_fields(&statement) else {
            return;
        };
        let limit = if limit.is_empty() { default_limit } else { limit };
        let values = [
            (&self.namespace, namespace),
            (&self.filter, filter),
            (&self.sort, sort),
            (&self.limit, limit),
        ];
        for (input, value) in values {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    fn write_pipeline(&mut self, window: &mut Window, cx: &mut App) {
        if !self.pipeline_is_generated(cx) {
            return;
        }
        let text = fields_pipeline(&self.filter.read(cx).value(), &self.sort.read(cx).value());
        self.set_pipeline(text, window, cx);
    }

    fn read_aggregate_statement(&mut self, window: &mut Window, cx: &mut App) {
        if !self.pipeline_is_generated(cx) {
            return;
        }
        let Some((namespace, statement)) = self.single_statement(cx) else {
            return;
        };
        let Some(text) = aggregate_pipeline(&statement) else {
            return;
        };
        self.namespace
            .update(cx, |input, cx| input.set_value(namespace, window, cx));
        self.set_pipeline(text, window, cx);
    }
}

async fn run_shell(
    session: &Session,
    statements: Vec<Statement>,
    mut database: String,
    page: Page,
) -> Result<Outcome, DbError> {
    let mongo = session.as_mongo()?;
    let count = statements.len();
    let mut outcome = Outcome::from(QueryOutput::default());
    for (index, statement) in statements.iter().enumerate() {
        if let Statement::Use(name) = statement {
            database = name.clone();
            outcome.database = Some(name.clone());
        }
        let page = if index + 1 == count {
            page
        } else {
            Page {
                skip: 0,
                limit: page.limit,
            }
        };
        outcome.output = mongo
            .run_statement(statement, &database, page)
            .await
            .map_err(|mut error| {
                if count > 1 {
                    error.message = format!("Statement {}: {}", index + 1, error.message);
                }
                error
            })?;
        outcome.schema_changed |= statement.changes_schema();
        if index + 1 == count {
            outcome.edit = statement
                .editable_find()
                .map(|(other, collection)| EditTarget::Mongo {
                    database: other.map_or_else(|| database.clone(), str::to_string),
                    collection: collection.to_string(),
                });
        }
    }
    Ok(outcome)
}

async fn sql_target(session: &Session, sql: &str, output: &QueryOutput) -> Option<EditTarget> {
    let table = single_table(sql)?;
    let key_columns = session.primary_key(&table).await.ok()?;
    let in_result = |key: &String| output.columns.iter().filter(|column| *column == key).count() == 1;
    (!key_columns.is_empty() && key_columns.iter().all(in_result))
        .then_some(EditTarget::Sql { table, key_columns })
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
        let edit = cx.new(|_| EditState::default());
        subscriptions.push(cx.subscribe_in(&edit, window, Self::on_edit_event));
        subscriptions.push(cx.observe(&edit, |this, _, cx| {
            this.table.update(cx, |_, cx| cx.notify());
            cx.notify();
        }));
        let table = cx.new(|cx| {
            TableState::new(ResultDelegate::new(edit.clone()), window, cx).select_on_modifier_click(false)
        });
        subscriptions.push(cx.subscribe_in(&table, window, Self::on_table_event));
        subscriptions.push(cx.subscribe_in(&app, window, Self::on_app_event));
        let tree = cx.new(|cx| DocTree::new(edit.clone(), cx));
        subscriptions.push(cx.observe(&tree, |_, _, cx| cx.notify()));
        let json = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .soft_wrap(true)
        });
        let detail = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(false)
                .soft_wrap(true)
        });
        let prefs = app.read(cx).prefs().clone();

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
                let (database_text, namespace_text, shell_text) = match &target {
                    TabTarget::Blank => {
                        let database = app
                            .read(cx)
                            .connection(&conn_id)
                            .and_then(|config| database_in_uri(&config.uri))
                            .unwrap_or_default();
                        (database, String::new(), String::new())
                    }
                    TabTarget::Object { namespace, name } => (
                        namespace.clone(),
                        format!("{namespace}.{name}"),
                        find_statement(name, "", "", ""),
                    ),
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
                    InputState::new(window, cx).default_value(prefs.find_limit.to_string())
                });
                let database = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("database")
                        .default_value(database_text)
                });
                for input in [&namespace, &filter, &sort, &limit, &database] {
                    subscriptions.push(cx.subscribe_in(input, window, Self::on_input_event));
                }
                let shell = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language("javascript")
                        .line_number(true)
                        .soft_wrap(false)
                        .placeholder("db.collection.find({ })")
                        .default_value(shell_text.clone())
                });
                let pipeline = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language("javascript")
                        .line_number(true)
                        .soft_wrap(false)
                        .placeholder("[ { $match: { status: \"PAID\" } }, { $sort: { total: -1 } } ]")
                });
                let providers = [
                    (&shell, MongoCompletion::new(app.clone(), conn_id.clone(), database.clone())),
                    (
                        &pipeline,
                        MongoCompletion::for_pipeline(app.clone(), conn_id.clone(), namespace.clone()),
                    ),
                ];
                for (editor, provider) in providers {
                    editor.update(cx, |editor, _| {
                        let lsp = editor.lsp_mut();
                        lsp.completion_provider = Some(Rc::new(provider));
                        lsp.set_completion_highlighter(Rc::new(highlight_match));
                    });
                }
                Mode::Mongo(MongoInputs {
                    namespace,
                    filter,
                    sort,
                    limit,
                    database,
                    shell,
                    pipeline,
                    query_mode: prefs.mongo_query_mode,
                    generated: shell_text,
                    generated_pipeline: String::new(),
                    ran_shell: None,
                    skip: 0,
                    page_size: prefs.find_limit as u64,
                    pageable: false,
                })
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
            tree,
            json,
            json_stale: false,
            view: prefs.mongo_result_view,
            detail,
            detail_visible: false,
            edit,
            save_task: None,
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

    pub fn is_mongo(&self) -> bool {
        matches!(self.mode, Mode::Mongo(_))
    }

    pub fn is_running(&self) -> bool {
        matches!(self.run, Run::Running { .. })
    }

    fn find_limit(&self, cx: &App) -> i64 {
        self.app.read(cx).prefs().find_limit
    }

    fn hint(&self, id: &str, cx: &App) -> String {
        key_hint(id, &self.app.read(cx).prefs().keybindings, cx)
    }

    pub fn is_pristine(&self, cx: &App) -> bool {
        if self.has_run || self.pending_run || self.is_running() {
            return false;
        }
        match &self.mode {
            Mode::Sql { editor } => editor.read(cx).value().trim().is_empty(),
            Mode::Mongo(inputs) => match inputs.query_mode {
                MongoQueryMode::Fields => inputs.namespace.read(cx).value().trim().is_empty(),
                MongoQueryMode::Pipeline => {
                    inputs.namespace.read(cx).value().trim().is_empty()
                        && inputs.pipeline.read(cx).value().trim().is_empty()
                }
                MongoQueryMode::Shell => inputs.shell.read(cx).value().trim().is_empty(),
            },
        }
    }

    pub fn shows_object(&self, namespace: &str, name: &str, cx: &App) -> bool {
        match &self.mode {
            Mode::Sql { editor } => {
                editor.read(cx).value().trim() == browse_sql(namespace, name, BROWSE_LIMIT)
            }
            Mode::Mongo(inputs) => match inputs.query_mode {
                MongoQueryMode::Fields => {
                    inputs.namespace.read(cx).value().trim() == format!("{namespace}.{name}")
                }
                MongoQueryMode::Pipeline => {
                    inputs.namespace.read(cx).value().trim() == format!("{namespace}.{name}")
                        && inputs.pipeline.read(cx).value().trim().is_empty()
                }
                MongoQueryMode::Shell => {
                    inputs.database.read(cx).value().trim() == namespace
                        && inputs.shell.read(cx).value().trim() == find_statement(name, "", "", "")
                }
            },
        }
    }

    pub fn open_object(&mut self, namespace: &str, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.mode {
            Mode::Sql { editor } => {
                let sql = browse_sql(namespace, name, BROWSE_LIMIT);
                editor.update(cx, |editor, cx| editor.set_value(sql, window, cx));
            }
            Mode::Mongo(inputs) => {
                let text = format!("{namespace}.{name}");
                let statement = find_statement(name, "", "", "");
                inputs
                    .namespace
                    .update(cx, |input, cx| input.set_value(text, window, cx));
                inputs
                    .database
                    .update(cx, |input, cx| input.set_value(namespace.to_string(), window, cx));
                inputs
                    .shell
                    .update(cx, |editor, cx| editor.set_value(statement.clone(), window, cx));
                inputs.generated = statement;
            }
        }
        self.title = name.to_string().into();
        self.run(window, cx);
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.mode {
            Mode::Sql { editor } => editor.update(cx, |editor, cx| editor.focus(window, cx)),
            Mode::Mongo(inputs) => match inputs.query_mode {
                MongoQueryMode::Fields => {
                    let target = if inputs.namespace.read(cx).value().trim().is_empty() {
                        &inputs.namespace
                    } else {
                        &inputs.filter
                    };
                    target.update(cx, |input, cx| input.focus(window, cx));
                }
                MongoQueryMode::Pipeline => {
                    if inputs.namespace.read(cx).value().trim().is_empty() {
                        inputs.namespace.update(cx, |input, cx| input.focus(window, cx));
                    } else {
                        inputs.pipeline.update(cx, |editor, cx| editor.focus(window, cx));
                    }
                }
                MongoQueryMode::Shell => {
                    inputs.shell.update(cx, |editor, cx| editor.focus(window, cx))
                }
            },
        }
    }

    pub fn collection_target(&self, cx: &App) -> Option<(String, String)> {
        let Mode::Mongo(inputs) = &self.mode else {
            return None;
        };
        match inputs.query_mode {
            MongoQueryMode::Fields | MongoQueryMode::Pipeline => {
                split_namespace(&inputs.namespace.read(cx).value())
                    .map(|(database, collection)| (database.to_string(), collection.to_string()))
            }
            MongoQueryMode::Shell => {
                let editor = inputs.shell.read(cx);
                let (texts, at_cursor) = statements_at(&editor.value(), editor.cursor());
                let mut database = inputs.database.read(cx).value().trim().to_string();
                let mut found = None;
                for (index, text) in texts.iter().enumerate() {
                    if index > at_cursor && found.is_some() {
                        break;
                    }
                    let Ok(statement) = parse_statement(text) else {
                        continue;
                    };
                    if let Statement::Use(name) = &statement {
                        database = name.clone();
                    }
                    if let Some((other, collection)) = statement.target() {
                        let database = other.map_or_else(|| database.clone(), str::to_string);
                        found = Some((database, collection.to_string()));
                    }
                }
                found.filter(|(database, _)| !database.is_empty())
            }
        }
    }

    fn show_collection_info(&mut self, cx: &mut Context<Self>) {
        match self.collection_target(cx) {
            Some((database, collection)) => cx.emit(QueryTabEvent::CollectionInfo {
                database,
                collection,
            }),
            None => {
                self.app.update(cx, |app, cx| {
                    app.notice("Enter a collection first, or select one in the sidebar.", true, cx)
                });
            }
        }
    }

    pub fn toggle_query_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Mode::Mongo(inputs) = &self.mode else {
            return false;
        };
        let next = inputs.query_mode.next();
        self.set_query_mode(next, window, cx);
        true
    }

    fn set_query_mode(&mut self, target: MongoQueryMode, window: &mut Window, cx: &mut Context<Self>) {
        let default_limit = self.find_limit(cx).to_string();
        let Mode::Mongo(inputs) = &mut self.mode else {
            return;
        };
        if inputs.query_mode == target {
            return;
        }
        inputs.ran_shell = None;
        match (inputs.query_mode, target) {
            (MongoQueryMode::Fields, MongoQueryMode::Shell) => {
                inputs.write_find_statement(&default_limit, window, cx)
            }
            (MongoQueryMode::Pipeline, MongoQueryMode::Shell) => {
                inputs.write_aggregate_statement(window, cx)
            }
            (MongoQueryMode::Shell, MongoQueryMode::Fields) => {
                inputs.read_find_statement(default_limit, window, cx)
            }
            (MongoQueryMode::Fields, MongoQueryMode::Pipeline) => inputs.write_pipeline(window, cx),
            (MongoQueryMode::Shell, MongoQueryMode::Pipeline) => {
                inputs.read_aggregate_statement(window, cx)
            }
            _ => {}
        }
        inputs.query_mode = target;
        inputs.skip = 0;
        self.focus_input(window, cx);
        cx.notify();
    }

    pub fn toggle_result_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_mongo() {
            return false;
        }
        self.set_view(self.view.next(), window, cx);
        true
    }

    fn set_view(&mut self, view: ResultView, window: &mut Window, cx: &mut Context<Self>) {
        self.view = view;
        self.sync_json(window, cx);
        cx.notify();
    }

    fn sync_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != ResultView::Json || !self.json_stale {
            return;
        }
        let text = self.tree.read(cx).all_json().unwrap_or_default();
        self.json
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        self.json_stale = false;
    }

    fn shows_tree(&self, cx: &App) -> bool {
        self.is_mongo() && self.view == ResultView::Tree && !self.tree.read(cx).is_empty()
    }

    fn shows_json(&self, cx: &App) -> bool {
        self.is_mongo() && self.view == ResultView::Json && !self.tree.read(cx).is_empty()
    }

    pub fn expand_all(&mut self, expand: bool, cx: &mut Context<Self>) -> bool {
        if !self.is_mongo() {
            return false;
        }
        self.view = ResultView::Tree;
        self.tree.update(cx, |tree, cx| {
            if expand {
                tree.expand_all(cx)
            } else {
                tree.collapse_all(cx)
            }
        });
        cx.notify();
        true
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
            Mode::Mongo(inputs) => match inputs.query_mode {
                MongoQueryMode::Fields => {
                    let namespace = inputs.namespace.read(cx).value();
                    let (database, collection) = split_namespace(&namespace).ok_or(
                        "Enter the namespace as database.collection, or select a collection in the sidebar.",
                    )?;
                    let filter = parse_document(&inputs.filter.read(cx).value())
                        .map_err(|error| format!("Filter: {error}"))?;
                    let sort = parse_document(&inputs.sort.read(cx).value())
                        .map_err(|error| format!("Sort: {error}"))?;
                    let limit = self.parse_limit(&inputs.limit.read(cx).value(), cx)?;
                    Ok(Request::Find(FindRequest {
                        database: database.to_string(),
                        collection: collection.to_string(),
                        filter,
                        sort: (!sort.is_empty()).then_some(sort),
                        skip: inputs.skip,
                        limit,
                    }))
                }
                MongoQueryMode::Pipeline => {
                    let namespace = inputs.namespace.read(cx).value();
                    let (database, collection) = split_namespace(&namespace).ok_or(
                        "Enter the namespace as database.collection, or select a collection in the sidebar.",
                    )?;
                    let pipeline = parse_pipeline(&inputs.pipeline.read(cx).value())
                        .map_err(|error| format!("Pipeline: {error}"))?;
                    let limit = self.parse_limit(&inputs.limit.read(cx).value(), cx)?;
                    Ok(Request::Aggregate(AggregateRequest {
                        database: database.to_string(),
                        collection: collection.to_string(),
                        pipeline,
                        skip: inputs.skip,
                        limit,
                    }))
                }
                MongoQueryMode::Shell => {
                    let text = match &inputs.ran_shell {
                        Some(text) => text.clone(),
                        None => {
                            let editor = inputs.shell.read(cx);
                            let selected = editor.selected_value();
                            if selected.trim().is_empty() {
                                statement_at(&editor.value(), editor.cursor()).unwrap_or_default()
                            } else {
                                selected.to_string()
                            }
                        }
                    };
                    Ok(Request::Shell {
                        statements: parse_script(&text)?,
                        text,
                        database: inputs.database.read(cx).value().trim().to_string(),
                        page: Page {
                            skip: inputs.skip,
                            limit: self.find_limit(cx),
                        },
                    })
                }
            },
        }
    }

    fn parse_limit(&self, text: &str, cx: &App) -> Result<i64, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(self.find_limit(cx));
        }
        match text.parse::<i64>() {
            Ok(limit) if (1..=MAX_FIND_LIMIT).contains(&limit) => Ok(limit),
            _ => Err(format!("Limit: enter a number from 1 to {MAX_FIND_LIMIT}.")),
        }
    }

    fn noun(&self) -> &'static str {
        if self.is_mongo() { "document" } else { "row" }
    }

    fn notice(&self, text: impl Into<SharedString>, error: bool, cx: &mut Context<Self>) {
        self.app.update(cx, |app, cx| app.notice(text, error, cx));
    }

    fn has_unsaved_changes(&self, cx: &mut Context<Self>) -> bool {
        let state = self.edit.read(cx);
        if !(state.is_dirty() || state.is_saving() || state.has_input()) {
            return false;
        }
        let noun = self.noun();
        self.notice(format!("Save or cancel the changes of the {noun} first."), true, cx);
        true
    }

    pub fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_unsaved_changes(cx) {
            return;
        }
        if let Mode::Mongo(inputs) = &mut self.mode {
            inputs.skip = 0;
            inputs.ran_shell = None;
        }
        self.execute(window, cx);
    }

    fn page(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_unsaved_changes(cx) {
            return;
        }
        if let Mode::Mongo(inputs) = &mut self.mode {
            inputs.skip = if forward {
                inputs.skip.saturating_add(inputs.page_size)
            } else {
                inputs.skip.saturating_sub(inputs.page_size)
            };
        }
        self.execute(window, cx);
    }

    fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        TextSelection::clear(window, cx);
        self.edit.update(cx, |edit, cx| edit.close(cx));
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
        if let Mode::Mongo(inputs) = &mut self.mode {
            match &request {
                Request::Find(find) => {
                    inputs.ran_shell = None;
                    inputs.page_size = find.limit as u64;
                    inputs.pageable = true;
                    self.title = find.collection.clone().into();
                }
                Request::Aggregate(aggregate) => {
                    inputs.ran_shell = None;
                    inputs.page_size = aggregate.limit as u64;
                    inputs.pageable = !writes_collection(&aggregate.pipeline);
                    self.title = aggregate.collection.clone().into();
                }
                Request::Shell {
                    text,
                    statements,
                    page,
                    ..
                } => {
                    inputs.ran_shell = Some(text.clone());
                    inputs.page_size = page.limit as u64;
                    inputs.pageable = statements
                        .last()
                        .is_some_and(|statement| statement.pageable_find().is_some());
                    let target = statements
                        .iter()
                        .rev()
                        .find_map(|statement| statement.target());
                    if let Some((_, collection)) = target {
                        self.title = collection.to_string().into();
                    }
                }
                Request::Sql(_) => {}
            }
        }
        self.pending_run = false;
        self.has_run = true;
        let started = Instant::now();
        let worker = session.clone();
        let handle = db::runtime().spawn(async move {
            match request {
                Request::Sql(sql) => {
                    let output = worker.run_sql(&sql).await?;
                    let edit = sql_target(&worker, &sql, &output).await;
                    Ok(Outcome {
                        edit,
                        ..Outcome::from(output)
                    })
                }
                Request::Find(find) => {
                    let edit = Some(EditTarget::Mongo {
                        database: find.database.clone(),
                        collection: find.collection.clone(),
                    });
                    worker.find(find).await.map(|output| Outcome {
                        edit,
                        ..Outcome::from(output)
                    })
                }
                Request::Aggregate(aggregate) => {
                    let schema_changed = writes_collection(&aggregate.pipeline);
                    worker.aggregate(aggregate).await.map(|output| Outcome {
                        schema_changed,
                        ..Outcome::from(output)
                    })
                }
                Request::Shell {
                    statements,
                    database,
                    page,
                    ..
                } => run_shell(&worker, statements, database, page).await,
            }
        });
        let abort = handle.abort_handle();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            this.update_in(cx, |this, window, cx| {
                this.finish(result, started.elapsed(), window, cx)
            })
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
        result: Result<Result<Outcome, DbError>, JoinError>,
        elapsed: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Ok(outcome)) => {
                let Outcome {
                    mut output,
                    database,
                    schema_changed,
                    edit,
                } = outcome;
                let summary = SharedString::from(output.summary.clone());
                let rows = output.rows.len();
                let columns = output.columns.clone();
                self.edit
                    .update(cx, |state, cx| state.set_target(edit, columns, cx));
                let documents = std::mem::take(&mut output.bson);
                let first_number = output.offset + 1;
                self.tree
                    .update(cx, |tree, cx| tree.set_documents(documents, first_number, cx));
                self.json_stale = true;
                self.sync_json(window, cx);
                self.table.update(cx, |table, cx| {
                    table.delegate_mut().set_output(output);
                    table.clear_selection(cx);
                    table.refresh(cx);
                });
                if let (Some(database), Mode::Mongo(inputs)) = (database, &self.mode) {
                    inputs
                        .database
                        .update(cx, |input, cx| input.set_value(database, window, cx));
                }
                if schema_changed {
                    let conn_id = self.conn_id.clone();
                    self.app
                        .update(cx, |app, cx| app.refresh_namespaces(&conn_id, cx));
                }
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

    fn read_only_reason(&self) -> &'static str {
        if self.is_mongo() {
            "Heimlich can edit only the documents of a find query that has no projection."
        } else {
            "Heimlich can edit only the rows of SELECT * FROM one table that has a primary key."
        }
    }

    fn focus_results(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_tree(cx) {
            self.tree.focus_handle(cx).focus(window, cx);
        } else if !self.shows_json(cx) {
            self.table.focus_handle(cx).focus(window, cx);
        }
    }

    fn selected_index(&self, cx: &App) -> Option<usize> {
        if self.shows_tree(cx) {
            return self.tree.read(cx).single_selected();
        }
        let table = self.table.read(cx);
        let delegate = table.delegate();
        let mut rows = delegate.marked_rows();
        if rows.is_empty() {
            rows.extend(table.selected_row());
        }
        match rows.as_slice() {
            [row_ix] => delegate.source(*row_ix),
            _ => None,
        }
    }

    fn edit_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit.read(cx).has_input() {
            return;
        }
        if self.shows_json(cx) {
            cx.propagate();
            return;
        }
        let Some(index) = self.selected_index(cx) else {
            let noun = self.noun();
            self.notice(format!("Select one {noun} first."), true, cx);
            return;
        };
        if self.edit.read(cx).index() == Some(index) {
            self.activate_field(window, cx);
        } else {
            self.start_edit(index, window, cx);
        }
    }

    fn start_edit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.edit.read(cx);
        if state.index() == Some(index) {
            return;
        }
        let noun = self.noun();
        let problem = if self.is_running() {
            Some("Wait until the query is complete.".to_string())
        } else if state.target().is_none() {
            Some(self.read_only_reason().to_string())
        } else if state.is_dirty() || state.is_saving() || state.has_input() {
            Some(format!("Save or cancel the changes of the current {noun} first."))
        } else {
            None
        };
        if let Some(problem) = problem {
            self.notice(problem, true, cx);
            return;
        }
        let record = if state.is_document_target() {
            match self.tree.read(cx).document(index) {
                Some(Bson::Document(document)) if !document.contains_key(ID_FIELD) => {
                    self.notice("The document has no _id field, so Heimlich cannot save changes to it.", true, cx);
                    return;
                }
                document => document.cloned().map(Record::Document),
            }
        } else {
            self.table.read(cx).delegate().cells(index).map(Record::Row)
        };
        let Some(record) = record else {
            return;
        };
        self.edit
            .update(cx, |edit, cx| edit.start(index, record, cx));
        self.focus_results(window, cx);
    }

    fn activate_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.edit.read(cx);
        let slot = if self.shows_tree(cx) {
            let tree = self.tree.read(cx);
            state
                .last_slot()
                .filter(|slot| tree.shows_slot(slot))
                .cloned()
                .or_else(|| tree.first_slot())
        } else {
            let delegate = self.table.read(cx).delegate();
            state
                .last_slot()
                .filter(|slot| delegate.shows_slot(slot))
                .cloned()
                .or_else(|| delegate.first_slot(state))
        };
        if let Some(slot) = slot {
            self.edit
                .update(cx, |edit, cx| edit.activate(slot, window, cx));
        }
    }

    fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.edit.read(cx).index() else {
            cx.propagate();
            return;
        };
        let Some(plan) = self.edit.update(cx, |edit, cx| edit.save_plan(cx)) else {
            if !self.edit.read(cx).is_open() {
                let noun = self.noun();
                self.notice(format!("The {noun} has no changes."), false, cx);
                self.focus_results(window, cx);
            }
            return;
        };
        let Some(session) = self.app.read(cx).session(&self.conn_id) else {
            self.edit.update(cx, |edit, cx| {
                edit.fail("The connection is closed. Connect again, then save the changes.", cx)
            });
            return;
        };
        let handle = db::runtime().spawn(async move {
            match plan {
                SavePlan::Document {
                    database,
                    collection,
                    filter,
                    update,
                } => session
                    .update_document(&database, &collection, filter, update)
                    .await
                    .map(|document| document.map(Saved::Document)),
                SavePlan::Row { sql } => session.update_row(&sql).await.map(|row| row.map(Saved::Row)),
            }
        });
        self.save_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            this.update_in(cx, |this, window, cx| this.finish_save(index, result, window, cx))
                .ok();
        }));
    }

    fn finish_save(
        &mut self,
        index: usize,
        result: Result<Result<Option<Saved>, DbError>, JoinError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_task = None;
        let noun = self.noun();
        let failure = match result {
            Ok(Ok(Some(saved))) => {
                self.apply_saved(index, saved, window, cx);
                return;
            }
            Ok(Ok(None)) => {
                let missing = if self.edit.read(cx).is_document_target() {
                    "The collection has no document with the original values."
                } else {
                    "The table has no row with this primary key."
                };
                format!("{missing} A different client changed or deleted the {noun}. Cancel, then run the query again.")
            }
            Ok(Err(error)) => {
                let conn_id = self.conn_id.clone();
                self.app
                    .update(cx, |app, cx| app.report_error(&conn_id, &error, cx));
                error.message
            }
            Err(_) => "The save operation stopped.".to_string(),
        };
        self.edit.update(cx, |edit, cx| edit.fail(failure, cx));
    }

    fn apply_saved(&mut self, index: usize, saved: Saved, window: &mut Window, cx: &mut Context<Self>) {
        match saved {
            Saved::Document(document) => {
                self.table.update(cx, |table, cx| {
                    if table.delegate_mut().replace_document(index, &document) {
                        table.refresh(cx);
                    }
                    cx.notify();
                });
                self.tree
                    .update(cx, |tree, cx| tree.replace_document(index, document, cx));
                self.json_stale = true;
                self.sync_json(window, cx);
            }
            Saved::Row(cells) => self.table.update(cx, |table, cx| {
                table.delegate_mut().replace_cells(index, cells);
                cx.notify();
            }),
        }
        self.edit.update(cx, |edit, cx| edit.close(cx));
        let table = self.table.read(cx);
        let detail = table
            .selected_row()
            .filter(|row_ix| self.detail_visible && table.delegate().source(*row_ix) == Some(index))
            .and_then(|row_ix| table.delegate().row_json(row_ix));
        if let Some(json) = detail {
            self.detail
                .update(cx, |detail, cx| detail.set_value(json, window, cx));
        }
        let noun = self.noun();
        self.notice(format!("Saved the {noun}."), false, cx);
        self.focus_results(window, cx);
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit.update(cx, |edit, cx| edit.close(cx));
        self.focus_results(window, cx);
    }

    fn on_edit_event(
        &mut self,
        _: &Entity<EditState>,
        event: &EditEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            EditEvent::StartRequested(index) => self.start_edit(*index, window, cx),
            EditEvent::InputClosed => self.focus_results(window, cx),
        }
    }

    fn selection(&self, cx: &App) -> (usize, Option<String>) {
        if self.shows_json(cx) {
            return (0, None);
        }
        if self.shows_tree(cx) {
            let tree = self.tree.read(cx);
            return (tree.selected_count(), tree.copy_text());
        }
        let table = self.table.read(cx);
        let delegate = table.delegate();
        let mut rows = delegate.marked_rows();
        if rows.is_empty() {
            rows.extend(table.selected_row());
        }
        (rows.len(), delegate.rows_json(&rows))
    }

    fn copy_text_or_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = TextSelection::selected_text(window, cx);
        if text.is_empty() {
            self.copy_rows(cx);
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn copy_rows(&mut self, cx: &mut Context<Self>) {
        let (count, json) = self.selection(cx);
        let Some(json) = json else {
            cx.propagate();
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(json));
        let noun = if self.is_mongo() { "document" } else { "row" };
        let text = if count == 1 {
            format!("Copied 1 {noun} as JSON.")
        } else {
            format!("Copied {count} {noun}s as a JSON list.")
        };
        self.app.update(cx, |app, cx| app.notice(text, false, cx));
    }

    fn extend_selection(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_tree(cx) || self.shows_json(cx) || self.table.read(cx).delegate().is_empty() {
            cx.propagate();
            return;
        }
        TextSelection::clear(window, cx);
        self.table.update(cx, |table, cx| {
            let cursor = table.selected_row();
            if let Some(row) = table.delegate_mut().extend_marks(cursor, down) {
                table.set_selected_row(row, cx);
                table
                    .vertical_scroll_handle
                    .scroll_to_item(row, ScrollStrategy::Nearest);
            }
        });
        cx.notify();
    }

    fn select_all_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_json(cx) {
            cx.propagate();
            return;
        }
        TextSelection::clear(window, cx);
        if self.shows_tree(cx) {
            self.tree.update(cx, |tree, cx| tree.select_all(cx));
        } else if !self.table.read(cx).delegate().is_empty() {
            self.table.update(cx, |table, cx| {
                table.delegate_mut().mark_all();
                cx.notify();
            });
        } else {
            cx.propagate();
            return;
        }
        cx.notify();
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
            TableEvent::ClearSelection => {
                table.update(cx, |table, cx| {
                    table.delegate_mut().clear_marks();
                    cx.notify();
                });
                cx.notify();
                return;
            }
            _ => return,
        };
        if !table.read(cx).delegate().is_marked(row) {
            table.update(cx, |table, cx| {
                table.delegate_mut().mark_only(row);
                cx.notify();
            });
        }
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
            AppEvent::PreferencesChanged | AppEvent::KeymapChanged => cx.notify(),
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
                .tooltip(format!("Stop the query{}", self.hint("cancel_query", cx)))
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
                .into_any_element()
        } else {
            Button::new("run")
                .primary()
                .small()
                .icon(IconName::Play)
                .label("Run")
                .loading(self.pending_run)
                .tooltip(format!("Run the query{}", self.hint("run_query", cx)))
                .on_click(cx.listener(|this, _, window, cx| this.run(window, cx)))
                .into_any_element()
        }
    }

    fn render_mode_buttons(&self, query_mode: MongoQueryMode, cx: &mut Context<Self>) -> AnyElement {
        let mode_button = |id: &'static str, mode: MongoQueryMode, icon: Lucide, tooltip: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .selected(query_mode == mode)
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_query_mode(mode, window, cx);
                }))
        };
        h_flex()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new("collection-info")
                    .ghost()
                    .small()
                    .icon(Lucide::Info)
                    .tooltip(format!(
                        "Show the indexes and the collection information{}",
                        self.hint("collection_info", cx)
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.show_collection_info(cx))),
            )
            .child(mode_button(
                "mode-fields",
                MongoQueryMode::Fields,
                Lucide::ListFilter,
                "Query with the filter fields",
            ))
            .child(mode_button(
                "mode-pipeline",
                MongoQueryMode::Pipeline,
                Lucide::Workflow,
                "Query with an aggregation pipeline",
            ))
            .child(mode_button(
                "mode-shell",
                MongoQueryMode::Shell,
                Lucide::SquareTerminal,
                "Query with free text",
            ))
            .into_any_element()
    }

    fn render_field(label: &'static str, input: &Entity<InputState>, cx: &App) -> Input {
        Input::new(input).small().prefix(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
    }

    fn render_bar(cx: &App) -> gpui_kit::Div {
        h_flex()
            .h_9()
            .px_2()
            .gap_2()
            .flex_shrink_0()
            .border_b_1()
            .border_color(cx.theme().border)
    }

    fn render_editor_bar(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        Self::render_bar(cx).child(self.render_run_button(cx))
    }

    fn render_query(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let hint = move |text: &'static str| {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(muted)
                .child(text)
        };
        let editor_panel = |bar: gpui_kit::Div, editor: &Entity<EditorState>| {
            v_flex()
                .size_full()
                .child(bar)
                .child(
                    div().flex_1().min_h_0().child(
                        Editor::new(editor)
                            .appearance(false)
                            .bordered(false)
                            .size_full(),
                    ),
                )
                .into_any_element()
        };
        match &self.mode {
            Mode::Sql { editor } => editor_panel(
                self.render_editor_bar(cx)
                    .child(hint("Select text to run only the selection.")),
                editor,
            ),
            Mode::Mongo(inputs) => match inputs.query_mode {
                MongoQueryMode::Fields => h_flex()
                    .w_full()
                    .p_2()
                    .gap_2()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().w(px(220.)).child(Input::new(&inputs.namespace).small()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Self::render_field("Filter", &inputs.filter, cx)),
                    )
                    .child(div().w(px(200.)).child(Self::render_field("Sort", &inputs.sort, cx)))
                    .child(div().w(px(96.)).child(Self::render_field("Limit", &inputs.limit, cx)))
                    .child(self.render_mode_buttons(inputs.query_mode, cx))
                    .child(self.render_run_button(cx))
                    .into_any_element(),
                MongoQueryMode::Pipeline => editor_panel(
                    Self::render_bar(cx)
                        .child(div().w(px(220.)).child(Input::new(&inputs.namespace).small()))
                        .child(div().w(px(96.)).child(Self::render_field("Limit", &inputs.limit, cx)))
                        .child(hint(
                            "Enter the stages as a list. The limit is the page size.",
                        ))
                        .child(self.render_mode_buttons(inputs.query_mode, cx))
                        .child(self.render_run_button(cx)),
                    &inputs.pipeline,
                ),
                MongoQueryMode::Shell => editor_panel(
                    Self::render_bar(cx)
                        .child(
                            div()
                                .w(px(220.))
                                .child(Self::render_field("Database", &inputs.database, cx)),
                        )
                        .child(hint(
                            "Run starts the statement at the cursor. Select text to run only the selection.",
                        ))
                        .child(self.render_mode_buttons(inputs.query_mode, cx))
                        .child(self.render_run_button(cx)),
                    &inputs.shell,
                ),
            },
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

    fn render_edit_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.edit.read(cx);
        if !state.is_open() {
            return None;
        }
        let theme = cx.theme();
        let changes = match state.change_count() {
            0 => "No changes. Click a value to change it.".to_string(),
            1 => "1 change".to_string(),
            count => format!("{count} changes"),
        };
        let saving = state.is_saving();
        Some(
            h_flex()
                .min_h_8()
                .px_2()
                .py_1()
                .gap_2()
                .flex_shrink_0()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.info.opacity(0.14))
                .text_xs()
                .child(Lucide::Pencil)
                .child(
                    div()
                        .flex_shrink_0()
                        .child(format!("Edit mode: {} {}", self.noun(), state.label())),
                )
                .child(div().flex_shrink_0().text_color(theme.muted_foreground).child(changes))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .max_h(px(EDIT_ERROR_MAX_HEIGHT))
                        .overflow_hidden()
                        .text_color(theme.danger)
                        .children(state.error()),
                )
                .child(
                    Button::new("cancel-edit")
                        .ghost()
                        .xsmall()
                        .label("Cancel")
                        .tooltip("Discard the changes")
                        .disabled(saving)
                        .on_click(cx.listener(|this, _, window, cx| this.cancel_edit(window, cx))),
                )
                .child(
                    Button::new("save-edit")
                        .primary()
                        .xsmall()
                        .label("Save")
                        .loading(saving)
                        .tooltip(format!("Save the changes{}", self.hint("save_record", cx)))
                        .on_click(cx.listener(|this, _, window, cx| this.save_edit(window, cx))),
                )
                .into_any_element(),
        )
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = self.render_result_view(cx);
        match self.render_edit_bar(cx) {
            Some(bar) => v_flex()
                .size_full()
                .child(bar)
                .child(div().flex_1().min_h_0().child(view))
                .into_any_element(),
            None => view,
        }
    }

    fn render_result_view(&self, cx: &mut Context<Self>) -> AnyElement {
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
                let run_keys = self.hint("run_query", cx);
                let hint = match &self.mode {
                    Mode::Sql { .. } => format!("Enter a SQL statement, then run it{run_keys}."),
                    Mode::Mongo(inputs) => match inputs.query_mode {
                        MongoQueryMode::Fields => {
                            "Select a collection in the sidebar, or enter a namespace and press ↵.".to_string()
                        }
                        MongoQueryMode::Pipeline => format!(
                            "Enter a namespace and the stages, for example [ {{ $match: {{ status: \"PAID\" }} }} ], then run the pipeline{run_keys}."
                        ),
                        MongoQueryMode::Shell => format!(
                            "Enter a statement, for example db.orders.find({{ status: \"PAID\" }}), then run it{run_keys}."
                        ),
                    },
                };
                return self.render_message(hint, false, cx);
            }
            Run::Done { summary, .. } if !has_table => {
                return self.render_message(summary.clone(), false, cx);
            }
            _ => {}
        }

        if self.shows_tree(cx) {
            return div().size_full().child(self.tree.clone()).into_any_element();
        }
        if self.shows_json(cx) {
            return div()
                .size_full()
                .child(
                    Editor::new(&self.json)
                        .appearance(false)
                        .bordered(false)
                        .readonly(true)
                        .size_full(),
                )
                .into_any_element();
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

    fn render_view_buttons(&self, cx: &mut Context<Self>) -> AnyElement {
        let shows_tree = self.shows_tree(cx);
        let view_hint = self.hint("toggle_result_view", cx);
        let set_view = |view: ResultView| {
            cx.listener(move |this, _, window, cx| this.set_view(view, window, cx))
        };
        h_flex()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new("view-table")
                    .ghost()
                    .xsmall()
                    .icon(Lucide::Table)
                    .selected(self.view == ResultView::Table)
                    .tooltip(format!("Show the documents as a table{view_hint}"))
                    .on_click(set_view(ResultView::Table)),
            )
            .child(
                Button::new("view-tree")
                    .ghost()
                    .xsmall()
                    .icon(Lucide::ListTree)
                    .selected(self.view == ResultView::Tree)
                    .tooltip(format!("Show the documents as trees{view_hint}"))
                    .on_click(set_view(ResultView::Tree)),
            )
            .child(
                Button::new("view-json")
                    .ghost()
                    .xsmall()
                    .icon(Lucide::Braces)
                    .selected(self.view == ResultView::Json)
                    .tooltip(format!("Show the documents as JSON{view_hint}"))
                    .on_click(set_view(ResultView::Json)),
            )
            .child(
                Button::new("expand-all")
                    .ghost()
                    .xsmall()
                    .icon(Lucide::ChevronsUpDown)
                    .disabled(!shows_tree)
                    .tooltip(format!(
                        "Expand all documents recursively{}",
                        self.hint("expand_all", cx)
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.expand_all(true, cx);
                    })),
            )
            .child(
                Button::new("collapse-all")
                    .ghost()
                    .xsmall()
                    .icon(Lucide::ChevronsDownUp)
                    .disabled(!shows_tree)
                    .tooltip(format!(
                        "Collapse all documents{}",
                        self.hint("collapse_all", cx)
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.expand_all(false, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_selection_buttons(&self, selected: usize, cx: &mut Context<Self>) -> AnyElement {
        let copy_hint = self.hint("copy_rows", cx);
        let copy_tooltip = if selected > 1 {
            format!("Copy as a JSON list{copy_hint}")
        } else {
            format!("Copy as JSON{copy_hint}")
        };
        let edit_tooltip = format!("Edit the selected {}{}", self.noun(), self.hint("edit_record", cx));
        h_flex()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new("copy-selection")
                    .ghost()
                    .xsmall()
                    .icon(Lucide::Copy)
                    .disabled(selected == 0)
                    .tooltip(copy_tooltip)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_rows(cx))),
            )
            .child(
                Button::new("edit-selection")
                    .ghost()
                    .xsmall()
                    .icon(Lucide::Pencil)
                    .disabled(selected != 1)
                    .tooltip(edit_tooltip)
                    .on_click(cx.listener(|this, _, window, cx| this.edit_selected(window, cx))),
            )
            .into_any_element()
    }

    fn render_pager(&self, cx: &mut Context<Self>) -> AnyElement {
        let (has_previous, has_next) = match (&self.mode, &self.run) {
            (Mode::Mongo(inputs), Run::Done { rows, .. }) if inputs.pageable => {
                (inputs.skip > 0, *rows as u64 >= inputs.page_size)
            }
            _ => (false, false),
        };
        h_flex()
            .gap_1()
            .flex_shrink_0()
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
            .into_any_element()
    }

    fn status_text(&self, selected: usize) -> String {
        let mut parts = Vec::new();
        match &self.run {
            Run::Done {
                summary, elapsed, ..
            } => parts.push(format!("{summary} · {} ms", elapsed.as_millis())),
            Run::Running { .. } => parts.push("Running…".to_string()),
            _ => {}
        }
        if selected > 0 {
            parts.push(format!("{selected} selected"));
        }
        parts.join(" · ")
    }

    fn render_status(&self, status: &Status, cx: &mut Context<Self>) -> AnyElement {
        let name = self
            .app
            .read(cx)
            .connection(&self.conn_id)
            .map(|config| SharedString::from(config.name.clone()))
            .unwrap_or_else(|| "Deleted connection".into());
        let has_result = !self.table.read(cx).delegate().is_empty();
        let selected = if has_result { self.selection(cx).0 } else { 0 };
        let text = self.status_text(selected);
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
            .when(!text.is_empty(), |this| {
                this.child(div().min_w_0().truncate().child(text))
            })
            .child(self.render_selection_buttons(selected, cx))
            .when(self.is_mongo(), |this| {
                this.child(self.render_view_buttons(cx))
                    .child(self.render_pager(cx))
            })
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
        let uses_editor = match &self.mode {
            Mode::Sql { .. } => true,
            Mode::Mongo(inputs) => inputs.query_mode != MongoQueryMode::Fields,
        };
        let body = if uses_editor {
            v_resizable("query-split")
                .child(
                    resizable_panel()
                        .size(px(220.))
                        .size_range(px(90.)..px(2000.))
                        .child(self.render_query(cx)),
                )
                .child(resizable_panel().child(self.render_results(cx)))
                .into_any_element()
        } else {
            v_flex()
                .size_full()
                .child(self.render_query(cx))
                .child(div().flex_1().min_h_0().child(self.render_results(cx)))
                .into_any_element()
        };
        v_flex()
            .id(("query-tab", cx.entity_id()))
            .key_context(QUERY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &RunQuery, window, cx| this.run(window, cx)))
            .on_action(cx.listener(|this, _: &CancelQuery, _, cx| this.cancel(cx)))
            .capture_action(cx.listener(|_, _: &SelectUp, window, cx| {
                TextSelection::clear(window, cx)
            }))
            .capture_action(cx.listener(|_, _: &SelectDown, window, cx| {
                TextSelection::clear(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyRow, window, cx| {
                this.copy_text_or_rows(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectAllRows, window, cx| {
                this.select_all_rows(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionUp, window, cx| {
                this.extend_selection(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionDown, window, cx| {
                this.extend_selection(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &EditRecord, window, cx| {
                this.edit_selected(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SaveRecord, window, cx| this.save_edit(window, cx)))
            .size_full()
            .children(self.render_banner(&status, cx))
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_status(&status, cx))
    }
}
