use std::cmp::Ordering;

use gpui_kit::base::{GlobalState, SelectableText, TextSelection};
use gpui_kit::component::input::{IndentInline, OutdentInline};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, InteractiveElement as _, IntoElement,
    Modifiers, MouseButton, MouseDownEvent, ParentElement as _, SharedString, Stateful, Styled as _,
    Window, div, px,
};
use mongodb::bson::Document;

use crate::db::QueryOutput;
use crate::db::json_text::{indent_valid_json, is_json, json_string};
use crate::db::mongo::{cell_text, pretty_document};
use crate::ui::edit::{EditState, Slot, field_editor};

const MAX_CELL_CHARS: usize = 240;
const WIDTH_SAMPLE_ROWS: usize = 200;
const MIN_COLUMN_WIDTH: f32 = 72.;
const MAX_COLUMN_WIDTH: f32 = 440.;
const CHAR_WIDTH: f32 = 8.4;
const CELL_PADDING: f32 = 36.;

#[derive(Clone)]
struct Cell {
    value: SharedString,
    display: Option<SharedString>,
}

impl Cell {
    fn new(value: String) -> Self {
        let needs_display = value.len() > MAX_CELL_CHARS || value.contains(['\n', '\r', '\t']);
        let display = needs_display.then(|| {
            let mut text: String = value
                .chars()
                .take(MAX_CELL_CHARS)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            if value.chars().count() > MAX_CELL_CHARS {
                text.push('…');
            }
            SharedString::from(text)
        });
        Self {
            value: value.into(),
            display,
        }
    }

    fn shown(&self) -> &SharedString {
        self.display.as_ref().unwrap_or(&self.value)
    }
}

struct Row {
    source: usize,
    cells: Vec<Option<Cell>>,
    document: Option<String>,
    marked: bool,
}

#[derive(Default)]
pub struct ResultDelegate {
    names: Vec<SharedString>,
    json_columns: Vec<bool>,
    columns: Vec<Column>,
    rows: Vec<Row>,
    anchor: Option<usize>,
    edit: Option<Entity<EditState>>,
    menu_cell: Option<(usize, usize)>,
}

pub fn json_list(values: Vec<serde_json::Value>) -> Option<String> {
    serde_json::to_string_pretty(&serde_json::Value::Array(values)).ok()
}

pub fn step_row(current: Option<usize>, count: usize, down: bool) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match current {
        None if down => 0,
        None => last,
        Some(row) if down => (row + 1).min(last),
        Some(row) => row.saturating_sub(1).min(last),
    })
}

pub fn copy_label(count: usize, noun: &str) -> String {
    if count > 1 {
        format!("Copy {count} {noun}s as JSON List")
    } else {
        format!("Copy {noun} as JSON")
    }
}

impl ResultDelegate {
    pub fn new(edit: Entity<EditState>) -> Self {
        Self {
            edit: Some(edit),
            ..Self::default()
        }
    }

    pub fn set_output(&mut self, output: QueryOutput) {
        let mut documents = output.documents.into_iter();
        self.rows = output
            .rows
            .into_iter()
            .enumerate()
            .map(|(source, cells)| Row {
                source,
                cells: cells.into_iter().map(|cell| cell.map(Cell::new)).collect(),
                document: documents.next(),
                marked: false,
            })
            .collect();
        self.anchor = None;
        self.menu_cell = None;
        self.names = output.columns.into_iter().map(SharedString::from).collect();
        self.json_columns = output.json_columns;
        self.columns = (0..self.names.len()).map(|index| self.new_column(index)).collect();
    }

    fn new_column(&self, index: usize) -> Column {
        let name = &self.names[index];
        Column::new(format!("column-{index}"), name.clone())
            .width(px(self.column_width(index, name)))
            .sortable()
    }

    pub fn source(&self, row_ix: usize) -> Option<usize> {
        self.rows.get(row_ix).map(|row| row.source)
    }

    pub fn row_of(&self, source: usize) -> Option<usize> {
        self.rows.iter().position(|row| row.source == source)
    }

