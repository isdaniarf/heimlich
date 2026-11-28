use std::cmp::Ordering;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window,
    div, px,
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
}

#[derive(Default)]
pub struct ResultDelegate {
    names: Vec<SharedString>,
    columns: Vec<Column>,
    rows: Vec<Row>,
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
            })
            .collect();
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

    pub fn row_json(&self, row_ix: usize) -> Option<String> {
        let row = self.rows.get(row_ix)?;
        if let Some(document) = &row.document {
            return Some(document.clone());
        }
        let mut object = serde_json::Map::new();
        for (name, cell) in self.names.iter().zip(&row.cells) {
            let value = match cell {
                Some(cell) => serde_json::Value::String(cell.value.to_string()),
                None => serde_json::Value::Null,
            };
            object.insert(name.to_string(), value);
        }
        serde_json::to_string_pretty(&serde_json::Value::Object(object)).ok()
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
        cx.notify();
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
        div()
            .w_full()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .when(cell.is_none(), |this| {
                this.text_color(cx.theme().muted_foreground.opacity(0.7))
            })
            .child(match cell {
                Some(cell) => cell.shown().clone(),
                None => SharedString::new_static("NULL"),
            })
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
        let Some(json) = self.row_json(row_ix) else {
            return menu;
        };
        menu.item(
            PopupMenuItem::new("Copy Row as JSON").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(json.clone()));
            }),
        )
    }
}
