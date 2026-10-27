use serde_json::Value;

use super::field::{ViewField, display};
use super::library::ItemValue;
use crate::config::Ui;
use crate::config::node::fields;

pub fn ui_fields() -> Vec<ViewField<()>> {
    Ui::FIELDS.iter().map(|field| ViewField::new(field, ())).collect()
}

pub fn ui_values(ui: &Ui) -> Vec<ViewField<ItemValue>> {
    let ui = fields(ui);
    (ui_fields().into_iter())
        .map(|field| {
            let value = ui.get(field.key).cloned().unwrap_or(Value::Null);
            let display = display(&value, field.control, &field.options);
            field.with(ItemValue { display, value, entries: Vec::new(), choices: None })
        })
        .collect()
}
