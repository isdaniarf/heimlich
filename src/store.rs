use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::model::{ConnectionConfig, ConnectionDraft, DbKind, GroupBy, with_password};
use crate::prefs::Preferences;

const STORE_FILE: &str = "connections.json";
const SECRETS_FILE: &str = "secrets.json";
const PREFERENCES_FILE: &str = "settings.json";
const SIDEBAR_FILE: &str = "sidebar.json";
const KEYCHAIN_SERVICE: &str = "Heimlich";
const VAULT_ACCOUNT: &str = "passwords";
const MOVED_MARK: &str = "Heimlich moved this password to the account \"passwords\".";
const EXPORT_FORMAT: &str = "heimlich.connections";
const ITEM_NOT_FOUND: i32 = -25300;
const INVALID_OWNER_EDIT: i32 = -25244;

pub trait SecretStore: Send + Sync {
    fn get(&self, id: &str) -> Result<Option<String>>;
    fn set(&self, id: &str, secret: &str) -> Result<()>;
    fn delete(&self, id: &str) -> Result<()>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Removal {
    Done,
    Refused,
}

pub trait Keychain: Send + Sync {
    fn read(&self, account: &str) -> Result<Option<String>>;
    fn write(&self, account: &str, secret: &str) -> Result<()>;
    fn remove(&self, account: &str) -> Result<Removal>;
}

pub struct MacKeychain {
    service: &'static str,
}

impl MacKeychain {
    pub fn new(service: &'static str) -> Self {
        Self { service }
    }
}

impl Keychain for MacKeychain {
    fn read(&self, account: &str) -> Result<Option<String>> {
        match security_framework::passwords::get_generic_password(self.service, account) {
            Ok(bytes) => Ok(Some(String::from_utf8(bytes)?)),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
            Err(error) => Err(anyhow!("Keychain read failed: {error}")),
        }
    }

    fn write(&self, account: &str, secret: &str) -> Result<()> {
        security_framework::passwords::set_generic_password(self.service, account, secret.as_bytes())
            .map_err(|error| anyhow!("Keychain write failed: {error}"))
    }

    fn remove(&self, account: &str) -> Result<Removal> {
        match security_framework::passwords::delete_generic_password(self.service, account) {
            Ok(()) => Ok(Removal::Done),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(Removal::Done),
            Err(error) if error.code() == INVALID_OWNER_EDIT => Ok(Removal::Refused),
            Err(error) => Err(anyhow!("Keychain delete failed: {error}")),
        }
    }
}

type Vault = BTreeMap<String, String>;

pub struct KeychainSecrets<K = MacKeychain> {
    keychain: K,
    vault: Mutex<Option<Vault>>,
}

impl<K: Keychain> KeychainSecrets<K> {
    pub fn new(keychain: K) -> Self {
        Self {
            keychain,
            vault: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Vault>> {
        self.vault.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn loaded<'a>(&self, cached: &'a mut Option<Vault>) -> Result<&'a mut Vault> {
        match cached {
            Some(vault) => Ok(vault),
            None => Ok(cached.insert(self.load()?)),
        }
    }

    fn load(&self) -> Result<Vault> {
        match self.keychain.read(VAULT_ACCOUNT)? {
            Some(text) => {
                serde_json::from_str(&text).context("The password item in the Keychain is not valid.")
            }
            None => Ok(Vault::new()),
        }
    }

    fn save(&self, vault: &Vault) -> Result<()> {
        self.keychain.write(VAULT_ACCOUNT, &serde_json::to_string(vault)?)?;
        if vault.is_empty() {
            let _ = self.keychain.remove(VAULT_ACCOUNT);
        }
        Ok(())
    }

    fn discard_old_item(&self, id: &str) -> Result<Removal> {
        let removal = self.keychain.remove(id)?;
        if removal == Removal::Refused {
            self.keychain.write(id, MOVED_MARK)?;
        }
        Ok(removal)
    }
}

impl<K: Keychain> SecretStore for KeychainSecrets<K> {
    fn get(&self, id: &str) -> Result<Option<String>> {
        let mut cached = self.lock();
        let vault = self.loaded(&mut cached)?;
        if let Some(secret) = vault.get(id) {
            return Ok(Some(secret.clone()).filter(|secret| !secret.is_empty()));
        }
        let Some(old_secret) = self.keychain.read(id)? else {
            return Ok(None);
        };
        let secret = if old_secret == MOVED_MARK { String::new() } else { old_secret };
        let mut moved = vault.clone();
        moved.insert(id.to_string(), secret.clone());
        if self.save(&moved).is_ok() {
            *vault = moved;
            let _ = self.discard_old_item(id);
        }
        Ok(Some(secret).filter(|secret| !secret.is_empty()))
    }

