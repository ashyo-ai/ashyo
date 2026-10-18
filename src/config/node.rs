use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::error::{Error, Result};
use super::refusal::{Refusal, field_refusal, refusal};
use super::value::normalize;

pub(crate) type Allow<'a> = &'a dyn Fn(&str) -> bool;

pub(crate) const DISPLAY_NAME: &str = "display_name";

pub(crate) trait Node: Serialize + DeserializeOwned + Default + Clone + PartialEq {
    const REQUIRED: &'static [&'static str] = &[];

    fn load_field(_key: &str, value: &Value, _path: &str) -> Result<Value> {
        Ok(value.clone())
    }

    fn write_field(_key: &str, value: Value) -> Value {
        value
    }

    fn check(&self, _path: &str) -> Result<()> {
        Ok(())
    }
}

macro_rules! nodes {
    ($($type:ty $([$($required:literal),+])?;)*) => {
        $(
            impl $crate::config::node::Node for $type {
                $(const REQUIRED: &'static [&'static str] = &[$($required),+];)?
            }
        )*
    };
}

pub(crate) use nodes;

pub(crate) fn field_path(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

pub(crate) fn invalid(path: impl Into<String>, reason: Refusal) -> Error {
    Error::InvalidValue { path: path.into(), reason, field: None }
}

pub(crate) fn allow_all(_: &str) -> bool {
    true
}

pub(crate) fn decode<T: DeserializeOwned>(value: &Value, path: &str, key: &str) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| invalid(field_path(path, key), refusal::<T>(value.clone())))
}

pub(crate) fn as_object<'a>(value: &'a Value, path: &str) -> Result<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| invalid(path, Refusal::WrongType))
}

pub(crate) fn as_array<'a>(value: &'a Value, path: &str) -> Result<&'a Vec<Value>> {
    value.as_array().ok_or_else(|| invalid(path, Refusal::WrongType))
}

pub(crate) fn check_keys(object: &Map<String, Value>, path: &str, known: impl Fn(&str) -> bool) -> Result<()> {
    match object.keys().find(|key| !known(key)) {
        Some(key) => Err(Error::UnknownKey { path: field_path(path, key) }),
        None => Ok(()),
    }
}

fn exact<T: Serialize>(node: &T) -> Map<String, Value> {
    match serde_json::to_value(node).expect("a node serializes") {
        Value::Object(object) => object,
        _ => unreachable!("a node is an object"),
    }
}

pub(crate) fn fields<T: Node>(node: &T) -> Map<String, Value> {
    match normalize(Value::Object(exact(node))) {
        Value::Object(object) => object,
        _ => unreachable!("a node is an object"),
    }
}

pub(crate) fn default_fields<T: Node>() -> Map<String, Value> {
    let mut fields = fields(&T::default());
    for key in T::REQUIRED {
        fields.insert((*key).to_owned(), Value::Null);
    }
    fields
}

fn known<T: Node>() -> Vec<String> {
    exact(&T::default()).into_iter().map(|(key, _)| key).collect()
}

pub(crate) fn is_known<T: Node>(key: &str) -> bool {
    known::<T>().iter().any(|known| known == key)
}

pub(crate) fn load_fields<T: Node>(object: &Map<String, Value>, base: Option<&T>, path: &str) -> Result<T> {
    let known = known::<T>();
    check_keys(object, path, |key| known.iter().any(|known| known == key))?;
    let reference = base.map_or_else(|| exact(&T::default()), exact);
    let mut merged = reference.clone();
    for key in &known {
        if let Some(value) = object.get(key) {
            merged.insert(key.clone(), T::load_field(key, value, path)?);
        }
    }
    if base.is_none() && merged.contains_key(DISPLAY_NAME) && !object.contains_key(DISPLAY_NAME) {
        merged.insert(DISPLAY_NAME.to_owned(), merged["name"].clone());
    }
    match serde_json::from_value::<T>(Value::Object(merged.clone())) {
        Ok(node) => {
            match base.is_none().then(|| T::REQUIRED.iter().find(|key| !object.contains_key(**key))).flatten() {
                Some(key) => Err(Error::MissingKey { path: field_path(path, key) }),
                None => node.check(path).map(|()| node),
            }
        }
        Err(_) => {
            for key in known.iter().filter(|key| object.contains_key(*key)) {
                let mut probe = reference.clone();
                probe.insert(key.clone(), merged[key].clone());
                if serde_json::from_value::<T>(Value::Object(probe.clone())).is_err() {
                    return Err(invalid(field_path(path, key), field_refusal::<T>(probe, key)));
                }
            }
            Err(invalid(path, Refusal::WrongType))
        }
    }
}