    pub fn cells(&self, source: usize) -> Option<Vec<Option<String>>> {
        let row = &self.rows[self.row_of(source)?];
        Some(
            row.cells
                .iter()
                .map(|cell| cell.as_ref().map(|cell| cell.value.to_string()))
                .collect(),
        )
    }

    pub fn replace_cells(&mut self, source: usize, cells: Vec<Option<String>>) {
        let count = self.names.len();
        let Some(row_ix) = self.row_of(source) else {
            return;
        };
        let mut cells: Vec<Option<Cell>> = cells.into_iter().map(|cell| cell.map(Cell::new)).collect();
        cells.resize(count, None);
        self.rows[row_ix].cells = cells;
    }

    pub fn replace_document(&mut self, source: usize, document: &Document) -> bool {
        let Some(row_ix) = self.row_of(source) else {
            return false;
        };
        let known = self.names.len();
        for key in document.keys() {
            if !self.names.iter().any(|name| name.as_ref() == key.as_str()) {
                self.names.push(key.clone().into());
            }
        }
        let count = self.names.len();
        for row in &mut self.rows {
            row.cells.resize(count, None);
        }
        let cells = self
            .names
            .iter()
            .map(|name| document.get(name.as_ref()).and_then(cell_text).map(Cell::new))
            .collect();
        let row = &mut self.rows[row_ix];
        row.cells = cells;
        row.document = Some(pretty_document(document.clone()));
        for index in known..count {
            let column = self.new_column(index);
            self.columns.push(column);
        }
        count > known
    }

