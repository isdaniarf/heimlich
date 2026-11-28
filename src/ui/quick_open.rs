use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::command::{Command, CommandItem, CommandState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, WeakEntity, Window, div, px,
};

use crate::db::ObjectKind;
use crate::model::DbKind;
use crate::state::AppState;
use crate::ui::workspace::Workspace;

const MAX_RESULTS: usize = 60;
const NAME_MATCH_BONUS: i32 = 1_000;
const SYSTEM_PENALTY: i32 = 500;
const SYSTEM_DATABASES: [&str; 3] = ["admin", "config", "local"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub conn_id: String,
    pub connection: String,
    pub database_kind: DbKind,
    pub namespace: String,
    pub name: String,
    pub kind: ObjectKind,
}

fn score_from(query: &[char], chars: &[char], lower: &[char], start: usize) -> Option<i32> {
    let mut score = 0;
    let mut position = 0;
    let mut previous: Option<usize> = None;
    for (index, wanted) in query.iter().enumerate() {
        let from = if index == 0 { start } else { position };
        let found = (from..lower.len()).find(|&at| lower[at] == *wanted)?;
        let starts_word = found == 0
            || matches!(chars[found - 1], '_' | '-' | '.' | ' ' | '/')
            || (chars[found].is_uppercase() && chars[found - 1].is_lowercase());
        score += 10;
        if previous.is_some_and(|previous| previous + 1 == found) {
            score += 15;
        }
        if starts_word {
            score += 12;
        }
        if found == 0 {
            score += 8;
        }
        score -= (found - position).min(6) as i32;
        previous = Some(found);
        position = found + 1;
    }
    Some(score - (chars.len() as i32 / 8))
}

pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let query: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let Some(first) = query.first() else {
        return Some(0);
    };
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    (0..lower.len())
        .filter(|&start| lower[start] == *first)
        .filter_map(|start| score_from(&query, &chars, &lower, start))
        .max()
}

fn path_score(query: &str, path: &str) -> Option<i32> {
    let path = path.to_lowercase();
    let query = query.to_lowercase();
    let mut tokens = query
        .split(|c: char| c.is_whitespace() || c == '.')
        .filter(|token| !token.is_empty())
        .peekable();
    tokens.peek()?;
    tokens
        .all(|token| path.contains(token))
        .then(|| -(path.chars().count() as i32))
}

fn is_system(target: &Target) -> bool {
    target.name.starts_with("system.")
        || (target.database_kind == DbKind::Mongodb
            && SYSTEM_DATABASES.contains(&target.namespace.as_str()))
}

pub fn rank(targets: &[Target], query: &str) -> Vec<Target> {
    let mut matches: Vec<(i32, &Target)> = targets
        .iter()
        .filter_map(|target| {
            let by_name = fuzzy_score(query, &target.name).map(|score| score + NAME_MATCH_BONUS);
            let by_path = || path_score(query, &format!("{}.{}", target.namespace, target.name));
            let penalty = if is_system(target) { SYSTEM_PENALTY } else { 0 };
            by_name
                .or_else(by_path)
                .map(|score| (score - penalty, target))
        })
        .collect();
    matches.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.namespace.cmp(&right.namespace))
    });
    matches
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, target)| target.clone())
        .collect()
}

pub fn targets(app: &AppState) -> Vec<Target> {
    let mut targets = Vec::new();
    for conn_id in app.open_connections() {
        let Some(config) = app.connection(&conn_id) else {
            continue;
        };
        for namespace in app.namespaces(&conn_id) {
            for object in namespace.objects.iter().flatten() {
                targets.push(Target {
                    conn_id: conn_id.clone(),
                    connection: config.name.clone(),
                    database_kind: config.kind,
                    namespace: namespace.name.clone(),
                    name: object.name.clone(),
                    kind: object.kind,
                });
            }
        }
    }
    targets
}

pub struct QuickOpen {
    app: Entity<AppState>,
    workspace: WeakEntity<Workspace>,
    state: Entity<CommandState>,
    query: String,
    results: Vec<Target>,
    _subscription: Subscription,
}

impl QuickOpen {
    pub fn open(
        app: Entity<AppState>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let open_connections = app.read(cx).open_connections();
        app.update(cx, |app, cx| {
            for conn_id in &open_connections {
                app.load_all_objects(conn_id, cx);
            }
        });
        let view = cx.new(|cx| {
            let state = cx.new(|cx| CommandState::new(window, cx));
            let subscription = cx.observe(&app, |_, _, cx| cx.notify());
            QuickOpen {
                app,
                workspace,
                state,
                query: String::new(),
                results: Vec::new(),
                _subscription: subscription,
            }
        });
        let state = view.read(cx).state.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .w(px(600.))
                .margin_top(px(88.))
                .close_button(false)
                .p_0()
                .child(view.clone())
        });
        state.update(cx, |state, cx| state.focus(window, cx));
    }

    fn confirm(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.results.get(row).cloned() else {
            return;
        };
        window.close_dialog(cx);
        let _ = self.workspace.update(cx, |workspace, cx| {
            workspace.open_target(&target, window, cx);
        });
    }
}

