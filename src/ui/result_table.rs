use std::cmp::Ordering;

use gpui_kit::base::{GlobalState, SelectableText};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, Context, Div, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, ParentElement as _, SharedString, Stateful, Styled as _, Window, div, px,
};

use crate::db::QueryOutput;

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
    cells: Vec<Option<Cell>>,
    document: Option<String>,
    marked: bool,
}

#[derive(Default)]
pub struct ResultDelegate {
    names: Vec<SharedString>,
    columns: Vec<Column>,
    rows: Vec<Row>,
    anchor: Option<usize>,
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
    pub fn set_output(&mut self, output: QueryOutput) {
        let mut documents = output.documents.into_iter();
        self.rows = output
            .rows
            .into_iter()
            .map(|cells| Row {
                cells: cells.into_iter().map(|cell| cell.map(Cell::new)).collect(),
                document: documents.next(),
                marked: false,
            })
            .collect();
        self.anchor = None;
        self.names = output.columns.into_iter().map(SharedString::from).collect();
        self.columns = self
            .names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                Column::new(format!("column-{index}"), name.clone())
                    .width(px(self.column_width(index, name)))
                    .sortable()
            })
            .collect();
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

    fn row_value(&self, row_ix: usize) -> Option<serde_json::Value> {
        let row = self.rows.get(row_ix)?;
        if let Some(document) = &row.document {
            return serde_json::from_str(document).ok();
        }
        let mut object = serde_json::Map::new();
        for (name, cell) in self.names.iter().zip(&row.cells) {
            let value = match cell {
                Some(cell) => serde_json::Value::String(cell.value.to_string()),
                None => serde_json::Value::Null,
            };
            object.insert(name.to_string(), value);
        }
        Some(serde_json::Value::Object(object))
    }

    pub fn row_json(&self, row_ix: usize) -> Option<String> {
        let row = self.rows.get(row_ix)?;
        if let Some(document) = &row.document {
            return Some(document.clone());
        }
        serde_json::to_string_pretty(&self.row_value(row_ix)?).ok()
    }

    pub fn rows_json(&self, rows: &[usize]) -> Option<String> {
        match rows {
            [] => None,
            [row_ix] => self.row_json(*row_ix),
            rows => json_list(rows.iter().filter_map(|row_ix| self.row_value(*row_ix)).collect()),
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
        div()
            .id(("row", row_ix))
            .when(marked, |row| row.bg(cx.theme().tokens.table_active))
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
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let rows = self.rows_for_menu(row_ix);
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
