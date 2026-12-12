use std::collections::{BTreeSet, HashSet};
use std::ops::Range;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{IndentInline, InputState, OutdentInline};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex};
use gpui_kit::base::{GlobalState, SelectableText, TextSelection};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Div, ElementId, Entity, FocusHandle, Focusable,
    HighlightStyle, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, Modifiers, MouseButton,
    MouseDownEvent, ParentElement as _, Render, ScrollStrategy, SharedString, Stateful, Styled as _,
    Subscription, UniformListScrollHandle, Window, div, px, uniform_list,
};
use mongodb::bson::{Bson, Document};

use crate::actions::{ExtendSelectionDown, ExtendSelectionUp, TREE_CONTEXT};
use crate::db::edit::{ID_FIELD, ValueType, value_at};
use crate::ui::edit::{EditState, Slot, field_editor};
use crate::ui::result_table::{copy_label, json_list, step_row};

const SEPARATOR: char = '\u{1f}';
const ROW_HEIGHT: f32 = 24.;
const INDENT: f32 = 16.;
const MAX_TEXT_CHARS: usize = 200;
const KEY_INPUT_WIDTH: f32 = 180.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValueKind {
    Container,
    Text,
    Number,
    Keyword,
    Special,
}

#[derive(Clone, Debug, PartialEq)]
struct TreeRow {
    path: String,
    document: usize,
    depth: usize,
    key: SharedString,
    value: SharedString,
    kind: ValueKind,
    expandable: bool,
    expanded: bool,
}

fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn shortened(text: String) -> String {
    if text.chars().count() <= MAX_TEXT_CHARS {
        return text;
    }
    let mut short: String = text.chars().take(MAX_TEXT_CHARS).collect();
    short.push('…');
    short
}

fn preview(value: &Bson) -> (String, ValueKind) {
    match value {
        Bson::Document(document) => (
            format!("{{ {} }}", counted(document.len(), "field")),
            ValueKind::Container,
        ),
        Bson::Array(items) => (
            format!("[ {} ]", counted(items.len(), "item")),
            ValueKind::Container,
        ),
        Bson::String(text) => (
            shortened(serde_json::to_string(text).unwrap_or_default()),
            ValueKind::Text,
        ),
        Bson::Int32(number) => (number.to_string(), ValueKind::Number),
        Bson::Int64(number) => (number.to_string(), ValueKind::Number),
        Bson::Double(number) => (number.to_string(), ValueKind::Number),
        Bson::Decimal128(number) => (format!("NumberDecimal(\"{number}\")"), ValueKind::Number),
        Bson::Boolean(flag) => (flag.to_string(), ValueKind::Keyword),
        Bson::Null => ("null".into(), ValueKind::Keyword),
        Bson::Undefined => ("undefined".into(), ValueKind::Keyword),
        Bson::ObjectId(id) => (format!("ObjectId(\"{}\")", id.to_hex()), ValueKind::Special),
        Bson::DateTime(date) => (
            match date.try_to_rfc3339_string() {
                Ok(text) => format!("ISODate(\"{text}\")"),
                Err(_) => format!("Date({})", date.timestamp_millis()),
            },
            ValueKind::Special,
        ),
        Bson::RegularExpression(regex) => (
            format!("/{}/{}", regex.pattern, regex.options),
            ValueKind::Special,
        ),
        Bson::Timestamp(timestamp) => (
            format!("Timestamp({}, {})", timestamp.time, timestamp.increment),
            ValueKind::Special,
        ),
        other => (
            shortened(
                serde_json::to_string(&other.clone().into_relaxed_extjson()).unwrap_or_default(),
            ),
            ValueKind::Special,
        ),
    }
}

fn document_summary(document: &Document) -> String {
    let fields = counted(document.len(), "field");
    match document.get("_id") {
        Some(id) if !matches!(id, Bson::Document(_) | Bson::Array(_)) => {
            format!("_id: {} · {fields}", preview(id).0)
        }
        _ => fields,
    }
}

fn child_path(parent: &str, key: &str) -> String {
    format!("{parent}{SEPARATOR}{key}")
}

fn row_text(row: &TreeRow) -> (String, usize) {
    let key = if row.depth == 0 {
        format!("#{} ", row.key)
    } else {
        format!("{}: ", row.key)
    };
    let value_start = key.len();
    (key + &row.value, value_start)
}

fn has_children(value: &Bson) -> bool {
    match value {
        Bson::Document(document) => !document.is_empty(),
        Bson::Array(items) => !items.is_empty(),
        _ => false,
    }
}