impl Render for QuickOpen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let app = self.app.read(cx);
        let has_connection = !app.open_connections().is_empty();
        self.results = rank(&targets(app), &self.query);
        let view = cx.entity().downgrade();
        let items = self.results.iter().map(|target| {
            let icon = match target.kind {
                ObjectKind::View => Lucide::Eye,
                ObjectKind::Table | ObjectKind::Collection => Lucide::Table,
            };
            let name = SharedString::from(target.name.clone());
            let location =
                SharedString::from(format!("{} · {}", target.namespace, target.connection));
            CommandItem::new()
                .label(name.clone())
                .child(move |_, cx| {
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(Icon::new(icon).small().text_color(cx.theme().muted_foreground))
                        .child(div().flex_shrink_0().child(name.clone()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_right()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(location.clone()),
                        )
                })
        });
        let empty_text = if has_connection {
            "No collection or table has this name."
        } else {
            "Open a connection first. Heimlich shows the collections and tables of open connections."
        };
        Command::new(&self.state)
            .items(items)
            .filterable(false)
            .bordered(false)
            .max_h(px(420.))
            .placeholder("Go to a collection or a table…")
            .empty(move |_, _, cx| {
                div()
                    .p_4()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(empty_text)
            })
            .on_query({
                let view = view.clone();
                move |query, _, cx| {
                    let query = query.to_string();
                    let _ = view.update(cx, |this, cx| {
                        this.query = query;
                        cx.notify();
                    });
                }
            })
            .on_confirm(move |path, window, cx| {
                let _ = view.update(cx, |this, cx| this.confirm(path.row, window, cx));
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(namespace: &str, name: &str) -> Target {
        Target {
            conn_id: "c".into(),
            connection: "Orders".into(),
            database_kind: DbKind::Mongodb,
            namespace: namespace.into(),
            name: name.into(),
            kind: ObjectKind::Collection,
        }
    }

    fn names(targets: &[Target]) -> Vec<String> {
        targets
            .iter()
            .map(|target| format!("{}.{}", target.namespace, target.name))
            .collect()
    }

    #[test]
    fn matches_characters_in_order() {
        assert!(fuzzy_score("ord", "orders").is_some());
        assert!(fuzzy_score("ODS", "orders").is_some());
        assert!(fuzzy_score("cu or", "customer_orders").is_some());
        assert_eq!(fuzzy_score("ordx", "orders"), None);
        assert_eq!(fuzzy_score("so", "orders"), None);
        assert_eq!(fuzzy_score("", "orders"), Some(0));
    }

    #[test]
    fn prefers_a_prefix_and_a_word_start() {
        let score = |text| fuzzy_score("ord", text).unwrap();
        assert!(score("orders") > score("customer_orders"));
        assert!(score("customer_orders") > score("coordinates"));
        assert!(fuzzy_score("co", "customerOrders").unwrap() > fuzzy_score("co", "economy").unwrap());
    }

    #[test]
    fn ranks_the_targets() {
        let all = vec![
            target("shop", "customers"),
            target("shop", "orders"),
            target("shop", "order_items"),
            target("audit", "orders"),
            target("shop", "products"),
        ];
        assert_eq!(names(&rank(&all, "ord")), ["audit.orders", "shop.orders", "shop.order_items"]);
        assert_eq!(names(&rank(&all, "shop.ord")), ["shop.orders", "shop.order_items"]);
        assert_eq!(names(&rank(&all, "audit")), ["audit.orders"]);
        assert_eq!(rank(&all, "").len(), 5);
        assert_eq!(names(&rank(&all, "zzz")), Vec::<String>::new());
    }

    #[test]
    fn puts_the_system_collections_last() {
        let all = vec![
            target("admin", "system.version"),
            target("local", "startup_log"),
            target("shop", "stock"),
            target("shop", "customers"),
        ];
        assert_eq!(
            names(&rank(&all, "")),
            ["shop.customers", "shop.stock", "local.startup_log", "admin.system.version"]
        );
        assert_eq!(names(&rank(&all, "st")), ["shop.stock", "shop.customers", "local.startup_log", "admin.system.version"]);
    }
}