pub(crate) fn load_node<T: Node>(value: &Value, base: Option<&T>, path: &str) -> Result<T> {
    load_fields(as_object(value, path)?, base, path)
}

pub(crate) fn load_vec<T: Node>(value: &Value, path: &str) -> Result<Vec<T>> {
    as_array(value, path)?
        .iter()
        .enumerate()
        .map(|(index, element)| load_node(element, None, &format!("{path}[{index}]")))
        .collect()
}

fn sparse(
    full: Map<String, Value>,
    reference: &Map<String, Value>,
    always: impl Fn(&str) -> bool,
    allow: Allow<'_>,
) -> Map<String, Value> {
    (full.into_iter()).filter(|(key, value)| allow(key) && (always(key) || reference.get(key) != Some(value))).collect()
}

pub(crate) fn save_node<T: Node>(node: &T, base: Option<&T>, allow: Allow<'_>) -> Map<String, Value> {
    let full = fields(node);
    let sparse = match base {
        Some(base) => sparse(full, &fields(base), |key| key == "name", allow),
        None => sparse(full, &fields(&T::default()), |key| T::REQUIRED.contains(&key), allow),
    };
    sparse.into_iter().map(|(key, value)| (key.clone(), T::write_field(&key, value))).collect()
}

pub(crate) fn sparse_elements<T: Node>(elements: Value) -> Value {
    let reference = fields(&T::default());
    let Value::Array(elements) = elements else { return elements };
    Value::Array(
        (elements.into_iter())
            .map(|element| match element {
                Value::Object(full) => {
                    Value::Object(sparse(full, &reference, |key| T::REQUIRED.contains(&key), &allow_all))
                }
                other => other,
            })
            .collect(),
    )
}

pub(crate) fn decode_field<T: Node>(key: &str, value: &Value, path: &str) -> Option<Result<Value>> {
    if !is_known::<T>(key) {
        return None;
    }
    Some(T::load_field(key, value, path).and_then(|value| {
        let mut probe = exact(&T::default());
        probe.insert(key.to_owned(), value);
        match serde_json::from_value::<T>(Value::Object(probe.clone())) {
            Ok(node) => Ok(fields(&node).swap_remove(key).unwrap_or(Value::Null)),
            Err(_) => Err(invalid(field_path(path, key), field_refusal::<T>(probe, key))),
        }
    }))
}

pub(crate) fn exact_field<T: Node>(key: &str, value: &Value) -> Option<Value> {
    if !is_known::<T>(key) {
        return None;
    }
    let mut probe = exact(&T::default());
    probe.insert(key.to_owned(), T::load_field(key, value, "").ok()?);
    let node = serde_json::from_value::<T>(Value::Object(probe)).ok()?;
    exact(&node).swap_remove(key)
}

pub(crate) trait Item: Node {
    fn name(&self) -> &str;

    fn set_name(&mut self, name: String);

    fn display_name_mut(&mut self) -> Option<&mut String> {
        None
    }
}

macro_rules! item {
    ($($type:ty $(: $display:ident)?),* $(,)?) => {
        $(
            impl Item for $type {
                fn name(&self) -> &str {
                    &self.name
                }

                fn set_name(&mut self, name: String) {
                    self.name = name;
                }

                $(fn display_name_mut(&mut self) -> Option<&mut String> {
                    Some(&mut self.$display)
                })?
            }
        )*
    };
}

item!(
    super::schema::ConnectionPreset,
    super::schema::TextCompletionsPreset,
    super::schema::ChatCompletionsPreset,
    super::schema::ContextTemplate,
    super::schema::InstructTemplate,
    super::schema::SystemPrompt,
    super::schema::Persona: display_name,
    super::schema::Character: display_name,
    super::schema::LoreBook,
    super::schema::RegexScript,
);

pub(crate) trait Shipped: Item {
    const KEY: &'static str;

    fn builtins() -> Vec<Self>;
}

macro_rules! shipped {
    ($($type:ident: $key:ident),* $(,)?) => {
        $(
            impl Shipped for super::schema::$type {
                const KEY: &'static str = stringify!($key);

                fn builtins() -> Vec<Self> {
                    super::builtin::$key()
                }
            }
        )*
    };
}

shipped!(
    ContextTemplate: context_templates,
    InstructTemplate: instruct_templates,
    SystemPrompt: system_prompts,
    Persona: personas,
    Character: characters,
);

pub(crate) fn sort_by_name<T: Item>(items: &mut [T]) {
    items.sort_by_cached_key(|item| item.name().to_lowercase());
}