    fn set(&self, id: &str, secret: &str) -> Result<()> {
        let mut cached = self.lock();
        let vault = self.loaded(&mut cached)?;
        let mut changed = vault.clone();
        changed.insert(id.to_string(), secret.to_string());
        self.save(&changed)?;
        *vault = changed;
        let _ = self.discard_old_item(id);
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<()> {
        let mut cached = self.lock();
        let vault = self.loaded(&mut cached)?;
        let mut changed = vault.clone();
        match self.discard_old_item(id)? {
            Removal::Done => changed.remove(id),
            Removal::Refused => changed.insert(id.to_string(), String::new()),
        };
        if changed != *vault {
            self.save(&changed)?;
            *vault = changed;
        }
        Ok(())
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarState {
    pub closed: BTreeSet<String>,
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
            Arc::new(KeychainSecrets::new(MacKeychain::new(KEYCHAIN_SERVICE)))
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

    pub fn load_sidebar(&self) -> Result<SidebarState> {
        let path = self.dir.join(SIDEBAR_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("{} is not a valid sidebar file.", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(SidebarState::default()),
            Err(error) => Err(error).with_context(|| format!("Cannot read {}.", path.display())),
        }
    }

    pub fn save_sidebar(&self, sidebar: &SidebarState) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_private(&self.dir.join(SIDEBAR_FILE), &serde_json::to_string_pretty(sidebar)?)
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
    use std::sync::atomic::{AtomicBool, Ordering};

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

    #[derive(Default)]
    struct FakeKeychain {
        items: Mutex<BTreeMap<String, String>>,
        reads: Mutex<Vec<String>>,
        fixed: Mutex<Vec<String>>,
        denied: AtomicBool,
    }

    impl FakeKeychain {
        fn with_old_items(items: &[(&str, &str)]) -> Self {
            let keychain = Self::default();
            for (account, secret) in items {
                keychain.write(account, secret).unwrap();
            }
            keychain
        }

        fn reads_of(&self, account: &str) -> usize {
            let reads = self.reads.lock().unwrap();
            reads.iter().filter(|read| *read == account).count()
        }
    }

    impl Keychain for FakeKeychain {
        fn read(&self, account: &str) -> Result<Option<String>> {
            if self.denied.load(Ordering::SeqCst) {
                bail!("The user denied the access.");
            }
            self.reads.lock().unwrap().push(account.to_string());
            Ok(self.items.lock().unwrap().get(account).cloned())
        }

        fn write(&self, account: &str, secret: &str) -> Result<()> {
            self.items.lock().unwrap().insert(account.to_string(), secret.to_string());
            Ok(())
        }

        fn remove(&self, account: &str) -> Result<Removal> {
            if self.fixed.lock().unwrap().iter().any(|fixed| fixed == account) {
                return Ok(Removal::Refused);
            }
            self.items.lock().unwrap().remove(account);
            Ok(Removal::Done)
        }
    }

    fn items(secrets: &KeychainSecrets<FakeKeychain>) -> Vec<(String, String)> {
        secrets.keychain.items.lock().unwrap().clone().into_iter().collect()
    }

    fn item(account: &str, secret: &str) -> (String, String) {
        (account.to_string(), secret.to_string())
    }

    fn restarted(secrets: KeychainSecrets<FakeKeychain>) -> KeychainSecrets<FakeKeychain> {
        secrets.keychain.reads.lock().unwrap().clear();
        KeychainSecrets::new(secrets.keychain)
    }

    #[test]
    fn keeps_all_passwords_in_one_keychain_item() {
        let secrets = KeychainSecrets::new(FakeKeychain::default());
        secrets.set("a", "one").unwrap();
        secrets.set("b", "two").unwrap();
        assert_eq!(items(&secrets), [item(VAULT_ACCOUNT, r#"{"a":"one","b":"two"}"#)]);

        let secrets = restarted(secrets);
        assert_eq!(secrets.get("a").unwrap().as_deref(), Some("one"));
        assert_eq!(secrets.get("b").unwrap().as_deref(), Some("two"));
        assert_eq!(secrets.get("c").unwrap(), None);
        assert_eq!(secrets.keychain.reads_of(VAULT_ACCOUNT), 1);

        secrets.delete("a").unwrap();
        assert_eq!(secrets.get("a").unwrap(), None);
        assert_eq!(items(&secrets), [item(VAULT_ACCOUNT, r#"{"b":"two"}"#)]);
        secrets.delete("b").unwrap();
        assert!(items(&secrets).is_empty());
    }

    #[test]
    fn moves_an_old_keychain_item_at_its_first_read() {
        let secrets = KeychainSecrets::new(FakeKeychain::with_old_items(&[("a", "one"), ("b", "two")]));

        assert_eq!(secrets.get("a").unwrap().as_deref(), Some("one"));
        assert_eq!(items(&secrets), [item("b", "two"), item(VAULT_ACCOUNT, r#"{"a":"one"}"#)]);

        let secrets = restarted(secrets);
        assert_eq!(secrets.get("a").unwrap().as_deref(), Some("one"));
        assert_eq!(secrets.get("b").unwrap().as_deref(), Some("two"));
        assert_eq!(items(&secrets), [item(VAULT_ACCOUNT, r#"{"a":"one","b":"two"}"#)]);
    }

    #[test]
    fn a_new_password_replaces_an_old_keychain_item() {
        let secrets = KeychainSecrets::new(FakeKeychain::with_old_items(&[("a", "old")]));

        secrets.set("a", "new").unwrap();
        assert_eq!(items(&secrets), [item(VAULT_ACCOUNT, r#"{"a":"new"}"#)]);
        assert_eq!(restarted(secrets).get("a").unwrap().as_deref(), Some("new"));
    }

    #[test]
    fn removes_an_old_keychain_item_with_its_connection() {
        let secrets = KeychainSecrets::new(FakeKeychain::with_old_items(&[("a", "one")]));

        secrets.delete("a").unwrap();
        assert!(items(&secrets).is_empty());
        assert_eq!(secrets.get("a").unwrap(), None);
    }

    #[test]
    fn marks_an_old_keychain_item_that_it_cannot_remove() {
        let keychain = FakeKeychain::with_old_items(&[("a", "one")]);
        keychain.fixed.lock().unwrap().push("a".to_string());
        let secrets = KeychainSecrets::new(keychain);

        assert_eq!(secrets.get("a").unwrap().as_deref(), Some("one"));
        assert_eq!(items(&secrets), [item("a", MOVED_MARK), item(VAULT_ACCOUNT, r#"{"a":"one"}"#)]);

        let secrets = restarted(secrets);
        secrets.delete("a").unwrap();
        assert_eq!(items(&secrets), [item("a", MOVED_MARK), item(VAULT_ACCOUNT, r#"{"a":""}"#)]);

        let secrets = restarted(secrets);
        assert_eq!(secrets.get("a").unwrap(), None);
        assert_eq!(secrets.keychain.reads_of("a"), 0);

        secrets.set("a", "new").unwrap();
        assert_eq!(restarted(secrets).get("a").unwrap().as_deref(), Some("new"));
    }

    #[test]
    fn reads_a_marked_keychain_item_one_time() {
        let keychain = FakeKeychain::with_old_items(&[("a", MOVED_MARK)]);
        keychain.fixed.lock().unwrap().push("a".to_string());
        let secrets = KeychainSecrets::new(keychain);

        assert_eq!(secrets.get("a").unwrap(), None);
        assert_eq!(items(&secrets), [item("a", MOVED_MARK), item(VAULT_ACCOUNT, r#"{"a":""}"#)]);

        let secrets = restarted(secrets);
        assert_eq!(secrets.get("a").unwrap(), None);
        assert_eq!(secrets.keychain.reads_of("a"), 0);
    }

    #[test]
    fn marks_an_old_keychain_item_of_a_deleted_connection() {
        let keychain = FakeKeychain::with_old_items(&[("a", "one")]);
        keychain.fixed.lock().unwrap().push("a".to_string());
        let secrets = KeychainSecrets::new(keychain);

        secrets.delete("a").unwrap();
        assert_eq!(items(&secrets), [item("a", MOVED_MARK), item(VAULT_ACCOUNT, r#"{"a":""}"#)]);
    }

    #[test]
    fn keeps_the_shared_item_when_it_cannot_remove_it() {
        let keychain = FakeKeychain::default();
        keychain.fixed.lock().unwrap().push(VAULT_ACCOUNT.to_string());
        let secrets = KeychainSecrets::new(keychain);

        secrets.set("a", "one").unwrap();
        secrets.delete("a").unwrap();
        assert_eq!(items(&secrets), [item(VAULT_ACCOUNT, "{}")]);
        assert_eq!(restarted(secrets).get("a").unwrap(), None);
    }

    #[test]
    fn keeps_the_passwords_when_the_keychain_read_fails() {
        let secrets = KeychainSecrets::new(FakeKeychain::default());
        secrets.set("a", "one").unwrap();

        let secrets = restarted(secrets);
        secrets.keychain.denied.store(true, Ordering::SeqCst);
        assert!(secrets.get("a").is_err());
        assert!(secrets.set("b", "two").is_err());
        assert!(secrets.delete("a").is_err());
        assert_eq!(items(&secrets), [item(VAULT_ACCOUNT, r#"{"a":"one"}"#)]);

        secrets.keychain.denied.store(false, Ordering::SeqCst);
        assert_eq!(secrets.get("a").unwrap().as_deref(), Some("one"));
        assert_eq!(secrets.get("b").unwrap(), None);
    }

    #[test]
    #[ignore = "writes to the login keychain"]
    fn stores_passwords_in_the_macos_keychain() {
        const SERVICE: &str = "Heimlich Test";
        let keychain = MacKeychain::new(SERVICE);
        for account in ["a", "b", VAULT_ACCOUNT] {
            assert_eq!(keychain.remove(account).unwrap(), Removal::Done);
        }
        keychain.write("a", "one").unwrap();

        let secrets = KeychainSecrets::new(MacKeychain::new(SERVICE));
        assert_eq!(secrets.get("a").unwrap().as_deref(), Some("one"));
        secrets.set("b", "p@ss wörd").unwrap();
        assert_eq!(keychain.read("a").unwrap(), None);

        let secrets = KeychainSecrets::new(MacKeychain::new(SERVICE));
        assert_eq!(secrets.get("a").unwrap().as_deref(), Some("one"));
        assert_eq!(secrets.get("b").unwrap().as_deref(), Some("p@ss wörd"));

        secrets.delete("a").unwrap();
        secrets.delete("b").unwrap();
        assert_eq!(keychain.read(VAULT_ACCOUNT).unwrap(), None);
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
