pub mod edit;
pub mod json_text;
pub mod mongo;
pub mod mongo_shell;
pub mod postgres;
pub mod shell_json;
pub mod sql_scan;

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use tokio::runtime::Runtime;

use crate::model::DbKind;

pub use mongo::FindRequest;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
pub const PING_TIMEOUT: Duration = Duration::from_secs(4);
pub const METADATA_TIMEOUT: Duration = Duration::from_secs(20);
pub const MAX_SQL_ROWS: usize = 5_000;

pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("heimlich-db")
            .enable_all()
            .build()
            .expect("the database runtime must start")
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbError {
    pub message: String,
    pub connection_lost: bool,
}

impl DbError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            connection_lost: false,
        }
    }

    pub fn lost(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            connection_lost: true,
        }
    }
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DbError {}

pub async fn with_timeout<T>(
    limit: Duration,
    what: &str,
    work: impl Future<Output = Result<T, DbError>>,
) -> Result<T, DbError> {
    match tokio::time::timeout(limit, work).await {
        Ok(result) => result,
        Err(_) => Err(DbError::lost(format!(
            "{what} did not complete in {} seconds.",
            limit.as_secs()
        ))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Collection,
    Table,
    View,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbObject {
    pub name: String,
    pub kind: ObjectKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Namespace {
    pub name: String,
    pub objects: Option<Vec<DbObject>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueryOutput {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub documents: Vec<String>,
    pub json_columns: Vec<bool>,
    pub bson: Vec<mongodb::bson::Document>,
    pub offset: u64,
    pub summary: String,
}

pub enum Session {
    Mongo(mongo::MongoSession),
    Postgres(postgres::PgSession),
}

impl Session {
    pub async fn connect(kind: DbKind, uri: &str) -> Result<Session, DbError> {
        with_timeout(CONNECT_TIMEOUT, "The connection", async {
            match kind {
                DbKind::Mongodb => mongo::MongoSession::connect(uri).await.map(Session::Mongo),
                DbKind::Postgres => postgres::PgSession::connect(uri).await.map(Session::Postgres),
            }
        })
        .await
    }

    pub fn kind(&self) -> DbKind {
        match self {
            Session::Mongo(_) => DbKind::Mongodb,
            Session::Postgres(_) => DbKind::Postgres,
        }
    }

    pub async fn ping(&self) -> Result<(), DbError> {
        with_timeout(PING_TIMEOUT, "The connection check", async {
            match self {
                Session::Mongo(session) => session.ping().await,
                Session::Postgres(session) => session.ping().await,
            }
        })
        .await
    }

    pub async fn namespaces(&self) -> Result<Vec<Namespace>, DbError> {
        with_timeout(METADATA_TIMEOUT, "The schema load", async {
            match self {
                Session::Mongo(session) => session.namespaces().await,
                Session::Postgres(session) => session.namespaces().await,
            }
        })
        .await
    }

    pub async fn objects(&self, namespace: &str) -> Result<Vec<DbObject>, DbError> {
        with_timeout(METADATA_TIMEOUT, "The schema load", async {
            match self {
                Session::Mongo(session) => session.collections(namespace).await,
                Session::Postgres(session) => session.objects(namespace).await,
            }
        })
        .await
    }

    pub async fn run_sql(&self, sql: &str) -> Result<QueryOutput, DbError> {
        match self {
            Session::Postgres(session) => session.run_sql(sql, MAX_SQL_ROWS).await,
            Session::Mongo(_) => Err(DbError::new("This connection does not accept SQL.")),
        }
    }

    pub async fn find(&self, request: FindRequest) -> Result<QueryOutput, DbError> {
        match self {
            Session::Mongo(session) => session.find(request).await,
            Session::Postgres(_) => Err(DbError::new("This connection does not accept a document query.")),
        }
    }

    pub async fn update_document(
        &self,
        database: &str,
        collection: &str,
        filter: mongodb::bson::Document,
        update: mongodb::bson::Document,
    ) -> Result<Option<mongodb::bson::Document>, DbError> {
        self.as_mongo()?
            .update_document(database, collection, filter, update)
            .await
    }

    pub async fn primary_key(&self, table: &str) -> Result<Vec<String>, DbError> {
        self.as_postgres()?.primary_key(table).await
    }

    pub async fn update_row(&self, sql: &str) -> Result<Option<Vec<Option<String>>>, DbError> {
        self.as_postgres()?.update_row(sql).await
    }

    pub async fn table_details(
        &self,
        schema: Option<&str>,
        name: &str,
    ) -> Result<postgres::TableDetails, DbError> {
        let session = self.as_postgres()?;
        with_timeout(
            METADATA_TIMEOUT,
            "The table information load",
            session.table_details(schema, name),
        )
        .await
    }

    pub fn as_postgres(&self) -> Result<&postgres::PgSession, DbError> {
        match self {
            Session::Postgres(session) => Ok(session),
            Session::Mongo(_) => Err(DbError::new("This connection is not a PostgreSQL connection.")),
        }
    }

    pub fn as_mongo(&self) -> Result<&mongo::MongoSession, DbError> {
        match self {
            Session::Mongo(session) => Ok(session),
            Session::Postgres(_) => Err(DbError::new("This connection is not a MongoDB connection.")),
        }
    }

    pub async fn cancel(&self) {
        if let Session::Postgres(session) = self {
            session.cancel().await;
        }
    }
}
