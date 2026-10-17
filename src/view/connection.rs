use serde_json::{Map, Value};

use super::field::{Control, Group, NamedOption, display, grouped, sections, step, valued};
use crate::chat::{Result, State};
use crate::config::registry::Field;
use crate::config::{Config, ConnectionPreset, Kind, Number, Provider};

#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionField<V> {
    pub key: &'static str,
    pub label: String,
    pub control: Control,
    pub integer: bool,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub step: Option<Number>,
    pub options: Vec<NamedOption<&'static str>>,
    pub value: V,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatValue {
    pub value: Value,
    pub display: String,
    pub inherited_display: String,
    pub overridden: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LibraryValue {
    pub value: Value,
    pub display: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionFields<V> {
    pub connection_groups: Vec<Group>,
    pub connection_fields: Vec<ConnectionField<V>>,
}

fn connection(field: &Field) -> ConnectionField<()> {
    ConnectionField {
        key: field.key,
        label: field.label(),
        control: field.control,
        integer: field.integer,
        min: field.min,
        max: field.max,
        step: step(field),
        options: Vec::new(),
        value: (),
    }
}

pub(super) fn connection_fields<V>(
    provider: Option<&Provider>,
    value: impl FnMut(&ConnectionField<()>) -> Result<V>,
) -> Result<ConnectionFields<V>> {
    let persists =
        |field: &ConnectionField<()>| provider.is_some_and(|provider| ConnectionPreset::persists(field.key, provider));
    let mut spec = sections(ConnectionPreset::FIELDS, connection);
    if let Some(provider) = provider {
        let adapter = provider.key.adapter();
        for field in spec.iter_mut().flat_map(|(_, fields)| fields) {
            let options = adapter.field_options(field.key).unwrap_or_default();
            field.options = (options.iter()).map(|&option| NamedOption { value: option, name: option }).collect();
        }
    }
    let (connection_groups, connection_fields) = grouped(spec, persists, value)?;
    Ok(ConnectionFields { connection_groups, connection_fields })
}

valued! { ConnectionField { key, label, control, integer, min, max, step, options } }

pub(super) fn chat_value(state: &State, config: &Config, field: &ConnectionField<()>) -> Result<ChatValue> {
    let setting = state.setting(config, Kind::Connection, field.key)?;
    let overridden = state.overrides(Kind::Connection).and_then(|overrides| overrides.get(field.key));
    let shown = |value: &Value| display(value, field.control, &[], &[]);
    let (display, inherited_display) = (shown(&setting.value), shown(&setting.base));
    Ok(ChatValue { value: setting.value, display, inherited_display, overridden: overridden.is_some() })
}

pub(super) fn library_value(
    fields: &Map<String, Value>,
    provider: Option<&Provider>,
    field: &ConnectionField<()>,
) -> LibraryValue {
    let mut value = fields.get(field.key).cloned().unwrap_or(Value::Null);
    if value.is_null()
        && let Some(provider) = provider
    {
        value = provider.field(field.key);
    }
    LibraryValue { display: display(&value, field.control, &[], &[]), value }
}
