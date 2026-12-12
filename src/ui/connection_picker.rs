use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::command::{Command, CommandItem, CommandState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, WeakEntity, Window, div, px,
};

use crate::model::{DbKind, folder_path};
use crate::state::{AppState, Status};
use crate::ui::quick_open::fuzzy_score;
use crate::ui::status_dot;
use crate::ui::workspace::Workspace;

const MAX_RESULTS: usize = 60;
const NAME_MATCH_BONUS: i32 = 1_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub conn_id: String,
    pub name: String,
    pub kind: DbKind,
    pub category: Option<String>,
    pub status: Status,
}

impl Choice {
    fn location(&self) -> String {
        let path = self.category.as_deref().map(folder_path).unwrap_or_default();
        if path.is_empty() {
            self.kind.label().to_string()
        } else {
            format!("{} · {}", path.join(" / "), self.kind.label())
        }
    }

    fn search_text(&self) -> String {
        format!("{} {}", self.name, self.location())
    }
}

fn has_all_words(query: &str, text: &str) -> bool {
    let text = text.to_lowercase();
    let query = query.to_lowercase();
    let mut words = query.split_whitespace().peekable();
    words.peek().is_some() && words.all(|word| text.contains(word))
}

pub fn rank(choices: &[Choice], query: &str) -> Vec<Choice> {
    let mut matches: Vec<(i32, &Choice)> = choices
        .iter()
        .filter_map(|choice| {
            let by_name = fuzzy_score(query, &choice.name).map(|score| score + NAME_MATCH_BONUS);
            let by_words = || has_all_words(query, &choice.search_text()).then_some(0);
            by_name.or_else(by_words).map(|score| (score, choice))
        })
        .collect();
    matches.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| right.status.is_open().cmp(&left.status.is_open()))
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.location().cmp(&right.location()))
    });
    matches
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, choice)| choice.clone())
        .collect()
}

pub fn choices(app: &AppState) -> Vec<Choice> {
    app.connections()
        .iter()
        .map(|config| Choice {
            conn_id: config.id.clone(),
            name: config.name.clone(),
            kind: config.kind,
            category: config.category.clone(),
            status: app.status(&config.id),
        })
        .collect()
}

pub struct ConnectionPicker {
    app: Entity<AppState>,
    workspace: WeakEntity<Workspace>,
    state: Entity<CommandState>,
    query: String,
    results: Vec<Choice>,
    _subscription: Subscription,
}

impl ConnectionPicker {
    pub fn open(
        app: Entity<AppState>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = cx.new(|cx| {
            let state = cx.new(|cx| CommandState::new(window, cx));
            let subscription = cx.observe(&app, |_, _, cx| cx.notify());
            ConnectionPicker {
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
        let Some(choice) = self.results.get(row).cloned() else {
            return;
        };
        window.close_dialog(cx);
        let _ = self.workspace.update(cx, |workspace, cx| {
            workspace.go_to_connection(&choice.conn_id, window, cx);
        });
    }
}

impl Render for ConnectionPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let all = choices(self.app.read(cx));
        let has_connection = !all.is_empty();
        self.results = rank(&all, &self.query);
        let view = cx.entity().downgrade();
        let items = self.results.iter().map(|choice| {
            let kind = choice.kind;
            let status = choice.status.clone();
            let name = SharedString::from(choice.name.clone());
            let location = SharedString::from(choice.location());
            CommandItem::new()
                .label(name.clone())
                .child(move |_, cx| {
                    let (icon, color) = match kind {
                        DbKind::Mongodb => (Lucide::Leaf, cx.theme().green),
                        DbKind::Postgres => (Lucide::Database, cx.theme().blue),
                    };
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(Icon::new(icon).small().text_color(color))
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
                        .child(status_dot(&status, cx))
                })
        });
        let empty_text = if has_connection {
            "No connection has this name."
        } else {
            "No connection is saved. Add a connection first."
        };
        Command::new(&self.state)
            .items(items)
            .filterable(false)
            .bordered(false)
            .max_h(px(420.))
            .placeholder("Go to a connection…")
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

    fn choice(name: &str, kind: DbKind, category: Option<&str>, status: Status) -> Choice {
        Choice {
            conn_id: format!("{name}-{}", category.unwrap_or("none")),
            name: name.into(),
            kind,
            category: category.map(str::to_string),
            status,
        }
    }

    fn names(choices: &[Choice]) -> Vec<&str> {
        choices.iter().map(|choice| choice.name.as_str()).collect()
    }

    fn saved() -> Vec<Choice> {
        vec![
            choice("shop staging", DbKind::Postgres, Some("staging"), Status::Disconnected),
            choice("audit dev", DbKind::Mongodb, Some("dev"), Status::Disconnected),
            choice("Shop dev", DbKind::Postgres, Some("dev"), Status::Connected),
            choice("billing", DbKind::Postgres, None, Status::Disconnected),
            choice("audit staging", DbKind::Mongodb, Some("staging"), Status::Connected),
        ]
    }

    #[test]
    fn lists_the_open_connections_first_for_an_empty_query() {
        assert_eq!(
            names(&rank(&saved(), "")),
            ["audit staging", "Shop dev", "audit dev", "billing", "shop staging"]
        );
    }

    #[test]
    fn matches_a_part_of_the_name() {
        assert_eq!(names(&rank(&saved(), "shop")), ["Shop dev", "shop staging"]);
        assert_eq!(names(&rank(&saved(), "shst")), ["shop staging"]);
        assert_eq!(names(&rank(&saved(), "bill")), ["billing"]);
        assert_eq!(names(&rank(&saved(), "zzz")), Vec::<&str>::new());
    }

    #[test]
    fn matches_the_category_and_the_database_type() {
        assert_eq!(names(&rank(&saved(), "mongo")), ["audit staging", "audit dev"]);
        assert_eq!(names(&rank(&saved(), "postgres staging")), ["shop staging"]);
        assert_eq!(names(&rank(&saved(), "dev audit")), ["audit dev"]);
    }

    #[test]
    fn matches_each_folder_of_the_category_path() {
        let all = vec![
            choice("account", DbKind::Postgres, Some("dev/enterprise"), Status::Disconnected),
            choice("account", DbKind::Postgres, Some("staging/enterprise"), Status::Disconnected),
            choice("lfs", DbKind::Mongodb, Some("dev"), Status::Disconnected),
        ];
        assert_eq!(all[0].location(), "dev / enterprise · PostgreSQL");
        let ranked = rank(&all, "enterprise dev");
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].category.as_deref(), Some("dev/enterprise"));
        assert_eq!(rank(&all, "dev").len(), 2);
    }

    #[test]
    fn puts_a_match_in_the_name_before_a_match_in_the_category() {
        let all = vec![
            choice("orders", DbKind::Postgres, Some("staging"), Status::Connected),
            choice("staging tools", DbKind::Postgres, None, Status::Disconnected),
        ];
        assert_eq!(names(&rank(&all, "staging")), ["staging tools", "orders"]);
    }

    #[test]
    fn keeps_each_connection_when_two_have_the_same_name() {
        let all = vec![
            choice("shop", DbKind::Postgres, Some("staging"), Status::Disconnected),
            choice("shop", DbKind::Postgres, Some("dev"), Status::Disconnected),
        ];
        let ranked = rank(&all, "shop");
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].category.as_deref(), Some("dev"));
    }
}
