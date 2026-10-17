use serde_json::{Map, Value};

use super::field::{Control, LabeledOption, display};
use super::library::ItemValue;
use crate::config::Ui;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppearanceField {
    pub key: &'static str,
    pub label: String,
    pub description: &'static str,
    pub control: Control,
    pub options: Vec<LabeledOption>,
}

pub fn appearance_fields() -> Vec<AppearanceField> {
    (Ui::FIELDS.iter().filter(|field| field.shown()))
        .map(|field| AppearanceField {
            key: field.key,
            label: field.label(),
            description: field.description.unwrap_or_default(),
            control: field.control,
            options: field.options(),
        })
        .collect()
}

pub fn appearance_values(ui: &Map<String, Value>) -> Vec<(AppearanceField, ItemValue)> {
    (appearance_fields().into_iter())
        .map(|field| {
            let value = ui.get(field.key).cloned().unwrap_or(Value::Null);
            let display = display(&value, field.control, &field.options, &[]);
            (field, ItemValue { display, value, entries: Vec::new(), choices: None })
        })
        .collect()
}