fn push_rows(
    value: &Bson,
    path: String,
    document: usize,
    depth: usize,
    key: SharedString,
    expanded: &HashSet<String>,
    rows: &mut Vec<TreeRow>,
) {
    let expandable = has_children(value);
    let is_expanded = expandable && expanded.contains(&path);
    let (text, kind) = match value {
        Bson::Document(fields) if depth == 0 => (document_summary(fields), ValueKind::Container),
        other => preview(other),
    };
    rows.push(TreeRow {
        path: path.clone(),
        document,
        depth,
        key,
        value: text.into(),
        kind,
        expandable,
        expanded: is_expanded,
    });
    if !is_expanded {
        return;
    }
    match value {
        Bson::Document(fields) => {
            for (name, child) in fields {
                push_rows(
                    child,
                    child_path(&path, name),
                    document,
                    depth + 1,
                    name.clone().into(),
                    expanded,
                    rows,
                );
            }
        }
        Bson::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                let name = index.to_string();
                push_rows(
                    child,
                    child_path(&path, &name),
                    document,
                    depth + 1,
                    name.into(),
                    expanded,
                    rows,
                );
            }
        }
        _ => {}
    }
}

fn flatten(
    documents: &[Bson],
    first_number: u64,
    expanded: &HashSet<String>,
    draft: Option<(usize, &Bson)>,
) -> Vec<TreeRow> {
    let mut rows = Vec::new();
    for (index, document) in documents.iter().enumerate() {
        let document = match draft {
            Some((edited, draft)) if edited == index => draft,
            _ => document,
        };
        let number = first_number + index as u64;
        push_rows(
            document,
            index.to_string(),
            index,
            0,
            number.to_string().into(),
            expanded,
            &mut rows,
        );
    }
    rows
}

fn first_document_open(documents: &[Bson]) -> HashSet<String> {
    documents.first().map(|_| 0.to_string()).into_iter().collect()
}

fn container_paths(value: &Bson, path: &str, paths: &mut Vec<String>) {
    match value {
        Bson::Document(fields) => {
            paths.push(path.to_string());
            for (name, child) in fields {
                container_paths(child, &child_path(path, name), paths);
            }
        }
        Bson::Array(items) => {
            paths.push(path.to_string());
            for (index, child) in items.iter().enumerate() {
                container_paths(child, &child_path(path, &index.to_string()), paths);
            }
        }
        _ => {}
    }
}

