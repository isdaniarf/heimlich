use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};

const USERINFO: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbKind {
    Mongodb,
    Postgres,
}

impl DbKind {
    pub const ALL: [DbKind; 2] = [DbKind::Mongodb, DbKind::Postgres];

    pub fn label(self) -> &'static str {
        match self {
            DbKind::Mongodb => "MongoDB",
            DbKind::Postgres => "PostgreSQL",
        }
    }

    pub fn from_uri(uri: &str) -> Option<DbKind> {
        let (scheme, _) = uri.trim().split_once("://")?;
        match scheme.to_ascii_lowercase().as_str() {
            "mongodb" | "mongodb+srv" => Some(DbKind::Mongodb),
            "postgres" | "postgresql" => Some(DbKind::Postgres),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupBy {
    #[default]
    Kind,
    Category,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub kind: DbKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub uri: String,
}

impl ConnectionConfig {
    pub fn new(name: &str, category: Option<&str>, uri: &str) -> Result<(Self, Option<String>), String> {
        let draft = ConnectionDraft::parse(name, category, uri)?;
        let config = ConnectionConfig {
            id: uuid::Uuid::new_v4().to_string(),
            name: draft.name,
            kind: draft.kind,
            category: draft.category,
            uri: draft.uri,
        };
        Ok((config, draft.password))
    }

    pub fn folder_path(&self) -> Vec<String> {
        self.category.as_deref().map(folder_path).unwrap_or_default()
    }

    pub fn host(&self) -> String {
        first_host(&self.uri)
    }
}

pub const FOLDER_SEPARATOR: char = '/';

pub fn folder_path(category: &str) -> Vec<String> {
    category
        .split(FOLDER_SEPARATOR)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn category_of(path: &[String]) -> Option<String> {
    (!path.is_empty()).then(|| path.join(&FOLDER_SEPARATOR.to_string()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionDraft {
    pub name: String,
    pub kind: DbKind,
    pub category: Option<String>,
    pub uri: String,
    pub password: Option<String>,
}

impl ConnectionDraft {
    pub fn parse(name: &str, category: Option<&str>, uri: &str) -> Result<Self, String> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("Enter a connection URI.".into());
        }
        let kind = DbKind::from_uri(uri).ok_or_else(|| {
            "The URI must start with mongodb://, mongodb+srv://, postgres://, or postgresql://."
                .to_string()
        })?;
        let (uri, password) = strip_password(uri);
        if first_host(&uri).is_empty() {
            return Err("The URI has no host.".into());
        }
        let name = match name.trim() {
            "" => default_name(&uri),
            name => name.to_string(),
        };
        let category = category.and_then(|category| category_of(&folder_path(category)));
        Ok(ConnectionDraft {
            name,
            kind,
            category,
            uri,
            password,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UriParts {
    pub scheme: String,
    pub user: Option<String>,
    pub password: Option<String>,
    pub tail: String,
}

pub fn split_uri(uri: &str) -> Option<UriParts> {
    let (scheme, rest) = uri.trim().split_once("://")?;
    let query_start = rest.find('?').unwrap_or(rest.len());
    let (userinfo, tail) = match rest[..query_start].rfind('@') {
        Some(at) => (Some(&rest[..at]), &rest[at + 1..]),
        None => (None, rest),
    };
    let (user, password) = match userinfo {
        Some(userinfo) => match userinfo.split_once(':') {
            Some((user, password)) => (
                Some(user.to_string()),
                Some(percent_decode_str(password).decode_utf8_lossy().into_owned()),
            ),
            None => (Some(userinfo.to_string()), None),
        },
        None => (None, None),
    };
    Some(UriParts {
        scheme: scheme.to_string(),
        user: user.filter(|user| !user.is_empty()),
        password: password.filter(|password| !password.is_empty()),
        tail: tail.to_string(),
    })
}

pub fn strip_password(uri: &str) -> (String, Option<String>) {
    match split_uri(uri) {
        Some(parts) => {
            let stripped = match &parts.user {
                Some(user) => format!("{}://{}@{}", parts.scheme, user, parts.tail),
                None => format!("{}://{}", parts.scheme, parts.tail),
            };
            (stripped, parts.password)
        }
        None => (uri.trim().to_string(), None),
    }
}

pub fn with_password(uri: &str, password: Option<&str>) -> String {
    let Some(parts) = split_uri(uri) else {
        return uri.trim().to_string();
    };
    let password = password.filter(|password| !password.is_empty());
    let user = parts.user.as_deref().unwrap_or("");
    match password {
        Some(password) => format!(
            "{}://{}:{}@{}",
            parts.scheme,
            user,
            utf8_percent_encode(password, USERINFO),
            parts.tail
        ),
        None if user.is_empty() => format!("{}://{}", parts.scheme, parts.tail),
        None => format!("{}://{}@{}", parts.scheme, user, parts.tail),
    }
}

fn hosts(uri: &str) -> String {
    let Some(parts) = split_uri(uri) else {
        return String::new();
    };
    let end = parts.tail.find(['/', '?', '#']).unwrap_or(parts.tail.len());
    parts.tail[..end].to_string()
}

pub fn first_host(uri: &str) -> String {
    hosts(uri).split(',').next().unwrap_or("").to_string()
}

pub fn database_in_uri(uri: &str) -> Option<String> {
    let parts = split_uri(uri)?;
    let start = parts.tail.find('/')? + 1;
    let path = &parts.tail[start..];
    let end = path.find(['?', '#']).unwrap_or(path.len());
    let database = percent_decode_str(&path[..end]).decode_utf8_lossy().into_owned();
    (!database.is_empty()).then_some(database)
}

pub fn default_name(uri: &str) -> String {
    let host = first_host(uri);
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name.to_string(),
        _ => host,
    };
    match database_in_uri(uri) {
        Some(database) => format!("{host}/{database}"),
        None => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_database_kind_from_the_scheme() {
        assert_eq!(DbKind::from_uri("mongodb://localhost"), Some(DbKind::Mongodb));
        assert_eq!(
            DbKind::from_uri("  mongodb+srv://cluster0.example.net/app"),
            Some(DbKind::Mongodb)
        );
        assert_eq!(DbKind::from_uri("postgres://localhost/db"), Some(DbKind::Postgres));
        assert_eq!(DbKind::from_uri("PostgreSQL://localhost/db"), Some(DbKind::Postgres));
        assert_eq!(DbKind::from_uri("mysql://localhost"), None);
        assert_eq!(DbKind::from_uri("localhost:27017"), None);
    }

    #[test]
    fn strips_and_decodes_the_password() {
        let (uri, password) = strip_password("mongodb://app:p%40ss%2Fword@h1:27017,h2:27017/db?replicaSet=rs0");
        assert_eq!(uri, "mongodb://app@h1:27017,h2:27017/db?replicaSet=rs0");
        assert_eq!(password.as_deref(), Some("p@ss/word"));
    }

    #[test]
    fn keeps_a_uri_without_credentials() {
        let (uri, password) = strip_password("postgres://localhost:5432/app?sslmode=disable");
        assert_eq!(uri, "postgres://localhost:5432/app?sslmode=disable");
        assert_eq!(password, None);
    }

    #[test]
    fn accepts_a_password_that_is_not_encoded() {
        let (uri, password) = strip_password("postgres://app:p@ss/w:rd@db.internal:5432/app");
        assert_eq!(uri, "postgres://app@db.internal:5432/app");
        assert_eq!(password.as_deref(), Some("p@ss/w:rd"));
    }

    #[test]
    fn ignores_an_at_sign_in_the_query() {
        let (uri, password) = strip_password("mongodb://localhost/db?appName=me@work");
        assert_eq!(uri, "mongodb://localhost/db?appName=me@work");
        assert_eq!(password, None);
    }

    #[test]
    fn puts_an_encoded_password_back() {
        let uri = with_password("mongodb+srv://app@cluster0.example.net/db", Some("p@ss/w:rd#1"));
        assert_eq!(uri, "mongodb+srv://app:p%40ss%2Fw%3Ard%231@cluster0.example.net/db");
        let (stripped, password) = strip_password(&uri);
        assert_eq!(stripped, "mongodb+srv://app@cluster0.example.net/db");
        assert_eq!(password.as_deref(), Some("p@ss/w:rd#1"));
    }

    #[test]
    fn leaves_the_uri_alone_without_a_password() {
        assert_eq!(
            with_password("postgres://app@localhost/db", None),
            "postgres://app@localhost/db"
        );
        assert_eq!(with_password("postgres://localhost/db", Some("")), "postgres://localhost/db");
    }

    #[test]
    fn derives_a_name_from_the_host_and_database() {
        assert_eq!(default_name("mongodb://app@h1:27017,h2:27017/orders?x=1"), "h1/orders");
        assert_eq!(default_name("postgres://db.internal:5432"), "db.internal");
        assert_eq!(default_name("mongodb+srv://cluster0.example.net/"), "cluster0.example.net");
    }

    #[test]
    fn builds_a_draft_from_a_pasted_uri() {
        let draft = ConnectionDraft::parse("", Some("  Staging "), "mongodb://app:secret@localhost:27017/shop").unwrap();
        assert_eq!(draft.name, "localhost/shop");
        assert_eq!(draft.kind, DbKind::Mongodb);
        assert_eq!(draft.category.as_deref(), Some("Staging"));
        assert_eq!(draft.uri, "mongodb://app@localhost:27017/shop");
        assert_eq!(draft.password.as_deref(), Some("secret"));
    }

    #[test]
    fn reads_a_category_as_a_folder_path() {
        let parts = |values: &[&str]| values.iter().map(|value| value.to_string()).collect::<Vec<_>>();
        assert_eq!(folder_path("dev"), parts(&["dev"]));
        assert_eq!(folder_path(" dev / enterprise /"), parts(&["dev", "enterprise"]));
        assert_eq!(folder_path("dev//core"), parts(&["dev", "core"]));
        assert_eq!(folder_path(" / "), Vec::<String>::new());
        assert_eq!(category_of(&parts(&["dev", "enterprise"])).as_deref(), Some("dev/enterprise"));
        assert_eq!(category_of(&[]), None);

        let uri = "postgres://app@localhost/shop";
        let draft = ConnectionDraft::parse("shop", Some(" dev / enterprise "), uri).unwrap();
        assert_eq!(draft.category.as_deref(), Some("dev/enterprise"));
        let draft = ConnectionDraft::parse("shop", Some(" / "), uri).unwrap();
        assert_eq!(draft.category, None);
    }

    #[test]
    fn rejects_an_unknown_scheme_and_an_empty_host() {
        assert!(ConnectionDraft::parse("x", None, "redis://localhost").is_err());
        assert!(ConnectionDraft::parse("x", None, "postgres:///db").is_err());
        assert!(ConnectionDraft::parse("x", None, "   ").is_err());
    }
}