    fn edit_at<'a>(&self, row_ix: usize, cx: &'a App) -> Option<(Entity<EditState>, &'a EditState)> {
        let edit = self.edit.as_ref()?;
        let state = edit.read(cx);
        let index = state.index()?;
        (self.source(row_ix) == Some(index)).then(|| (edit.clone(), state))
    }

    fn slot(&self, col_ix: usize, state: &EditState) -> Option<Slot> {
        let name = self.names.get(col_ix)?;
        Some(if state.is_document_target() {
            Slot::Value(vec![name.to_string()])
        } else {
            Slot::Cell(col_ix)
        })
    }

    fn column_of(&self, slot: &Slot) -> Option<usize> {
        match slot {
            Slot::Cell(col_ix) => Some(*col_ix),
            Slot::Value(path) | Slot::Key(path) => {
                let [name] = path.as_slice() else {
                    return None;
                };
                self.names.iter().position(|other| other.as_ref() == name.as_str())
            }
        }
    }

    fn editable_slot(&self, col_ix: usize, state: &EditState) -> Option<Slot> {
        let slot = self.slot(col_ix, state)?;
        state.draft()?.check(&slot).is_ok().then_some(slot)
    }

    pub fn shows_slot(&self, slot: &Slot) -> bool {
        !matches!(slot, Slot::Key(_)) && self.column_of(slot).is_some()
    }

    pub fn first_slot(&self, state: &EditState) -> Option<Slot> {
        (0..self.names.len()).find_map(|col_ix| self.editable_slot(col_ix, state))
    }

    fn next_slot(&self, state: &EditState, forward: bool) -> Option<(usize, Slot)> {
        let mut col_ix = state.last_slot().and_then(|slot| self.column_of(slot))?;
        loop {
            col_ix = if forward { col_ix + 1 } else { col_ix.checked_sub(1)? };
            if col_ix >= self.names.len() {
                return None;
            }
            if let Some(slot) = self.editable_slot(col_ix, state) {
                return Some((col_ix, slot));
            }
        }
    }

    fn draft_text(&self, col_ix: usize, state: &EditState) -> Option<String> {
        let draft = state.draft()?;
        match draft.row() {
            Some(cells) => cells.get(col_ix)?.clone(),
            None => draft
                .value(&[self.names.get(col_ix)?.to_string()])
                .and_then(cell_text),
        }
    }

    fn activate(table: &mut TableState<Self>, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) {
        let Some(edit) = table.delegate().edit.clone() else {
            return;
        };
        let Some(slot) = table.delegate().slot(col_ix, edit.read(cx)) else {
            return;
        };
        edit.update(cx, |edit, cx| edit.activate(slot, window, cx));
    }

    fn step_input(table: &mut TableState<Self>, forward: bool, window: &mut Window, cx: &mut Context<TableState<Self>>) {
        let Some(edit) = table.delegate().edit.clone() else {
            return;
        };
        if !edit.update(cx, |edit, cx| edit.commit(cx)) {
            return;
        }
        match table.delegate().next_slot(edit.read(cx), forward) {
            Some((col_ix, slot)) => {
                edit.update(cx, |edit, cx| edit.activate(slot, window, cx));
                table.scroll_to_col(col_ix, cx);
            }
            None => edit.update(cx, |edit, cx| edit.release(cx)),
        }
    }

    fn render_edit_cell(
        &self,
        row_ix: usize,
        col_ix: usize,
        edit: Entity<EditState>,
        state: &EditState,
        cx: &Context<TableState<Self>>,
    ) -> AnyElement {
        let slot = self.slot(col_ix, state);
        if let Some(input) = slot.as_ref().and_then(|slot| state.input_for(slot)) {
            return field_editor(&input, &edit)
                .size_full()
                .on_action(cx.listener(|table, _: &IndentInline, window, cx| {
                    Self::step_input(table, true, window, cx)
                }))
                .on_action(cx.listener(|table, _: &OutdentInline, window, cx| {
                    Self::step_input(table, false, window, cx)
                }))
                .into_any_element();
        }
        let text = self.draft_text(col_ix, state).map(|text| Cell::new(text).shown().clone());
        let changed = slot.as_ref().is_some_and(|slot| state.is_changed(slot));
        let editable = self.editable_slot(col_ix, state).is_some();
        div()
            .id(("edit-cell", col_ix))
            .size_full()
            .flex()
            .items_center()
            .overflow_hidden()
            .rounded_sm()
            .when(editable, |this| this.cursor_text())
            .when(changed, |this| this.bg(cx.theme().warning.opacity(0.28)))
            .when(text.is_none(), |this| {
                this.text_color(cx.theme().muted_foreground.opacity(0.7))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    TextSelection::clear(window, cx);
                    Self::activate(table, col_ix, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, _: &MouseDownEvent, _, _| {
                    table.delegate_mut().menu_cell = Some((row_ix, col_ix));
                }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .child(text.unwrap_or_else(|| SharedString::new_static("NULL"))),
            )
            .into_any_element()
    }

    pub fn clear(&mut self) {
        self.names.clear();
        self.columns.clear();
        self.rows.clear();
        self.anchor = None;
    }

    pub fn is_marked(&self, row_ix: usize) -> bool {
        self.rows.get(row_ix).is_some_and(|row| row.marked)
    }

    pub fn marked_rows(&self) -> Vec<usize> {
        (0..self.rows.len())
            .filter(|row_ix| self.rows[*row_ix].marked)
            .collect()
    }

    pub fn marked_count(&self) -> usize {
        self.rows.iter().filter(|row| row.marked).count()
    }

    pub fn clear_marks(&mut self) {
        for row in &mut self.rows {
            row.marked = false;
        }
        self.anchor = None;
    }

    pub fn mark_only(&mut self, row_ix: usize) {
        for (index, row) in self.rows.iter_mut().enumerate() {
            row.marked = index == row_ix;
        }
        self.anchor = Some(row_ix);
    }

    pub fn mark_all(&mut self) {
        for row in &mut self.rows {
            row.marked = true;
        }
    }

    fn toggle_mark(&mut self, row_ix: usize) {
        if let Some(row) = self.rows.get_mut(row_ix) {
            row.marked = !row.marked;
            self.anchor = Some(row_ix);
        }
    }

    fn mark_range(&mut self, row_ix: usize) {
        let anchor = self.anchor.unwrap_or(row_ix);
        let range = anchor.min(row_ix)..=anchor.max(row_ix);
        for (index, row) in self.rows.iter_mut().enumerate() {
            row.marked = range.contains(&index);
        }
        self.anchor = Some(anchor);
    }

    pub fn extend_marks(&mut self, cursor: Option<usize>, down: bool) -> Option<usize> {
        let start = cursor.or(self.anchor);
        let target = step_row(start, self.rows.len(), down)?;
        if self.anchor.is_none() {
            self.anchor = start;
        }
        self.mark_range(target);
        Some(target)
    }

    pub fn click_row(&mut self, row_ix: usize, modifiers: Modifiers) {
        if row_ix >= self.rows.len() {
            return;
        }
        if modifiers.shift {
            self.mark_range(row_ix);
        } else if modifiers.platform {
            self.toggle_mark(row_ix);
        } else {
            self.mark_only(row_ix);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    fn column_width(&self, index: usize, name: &str) -> f32 {
        let widest = self
            .rows
            .iter()
            .take(WIDTH_SAMPLE_ROWS)
            .filter_map(|row| row.cells.get(index)?.as_ref())
            .map(|cell| cell.shown().chars().count())
            .max()
            .unwrap_or(4)
            .max(name.chars().count() + 3);
        (widest as f32 * CHAR_WIDTH + CELL_PADDING).clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH)
    }

    fn cell_json(&self, index: usize, cell: &Cell) -> String {
        let has_json_type = self.json_columns.get(index).copied().unwrap_or(false);
        if has_json_type && is_json(&cell.value) {
            cell.value.to_string()
        } else {
            json_string(&cell.value)
        }
    }

    fn row_object(&self, row: &Row) -> String {
        let mut fields: Vec<(&str, String)> = Vec::new();
        for (index, (name, cell)) in self.names.iter().zip(&row.cells).enumerate() {
            let value = match cell {
                Some(cell) => self.cell_json(index, cell),
                None => "null".to_string(),
            };
            match fields.iter_mut().find(|(known, _)| *known == name.as_ref()) {
                Some(field) => field.1 = value,
                None => fields.push((name.as_ref(), value)),
            }
        }
        let fields: Vec<String> = fields
            .into_iter()
            .map(|(name, value)| format!("{}:{value}", json_string(name)))
            .collect();
        format!("{{{}}}", fields.join(","))
    }

    fn document_value(&self, row_ix: usize) -> Option<serde_json::Value> {
        serde_json::from_str(self.rows.get(row_ix)?.document.as_ref()?).ok()
    }

    pub fn row_json(&self, row_ix: usize) -> Option<String> {
        let row = self.rows.get(row_ix)?;
        Some(match &row.document {
            Some(document) => document.clone(),
            None => indent_valid_json(&self.row_object(row)),
        })
    }

    pub fn rows_json(&self, rows: &[usize]) -> Option<String> {
        let has_documents = rows
            .iter()
            .any(|row_ix| self.rows.get(*row_ix).is_some_and(|row| row.document.is_some()));
        match rows {
            [] => None,
            [row_ix] => self.row_json(*row_ix),
            rows if has_documents => json_list(rows.iter().filter_map(|row_ix| self.document_value(*row_ix)).collect()),
            rows => {
                let objects: Vec<String> = rows
                    .iter()
                    .filter_map(|row_ix| self.rows.get(*row_ix))
                    .map(|row| self.row_object(row))
                    .collect();
                Some(indent_valid_json(&format!("[{}]", objects.join(","))))
            }
        }
    }

    fn edit_menu(&mut self, row_ix: usize, count: usize, menu: PopupMenu, cx: &App) -> PopupMenu {
        let cell = self.menu_cell.take().filter(|(row, _)| *row == row_ix);
        let (Some(edit), Some(source)) = (self.edit.clone(), self.source(row_ix)) else {
            return menu;
        };
        let state = edit.read(cx);
        if state.target().is_none() || count != 1 {
            return menu;
        }
        let documents = state.is_document_target();
        if state.index() != Some(source) {
            let label = if documents { "Edit Document" } else { "Edit Row" };
            return menu
                .item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    edit.update(cx, |edit, cx| edit.request_start(source, cx));
                }))
                .separator();
        }
        let Some(slot) = cell.and_then(|(_, col_ix)| self.editable_slot(col_ix, state)) else {
            return menu;
        };
        let set_null = {
            let (edit, slot) = (edit.clone(), slot.clone());
            PopupMenuItem::new(if documents { "Set to Null" } else { "Set to NULL" }).on_click(move |_, _, cx| {
                edit.update(cx, |edit, cx| edit.set_null(slot.clone(), cx));
            })
        };
        let menu = menu.item(set_null);
        match slot {
            Slot::Value(path) if state.draft().is_some_and(|draft| draft.value(&path).is_some()) => menu
                .item(PopupMenuItem::new("Remove Field").on_click(move |_, _, cx| {
                    edit.update(cx, |edit, cx| edit.remove(path.clone(), cx));
                }))
                .separator(),
            _ => menu.separator(),
        }
    }

    fn rows_for_menu(&self, row_ix: usize) -> Vec<usize> {
        if self.is_marked(row_ix) {
            self.marked_rows()
        } else {
            vec![row_ix]
        }
    }

    fn compare(left: Option<&Cell>, right: Option<&Cell>) -> Ordering {
        match (left, right) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(left), Some(right)) => {
                match (left.value.parse::<f64>(), right.value.parse::<f64>()) {
                    (Ok(left), Ok(right)) => left.partial_cmp(&right).unwrap_or(Ordering::Equal),
                    _ => left.value.cmp(&right.value),
                }
            }
        }
    }
}

