use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use gpui_kit::{Context, EventEmitter, SharedString, Task};

use crate::db::{self, DbError, DbObject, Namespace, Session};
use crate::model::{ConnectionConfig, ConnectionDraft, DbKind, GroupBy, UNCATEGORIZED};
use crate::prefs::Preferences;
use crate::store::{Store, StoreData, export_connections, parse_import};

const HEALTH_INTERVAL: Duration = Duration::from_secs(4);
const PING_FAILURES_BEFORE_LOSS: u8 = 2;
const BACKOFF_SECONDS: [u64; 6] = [1, 2, 4, 8, 15, 30];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting { attempt: u32, error: SharedString },
    Failed(SharedString),
}

impl Status {
    pub fn is_open(&self) -> bool {
        matches!(self, Status::Connected | Status::Reconnecting { .. })
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, Status::Connecting | Status::Reconnecting { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppEvent {
    ConnectionsChanged,
    SessionChanged(String),
    ConnectionLost(String),
    Reconnected(String),
    PreferencesChanged,
    KeymapChanged,
    Notice { text: SharedString, error: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordChange {
    Keep,
    Set(Option<String>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub imported: usize,
    pub skipped: usize,
}

pub struct ConnectionGroup {
    pub label: String,
    pub connections: Vec<ConnectionConfig>,
}

struct SessionEntry {
    status: Status,
    session: Option<Arc<Session>>,
    namespaces: Vec<Namespace>,
    namespaces_loaded: bool,
    loading: HashSet<String>,
    fields: HashMap<String, Arc<Vec<String>>>,
    epoch: u64,
    ping_failures: u8,
    ping_in_flight: bool,
    task: Option<Task<()>>,
}

impl Default for SessionEntry {
    fn default() -> Self {
        Self {
            status: Status::Disconnected,
            session: None,
            namespaces: Vec::new(),
            namespaces_loaded: false,
            loading: HashSet::new(),
            fields: HashMap::new(),
            epoch: 0,
            ping_failures: 0,
            ping_in_flight: false,
            task: None,
        }
    }
}

pub struct AppState {
    store: Store,
    connections: Vec<ConnectionConfig>,
    group_by: GroupBy,
    prefs: Preferences,
    sessions: HashMap<String, SessionEntry>,
    load_error: Option<SharedString>,
    _health: Task<()>,
}

impl EventEmitter<AppEvent> for AppState {}

pub async fn run_db<T: Send + 'static>(
    work: impl Future<Output = Result<T, DbError>> + Send + 'static,
) -> Result<T, DbError> {
    match db::runtime().spawn(work).await {
        Ok(result) => result,
        Err(error) => Err(DbError::new(format!("The database task stopped: {error}"))),
    }
}

async fn open_session(store: Store, config: ConnectionConfig) -> Result<Session, DbError> {
    run_db(async move {
        let kind = config.kind;
        let uri = tokio::task::spawn_blocking(move || store.full_uri(&config))
            .await
            .map_err(|error| DbError::new(error.to_string()))?
            .map_err(|error| DbError::new(format!("The password is not available. {error}")))?;
        Session::connect(kind, &uri).await
    })
    .await
}

fn backoff(attempt: u32) -> Duration {
    let index = (attempt as usize).min(BACKOFF_SECONDS.len() - 1);
    Duration::from_secs(BACKOFF_SECONDS[index])
}

impl AppState {
    pub fn new(store: Store, cx: &mut Context<Self>) -> Self {
        let (data, mut load_error) = match store.load() {
            Ok(data) => (data, None),
            Err(error) => (StoreData::default(), Some(format!("{error:#}").into())),
        };
        let prefs = match store.load_preferences() {
            Ok(prefs) => prefs,
            Err(error) => {
                load_error.get_or_insert_with(|| format!("{error:#}").into());
                Preferences::default()
            }
        };
        let health = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(HEALTH_INTERVAL).await;
                if this.update(cx, |this, cx| this.check_health(cx)).is_err() {
                    return;
                }
            }
        });
        Self {
            store,
            connections: data.connections,
            group_by: data.group_by,
            prefs,
            sessions: HashMap::new(),
            load_error,
            _health: health,
        }
    }

    pub fn load_error(&self) -> Option<SharedString> {
        self.load_error.clone()
    }

    pub fn connections(&self) -> &[ConnectionConfig] {
        &self.connections
    }

    pub fn connection(&self, id: &str) -> Option<&ConnectionConfig> {
        self.connections.iter().find(|config| config.id == id)
    }

    pub fn group_by(&self) -> GroupBy {
        self.group_by
    }

    pub fn prefs(&self) -> &Preferences {
        &self.prefs
    }

    pub fn update_prefs(&mut self, change: impl FnOnce(&mut Preferences), cx: &mut Context<Self>) {
        let mut next = self.prefs.clone();
        change(&mut next);
        let next = next.normalized();
        if next == self.prefs {
            return;
        }
        let keymap_changed = next.keybindings != self.prefs.keybindings;
        self.prefs = next;
        if let Err(error) = self.store.save_preferences(&self.prefs) {
            self.notice(format!("The settings were not saved. {error:#}"), true, cx);
        }
        if keymap_changed {
            cx.emit(AppEvent::KeymapChanged);
        }
        cx.emit(AppEvent::PreferencesChanged);
        cx.notify();
    }

    pub fn fields(&self, id: &str, namespace: &str, collection: &str) -> Option<Arc<Vec<String>>> {
        self.sessions
            .get(id)?
            .fields
            .get(&format!("{namespace}.{collection}"))
            .cloned()
    }

    pub fn set_fields(&mut self, id: &str, namespace: &str, collection: &str, fields: Vec<String>) {
        if let Some(entry) = self.sessions.get_mut(id) {
            entry
                .fields
                .insert(format!("{namespace}.{collection}"), Arc::new(fields));
        }
    }

    pub fn load_all_objects(&mut self, id: &str, cx: &mut Context<Self>) {
        let pending: Vec<String> = self
            .namespaces(id)
            .iter()
            .filter(|namespace| namespace.objects.is_none())
            .map(|namespace| namespace.name.clone())
            .collect();
        for namespace in pending {
            self.load_objects(id, &namespace, false, cx);
        }
    }

    pub fn open_connections(&self) -> Vec<String> {
        self.connections
            .iter()
            .filter(|config| self.status(&config.id) == Status::Connected)
            .map(|config| config.id.clone())
            .collect()
    }

    pub fn categories(&self) -> Vec<String> {
        let mut categories: Vec<String> = self
            .connections
            .iter()
            .filter_map(|config| config.category.clone())
            .collect();
        categories.sort_by_key(|category| category.to_lowercase());
        categories.dedup();
        categories
    }

    pub fn groups(&self) -> Vec<ConnectionGroup> {
        let mut groups: Vec<ConnectionGroup> = Vec::new();
        match self.group_by {
            GroupBy::Kind => {
                for kind in DbKind::ALL {
                    groups.push(ConnectionGroup {
                        label: kind.label().to_string(),
                        connections: self
                            .connections
                            .iter()
                            .filter(|config| config.kind == kind)
                            .cloned()
                            .collect(),
                    });
                }
            }
            GroupBy::Category => {
                let mut labels = self.categories();
                labels.push(UNCATEGORIZED.to_string());
                for label in labels {
                    let connections = self
                        .connections
                        .iter()
                        .filter(|config| config.category_label() == label)
                        .cloned()
                        .collect();
                    groups.push(ConnectionGroup { label, connections });
                }
            }
        }
        groups.retain(|group| !group.connections.is_empty());
        for group in &mut groups {
            group
                .connections
                .sort_by_key(|config| config.name.to_lowercase());
        }
        groups
    }

    pub fn status(&self, id: &str) -> Status {
        self.sessions
            .get(id)
            .map(|entry| entry.status.clone())
            .unwrap_or(Status::Disconnected)
    }

    pub fn session(&self, id: &str) -> Option<Arc<Session>> {
        let entry = self.sessions.get(id)?;
        match entry.status {
            Status::Connected => entry.session.clone(),
            _ => None,
        }
    }

    pub fn namespaces(&self, id: &str) -> &[Namespace] {
        self.sessions
            .get(id)
            .map(|entry| entry.namespaces.as_slice())
            .unwrap_or(&[])
    }

    pub fn namespaces_loaded(&self, id: &str) -> bool {
        self.sessions
            .get(id)
            .is_some_and(|entry| entry.namespaces_loaded)
    }

    pub fn password(&self, id: &str) -> Result<Option<String>> {
        self.store.password(id)
    }

    fn persist(&self) -> Result<()> {
        self.store.save(&StoreData {
            group_by: self.group_by,
            connections: self.connections.clone(),
        })
    }

    pub fn notice(&self, text: impl Into<SharedString>, error: bool, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Notice {
            text: text.into(),
            error,
        });
    }

    fn persist_or_report(&self, cx: &mut Context<Self>) {
        if let Err(error) = self.persist() {
            self.notice(format!("The connections were not saved. {error:#}"), true, cx);
        }
    }

    pub fn set_group_by(&mut self, group_by: GroupBy, cx: &mut Context<Self>) {
        if self.group_by == group_by {
            return;
        }
        self.group_by = group_by;
        self.persist_or_report(cx);
        cx.emit(AppEvent::ConnectionsChanged);
        cx.notify();
    }

    pub fn save_connection(
        &mut self,
        existing: Option<&str>,
        draft: ConnectionDraft,
        password: PasswordChange,
        cx: &mut Context<Self>,
    ) -> Result<String> {
        let id = match existing {
            Some(id) => id.to_string(),
            None => uuid::Uuid::new_v4().to_string(),
        };
        if let PasswordChange::Set(password) = &password {
            self.store.set_password(&id, password.as_deref())?;
        }
        let config = ConnectionConfig {
            id: id.clone(),
            name: draft.name,
            kind: draft.kind,
            category: draft.category,
            uri: draft.uri,
        };
        let previous = self.connections.clone();
        let target_changed = match self.connections.iter_mut().find(|config| config.id == id) {
            Some(current) => {
                let changed = current.uri != config.uri
                    || current.kind != config.kind
                    || matches!(password, PasswordChange::Set(_));
                *current = config;
                changed
            }
            None => {
                self.connections.push(config);
                false
            }
        };
        if let Err(error) = self.persist() {
            self.connections = previous;
            return Err(error);
        }
        if target_changed && self.status(&id) != Status::Disconnected {
            self.disconnect(&id, cx);
        }
        cx.emit(AppEvent::ConnectionsChanged);
        cx.notify();
        Ok(id)
    }

    pub fn duplicate_connection(&mut self, id: &str, cx: &mut Context<Self>) -> Result<String> {
        let source = self
            .connection(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("The connection does not exist."))?;
        let password = self.store.password(id)?;
        let draft = ConnectionDraft {
            name: format!("{} copy", source.name),
            kind: source.kind,
            category: source.category,
            uri: source.uri,
            password: None,
        };
        self.save_connection(None, draft, PasswordChange::Set(password), cx)
    }

    pub fn delete_connection(&mut self, id: &str, cx: &mut Context<Self>) {
        self.disconnect(id, cx);
        self.sessions.remove(id);
        self.connections.retain(|config| config.id != id);
        if let Err(error) = self.store.set_password(id, None) {
            self.notice(format!("The stored password was not removed. {error:#}"), true, cx);
        }
        self.persist_or_report(cx);
        cx.emit(AppEvent::ConnectionsChanged);
        cx.notify();
    }

    pub fn export(&self, include_passwords: bool) -> Result<String> {
        if include_passwords {
            let store = self.store.clone();
            let lookup = move |config: &ConnectionConfig| store.password(&config.id);
            export_connections(&self.connections, Some(&lookup))
        } else {
            export_connections(&self.connections, None)
        }
    }

    pub fn import(&mut self, text: &str, cx: &mut Context<Self>) -> Result<ImportSummary> {
        let drafts = parse_import(text)?;
        let mut summary = ImportSummary::default();
        for draft in drafts {
            let duplicate = self.connections.iter().any(|config| {
                config.kind == draft.kind && config.name == draft.name && config.uri == draft.uri
            });
            if duplicate {
                summary.skipped += 1;
                continue;
            }
            let password = draft.password.clone();
            self.save_connection(None, draft, PasswordChange::Set(password), cx)?;
            summary.imported += 1;
        }
        Ok(summary)
    }

    pub fn connect(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(config) = self.connection(id).cloned() else {
            return;
        };
        let entry = self.sessions.entry(id.to_string()).or_default();
        if entry.status.is_open() || entry.status == Status::Connecting {
            return;
        }
        entry.epoch += 1;
        entry.status = Status::Connecting;
        entry.session = None;
        entry.namespaces.clear();
        entry.namespaces_loaded = false;
        entry.loading.clear();
        entry.fields.clear();
        entry.ping_failures = 0;
        let epoch = entry.epoch;
        let store = self.store.clone();
        let key = id.to_string();
        entry.task = Some(cx.spawn(async move |this, cx| {
            let result = open_session(store, config).await;
            this.update(cx, |this, cx| this.finish_connect(&key, epoch, result, cx))
                .ok();
        }));
        cx.emit(AppEvent::SessionChanged(id.to_string()));
        cx.notify();
    }

    fn finish_connect(
        &mut self,
        id: &str,
        epoch: u64,
        result: Result<Session, DbError>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.sessions.get_mut(id).filter(|entry| entry.epoch == epoch) else {
            return;
        };
        match result {
            Ok(session) => {
                entry.status = Status::Connected;
                entry.session = Some(Arc::new(session));
                entry.ping_failures = 0;
                self.refresh_namespaces(id, cx);
            }
            Err(error) => {
                entry.status = Status::Failed(error.message.into());
                entry.session = None;
            }
        }
        cx.emit(AppEvent::SessionChanged(id.to_string()));
        cx.notify();
    }

    pub fn disconnect(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.sessions.get_mut(id) else {
            return;
        };
        let was_open = entry.status != Status::Disconnected;
        entry.epoch += 1;
        entry.status = Status::Disconnected;
        entry.session = None;
        entry.task = None;
        entry.namespaces.clear();
        entry.namespaces_loaded = false;
        entry.loading.clear();
        entry.ping_failures = 0;
        if was_open {
            cx.emit(AppEvent::ConnectionLost(id.to_string()));
        }
        cx.emit(AppEvent::SessionChanged(id.to_string()));
        cx.notify();
    }

    pub fn retry_now(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.status(id) {
            Status::Reconnecting { error, .. } => self.start_reconnect(id, error, true, cx),
            Status::Failed(_) | Status::Disconnected => self.connect(id, cx),
            Status::Connected | Status::Connecting => {}
        }
    }

    pub fn report_error(&mut self, id: &str, error: &DbError, cx: &mut Context<Self>) {
        if error.connection_lost {
            self.mark_lost(id, error.message.clone(), cx);
        }
    }

    fn mark_lost(&mut self, id: &str, message: String, cx: &mut Context<Self>) {
        if self.status(id) != Status::Connected {
            return;
        }
        cx.emit(AppEvent::ConnectionLost(id.to_string()));
        self.start_reconnect(id, message.into(), false, cx);
    }

    fn start_reconnect(
        &mut self,
        id: &str,
        error: SharedString,
        immediately: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(config) = self.connection(id).cloned() else {
            return;
        };
        let Some(entry) = self.sessions.get_mut(id) else {
            return;
        };
        entry.epoch += 1;
        entry.status = Status::Reconnecting { attempt: 0, error };
        entry.session = None;
        entry.ping_failures = 0;
        let epoch = entry.epoch;
        let store = self.store.clone();
        let key = id.to_string();
        entry.task = Some(cx.spawn(async move |this, cx| {
            let mut attempt = 0u32;
            loop {
                if attempt > 0 || !immediately {
                    cx.background_executor().timer(backoff(attempt)).await;
                }
                attempt += 1;
                let current = this.update(cx, |this, cx| this.begin_attempt(&key, epoch, attempt, cx));
                if !matches!(current, Ok(true)) {
                    return;
                }
                let result = open_session(store.clone(), config.clone()).await;
                let done = this.update(cx, |this, cx| this.finish_attempt(&key, epoch, attempt, result, cx));
                if !matches!(done, Ok(false)) {
                    return;
                }
            }
        }));
        cx.emit(AppEvent::SessionChanged(id.to_string()));
        cx.notify();
    }

    fn begin_attempt(&mut self, id: &str, epoch: u64, attempt: u32, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.sessions.get_mut(id).filter(|entry| entry.epoch == epoch) else {
            return false;
        };
        if let Status::Reconnecting { error, .. } = &entry.status {
            entry.status = Status::Reconnecting {
                attempt,
                error: error.clone(),
            };
        }
        cx.emit(AppEvent::SessionChanged(id.to_string()));
        cx.notify();
        true
    }

    fn finish_attempt(
        &mut self,
        id: &str,
        epoch: u64,
        attempt: u32,
        result: Result<Session, DbError>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(entry) = self.sessions.get_mut(id).filter(|entry| entry.epoch == epoch) else {
            return true;
        };
        let done = match result {
            Ok(session) => {
                entry.status = Status::Connected;
                entry.session = Some(Arc::new(session));
                entry.ping_failures = 0;
                cx.emit(AppEvent::Reconnected(id.to_string()));
                self.refresh_namespaces(id, cx);
                true
            }
            Err(error) if error.connection_lost => {
                entry.status = Status::Reconnecting {
                    attempt,
                    error: error.message.into(),
                };
                false
            }
            Err(error) => {
                entry.status = Status::Failed(error.message.into());
                true
            }
        };
        cx.emit(AppEvent::SessionChanged(id.to_string()));
        cx.notify();
        done
    }

    fn check_health(&mut self, cx: &mut Context<Self>) {
        let mut checks = Vec::new();
        for (id, entry) in &mut self.sessions {
            if entry.status != Status::Connected || entry.ping_in_flight {
                continue;
            }
            let Some(session) = entry.session.clone() else {
                continue;
            };
            entry.ping_in_flight = true;
            checks.push((id.clone(), entry.epoch, session));
        }
        for (id, epoch, session) in checks {
            cx.spawn(async move |this, cx| {
                let result = run_db(async move { session.ping().await }).await;
                this.update(cx, |this, cx| this.finish_ping(&id, epoch, result, cx))
                    .ok();
            })
            .detach();
        }
    }

    fn finish_ping(&mut self, id: &str, epoch: u64, result: Result<(), DbError>, cx: &mut Context<Self>) {
        let Some(entry) = self.sessions.get_mut(id) else {
            return;
        };
        entry.ping_in_flight = false;
        if entry.epoch != epoch {
            return;
        }
        match result {
            Ok(()) => entry.ping_failures = 0,
            Err(error) => {
                entry.ping_failures += 1;
                if entry.ping_failures >= PING_FAILURES_BEFORE_LOSS {
                    self.mark_lost(id, error.message, cx);
                }
            }
        }
    }

    pub fn refresh_namespaces(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(session) = entry.session.clone().filter(|_| entry.status == Status::Connected) else {
            return;
        };
        entry.fields.clear();
        let epoch = entry.epoch;
        let key = id.to_string();
        cx.spawn(async move |this, cx| {
            let result = run_db(async move { session.namespaces().await }).await;
            this.update(cx, |this, cx| this.finish_namespaces(&key, epoch, result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_namespaces(
        &mut self,
        id: &str,
        epoch: u64,
        result: Result<Vec<Namespace>, DbError>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.sessions.get_mut(id).filter(|entry| entry.epoch == epoch) else {
            return;
        };
        match result {
            Ok(mut namespaces) => {
                let mut reload = Vec::new();
                for namespace in &mut namespaces {
                    if namespace.objects.is_some() {
                        continue;
                    }
                    let previous = entry
                        .namespaces
                        .iter()
                        .find(|previous| previous.name == namespace.name)
                        .and_then(|previous| previous.objects.clone());
                    if previous.is_some() {
                        namespace.objects = previous;
                        reload.push(namespace.name.clone());
                    }
                }
                entry.namespaces = namespaces;
                entry.namespaces_loaded = true;
                for namespace in reload {
                    self.load_objects(id, &namespace, true, cx);
                }
            }
            Err(error) => {
                self.notice(format!("The schema did not load. {}", error.message), true, cx);
                self.report_error(id, &error, cx);
            }
        }
        cx.emit(AppEvent::SessionChanged(id.to_string()));
        cx.notify();
    }

    pub fn load_objects(&mut self, id: &str, namespace: &str, force: bool, cx: &mut Context<Self>) {
        let Some(entry) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(session) = entry.session.clone().filter(|_| entry.status == Status::Connected) else {
            return;
        };
        let loaded = entry
            .namespaces
            .iter()
            .any(|current| current.name == namespace && current.objects.is_some());
        if (loaded && !force) || !entry.loading.insert(namespace.to_string()) {
            return;
        }
        let epoch = entry.epoch;
        let key = id.to_string();
        let name = namespace.to_string();
        cx.spawn(async move |this, cx| {
            let result = run_db({
                let name = name.clone();
                async move { session.objects(&name).await }
            })
            .await;
            this.update(cx, |this, cx| this.finish_objects(&key, epoch, &name, result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_objects(
        &mut self,
        id: &str,
        epoch: u64,
        namespace: &str,
        result: Result<Vec<DbObject>, DbError>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.sessions.get_mut(id) else {
            return;
        };
        entry.loading.remove(namespace);
        if entry.epoch != epoch {
            return;
        }
        let objects = match result {
            Ok(objects) => objects,
            Err(error) => {
                self.notice(
                    format!("The objects of {namespace} did not load. {}", error.message),
                    true,
                    cx,
                );
                self.report_error(id, &error, cx);
                Vec::new()
            }
        };
        if let Some(entry) = self.sessions.get_mut(id)
            && let Some(current) = entry
                .namespaces
                .iter_mut()
                .find(|current| current.name == namespace)
        {
            current.objects = Some(objects);
        }
        cx.emit(AppEvent::SessionChanged(id.to_string()));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use tempfile::TempDir;

    use super::*;

    fn open_app(dir: &TempDir, cx: &mut TestAppContext) -> Entity<AppState> {
        let store = Store::in_dir(dir.path().to_path_buf());
        cx.new(|cx| AppState::new(store, cx))
    }

    fn add(app: &Entity<AppState>, name: &str, category: &str, uri: &str, cx: &mut TestAppContext) -> String {
        let draft = ConnectionDraft::parse(name, Some(category), uri).unwrap();
        let password = PasswordChange::Set(draft.password.clone());
        app.update(cx, |app, cx| app.save_connection(None, draft, password, cx))
            .unwrap()
    }

    fn group_names(app: &Entity<AppState>, cx: &mut TestAppContext) -> Vec<(String, Vec<String>)> {
        app.read_with(cx, |app, _| {
            app.groups()
                .into_iter()
                .map(|group| {
                    let names = group.connections.into_iter().map(|config| config.name).collect();
                    (group.label, names)
                })
                .collect()
        })
    }

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[gpui_kit::test]
    fn groups_connections_by_type_and_by_category(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let app = open_app(&dir, cx);
        add(&app, "orders", "Staging", "mongodb://stg.example.com/orders", cx);
        add(&app, "Billing", "Local", "postgres://app@localhost/billing", cx);
        add(&app, "analytics", "", "mongodb://localhost/analytics", cx);

        assert_eq!(
            group_names(&app, cx),
            [
                ("MongoDB".to_string(), names(&["analytics", "orders"])),
                ("PostgreSQL".to_string(), names(&["Billing"])),
            ]
        );

        app.update(cx, |app, cx| app.set_group_by(GroupBy::Category, cx));
        assert_eq!(
            group_names(&app, cx),
            [
                ("Local".to_string(), names(&["Billing"])),
                ("Staging".to_string(), names(&["orders"])),
                (UNCATEGORIZED.to_string(), names(&["analytics"])),
            ]
        );

        let reopened = open_app(&dir, cx);
        assert_eq!(reopened.read_with(cx, |app, _| app.group_by()), GroupBy::Category);
        assert_eq!(reopened.read_with(cx, |app, _| app.connections().len()), 3);
    }

    #[gpui_kit::test]
    fn keeps_the_password_out_of_the_connection_file(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let app = open_app(&dir, cx);
        let id = add(&app, "Shop", "Local", "mongodb://app:s3cret@localhost:27017/shop", cx);

        let file = std::fs::read_to_string(dir.path().join("connections.json")).unwrap();
        assert!(!file.contains("s3cret"), "{file}");
        assert!(file.contains("mongodb://app@localhost:27017/shop"), "{file}");
        assert_eq!(
            app.read_with(cx, |app, _| app.password(&id)).unwrap().as_deref(),
            Some("s3cret")
        );

        let renamed = ConnectionDraft::parse("Shop 2", Some("Local"), "mongodb://app@localhost:27017/shop").unwrap();
        app.update(cx, |app, cx| {
            app.save_connection(Some(&id), renamed.clone(), PasswordChange::Keep, cx)
        })
        .unwrap();
        assert_eq!(
            app.read_with(cx, |app, _| app.password(&id)).unwrap().as_deref(),
            Some("s3cret")
        );
        assert_eq!(app.read_with(cx, |app, _| app.connections().len()), 1);
        assert_eq!(
            app.read_with(cx, |app, _| app.connection(&id).unwrap().name.clone()),
            "Shop 2"
        );

        app.update(cx, |app, cx| {
            app.save_connection(Some(&id), renamed, PasswordChange::Set(None), cx)
        })
        .unwrap();
        assert_eq!(app.read_with(cx, |app, _| app.password(&id)).unwrap(), None);
    }

    #[gpui_kit::test]
    fn exports_and_imports_connections(cx: &mut TestAppContext) {
        let source_dir = TempDir::new().unwrap();
        let source = open_app(&source_dir, cx);
        add(&source, "Shop", "Local", "mongodb://app:s3cret@localhost:27017/shop", cx);
        add(&source, "Billing", "Staging", "postgres://app@db.example.com/billing?sslmode=require", cx);

        let plain = source.read_with(cx, |app, _| app.export(false)).unwrap();
        assert!(!plain.contains("s3cret"), "{plain}");
        let with_passwords = source.read_with(cx, |app, _| app.export(true)).unwrap();
        assert!(with_passwords.contains("s3cret"), "{with_passwords}");

        let target_dir = TempDir::new().unwrap();
        let target = open_app(&target_dir, cx);
        let summary = target
            .update(cx, |app, cx| app.import(&with_passwords, cx))
            .unwrap();
        assert_eq!((summary.imported, summary.skipped), (2, 0));
        let summary = target.update(cx, |app, cx| app.import(&plain, cx)).unwrap();
        assert_eq!((summary.imported, summary.skipped), (0, 2));

        let shop = target.read_with(cx, |app, _| {
            app.connections()
                .iter()
                .find(|config| config.name == "Shop")
                .cloned()
                .unwrap()
        });
        assert_eq!(shop.kind, DbKind::Mongodb);
        assert_eq!(shop.category.as_deref(), Some("Local"));
        assert_eq!(shop.uri, "mongodb://app@localhost:27017/shop");
        assert_eq!(
            target.read_with(cx, |app, _| app.password(&shop.id)).unwrap().as_deref(),
            Some("s3cret")
        );
        assert!(target.update(cx, |app, cx| app.import("not json", cx)).is_err());
    }

    #[gpui_kit::test]
    fn duplicates_and_deletes_connections(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let app = open_app(&dir, cx);
        let id = add(&app, "Shop", "Local", "mongodb://app:s3cret@localhost:27017/shop", cx);

        let copy = app
            .update(cx, |app, cx| app.duplicate_connection(&id, cx))
            .unwrap();
        assert_ne!(copy, id);
        assert_eq!(
            app.read_with(cx, |app, _| app.connection(&copy).unwrap().name.clone()),
            "Shop copy"
        );
        assert_eq!(
            app.read_with(cx, |app, _| app.password(&copy)).unwrap().as_deref(),
            Some("s3cret")
        );

        app.update(cx, |app, cx| app.delete_connection(&id, cx));
        assert!(app.read_with(cx, |app, _| app.connection(&id).is_none()));
        assert_eq!(app.read_with(cx, |app, _| app.password(&id)).unwrap(), None);
        assert_eq!(
            app.read_with(cx, |app, _| app.password(&copy)).unwrap().as_deref(),
            Some("s3cret")
        );
        assert_eq!(app.read_with(cx, |app, _| app.status(&id)), Status::Disconnected);
    }
}
