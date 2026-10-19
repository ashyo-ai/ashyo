use serde_json::{Map, Value};

use super::field::{ViewField, display};
use super::library::ItemValue;
use crate::config::Ui;

pub fn appearance_fields() -> Vec<ViewField<()>> {
    (Ui::FIELDS.iter().filter(|field| field.shown())).map(|field| ViewField::new(field, ())).collect()
}

pub fn appearance_values(ui: &Map<String, Value>) -> Vec<ViewField<ItemValue>> {
    (appearance_fields().into_iter())
        .map(|field| {
            let value = ui.get(field.key).cloned().unwrap_or(Value::Null);
            let display = display(&value, field.control, &field.options, &[]);
            field.with(ItemValue { display, value, entries: Vec::new(), choices: None })
        })
        .collect()
}
