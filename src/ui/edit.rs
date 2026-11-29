use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::{
    AppContext as _, Context, Div, Entity, EventEmitter, InteractiveElement as _, MouseButton,
    ParentElement as _, SharedString, Styled as _, Subscription, Window, div,
};
use mongodb::bson::{Bson, Document};

use crate::db::edit::{
    ID_FIELD, ValueType, add_child, changed_cells, changed_fields, convert, document_update, edit_text,
    parse_edit, remove_value, rename_key, row_update, set_value, value_at,
};

const ID_MESSAGE: &str = "You cannot change the _id field.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditTarget {
    Mongo { database: String, collection: String },
    Sql { table: String, key_columns: Vec<String> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Record {
    Document(Bson),
    Row(Vec<Option<String>>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Slot {
    Cell(usize),
    Value(Vec<String>),
    Key(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SavePlan {
    Document {
        database: String,
        collection: String,
        filter: Document,
        update: Document,
    },
    Row {
        sql: String,
    },
}

pub enum EditEvent {
    StartRequested(usize),
    InputClosed,
}

fn is_id(path: &[String]) -> bool {
    matches!(path, [name] if name == ID_FIELD)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    index: usize,
    original: Record,
    current: Record,
}

impl Draft {
    pub fn new(index: usize, record: Record) -> Self {
        Self {
            index,
            original: record.clone(),
            current: record,
        }
    }

    pub fn document(&self) -> Option<&Bson> {
        match &self.current {
            Record::Document(document) => Some(document),
            Record::Row(_) => None,
        }
    }

    pub fn row(&self) -> Option<&[Option<String>]> {
        match &self.current {
            Record::Row(cells) => Some(cells),
            Record::Document(_) => None,
        }
    }

    pub fn value(&self, path: &[String]) -> Option<&Bson> {
        value_at(self.document()?, path)
    }

    fn original_value(&self, path: &[String]) -> Option<&Bson> {
        match &self.original {
            Record::Document(document) => value_at(document, path),
            Record::Row(_) => None,
        }
    }

    pub fn change_count(&self) -> usize {
        match (&self.original, &self.current) {
            (Record::Document(Bson::Document(original)), Record::Document(Bson::Document(current))) => {
                changed_fields(original, current).len()
            }
            (Record::Row(original), Record::Row(current)) => changed_cells(original, current).len(),
            _ => 0,
        }
    }

    pub fn is_changed(&self, slot: &Slot) -> bool {
        match (slot, &self.original, &self.current) {
            (Slot::Cell(column), Record::Row(original), Record::Row(current)) => {
                original.get(*column) != current.get(*column)
            }
            (Slot::Value(path) | Slot::Key(path), ..) => self.original_value(path) != self.value(path),
            _ => false,
        }
    }

    pub fn check(&self, slot: &Slot) -> Result<(), String> {
        const NOT_HERE: &str = "This value is not in the record.";
        match (slot, &self.current) {
            (Slot::Cell(column), Record::Row(cells)) if *column < cells.len() => Ok(()),
            (Slot::Value(path) | Slot::Key(path), Record::Document(_)) if is_id(path) => {
                Err(ID_MESSAGE.to_string())
            }
            (Slot::Value(path), Record::Document(_)) => {
                if self.value(path).is_some() || path.len() == 1 {
                    Ok(())
                } else {
                    Err(NOT_HERE.to_string())
                }
            }
            (Slot::Key(path), Record::Document(root)) => {
                let parent = path.split_last().and_then(|(_, parent)| value_at(root, parent));
                match (self.value(path), parent) {
                    (Some(_), Some(Bson::Document(_))) => Ok(()),
                    (Some(_), _) => Err("A list item has no field name.".to_string()),
                    _ => Err(NOT_HERE.to_string()),
                }
            }
            _ => Err(NOT_HERE.to_string()),
        }
    }

    pub fn initial_text(&self, slot: &Slot) -> String {
        match slot {
            Slot::Cell(column) => self
                .row()
                .and_then(|cells| cells.get(*column)?.clone())
                .unwrap_or_default(),
            Slot::Value(path) => self.value(path).map(edit_text).unwrap_or_default(),
            Slot::Key(path) => path.last().cloned().unwrap_or_default(),
        }
    }

    pub fn apply(&mut self, slot: &Slot, text: &str) -> Result<Slot, String> {
        self.check(slot)?;
        if text == self.initial_text(slot) {
            return Ok(slot.clone());
        }
        match (slot, &mut self.current) {
            (Slot::Cell(column), Record::Row(cells)) => {
                cells[*column] = Some(text.to_string());
                Ok(slot.clone())
            }
            (Slot::Value(path), Record::Document(root)) => {
                let value = parse_edit(value_at(root, path), text)?;
                set_value(root, path, value);
                Ok(slot.clone())
            }
            (Slot::Key(path), Record::Document(root)) => rename_key(root, path, text.trim()).map(Slot::Key),
            _ => Ok(slot.clone()),
        }
    }

    pub fn set_null(&mut self, slot: &Slot) -> Result<(), String> {
        self.check(slot)?;
        match (slot, &mut self.current) {
            (Slot::Cell(column), Record::Row(cells)) => cells[*column] = None,
            (Slot::Value(path), Record::Document(root)) => {
                set_value(root, path, Bson::Null);
            }
            _ => {}
        }
        Ok(())
    }

    pub fn remove(&mut self, path: &[String]) -> Result<(), String> {
        if is_id(path) {
            return Err(ID_MESSAGE.to_string());
        }
        if let Record::Document(root) = &mut self.current {
            remove_value(root, path);
        }
        Ok(())
    }

    pub fn set_type(&mut self, path: &[String], value_type: ValueType) -> Result<(), String> {
        if is_id(path) {
            return Err(ID_MESSAGE.to_string());
        }
        if let Record::Document(root) = &mut self.current
            && let Some(value) = value_at(root, path)
        {
            let converted = convert(value, value_type);
            set_value(root, path, converted);
        }
        Ok(())
    }

    pub fn add_child(&mut self, parent: &[String]) -> Option<Vec<String>> {
        match &mut self.current {
            Record::Document(root) => add_child(root, parent),
            Record::Row(_) => None,
        }
    }

    pub fn save_plan(&self, target: &EditTarget, columns: &[String]) -> Result<Option<SavePlan>, String> {
        match (target, &self.original, &self.current) {
            (
                EditTarget::Mongo {
                    database,
                    collection,
                },
                Record::Document(Bson::Document(original)),
                Record::Document(Bson::Document(current)),
            ) => Ok(document_update(original, current)?.map(|plan| SavePlan::Document {
                database: database.clone(),
                collection: collection.clone(),
                filter: plan.filter,
                update: plan.update,
            })),
            (EditTarget::Sql { table, key_columns }, Record::Row(original), Record::Row(current)) => {
                Ok(row_update(table, columns, key_columns, original, current)?.map(|sql| SavePlan::Row { sql }))
            }
            _ => Err("Heimlich cannot save this record.".to_string()),
        }
    }

    fn label(&self, target: Option<&EditTarget>, columns: &[String]) -> String {
        match (&self.original, target) {
            (Record::Document(document), _) => match value_at(document, &[ID_FIELD.to_string()]) {
                Some(id) => format!("_id {}", edit_text(id)),
                None => "document".to_string(),
            },
            (Record::Row(cells), Some(EditTarget::Sql { key_columns, .. })) => key_columns
                .iter()
                .filter_map(|key| {
                    let index = columns.iter().position(|column| column == key)?;
                    Some(format!("{key} = {}", cells.get(index)?.as_deref().unwrap_or("NULL")))
                })
                .collect::<Vec<_>>()
                .join(", "),
            _ => "record".to_string(),
        }
    }
}

pub fn field_editor(input: &Entity<InputState>, edit: &Entity<EditState>) -> Div {
    let edit = edit.clone();
    div()
        .key_context("FieldEditor")
        .flex()
        .items_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_action(move |_: &Escape, _, cx| edit.update(cx, |edit, cx| edit.cancel_input(cx)))
        .on_action(|_: &MoveUp, _, _| {})
        .on_action(|_: &MoveDown, _, _| {})
        .child(Input::new(input).xsmall())
}

struct ActiveInput {
    slot: Slot,
    input: Entity<InputState>,
    _subscription: Subscription,
}

#[derive(Default)]
pub struct EditState {
    target: Option<EditTarget>,
    columns: Vec<String>,
    draft: Option<Draft>,
    active: Option<ActiveInput>,
    last: Option<Slot>,
    error: Option<SharedString>,
    saving: bool,
}

impl EventEmitter<EditEvent> for EditState {}

impl EditState {
    pub fn set_target(&mut self, target: Option<EditTarget>, columns: Vec<String>, cx: &mut Context<Self>) {
        self.target = target;
        self.columns = columns;
        self.close(cx);
    }

    pub fn target(&self) -> Option<&EditTarget> {
        self.target.as_ref()
    }

    pub fn is_document_target(&self) -> bool {
        matches!(self.target, Some(EditTarget::Mongo { .. }))
    }

    pub fn draft(&self) -> Option<&Draft> {
        self.draft.as_ref()
    }

    pub fn index(&self) -> Option<usize> {
        self.draft.as_ref().map(|draft| draft.index)
    }

    pub fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    pub fn is_dirty(&self) -> bool {
        self.draft.as_ref().is_some_and(|draft| draft.change_count() > 0)
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    pub fn has_input(&self) -> bool {
        self.active.is_some()
    }

    pub fn error(&self) -> Option<SharedString> {
        self.error.clone()
    }

    pub fn change_count(&self) -> usize {
        self.draft.as_ref().map_or(0, Draft::change_count)
    }

    pub fn label(&self) -> String {
        self.draft
            .as_ref()
            .map(|draft| draft.label(self.target.as_ref(), &self.columns))
            .unwrap_or_default()
    }

    pub fn is_changed(&self, slot: &Slot) -> bool {
        self.draft.as_ref().is_some_and(|draft| draft.is_changed(slot))
    }

    pub fn input_for(&self, slot: &Slot) -> Option<Entity<InputState>> {
        self.active
            .as_ref()
            .filter(|active| active.slot == *slot)
            .map(|active| active.input.clone())
    }

    pub fn active_slot(&self) -> Option<&Slot> {
        self.active.as_ref().map(|active| &active.slot)
    }

    pub fn last_slot(&self) -> Option<&Slot> {
        let draft = self.draft.as_ref()?;
        self.last.as_ref().filter(|slot| draft.check(slot).is_ok())
    }

    pub fn request_start(&mut self, index: usize, cx: &mut Context<Self>) {
        cx.emit(EditEvent::StartRequested(index));
    }

    pub fn start(&mut self, index: usize, record: Record, cx: &mut Context<Self>) {
        self.draft = Some(Draft::new(index, record));
        self.active = None;
        self.last = None;
        self.error = None;
        self.saving = false;
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.draft = None;
        self.active = None;
        self.last = None;
        self.error = None;
        self.saving = false;
        cx.notify();
    }

    pub fn fail(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(message.into());
        self.saving = false;
        cx.notify();
    }

    fn report(&mut self, result: Result<(), String>, cx: &mut Context<Self>) -> bool {
        let done = result.is_ok();
        self.error = result.err().map(SharedString::from);
        cx.notify();
        done
    }

    pub fn activate(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.saving || !self.commit(cx) {
            return false;
        }
        let Some(draft) = &self.draft else {
            return false;
        };
        if let Err(message) = draft.check(&slot) {
            return self.report(Err(message), cx);
        }
        let text = draft.initial_text(&slot);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if this.active.as_ref().is_none_or(|active| active.input != input) {
                return;
            }
            match event {
                InputEvent::PressEnter { .. } => this.confirm(cx),
                InputEvent::Blur => {
                    this.commit(cx);
                }
                _ => {}
            }
        });
        self.last = Some(slot.clone());
        self.active = Some(ActiveInput {
            slot,
            input,
            _subscription: subscription,
        });
        self.error = None;
        cx.notify();
        true
    }

    pub fn commit(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(active), Some(draft)) = (&self.active, &mut self.draft) else {
            return true;
        };
        let text = active.input.read(cx).value().to_string();
        match draft.apply(&active.slot, &text) {
            Ok(slot) => {
                self.last = Some(slot);
                self.active = None;
                self.report(Ok(()), cx)
            }
            Err(message) => self.report(Err(message), cx),
        }
    }

    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.commit(cx) {
            cx.emit(EditEvent::InputClosed);
        }
    }

    pub fn release(&mut self, cx: &mut Context<Self>) {
        cx.emit(EditEvent::InputClosed);
    }

    pub fn cancel_input(&mut self, cx: &mut Context<Self>) {
        if self.active.take().is_some() {
            self.error = None;
            cx.emit(EditEvent::InputClosed);
            cx.notify();
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, action: impl FnOnce(&mut Draft) -> Result<(), String>) -> bool {
        if self.saving || !self.commit(cx) {
            return false;
        }
        let Some(draft) = &mut self.draft else {
            return false;
        };
        let result = action(draft);
        self.report(result, cx)
    }

    pub fn set_null(&mut self, slot: Slot, cx: &mut Context<Self>) -> bool {
        self.change(cx, |draft| draft.set_null(&slot))
    }

    pub fn remove(&mut self, path: Vec<String>, cx: &mut Context<Self>) -> bool {
        self.change(cx, |draft| draft.remove(&path))
    }

    pub fn set_type(&mut self, path: Vec<String>, value_type: ValueType, cx: &mut Context<Self>) -> bool {
        self.change(cx, |draft| draft.set_type(&path, value_type))
    }

    pub fn add_child(
        &mut self,
        parent: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<String>> {
        if self.saving || !self.commit(cx) {
            return None;
        }
        let draft = self.draft.as_mut()?;
        let path = draft.add_child(&parent)?;
        let is_field = matches!(draft.value(&parent), Some(Bson::Document(_)));
        let slot = if is_field {
            Slot::Key(path.clone())
        } else {
            Slot::Value(path.clone())
        };
        self.activate(slot, window, cx);
        Some(path)
    }

    pub fn save_plan(&mut self, cx: &mut Context<Self>) -> Option<SavePlan> {
        if self.saving || !self.commit(cx) {
            return None;
        }
        let (Some(draft), Some(target)) = (&self.draft, &self.target) else {
            return None;
        };
        match draft.save_plan(target, &self.columns) {
            Ok(Some(plan)) => {
                self.saving = true;
                self.error = None;
                cx.notify();
                Some(plan)
            }
            Ok(None) => {
                self.close(cx);
                None
            }
            Err(message) => {
                self.report(Err(message), cx);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn document_draft() -> Draft {
        Draft::new(
            2,
            Record::Document(Bson::Document(doc! {
                "_id": 7,
                "status": "PAID",
                "qty": 3,
                "customer": { "name": "Ana", "tags": ["a"] },
                "note": Bson::Null,
            })),
        )
    }

    fn mongo_target() -> EditTarget {
        EditTarget::Mongo {
            database: "shop".into(),
            collection: "orders".into(),
        }
    }

    #[test]
    fn a_document_draft_applies_typed_text() {
        let mut draft = document_draft();
        let status = Slot::Value(path(&["status"]));
        assert_eq!(draft.initial_text(&status), "PAID");
        assert_eq!(draft.apply(&status, "PAID").unwrap(), status);
        assert_eq!(draft.change_count(), 0);
        draft.apply(&status, "SHIPPED").unwrap();
        draft.apply(&Slot::Value(path(&["qty"])), "4").unwrap();
        draft.apply(&Slot::Value(path(&["customer", "tags", "0"])), "b").unwrap();
        draft.apply(&Slot::Value(path(&["note"])), "5").unwrap();
        draft.apply(&Slot::Value(path(&["extra"])), "hello").unwrap();
        assert_eq!(
            draft.document().unwrap(),
            &Bson::Document(doc! {
                "_id": 7,
                "status": "SHIPPED",
                "qty": 4,
                "customer": { "name": "Ana", "tags": ["b"] },
                "note": 5,
                "extra": "hello",
            })
        );
        assert_eq!(draft.change_count(), 5);
        assert!(draft.is_changed(&status));
        assert!(draft.is_changed(&Slot::Value(path(&["customer", "tags", "0"]))));
        assert!(!draft.is_changed(&Slot::Value(path(&["customer", "name"]))));
        assert_eq!(
            draft.apply(&Slot::Value(path(&["qty"])), "many").unwrap_err(),
            "Enter a number."
        );
    }

    #[test]
    fn a_document_draft_protects_the_id_field() {
        let mut draft = document_draft();
        let id = path(&["_id"]);
        assert_eq!(draft.check(&Slot::Value(id.clone())).unwrap_err(), ID_MESSAGE);
        assert_eq!(draft.check(&Slot::Key(id.clone())).unwrap_err(), ID_MESSAGE);
        assert!(draft.apply(&Slot::Value(id.clone()), "8").is_err());
        assert!(draft.remove(&id).is_err());
        assert!(draft.set_type(&id, ValueType::String).is_err());
        assert!(draft.set_null(&Slot::Value(id)).is_err());
        assert_eq!(draft.change_count(), 0);
        assert!(draft.check(&Slot::Key(path(&["customer", "tags", "0"]))).is_err());
        assert!(draft.check(&Slot::Value(path(&["customer", "none"]))).is_err());
        assert!(draft.check(&Slot::Cell(0)).is_err());
    }

    #[test]
    fn a_document_draft_changes_its_fields() {
        let mut draft = document_draft();
        let renamed = draft.apply(&Slot::Key(path(&["status"])), " state ").unwrap();
        assert_eq!(renamed, Slot::Key(path(&["state"])));
        draft.set_type(&path(&["qty"]), ValueType::String).unwrap();
        draft.set_null(&Slot::Value(path(&["customer", "name"]))).unwrap();
        draft.remove(&path(&["note"])).unwrap();
        assert_eq!(draft.add_child(&[]).unwrap(), path(&["newField"]));
        assert_eq!(draft.add_child(&path(&["customer", "tags"])).unwrap(), path(&["customer", "tags", "1"]));
        assert_eq!(
            draft.document().unwrap(),
            &Bson::Document(doc! {
                "_id": 7,
                "state": "PAID",
                "qty": "3",
                "customer": { "name": Bson::Null, "tags": ["a", Bson::Null] },
                "newField": Bson::Null,
            })
        );
        let plan = draft.save_plan(&mongo_target(), &[]).unwrap().unwrap();
        let SavePlan::Document {
            database,
            collection,
            filter,
            update,
        } = plan
        else {
            panic!("not a document plan");
        };
        assert_eq!((database.as_str(), collection.as_str()), ("shop", "orders"));
        assert_eq!(filter.get("_id"), Some(&Bson::Int32(7)));
        assert_eq!(
            update.get_document("$unset").unwrap(),
            &doc! { "status": "", "note": "" }
        );
        let set = update.get_document("$set").unwrap();
        let keys: Vec<&str> = set.keys().map(String::as_str).collect();
        assert_eq!(keys, ["state", "qty", "customer", "newField"]);
        assert_eq!(document_draft().save_plan(&mongo_target(), &[]).unwrap(), None);
    }

    #[test]
    fn a_row_draft_changes_cells_and_builds_the_statement() {
        let columns = path(&["id", "status", "note"]);
        let target = EditTarget::Sql {
            table: "\"public\".\"orders\"".into(),
            key_columns: path(&["id"]),
        };
        let mut draft = Draft::new(0, Record::Row(vec![Some("7".into()), Some("OPEN".into()), None]));
        assert_eq!(draft.label(Some(&target), &columns), "id = 7");
        assert_eq!(draft.initial_text(&Slot::Cell(2)), "");
        draft.apply(&Slot::Cell(2), "").unwrap();
        assert_eq!(draft.change_count(), 0);
        draft.apply(&Slot::Cell(2), "late").unwrap();
        draft.apply(&Slot::Cell(1), "").unwrap();
        assert_eq!(draft.row().unwrap(), [Some("7".to_string()), Some(String::new()), Some("late".to_string())]);
        draft.set_null(&Slot::Cell(1)).unwrap();
        assert!(draft.is_changed(&Slot::Cell(1)));
        assert!(!draft.is_changed(&Slot::Cell(0)));
        assert!(draft.check(&Slot::Cell(3)).is_err());
        assert!(draft.check(&Slot::Value(path(&["status"]))).is_err());
        assert_eq!(
            draft.save_plan(&target, &columns).unwrap().unwrap(),
            SavePlan::Row {
                sql: "UPDATE \"public\".\"orders\" SET \"status\" = NULL, \"note\" = 'late' WHERE \"id\" = '7' RETURNING *"
                    .into()
            }
        );
        assert!(draft.save_plan(&mongo_target(), &columns).is_err());
        assert_eq!(document_draft().label(Some(&mongo_target()), &[]), "_id 7");
    }
}