fn resolve<'a>(documents: &'a [Bson], path: &str) -> Option<&'a Bson> {
    let mut parts = path.split(SEPARATOR);
    let mut value = documents.get(parts.next()?.parse::<usize>().ok()?)?;
    for part in parts {
        value = match value {
            Bson::Document(fields) => fields.get(part)?,
            Bson::Array(items) => items.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(value)
}

fn field_path(path: &str) -> String {
    path.split(SEPARATOR).skip(1).collect::<Vec<_>>().join(".")
}

fn path_parts(path: &str) -> Vec<String> {
    path.split(SEPARATOR).skip(1).map(str::to_string).collect()
}

fn row_path(document: usize, parts: &[String]) -> String {
    parts
        .iter()
        .fold(document.to_string(), |path, part| child_path(&path, part))
}

fn slot_parts(slot: &Slot) -> Option<&[String]> {
    match slot {
        Slot::Value(parts) | Slot::Key(parts) => Some(parts),
        Slot::Cell(_) => None,
    }
}

fn value_text(value: &Bson) -> String {
    match value {
        Bson::String(text) => text.clone(),
        other => serde_json::to_string_pretty(&other.clone().into_relaxed_extjson())
            .unwrap_or_default(),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Selection {
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    cursor: Option<usize>,
}

impl Selection {
    fn only(&mut self, document: usize) {
        self.selected = BTreeSet::from([document]);
        self.anchor = Some(document);
        self.cursor = Some(document);
    }

    fn range_to(&mut self, document: usize) {
        let anchor = self.anchor.unwrap_or(document);
        self.selected = (anchor.min(document)..=anchor.max(document)).collect();
        self.anchor = Some(anchor);
        self.cursor = Some(document);
    }

    fn toggle(&mut self, document: usize) {
        if !self.selected.remove(&document) {
            self.selected.insert(document);
        }
        self.anchor = Some(document);
        self.cursor = Some(document);
    }

    fn click(&mut self, document: usize, modifiers: Modifiers) {
        if modifiers.shift {
            self.range_to(document);
        } else if modifiers.platform {
            self.toggle(document);
        } else {
            self.only(document);
        }
    }

    fn step(&mut self, count: usize, down: bool, extend: bool) -> Option<usize> {
        let start = self.cursor.or(self.anchor);
        let target = step_row(start, count, down)?;
        if extend {
            if self.anchor.is_none() {
                self.anchor = start;
            }
            self.range_to(target);
        } else {
            self.only(target);
        }
        Some(target)
    }
}

pub struct DocTree {
    documents: Vec<Bson>,
    first_number: u64,
    expanded: HashSet<String>,
    rows: Vec<TreeRow>,
    selection: Selection,
    menu_row: Option<usize>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    edit: Entity<EditState>,
    edit_index: Option<usize>,
    active_path: Option<String>,
    _subscription: Subscription,
}

impl DocTree {
    pub fn new(edit: Entity<EditState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&edit, |this, _, cx| this.on_edit_changed(cx));
        Self {
            documents: Vec::new(),
            first_number: 1,
            expanded: HashSet::new(),
            rows: Vec::new(),
            selection: Selection::default(),
            menu_row: None,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            edit,
            edit_index: None,
            active_path: None,
            _subscription: subscription,
        }
    }

    pub fn set_documents(&mut self, documents: Vec<Document>, first_number: u64, cx: &mut Context<Self>) {
        self.documents = documents.into_iter().map(Bson::Document).collect();
        self.first_number = first_number;
        self.expanded = first_document_open(&self.documents);
        self.selection = Selection::default();
        self.menu_row = None;
        self.scroll = UniformListScrollHandle::new();
        self.rebuild(cx);
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }

    pub fn selected_count(&self) -> usize {
        self.selection.selected.len()
    }

    pub fn single_selected(&self) -> Option<usize> {
        match self.selection.selected.len() {
            1 => self.selection.selected.first().copied(),
            _ => None,
        }
    }

    pub fn document(&self, index: usize) -> Option<&Bson> {
        self.documents.get(index)
    }

    pub fn replace_document(&mut self, index: usize, document: Document, cx: &mut Context<Self>) {
        if let Some(current) = self.documents.get_mut(index) {
            *current = Bson::Document(document);
        }
        self.rebuild(cx);
    }

    fn on_edit_changed(&mut self, cx: &mut Context<Self>) {
        let state = self.edit.read(cx);
        let index = state
            .index()
            .filter(|_| state.draft().is_some_and(|draft| draft.document().is_some()));
        let active = index
            .zip(state.active_slot().and_then(slot_parts))
            .map(|(index, parts)| row_path(index, parts));
        let opened = index.filter(|index| self.edit_index != Some(*index));
        self.edit_index = index;
        if let Some(index) = opened {
            self.expanded.insert(index.to_string());
        }
        self.rebuild(cx);
        let target = match &active {
            Some(path) if self.active_path.as_ref() != Some(path) => {
                self.rows.iter().position(|row| row.path == *path)
            }
            _ => opened.and_then(|index| self.root_row(index)),
        };
        self.active_path = active;
        if let Some(row_ix) = target {
            self.scroll.scroll_to_item(row_ix, ScrollStrategy::Nearest);
        }
    }

    fn value_of<'a>(&'a self, path: &str, cx: &'a App) -> Option<&'a Bson> {
        let index = path.split(SEPARATOR).next()?.parse::<usize>().ok()?;
        let state = self.edit.read(cx);
        let draft = state
            .draft()
            .filter(|_| state.index() == Some(index))
            .and_then(|draft| draft.document());
        match draft {
            Some(root) => value_at(root, &path_parts(path)),
            None => resolve(&self.documents, path),
        }
    }

    fn value_slots(&self) -> Vec<(usize, Slot)> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                Some(row.document) == self.edit_index && row.depth > 0 && row.kind != ValueKind::Container
            })
            .map(|(row_ix, row)| (row_ix, path_parts(&row.path)))
            .filter(|(_, parts)| parts.as_slice() != [ID_FIELD])
            .map(|(row_ix, parts)| (row_ix, Slot::Value(parts)))
            .collect()
    }

    pub fn shows_slot(&self, slot: &Slot) -> bool {
        let path = self
            .edit_index
            .zip(slot_parts(slot))
            .map(|(index, parts)| row_path(index, parts));
        path.is_some_and(|path| self.rows.iter().any(|row| row.path == path))
    }

    pub fn first_slot(&self) -> Option<Slot> {
        self.value_slots().into_iter().next().map(|(_, slot)| slot)
    }

    fn next_slot(&self, current: Option<&Slot>, forward: bool) -> Option<Slot> {
        let current = current?;
        let path = row_path(self.edit_index?, slot_parts(current)?);
        let row_ix = self.rows.iter().position(|row| row.path == path)?;
        let from_key = matches!(current, Slot::Key(_));
        let slots = self.value_slots();
        let found = if forward {
            slots
                .into_iter()
                .find(|(other, _)| *other > row_ix || (from_key && *other == row_ix))
        } else {
            slots.into_iter().rev().find(|(other, _)| *other < row_ix)
        };
        found.map(|(_, slot)| slot)
    }

    fn step_input(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let edit = self.edit.clone();
        if !edit.update(cx, |edit, cx| edit.commit(cx)) {
            return;
        }
        self.rebuild(cx);
        let next = self.next_slot(edit.read(cx).last_slot(), forward);
        edit.update(cx, |edit, cx| match next {
            Some(slot) => {
                edit.activate(slot, window, cx);
            }
            None => edit.release(cx),
        });
    }

    fn activate(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        TextSelection::clear(window, cx);
        self.edit
            .update(cx, |edit, cx| edit.activate(slot, window, cx));
    }

    fn add_child(&mut self, row_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(row_ix) else {
            return;
        };
        let parts = path_parts(&row.path);
        self.expanded.insert(row.path.clone());
        self.edit
            .update(cx, |edit, cx| edit.add_child(parts, window, cx));
    }

    fn remove_row(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(row_ix) else {
            return;
        };
        let parts = path_parts(&row.path);
        self.edit.update(cx, |edit, cx| edit.remove(parts, cx));
    }

    pub fn all_json(&self) -> Option<String> {
        if self.documents.is_empty() {
            return None;
        }
        json_list(
            self.documents
                .iter()
                .map(|document| document.clone().into_relaxed_extjson())
                .collect(),
        )
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let state = self.edit.read(cx);
        let draft = state
            .index()
            .zip(state.draft().and_then(|draft| draft.document()));
        self.rows = flatten(&self.documents, self.first_number, &self.expanded, draft);
        cx.notify();
    }

    pub fn expand_all(&mut self, cx: &mut Context<Self>) {
        let mut paths = Vec::new();
        for (index, document) in self.documents.iter().enumerate() {
            container_paths(document, &index.to_string(), &mut paths);
        }
        self.expanded = paths.into_iter().collect();
        self.rebuild(cx);
    }

    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded.clear();
        self.rebuild(cx);
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection.selected = (0..self.documents.len()).collect();
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selection = Selection::default();
        cx.notify();
    }

    fn root_row(&self, document: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.document == document && row.depth == 0)
    }

    pub fn move_selection(&mut self, down: bool, extend: bool, cx: &mut Context<Self>) {
        let Some(document) = self.selection.step(self.documents.len(), down, extend) else {
            return;
        };
        if let Some(row_ix) = self.root_row(document) {
            self.scroll.scroll_to_item(row_ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn expand_cursor(&mut self, expand: bool, cx: &mut Context<Self>) {
        let Some(row_ix) = self
            .selection
            .cursor
            .and_then(|document| self.root_row(document))
        else {
            return;
        };
        if self.rows[row_ix].expanded != expand {
            self.toggle(row_ix, cx);
        }
    }

    fn move_with_keys(&mut self, down: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        TextSelection::clear(window, cx);
        self.move_selection(down, extend, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "up" => self.move_with_keys(false, false, window, cx),
            "down" => self.move_with_keys(true, false, window, cx),
            "left" => self.expand_cursor(false, cx),
            "right" => self.expand_cursor(true, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn toggle(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(row_ix).filter(|row| row.expandable) else {
            return;
        };
        if !self.expanded.remove(&row.path) {
            self.expanded.insert(row.path.clone());
        }
        self.rebuild(cx);
    }

    fn expand_recursively(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(row_ix) else {
            return;
        };
        let mut paths = Vec::new();
        if let Some(value) = self.value_of(&row.path, cx) {
            container_paths(value, &row.path, &mut paths);
        }
        self.expanded.extend(paths);
        self.rebuild(cx);
    }

    fn collapse_recursively(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(row_ix) else {
            return;
        };
        let nested = format!("{}{SEPARATOR}", row.path);
        let path = row.path.clone();
        self.expanded
            .retain(|other| *other != path && !other.starts_with(&nested));
        self.rebuild(cx);
    }

    fn documents_json(&self, documents: &[usize]) -> Option<String> {
        let mut values = documents
            .iter()
            .filter_map(|index| self.documents.get(*index))
            .map(|document| document.clone().into_relaxed_extjson());
        if documents.len() == 1 {
            return serde_json::to_string_pretty(&values.next()?).ok();
        }
        let values: Vec<_> = values.collect();
        if values.is_empty() {
            return None;
        }
        json_list(values)
    }

    pub fn copy_text(&self) -> Option<String> {
        let documents: Vec<usize> = self.selection.selected.iter().copied().collect();
        self.documents_json(&documents)
    }

    fn on_row_down(&mut self, row_ix: usize, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.rows.get(row_ix).map(|row| row.document) else {
            return;
        };
        self.focus_handle.focus(window, cx);
        let plain = !(event.modifiers.shift || event.modifiers.platform);
        if !plain {
            GlobalState::suppress_text_selection(cx);
        }
        self.selection.click(document, event.modifiers);
        let on_text = TextSelection::is_selectable_at(event.position, window, cx);
        if plain && event.click_count == 2 && !on_text {
            self.toggle(row_ix, cx);
        }
        cx.notify();
    }

    fn on_row_menu(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let Some(document) = self.rows.get(row_ix).map(|row| row.document) else {
            return;
        };
        self.menu_row = Some(row_ix);
        if !self.selection.selected.contains(&document) {
            self.selection.only(document);
        }
        cx.notify();
    }

    fn edit_menu(&self, row: &TreeRow, menu: PopupMenu, cx: &App) -> PopupMenu {
        let state = self.edit.read(cx);
        if state.target().is_none() {
            return menu;
        }
        let edit = self.edit.clone();
        if state.index() != Some(row.document) {
            let document = row.document;
            return match self.single_selected() {
                Some(selected) if selected == document => menu
                    .item(PopupMenuItem::new("Edit Document").on_click(move |_, _, cx| {
                        edit.update(cx, |edit, cx| edit.request_start(document, cx));
                    }))
                    .separator(),
                _ => menu,
            };
        }
        let parts = path_parts(&row.path);
        let slot = Slot::Value(parts.clone());
        if row.depth == 0 || state.draft().is_none_or(|draft| draft.check(&slot).is_err()) {
            return menu;
        }
        let in_list = parts
            .split_last()
            .and_then(|(_, parent)| state.draft()?.value(parent))
            .is_some_and(|parent| matches!(parent, Bson::Array(_)));
        let set_null = {
            let edit = edit.clone();
            PopupMenuItem::new("Set to Null").on_click(move |_, _, cx| {
                edit.update(cx, |edit, cx| edit.set_null(slot.clone(), cx));
            })
        };
        let remove = PopupMenuItem::new(if in_list { "Remove Item" } else { "Remove Field" }).on_click(
            move |_, _, cx| {
                edit.update(cx, |edit, cx| edit.remove(parts.clone(), cx));
            },
        );
        menu.item(set_null).item(remove).separator()
    }

    fn build_menu(&self, menu: PopupMenu, view: &Entity<Self>, cx: &App) -> PopupMenu {
        let Some((row_ix, row)) = self
            .menu_row
            .and_then(|row_ix| Some((row_ix, self.rows.get(row_ix)?)))
        else {
            return menu;
        };
        let menu = self.edit_menu(row, menu, cx);
        let act = |label: &'static str, action: fn(&mut Self, usize, &mut Context<Self>)| {
            let view = view.clone();
            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                view.update(cx, |this, cx| action(this, row_ix, cx));
            })
        };
        let copy = |label: String, text: String| {
            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            })
        };
        let mut menu = menu;
        if row.expandable {
            menu = menu
                .item(act("Expand Recursively", Self::expand_recursively))
                .item(act("Collapse Recursively", Self::collapse_recursively))
                .separator();
        }
        if row.depth > 0 {
            if let Some(value) = self.value_of(&row.path, cx) {
                menu = menu.item(copy("Copy Value".into(), value_text(value)));
            }
            menu = menu.item(copy("Copy Field Path".into(), field_path(&row.path)));
        }
        let documents: Vec<usize> = self.selection.selected.iter().copied().collect();
        match self.documents_json(&documents) {
            Some(json) => menu.item(copy(copy_label(documents.len(), "Document"), json)),
            None => menu,
        }
    }

    fn value_color(kind: ValueKind, cx: &App) -> Hsla {
        let theme = cx.theme();
        match kind {
            ValueKind::Container => theme.muted_foreground,
            ValueKind::Text => theme.green,
            ValueKind::Number => theme.blue,
            ValueKind::Keyword => theme.magenta,
            ValueKind::Special => theme.yellow,
        }
    }

    fn render_chevron(&self, row_ix: usize, cx: &Context<Self>) -> Stateful<Div> {
        let row = &self.rows[row_ix];
        let muted = cx.theme().muted_foreground;
        div()
            .id(("doc-chevron", row_ix))
            .w(px(INDENT))
            .h_full()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .when(row.expandable, |this| {
                let icon = if row.expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                this.cursor_pointer()
                    .child(Icon::new(icon).xsmall().text_color(muted))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let expanded = this.rows.get(row_ix).is_some_and(|row| row.expanded);
                            match (event.modifiers.alt, expanded) {
                                (true, true) => this.collapse_recursively(row_ix, cx),
                                (true, false) => this.expand_recursively(row_ix, cx),
                                (false, _) => this.toggle(row_ix, cx),
                            }
                        }),
                    )
            })
    }

    fn render_frame(&self, row_ix: usize, cx: &Context<Self>) -> Stateful<Div> {
        let row = &self.rows[row_ix];
        let theme = cx.theme();
        h_flex()
            .id(ElementId::Name(format!("doc-row-{}", row.path).into()))
            .w_full()
            .h(px(ROW_HEIGHT))
            .pl(px(6. + INDENT * row.depth as f32))
            .pr_3()
            .gap_1()
            .when(row.depth == 0 && row_ix > 0, |this| {
                this.border_t_1().border_color(theme.border)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.on_row_down(row_ix, event, window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| this.on_row_menu(row_ix, cx)),
            )
            .child(self.render_chevron(row_ix, cx))
    }

    fn render_row(&self, row_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[row_ix];
        if Some(row.document) == self.edit_index {
            return self.render_edit_row(row_ix, cx);
        }
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let selected = self.selection.selected.contains(&row.document);
        let key_color = if row.depth == 0 { muted } else { theme.foreground };
        let (text, value_start) = row_text(row);
        let color = |color| HighlightStyle {
            color: Some(color),
            ..Default::default()
        };
        let highlights = [
            (0..value_start, color(key_color)),
            (value_start..text.len(), color(Self::value_color(row.kind, cx))),
        ];
        self.render_frame(row_ix, cx)
            .map(|this| {
                if selected {
                    this.bg(theme.tokens.table_active)
                } else {
                    this.hover(|this| this.bg(theme.tokens.table_hover))
                }
            })
            .child(
                h_flex().flex_1().min_w_0().overflow_hidden().child(
                    div().flex_shrink_0().whitespace_nowrap().child(
                        SelectableText::new("text", text)
                            .document_order(row_ix as u64)
                            .highlights(highlights),
                    ),
                ),
            )
            .into_any_element()
    }

    fn render_field_input(&self, input: &Entity<InputState>, cx: &Context<Self>) -> Div {
        field_editor(input, &self.edit)
            .on_action(cx.listener(|this, _: &IndentInline, window, cx| {
                this.step_input(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                this.step_input(false, window, cx)
            }))
    }

    fn render_type_button(&self, row_ix: usize, parts: &[String], current: ValueType) -> impl IntoElement + use<> {
        let edit = self.edit.clone();
        let parts = parts.to_vec();
        Button::new(("value-type", row_ix))
            .ghost()
            .xsmall()
            .label(current.label())
            .tooltip("Change the type of the value")
            .dropdown_menu(move |menu, _, _| {
                ValueType::CHOICES.into_iter().fold(menu, |menu, choice| {
                    let (edit, parts) = (edit.clone(), parts.clone());
                    menu.item(
                        PopupMenuItem::new(choice.label())
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                edit.update(cx, |edit, cx| edit.set_type(parts.clone(), choice, cx));
                            }),
                    )
                })
            })
    }

    fn render_edit_row(&self, row_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[row_ix];
        let state = self.edit.read(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let parts = path_parts(&row.path);
        let is_root = row.depth == 0;
        let value = state.draft().and_then(|draft| draft.value(&parts));
        let value_type = value.map(ValueType::of);
        let parent = parts
            .split_last()
            .and_then(|(_, parent)| state.draft()?.value(parent));
        let in_list = matches!(parent, Some(Bson::Array(_)));
        let is_list = value_type == Some(ValueType::Array);
        let key_slot = Slot::Key(parts.clone());
        let value_slot = Slot::Value(parts.clone());
        let locked = is_root || state.draft().is_none_or(|draft| draft.check(&value_slot).is_err());
        let can_rename = !locked && !in_list;
        let can_edit = !locked && row.kind != ValueKind::Container;
        let activate = |slot: Slot| {
            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.activate(slot.clone(), window, cx);
            })
        };
        let key = match state.input_for(&key_slot) {
            Some(input) => self
                .render_field_input(&input, cx)
                .w(px(KEY_INPUT_WIDTH))
                .flex_shrink_0()
                .into_any_element(),
            None => div()
                .id(("doc-key", row_ix))
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_color(if is_root || in_list { muted } else { theme.foreground })
                .when(can_rename, |this| {
                    this.cursor_text()
                        .on_mouse_down(MouseButton::Left, activate(key_slot))
                })
                .child(if is_root {
                    SharedString::from(format!("#{}", row.key))
                } else {
                    row.key.clone()
                })
                .into_any_element(),
        };
        let value = match state.input_for(&value_slot) {
            Some(input) => self
                .render_field_input(&input, cx)
                .flex_1()
                .min_w_0()
                .into_any_element(),
            None => h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(
                    div()
                        .id(("doc-value", row_ix))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .rounded_sm()
                        .text_color(Self::value_color(row.kind, cx))
                        .when(!is_root && state.is_changed(&value_slot), |this| {
                            this.bg(theme.warning.opacity(0.28))
                        })
                        .when(can_edit, |this| {
                            this.cursor_text()
                                .on_mouse_down(MouseButton::Left, activate(value_slot))
                        })
                        .child(row.value.clone()),
                )
                .into_any_element(),
        };
        let add_button = |tooltip: &'static str| {
            Button::new(("add-child", row_ix))
                .ghost()
                .xsmall()
                .icon(Lucide::Plus)
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _, window, cx| this.add_child(row_ix, window, cx)))
        };
        let controls = h_flex()
            .flex_shrink_0()
            .gap_1()
            .when(is_root, |this| this.child(add_button("Add a field")))
            .when(!locked, |this| {
                this.children(value_type.map(|current| self.render_type_button(row_ix, &parts, current)))
                    .when(row.kind == ValueKind::Container, |this| {
                        this.child(add_button(if is_list { "Add an item" } else { "Add a field" }))
                    })
                    .child(
                        Button::new(("remove-value", row_ix))
                            .ghost()
                            .xsmall()
                            .icon(Lucide::X)
                            .tooltip(if in_list { "Remove the item" } else { "Remove the field" })
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_row(row_ix, cx))),
                    )
            });
        self.render_frame(row_ix, cx)
            .bg(theme.info.opacity(0.14))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .child(key)
                    .when(!is_root, |this| this.child(div().text_color(muted).child(":"))),
            )
            .child(value)
            .child(controls)
            .into_any_element()
    }
}