impl TableDelegate for ResultDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let cell = |row: &Row| row.cells.get(col_ix).and_then(|cell| cell.as_ref()).cloned();
        match sort {
            ColumnSort::Ascending => self
                .rows
                .sort_by(|a, b| Self::compare(cell(a).as_ref(), cell(b).as_ref())),
            ColumnSort::Descending => self
                .rows
                .sort_by(|a, b| Self::compare(cell(b).as_ref(), cell(a).as_ref())),
            ColumnSort::Default => {}
        }
        self.anchor = None;
        cx.notify();
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let marked = self.is_marked(row_ix);
        let editing = self.edit_at(row_ix, cx).is_some();
        div()
            .id(("row", row_ix))
            .when(marked, |row| row.bg(cx.theme().tokens.table_active))
            .when(editing, |row| row.bg(cx.theme().info.opacity(0.16)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseDownEvent, _, cx| {
                    let plain = !(event.modifiers.shift || event.modifiers.platform);
                    if !plain {
                        GlobalState::suppress_text_selection(cx);
                    }
                    let delegate = table.delegate_mut();
                    delegate.click_row(row_ix, event.modifiers);
                    let primary = if delegate.is_marked(row_ix) {
                        Some(row_ix)
                    } else {
                        delegate.marked_rows().first().copied()
                    };
                    if !plain {
                        match primary {
                            Some(row) if table.selected_row() != Some(row) => {
                                table.set_selected_row(row, cx)
                            }
                            Some(_) => {}
                            None => table.clear_selection(cx),
                        }
                    }
                    cx.notify();
                }),
            )
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if let Some((edit, state)) = self.edit_at(row_ix, cx) {
            return self.render_edit_cell(row_ix, col_ix, edit, state, cx);
        }
        let cell = self
            .rows
            .get(row_ix)
            .and_then(|row| row.cells.get(col_ix))
            .and_then(|cell| cell.as_ref());
        let text = match cell {
            Some(cell) => cell.shown().clone(),
            None => SharedString::new_static("NULL"),
        };
        let order = row_ix * self.columns.len() + col_ix;
        div()
            .w_full()
            .flex()
            .overflow_hidden()
            .when(cell.is_none(), |this| {
                this.text_color(cx.theme().muted_foreground.opacity(0.7))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .child(SelectableText::new(("cell", order), text).document_order(order as u64)),
            )
            .into_any_element()
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let cell = self.rows.get(row_ix)?.cells.get(col_ix)?.as_ref()?;
        Some(cell.shown().clone())
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let rows = self.rows_for_menu(row_ix);
        let menu = self.edit_menu(row_ix, rows.len(), menu, cx);
        let Some(json) = self.rows_json(&rows) else {
            return menu;
        };
        menu.item(
            PopupMenuItem::new(copy_label(rows.len(), "Row")).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(json.clone()));
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delegate() -> ResultDelegate {
        let mut delegate = ResultDelegate::default();
        delegate.set_output(QueryOutput {
            columns: vec!["id".into(), "name".into()],
            rows: (1..=5)
                .map(|id| vec![Some(id.to_string()), (id != 3).then(|| format!("n{id}"))])
                .collect(),
            ..QueryOutput::default()
        });
        delegate
    }

    fn modifiers(platform: bool, shift: bool) -> Modifiers {
        Modifiers {
            platform,
            shift,
            ..Modifiers::default()
        }
    }

    #[test]
    fn a_click_marks_one_row() {
        let mut delegate = delegate();
        delegate.click_row(1, modifiers(false, false));
        delegate.click_row(3, modifiers(false, false));
        assert_eq!(delegate.marked_rows(), [3]);
        delegate.click_row(9, modifiers(false, false));
        assert_eq!(delegate.marked_rows(), [3]);
    }

    #[test]
    fn a_command_click_adds_and_removes_a_row() {
        let mut delegate = delegate();
        delegate.click_row(0, modifiers(false, false));
        delegate.click_row(2, modifiers(true, false));
        delegate.click_row(4, modifiers(true, false));
        assert_eq!(delegate.marked_rows(), [0, 2, 4]);
        delegate.click_row(2, modifiers(true, false));
        assert_eq!(delegate.marked_rows(), [0, 4]);
    }

    #[test]
    fn a_shift_click_marks_a_range_from_the_anchor() {
        let mut delegate = delegate();
        delegate.click_row(3, modifiers(false, false));
        delegate.click_row(1, modifiers(false, true));
        assert_eq!(delegate.marked_rows(), [1, 2, 3]);
        delegate.click_row(4, modifiers(false, true));
        assert_eq!(delegate.marked_rows(), [3, 4]);
    }

    #[test]
    fn shift_arrows_extend_and_shrink_the_marks() {
        let mut delegate = delegate();
        delegate.click_row(2, modifiers(false, false));
        assert_eq!(delegate.extend_marks(Some(2), true), Some(3));
        assert_eq!(delegate.extend_marks(Some(3), true), Some(4));
        assert_eq!(delegate.marked_rows(), [2, 3, 4]);
        assert_eq!(delegate.extend_marks(Some(4), true), Some(4));
        assert_eq!(delegate.marked_rows(), [2, 3, 4]);
        assert_eq!(delegate.extend_marks(Some(4), false), Some(3));
        assert_eq!(delegate.marked_rows(), [2, 3]);
        assert_eq!(delegate.extend_marks(Some(3), false), Some(2));
        assert_eq!(delegate.extend_marks(Some(2), false), Some(1));
        assert_eq!(delegate.marked_rows(), [1, 2]);
    }

    #[test]
    fn a_shift_arrow_with_no_anchor_starts_at_the_cursor_or_at_the_end() {
        let mut delegate = delegate();
        assert_eq!(delegate.extend_marks(None, true), Some(0));
        assert_eq!(delegate.marked_rows(), [0]);
        delegate.clear_marks();
        assert_eq!(delegate.extend_marks(None, false), Some(4));
        assert_eq!(delegate.marked_rows(), [4]);
        delegate.mark_only(1);
        delegate.anchor = None;
        assert_eq!(delegate.extend_marks(Some(1), true), Some(2));
        assert_eq!(delegate.marked_rows(), [1, 2]);
        assert_eq!(ResultDelegate::default().extend_marks(None, true), None);
    }

    #[test]
    fn copies_one_row_as_an_object_and_many_rows_as_a_list() {
        let mut delegate = delegate();
        delegate.click_row(2, modifiers(false, false));
        let one: serde_json::Value =
            serde_json::from_str(&delegate.rows_json(&delegate.marked_rows()).unwrap()).unwrap();
        assert_eq!(one, serde_json::json!({ "id": "3", "name": null }));
        delegate.mark_all();
        let many: serde_json::Value =
            serde_json::from_str(&delegate.rows_json(&delegate.marked_rows()).unwrap()).unwrap();
        assert_eq!(many.as_array().unwrap().len(), 5);
        assert_eq!(many[0], serde_json::json!({ "id": "1", "name": "n1" }));
        delegate.clear_marks();
        assert_eq!(delegate.rows_json(&delegate.marked_rows()), None);
    }

    #[test]
    fn shows_a_json_column_as_json_and_the_other_columns_as_text() {
        let mut delegate = ResultDelegate::default();
        let bill_key = r#"{"key": "PHONE_NUMBER", "value": "085512349999"}"#;
        delegate.set_output(QueryOutput {
            columns: vec!["id".into(), "primary_bill_key".into(), "tags".into(), "note".into()],
            rows: vec![
                vec![Some("1".into()), Some(bill_key.into()), Some("{}".into()), Some(bill_key.into())],
                vec![Some("2".into()), None, Some("[1, 2.50]".into()), Some("a \"b\"".into())],
            ],
            json_columns: vec![false, true, true, false],
            ..QueryOutput::default()
        });
        assert_eq!(
            delegate.row_json(0).unwrap(),
            [
                "{",
                "  \"id\": \"1\",",
                "  \"primary_bill_key\": {",
                "    \"key\": \"PHONE_NUMBER\",",
                "    \"value\": \"085512349999\"",
                "  },",
                "  \"tags\": {},",
                "  \"note\": \"{\\\"key\\\": \\\"PHONE_NUMBER\\\", \\\"value\\\": \\\"085512349999\\\"}\"",
                "}",
            ]
            .join("\n")
        );
        assert_eq!(
            delegate.rows_json(&[1, 0]).unwrap().lines().take(10).collect::<Vec<_>>(),
            [
                "[",
                "  {",
                "    \"id\": \"2\",",
                "    \"primary_bill_key\": null,",
                "    \"tags\": [",
                "      1,",
                "      2.50",
                "    ],",
                "    \"note\": \"a \\\"b\\\"\"",
                "  },",
            ]
        );
        delegate.replace_cells(0, vec![Some("1".into()), Some("not json".into()), None, None]);
        assert_eq!(
            delegate.row_json(0).unwrap(),
            "{\n  \"id\": \"1\",\n  \"primary_bill_key\": \"not json\",\n  \"tags\": null,\n  \"note\": null\n}"
        );
    }

    #[test]
    fn writes_a_row_with_no_json_column_like_the_pretty_printer() {
        let mut delegate = ResultDelegate::default();
        delegate.set_output(QueryOutput {
            columns: vec!["id".into(), "name".into(), "id".into()],
            rows: vec![vec![Some("1".into()), Some("line 1\nline \"2\" {x}".into()), Some("7".into())]],
            ..QueryOutput::default()
        });
        let expected = serde_json::json!({ "id": "7", "name": "line 1\nline \"2\" {x}" });
        assert_eq!(
            delegate.row_json(0).unwrap(),
            serde_json::to_string_pretty(&expected).unwrap()
        );
        assert_eq!(ResultDelegate::default().row_json(0), None);
    }

    #[test]
    fn keeps_the_document_text_of_a_mongodb_row() {
        let mut delegate = ResultDelegate::default();
        delegate.set_output(QueryOutput {
            columns: vec!["_id".into()],
            rows: vec![vec![Some("1".into())], vec![Some("2".into())]],
            documents: vec!["{\n  \"_id\": 1\n}".into(), "{\n  \"_id\": 2\n}".into()],
            ..QueryOutput::default()
        });
        assert_eq!(delegate.rows_json(&[1]).unwrap(), "{\n  \"_id\": 2\n}");
        assert_eq!(
            delegate.rows_json(&[0, 1]).unwrap(),
            "[\n  {\n    \"_id\": 1\n  },\n  {\n    \"_id\": 2\n  }\n]"
        );
        assert_eq!(copy_label(1, "Row"), "Copy Row as JSON");
        assert_eq!(copy_label(3, "Document"), "Copy 3 Documents as JSON List");
    }
}
