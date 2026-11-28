use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::model::{ConnectionConfig, ConnectionDraft, DbKind, GroupBy, with_password};
use crate::prefs::Preferences;

const STORE_FILE: &str = "connections.json";
const SECRETS_FILE: &str = "secrets.json";
const PREFERENCES_FILE: &str = "settings.json";
const KEYCHAIN_SERVICE: &str = "Heimlich";
const EXPORT_FORMAT: &str = "heimlich.connections";
const ITEM_NOT_FOUND: i32 = -25300;

pub trait SecretStore: Send + Sync {
    fn get(&self, id: &str) -> Result<Option<String>>;
    fn set(&self, id: &str, secret: &str) -> Result<()>;
    fn delete(&self, id: &str) -> Result<()>;
}

pub struct KeychainSecrets;

impl SecretStore for KeychainSecrets {
    fn get(&self, id: &str) -> Result<Option<String>> {
        match security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, id) {
            Ok(bytes) => Ok(Some(String::from_utf8(bytes)?)),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
            Err(error) => Err(anyhow!("Keychain read failed: {error}")),
        }
    }

    fn set(&self, id: &str, secret: &str) -> Result<()> {
        security_framework::passwords::set_generic_password(KEYCHAIN_SERVICE, id, secret.as_bytes())
            .map_err(|error| anyhow!("Keychain write failed: {error}"))
    }

    fn delete(&self, id: &str) -> Result<()> {
        match security_framework::passwords::delete_generic_password(KEYCHAIN_SERVICE, id) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
            Err(error) => Err(anyhow!("Keychain delete failed: {error}")),
        }
    }
}

pub struct FileSecrets {
    path: PathBuf,
}

impl FileSecrets {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn read(&self) -> Result<BTreeMap<String, String>> {
        match fs::read_to_string(&self.path) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error.into()),
        }
    }

    fn write(&self, secrets: &BTreeMap<String, String>) -> Result<()> {
        write_private(&self.path, &serde_json::to_string_pretty(secrets)?)
    }
}

impl SecretStore for FileSecrets {
    fn get(&self, id: &str) -> Result<Option<String>> {
        Ok(self.read()?.get(id).cloned())
    }

    fn set(&self, id: &str, secret: &str) -> Result<()> {
        let mut secrets = self.read()?;
        secrets.insert(id.to_string(), secret.to_string());
        self.write(&secrets)
    }

    fn delete(&self, id: &str) -> Result<()> {
        let mut secrets = self.read()?;
        if secrets.remove(id).is_some() {
            self.write(&secrets)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreData {
    #[serde(default)]
    pub group_by: GroupBy,
    #[serde(default)]
    pub connections: Vec<ConnectionConfig>,
}

#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    secrets: Arc<dyn SecretStore>,
}

impl Store {
    pub fn open_default() -> Result<Self> {
        let dir = match std::env::var_os("HEIMLICH_DATA_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => {
                let base = dirs::data_dir().context("The user data directory is not available.")?;
                base.join(if cfg!(debug_assertions) {
                    "Heimlich-Dev"
                } else {
                    "Heimlich"
                })
            }
        };
        let secrets: Arc<dyn SecretStore> = if cfg!(debug_assertions) {
            Arc::new(FileSecrets::new(dir.join(SECRETS_FILE)))
        } else {
            Arc::new(KeychainSecrets)
        };
        Ok(Self::open(dir, secrets))
    }

    pub fn open(dir: PathBuf, secrets: Arc<dyn SecretStore>) -> Self {
        Self { dir, secrets }
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        let secrets = Arc::new(FileSecrets::new(dir.join(SECRETS_FILE)));
        Self::open(dir, secrets)
    }

    pub fn load(&self) -> Result<StoreData> {
        let path = self.dir.join(STORE_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("{} is not a valid connection file.", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(StoreData::default()),
            Err(error) => Err(error).with_context(|| format!("Cannot read {}.", path.display())),
        }
    }

    pub fn save(&self, data: &StoreData) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_private(&self.dir.join(STORE_FILE), &serde_json::to_string_pretty(data)?)
    }

    pub fn load_preferences(&self) -> Result<Preferences> {
        let path = self.dir.join(PREFERENCES_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<Preferences>(&text)
                .map(Preferences::normalized)
                .with_context(|| format!("{} is not a valid settings file.", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Preferences::default()),
            Err(error) => Err(error).with_context(|| format!("Cannot read {}.", path.display())),
        }
    }

    pub fn save_preferences(&self, preferences: &Preferences) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_private(
            &self.dir.join(PREFERENCES_FILE),
            &serde_json::to_string_pretty(preferences)?,
        )
    }

    pub fn password(&self, id: &str) -> Result<Option<String>> {
        self.secrets.get(id)
    }

    pub fn set_password(&self, id: &str, password: Option<&str>) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        match password.filter(|password| !password.is_empty()) {
            Some(password) => self.secrets.set(id, password),
            None => self.secrets.delete(id),
        }
    }

