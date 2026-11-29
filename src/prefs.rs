use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const MIN_FIND_LIMIT: i64 = 1;
pub const MAX_FIND_LIMIT: i64 = 1_000;
pub const DEFAULT_FIND_LIMIT: i64 = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark];

    pub fn key(self) -> &'static str {
        match self {
            ThemeChoice::System => "system",
            ThemeChoice::Light => "light",
            ThemeChoice::Dark => "dark",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeChoice::System => "Same as macOS",
            ThemeChoice::Light => "Light",
            ThemeChoice::Dark => "Dark",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|choice| choice.key() == key)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MongoQueryMode {
    #[default]
    Fields,
    Pipeline,
    Shell,
}

impl MongoQueryMode {
    pub const ALL: [MongoQueryMode; 3] = [
        MongoQueryMode::Fields,
        MongoQueryMode::Pipeline,
        MongoQueryMode::Shell,
    ];

    pub fn key(self) -> &'static str {
        match self {
            MongoQueryMode::Fields => "fields",
            MongoQueryMode::Pipeline => "pipeline",
            MongoQueryMode::Shell => "shell",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MongoQueryMode::Fields => "Fields (collection, filter, sort, limit)",
            MongoQueryMode::Pipeline => "Pipeline (collection, aggregation stages, limit)",
            MongoQueryMode::Shell => "Free text (shell syntax)",
        }
    }

    pub fn next(self) -> Self {
        match self {
            MongoQueryMode::Fields => MongoQueryMode::Pipeline,
            MongoQueryMode::Pipeline => MongoQueryMode::Shell,
            MongoQueryMode::Shell => MongoQueryMode::Fields,
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.key() == key)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResultView {
    #[default]
    Table,
    Tree,
    Json,
}

impl ResultView {
    pub const ALL: [ResultView; 3] = [ResultView::Table, ResultView::Tree, ResultView::Json];

    pub fn key(self) -> &'static str {
        match self {
            ResultView::Table => "table",
            ResultView::Tree => "tree",
            ResultView::Json => "json",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ResultView::Table => "Table",
            ResultView::Tree => "Document trees",
            ResultView::Json => "JSON",
        }
    }

    pub fn next(self) -> Self {
        match self {
            ResultView::Table => ResultView::Tree,
            ResultView::Tree => ResultView::Json,
            ResultView::Json => ResultView::Table,
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.key() == key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub theme: ThemeChoice,
    pub mongo_query_mode: MongoQueryMode,
    pub mongo_result_view: ResultView,
    pub find_limit: i64,
    pub keybindings: BTreeMap<String, Option<String>>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            mongo_query_mode: MongoQueryMode::default(),
            mongo_result_view: ResultView::default(),
            find_limit: DEFAULT_FIND_LIMIT,
            keybindings: BTreeMap::new(),
        }
    }
}

impl Preferences {
    pub fn normalized(mut self) -> Self {
        self.find_limit = self.find_limit.clamp(MIN_FIND_LIMIT, MAX_FIND_LIMIT);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_use_the_defaults() {
        let prefs: Preferences = serde_json::from_str(r#"{ "theme": "dark" }"#).unwrap();
        assert_eq!(prefs.theme, ThemeChoice::Dark);
        assert_eq!(prefs.mongo_query_mode, MongoQueryMode::Fields);
        assert_eq!(prefs.mongo_result_view, ResultView::Table);
        assert_eq!(prefs.find_limit, DEFAULT_FIND_LIMIT);
        assert!(prefs.keybindings.is_empty());
    }

    #[test]
    fn reads_each_result_view_and_changes_to_the_next_view() {
        for view in ResultView::ALL {
            let text = format!(r#"{{ "mongo_result_view": "{}" }}"#, view.key());
            let prefs: Preferences = serde_json::from_str(&text).unwrap();
            assert_eq!(prefs.mongo_result_view, view);
            assert_eq!(ResultView::from_key(view.key()), Some(view));
        }
        assert_eq!(ResultView::Table.next(), ResultView::Tree);
        assert_eq!(ResultView::Tree.next(), ResultView::Json);
        assert_eq!(ResultView::Json.next(), ResultView::Table);
    }

    #[test]
    fn reads_each_query_mode_and_changes_to_the_next_mode() {
        for mode in MongoQueryMode::ALL {
            let text = format!(r#"{{ "mongo_query_mode": "{}" }}"#, mode.key());
            let prefs: Preferences = serde_json::from_str(&text).unwrap();
            assert_eq!(prefs.mongo_query_mode, mode);
            assert_eq!(MongoQueryMode::from_key(mode.key()), Some(mode));
        }
        assert_eq!(MongoQueryMode::Fields.next(), MongoQueryMode::Pipeline);
        assert_eq!(MongoQueryMode::Pipeline.next(), MongoQueryMode::Shell);
        assert_eq!(MongoQueryMode::Shell.next(), MongoQueryMode::Fields);
    }

    #[test]
    fn keeps_a_removed_shortcut_and_a_changed_shortcut() {
        let text = r#"{ "keybindings": { "new_connection": null, "run_query": "cmd-r" } }"#;
        let prefs: Preferences = serde_json::from_str(text).unwrap();
        assert_eq!(prefs.keybindings.get("new_connection"), Some(&None));
        assert_eq!(prefs.keybindings.get("run_query"), Some(&Some("cmd-r".to_string())));
        let again: Preferences = serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(again, prefs);
    }

    #[test]
    fn normalizes_the_limit() {
        let prefs = Preferences {
            find_limit: 50_000,
            ..Preferences::default()
        };
        assert_eq!(prefs.normalized().find_limit, MAX_FIND_LIMIT);
    }
}