impl Focusable for DocTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DocTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        div()
            .id("doc-tree")
            .key_context(TREE_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, _: &ExtendSelectionUp, window, cx| {
                this.move_with_keys(false, true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionDown, window, cx| {
                this.move_with_keys(true, true, window, cx)
            }))
            .relative()
            .size_full()
            .vertical_scrollbar(&self.scroll)
            .context_menu(move |menu, _, cx| view.read(cx).build_menu(menu, &view, cx))
            .child(
                div()
                    .size_full()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(12.))
                    .child(
                        uniform_list(
                            "doc-tree-rows",
                            self.rows.len(),
                            cx.processor(|this, range: Range<usize>, _, cx| {
                                range
                                    .map(|row_ix| this.render_row(row_ix, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    fn documents() -> Vec<Bson> {
        vec![
            Bson::Document(doc! {
                "_id": 7,
                "status": "PAID",
                "customer": { "name": "Ana", "address": { "city": "Bandung" } },
                "items": [{ "sku": "A-1", "qty": 2 }, { "sku": "B-2", "qty": 1 }],
                "tags": [],
            }),
            Bson::Document(doc! { "name": "no id" }),
        ]
    }

    fn labels(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .map(|row| format!("{}{} = {}", "  ".repeat(row.depth), row.key, row.value))
            .collect()
    }

    fn path(parts: &[&str]) -> String {
        parts.join(&SEPARATOR.to_string())
    }

    #[test]
    fn shows_only_the_document_rows_when_all_are_collapsed() {
        let rows = flatten(&documents(), 51, &HashSet::new(), None);
        assert_eq!(labels(&rows), ["51 = _id: 7 · 5 fields", "52 = 1 field"]);
        assert!(rows.iter().all(|row| row.expandable && !row.expanded));
    }

    #[test]
    fn a_new_result_shows_the_fields_of_the_first_document_only() {
        let rows = flatten(&documents(), 1, &first_document_open(&documents()), None);
        assert_eq!(
            labels(&rows),
            [
                "1 = _id: 7 · 5 fields",
                "  _id = 7",
                "  status = \"PAID\"",
                "  customer = { 2 fields }",
                "  items = [ 2 items ]",
                "  tags = [ 0 items ]",
                "2 = 1 field",
            ]
        );
        assert!(first_document_open(&[]).is_empty());
    }

    #[test]
    fn shows_the_fields_of_an_expanded_document() {
        let expanded = HashSet::from(["0".to_string(), path(&["0", "customer"])]);
        let rows = flatten(&documents(), 1, &expanded, None);
        assert_eq!(
            labels(&rows),
            [
                "1 = _id: 7 · 5 fields",
                "  _id = 7",
                "  status = \"PAID\"",
                "  customer = { 2 fields }",
                "    name = \"Ana\"",
                "    address = { 1 field }",
                "  items = [ 2 items ]",
                "  tags = [ 0 items ]",
                "2 = 1 field",
            ]
        );
        let tags = rows.iter().find(|row| row.key == "tags").unwrap();
        assert!(!tags.expandable);
        assert_eq!(rows[2].kind, ValueKind::Text);
        assert_eq!(rows[1].kind, ValueKind::Number);
    }

    #[test]
    fn finds_all_containers_for_a_recursive_expansion() {
        let documents = documents();
        let mut paths = Vec::new();
        container_paths(&documents[0], "0", &mut paths);
        assert_eq!(
            paths,
            [
                "0".to_string(),
                path(&["0", "customer"]),
                path(&["0", "customer", "address"]),
                path(&["0", "items"]),
                path(&["0", "items", "0"]),
                path(&["0", "items", "1"]),
                path(&["0", "tags"]),
            ]
        );
        let rows = flatten(&documents, 1, &paths.into_iter().collect(), None);
        assert_eq!(rows.len(), 16);
        assert_eq!(rows.iter().map(|row| row.depth).max(), Some(3));
    }

    #[test]
    fn resolves_a_value_and_a_field_path() {
        let documents = documents();
        let sku = path(&["0", "items", "1", "sku"]);
        assert_eq!(resolve(&documents, &sku), Some(&Bson::String("B-2".into())));
        assert_eq!(field_path(&sku), "items.1.sku");
        assert_eq!(resolve(&documents, &path(&["0", "items", "5"])), None);
        assert_eq!(resolve(&documents, &path(&["9"])), None);
        assert_eq!(value_text(&Bson::String("B-2".into())), "B-2");
        assert_eq!(value_text(&Bson::Int32(4)), "4");
    }

    #[test]
    fn previews_the_special_types() {
        let id = mongodb::bson::oid::ObjectId::parse_str("65f0c0a1b2c3d4e5f6a7b8c9").unwrap();
        assert_eq!(preview(&Bson::ObjectId(id)).0, "ObjectId(\"65f0c0a1b2c3d4e5f6a7b8c9\")");
        assert_eq!(preview(&Bson::Null), ("null".to_string(), ValueKind::Keyword));
        assert_eq!(preview(&Bson::Boolean(true)).0, "true");
        let long = preview(&Bson::String("x".repeat(500))).0;
        assert_eq!(long.chars().count(), MAX_TEXT_CHARS + 1);
        assert!(long.ends_with('…'));
        let date = mongodb::bson::DateTime::from_millis(0);
        assert_eq!(preview(&Bson::DateTime(date)).0, "ISODate(\"1970-01-01T00:00:00Z\")");
    }

    #[test]
    fn a_row_is_one_text_with_the_key_before_the_value() {
        let rows = flatten(&documents(), 1, &HashSet::from(["0".to_string()]), None);
        let texts: Vec<(String, usize)> = rows.iter().map(row_text).collect();
        assert_eq!(texts[0], ("#1 _id: 7 · 5 fields".to_string(), 3));
        assert_eq!(texts[2], ("status: \"PAID\"".to_string(), 8));
        assert_eq!(&texts[2].0[texts[2].1..], "\"PAID\"");
    }

    #[test]
    fn arrow_keys_move_and_extend_the_selection() {
        let mut selection = Selection::default();
        assert_eq!(selection.step(4, true, false), Some(0));
        assert_eq!(selection.step(4, true, true), Some(1));
        assert_eq!(selection.step(4, true, true), Some(2));
        assert_eq!(selection.selected, BTreeSet::from([0, 1, 2]));
        assert_eq!(selection.step(4, false, true), Some(1));
        assert_eq!(selection.selected, BTreeSet::from([0, 1]));
        assert_eq!(selection.step(4, false, true), Some(0));
        assert_eq!(selection.step(4, false, true), Some(0));
        assert_eq!(selection.selected, BTreeSet::from([0]));
        assert_eq!(selection.step(4, true, false), Some(1));
        assert_eq!(selection.selected, BTreeSet::from([1]));
        assert_eq!(selection.step(4, false, false), Some(0));
        assert_eq!(selection.selected, BTreeSet::from([0]));
        assert_eq!(Selection::default().step(4, false, false), Some(3));
        assert_eq!(Selection::default().step(0, true, false), None);
    }

    #[test]
    fn a_shift_arrow_extends_from_a_clicked_document() {
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let mut selection = Selection::default();
        selection.click(2, Modifiers::default());
        assert_eq!(selection.step(5, false, true), Some(1));
        assert_eq!(selection.selected, BTreeSet::from([1, 2]));
        assert_eq!(selection.step(5, true, true), Some(2));
        assert_eq!(selection.step(5, true, true), Some(3));
        assert_eq!(selection.selected, BTreeSet::from([2, 3]));
        selection.click(0, shift);
        assert_eq!(selection.selected, BTreeSet::from([0, 1, 2]));
        assert_eq!(selection.step(5, true, true), Some(1));
        assert_eq!(selection.selected, BTreeSet::from([1, 2]));
    }
}