    pub fn full_uri(&self, config: &ConnectionConfig) -> Result<String> {
        let password = self.password(&config.id)?;
        Ok(with_password(&config.uri, password.as_deref()))
    }
}

fn write_private(path: &Path, text: &str) -> Result<()> {
    let temporary = path.with_extension("tmp");
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&temporary, path)?;
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
struct ExportFile {
    format: String,
    version: u32,
    connections: Vec<ExportedConnection>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ExportedConnection {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<DbKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    uri: String,
}

pub fn export_connections(
    connections: &[ConnectionConfig],
    passwords: Option<&dyn Fn(&ConnectionConfig) -> Result<Option<String>>>,
) -> Result<String> {
    let mut exported = Vec::with_capacity(connections.len());
    for config in connections {
        let uri = match passwords {
            Some(password) => with_password(&config.uri, password(config)?.as_deref()),
            None => config.uri.clone(),
        };
        exported.push(ExportedConnection {
            name: config.name.clone(),
            kind: Some(config.kind),
            category: config.category.clone(),
            uri,
        });
    }
    Ok(serde_json::to_string_pretty(&ExportFile {
        format: EXPORT_FORMAT.to_string(),
        version: 1,
        connections: exported,
    })?)
}

pub fn parse_import(text: &str) -> Result<Vec<ConnectionDraft>> {
    let file: ExportFile =
        serde_json::from_str(text).context("The file is not a Heimlich connection export.")?;
    if file.format != EXPORT_FORMAT {
        bail!("The file is not a Heimlich connection export.");
    }
    if file.version != 1 {
        bail!("Export version {} is not supported.", file.version);
    }
    file.connections
        .iter()
        .map(|entry| {
            ConnectionDraft::parse(&entry.name, entry.category.as_deref(), &entry.uri)
                .map_err(|error| anyhow!("Connection \"{}\": {error}", entry.name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str, uri: &str, category: Option<&str>) -> (ConnectionConfig, Option<String>) {
        ConnectionConfig::new(name, category, uri).unwrap()
    }

    #[test]
    fn saves_and_loads_connections_without_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::in_dir(dir.path().to_path_buf());
        assert_eq!(store.load().unwrap(), StoreData::default());

        let (config, password) = sample("Orders", "mongodb://app:s3cret@localhost:27017/orders", Some("Dev"));
        store.set_password(&config.id, password.as_deref()).unwrap();
        let data = StoreData {
            group_by: GroupBy::Category,
            connections: vec![config.clone()],
        };
        store.save(&data).unwrap();

        let text = fs::read_to_string(dir.path().join(STORE_FILE)).unwrap();
        assert!(!text.contains("s3cret"));
        assert_eq!(store.load().unwrap(), data);
        assert_eq!(
            store.full_uri(&config).unwrap(),
            "mongodb://app:s3cret@localhost:27017/orders"
        );

        let mode = fs::metadata(dir.path().join(STORE_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let mode = fs::metadata(dir.path().join(SECRETS_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn deletes_a_password() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::in_dir(dir.path().to_path_buf());
        store.set_password("a", Some("one")).unwrap();
        store.set_password("b", Some("two")).unwrap();
        store.set_password("a", None).unwrap();
        assert_eq!(store.password("a").unwrap(), None);
        assert_eq!(store.password("b").unwrap().as_deref(), Some("two"));
    }

    #[test]
    fn exports_without_passwords_by_default() {
        let (config, _) = sample("Orders", "postgres://app:s3cret@db.internal/orders", None);
        let text = export_connections(&[config], None).unwrap();
        assert!(!text.contains("s3cret"));
        let drafts = parse_import(&text).unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].name, "Orders");
        assert_eq!(drafts[0].kind, DbKind::Postgres);
        assert_eq!(drafts[0].uri, "postgres://app@db.internal/orders");
        assert_eq!(drafts[0].password, None);
    }

    #[test]
    fn exports_and_imports_passwords_on_request() {
        let (config, password) = sample("Shop", "mongodb+srv://app:p%40ss@cluster0.example.net/shop", Some("Prod"));
        let lookup = move |_: &ConnectionConfig| Ok(password.clone());
        let text = export_connections(&[config], Some(&lookup)).unwrap();
        let drafts = parse_import(&text).unwrap();
        assert_eq!(drafts[0].password.as_deref(), Some("p@ss"));
        assert_eq!(drafts[0].category.as_deref(), Some("Prod"));
        assert_eq!(drafts[0].uri, "mongodb+srv://app@cluster0.example.net/shop");
    }

    #[test]
    fn rejects_a_file_that_is_not_an_export() {
        assert!(parse_import("{}").is_err());
        assert!(parse_import("not json").is_err());
        assert!(parse_import(r#"{"format":"other","version":1,"connections":[]}"#).is_err());
        assert!(parse_import(r#"{"format":"heimlich.connections","version":2,"connections":[]}"#).is_err());
        let bad_uri = r#"{"format":"heimlich.connections","version":1,"connections":[{"name":"x","uri":"redis://h"}]}"#;
        assert!(parse_import(bad_uri).is_err());
    }
}
