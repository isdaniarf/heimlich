use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{Backspace, Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div,
};

use crate::model::{FOLDER_SEPARATOR, folder_path};

pub enum PathInputEvent {
    Changed,
    Submit,
}

pub struct PathInput {
    parts: Vec<String>,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl EventEmitter<PathInputEvent> for PathInput {}

pub fn take_parts(text: &str) -> Option<(Vec<String>, String)> {
    let (complete, rest) = text.rsplit_once(FOLDER_SEPARATOR)?;
    Some((folder_path(complete), rest.trim_start().to_string()))
}

impl PathInput {
    pub fn new(path: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Folder name, then / or Enter"));
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        Self {
            parts: path,
            input,
            _subscription: subscription,
        }
    }

    pub fn path(&self, cx: &App) -> Vec<String> {
        let mut path = self.parts.clone();
        path.extend(folder_path(&self.input.read(cx).value()));
        path
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn add_parts(&mut self, parts: Vec<String>, rest: String, window: &mut Window, cx: &mut Context<Self>) {
        self.parts.extend(parts);
        self.input
            .update(cx, |input, cx| input.set_value(rest, window, cx));
    }

    fn on_input_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let text = input.read(cx).value();
                if let Some((parts, rest)) = take_parts(&text) {
                    self.add_parts(parts, rest, window, cx);
                }
                cx.emit(PathInputEvent::Changed);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                let parts = folder_path(&input.read(cx).value());
                if parts.is_empty() {
                    cx.emit(PathInputEvent::Submit);
                } else {
                    self.add_parts(parts, String::new(), window, cx);
                    cx.emit(PathInputEvent::Changed);
                    cx.notify();
                }
            }
            InputEvent::Focus | InputEvent::Blur => {}
        }
    }

    fn remove_last(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        if self.parts.pop().is_none() {
            cx.propagate();
            return;
        }
        cx.emit(PathInputEvent::Changed);
        cx.notify();
    }

    fn remove_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.parts.len() {
            self.parts.remove(index);
            cx.emit(PathInputEvent::Changed);
            cx.notify();
        }
        self.focus(window, cx);
    }
}

impl Render for PathInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;
        let chips: Vec<_> = self
            .parts
            .iter()
            .enumerate()
            .map(|(index, part)| {
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_1()
                            .pl_2()
                            .pr_1()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().secondary)
                            .text_color(cx.theme().secondary_foreground)
                            .text_sm()
                            .child(part.clone())
                            .child(
                                div()
                                    .id(("remove-folder", index))
                                    .cursor_pointer()
                                    .text_color(muted)
                                    .hover(|this| this.text_color(foreground))
                                    .child(Icon::new(Lucide::X).xsmall())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove_at(index, window, cx)
                                    })),
                            ),
                    )
                    .child(div().text_color(muted).child(FOLDER_SEPARATOR.to_string()))
            })
            .collect();
        let input = Input::new(&self.input);
        let input = if chips.is_empty() {
            input
        } else {
            input.prefix(h_flex().gap_1().children(chips))
        };
        div()
            .w_full()
            .on_action(cx.listener(Self::remove_last))
            .child(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn keeps_the_text_that_has_no_separator() {
        assert_eq!(take_parts("dev"), None);
        assert_eq!(take_parts(""), None);
    }

    #[test]
    fn takes_each_complete_part_and_keeps_the_rest() {
        assert_eq!(take_parts("dev/"), Some((parts(&["dev"]), String::new())));
        assert_eq!(take_parts("dev/ent"), Some((parts(&["dev"]), "ent".to_string())));
        assert_eq!(
            take_parts(" dev / enterprise / acc"),
            Some((parts(&["dev", "enterprise"]), "acc".to_string()))
        );
    }

    #[test]
    fn ignores_an_empty_part() {
        assert_eq!(take_parts("/"), Some((Vec::new(), String::new())));
        assert_eq!(take_parts("dev//x"), Some((parts(&["dev"]), "x".to_string())));
    }
}
