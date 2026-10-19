use serde_json::{Map, Value};

use super::field::{Group, LabeledOption, ViewField, display, grouped};
use super::library::ItemValue;
use crate::chat::{Result, State};
use crate::config::registry::Field;
use crate::config::{Config, ConnectionPreset, Kind, Provider};

#[derive(Debug, Clone, PartialEq)]
pub struct ChatValue {
    pub value: Value,
    pub display: String,
    pub inherited_display: String,
    pub overridden: bool,
}

pub(super) fn connection_fields<V>(
    provider: Option<&Provider>,
    value: impl FnMut(&ViewField<()>) -> Result<V>,
) -> Result<Vec<Group<V>>> {
    let Some(provider) = provider else {
        return Ok(Vec::new());
    };
    let adapter = provider.key.adapter();
    let view = |field: &Field| {
        let options = adapter.field_options(field.key).unwrap_or_default().iter();
        let options = options.map(|&option| LabeledOption { value: option.to_owned(), label: option }).collect();
        ConnectionPreset::persists(field.key, provider).then(|| ViewField { options, ..ViewField::new(field, ()) })
    };
    grouped(ConnectionPreset::FIELDS, view, value)
}

pub(super) fn chat_value(state: &State, config: &Config, field: &ViewField<()>) -> Result<ChatValue> {
    let setting = state.setting(config, Kind::Connection, field.key)?;
    let overridden = state.overrides(Kind::Connection).and_then(|overrides| overrides.get(field.key));
    let shown = |value: &Value| display(value, field.control, &[], &[]);
    let (display, inherited_display) = (shown(&setting.value), shown(&setting.base));
    Ok(ChatValue { value: setting.value, display, inherited_display, overridden: overridden.is_some() })
}

pub(super) fn library_value(
    fields: &Map<String, Value>,
    provider: Option<&Provider>,
    field: &ViewField<()>,
) -> ItemValue {
    let mut value = fields.get(field.key).cloned().unwrap_or(Value::Null);
    if value.is_null()
        && let Some(provider) = provider
    {
        value = provider.field(field.key);
    }
    ItemValue { display: display(&value, field.control, &[], &[]), value, ..ItemValue::default() }
}
