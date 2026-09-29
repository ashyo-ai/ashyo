//! Each node loads against a base (a built-in's values or the schema defaults) and saves sparsely.

use serde_json::{Map, Value};

use super::error::{Error, Result};
use super::value::Scalar;

pub(crate) type Allow<'a> = &'a dyn Fn(&str) -> bool;

pub(crate) trait Node: Sized {
    /// Includes inlined fields.
    fn is_known(key: &str) -> bool;

    /// An absent field takes `base`'s value, else the schema default, else it is an error.
    fn load_fields(object: &Map<String, Value>, base: Option<&Self>, path: &str) -> Result<Self>;

    fn save_fields(&self, base: Option<&Self>, out: &mut Map<String, Value>, allow: Allow<'_>);

    /// A vector's elements are written whole.
    fn write_fields(&self, out: &mut Map<String, Value>);

    /// Null for a field without a default.
    fn write_default_fields(out: &mut Map<String, Value>);

    /// Validated as a load validates it; `None` when `key` is not a field.
    fn decode_field(key: &str, value: &Value, path: &str) -> Option<Result<Value>>;

    /// A real keeps its fraction; `None` for a non-scalar `key` or a `value` of the wrong type.
    fn exact_field(key: &str, value: &Value) -> Option<Value>;
}

pub(crate) fn field_path(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

pub(crate) fn invalid(path: impl Into<String>) -> Error {
    Error::InvalidValue { path: path.into() }
}

pub(crate) fn allow_all(_: &str) -> bool {
    true
}

pub(crate) fn decode<T: Scalar>(
    value: &Value,
    path: &str,
    key: &str,
    post: impl Fn(T) -> T,
    valid: impl Fn(&T) -> bool,
) -> Result<T> {
    T::decode(value)
        .map(post)
        .filter(|value| valid(value))
        .ok_or_else(|| invalid(field_path(path, key)))
}

pub(crate) fn as_object<'a>(value: &'a Value, path: &str) -> Result<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| invalid(path))
}

pub(crate) fn as_array<'a>(value: &'a Value, path: &str) -> Result<&'a Vec<Value>> {
    value.as_array().ok_or_else(|| invalid(path))
}

pub(crate) fn check_keys(
    object: &Map<String, Value>,
    path: &str,
    known: impl Fn(&str) -> bool,
) -> Result<()> {
    match object.keys().find(|key| !known(key)) {
        Some(key) => Err(Error::UnknownKey {
            path: field_path(path, key),
        }),
        None => Ok(()),
    }
}

pub(crate) fn load_node<T: Node>(value: &Value, base: Option<&T>, path: &str) -> Result<T> {
    let object = as_object(value, path)?;
    check_keys(object, path, T::is_known)?;
    T::load_fields(object, base, path)
}

/// Elements have no identity; each loads against the schema defaults.
pub(crate) fn load_vec<T: Node>(value: &Value, path: &str) -> Result<Vec<T>> {
    as_array(value, path)?
        .iter()
        .enumerate()
        .map(|(index, element)| load_node(element, None, &format!("{path}[{index}]")))
        .collect()
}

pub(crate) fn save_node<T: Node>(
    node: &T,
    base: Option<&T>,
    allow: Allow<'_>,
) -> Map<String, Value> {
    let mut out = Map::new();
    node.save_fields(base, &mut out, allow);
    out
}

pub(crate) fn fields<T: Node>(node: &T) -> Map<String, Value> {
    let mut out = Map::new();
    node.write_fields(&mut out);
    out
}

pub(crate) fn default_fields<T: Node>() -> Map<String, Value> {
    let mut out = Map::new();
    T::write_default_fields(&mut out);
    out
}

pub(crate) fn vec_value<T: Node>(nodes: &[T]) -> Value {
    Value::Array(
        nodes
            .iter()
            .map(|node| Value::Object(fields(node)))
            .collect(),
    )
}

pub(crate) trait Item: Node + Clone {
    fn name(&self) -> &str;

    fn set_name(&mut self, name: String);
}

macro_rules! item {
    ($($type:ty),* $(,)?) => {
        $(
            impl Item for $type {
                fn name(&self) -> &str {
                    &self.name
                }

                fn set_name(&mut self, name: String) {
                    self.name = name;
                }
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
    super::schema::Persona,
    super::schema::Character,
);

/// Stable, so equal names keep their relative order.
pub(crate) fn sort_by_name<T: Item>(items: &mut [T]) {
    items.sort_by_cached_key(|item| item.name().to_lowercase());
}

/// Fields: `scalar` (no default = required), `optstr` (blank = `None`), `flatten`, and `vec`.
macro_rules! node {
    (
        $(#[$attr:meta])*
        pub struct $name:ident {
            $(
                $(#[$field_attr:meta])*
                $kind:ident $field:ident : $type:ty $(= $default:expr)? $(=> $valid:expr)?;
            )*
        }
    ) => {
        $(#[$attr])*
        #[derive(Debug, Clone, PartialEq)]
        pub struct $name {
            $($(#[$field_attr])* pub $field: $type,)*
        }

        impl $crate::config::node::Node for $name {
            fn is_known(key: &str) -> bool {
                false $(|| $crate::config::node::node!(@known $kind $field $type, key))*
            }

            fn load_fields(
                object: &serde_json::Map<String, serde_json::Value>,
                base: Option<&Self>,
                path: &str,
            ) -> $crate::config::Result<Self> {
                $(
                    let $field: $type = $crate::config::node::node!(
                        @load $kind $field $type, [$($default)?], [$($valid)?], object, base, path
                    );
                )*
                Ok(Self { $($field,)* })
            }

            fn save_fields(
                &self,
                base: Option<&Self>,
                out: &mut serde_json::Map<String, serde_json::Value>,
                allow: $crate::config::node::Allow<'_>,
            ) {
                $(
                    $crate::config::node::node!(
                        @save $kind $field $type, [$($default)?], self, base, out, allow
                    );
                )*
            }

            fn write_fields(&self, out: &mut serde_json::Map<String, serde_json::Value>) {
                $($crate::config::node::node!(@fields $kind $field $type, self, out);)*
            }

            fn write_default_fields(out: &mut serde_json::Map<String, serde_json::Value>) {
                $($crate::config::node::node!(@defaults $kind $field $type, [$($default)?], out);)*
            }

            fn decode_field(
                key: &str,
                value: &serde_json::Value,
                path: &str,
            ) -> Option<$crate::config::Result<serde_json::Value>> {
                $(
                    $crate::config::node::node!(
                        @decode $kind $field $type, [$($valid)?], key, value, path
                    );
                )*
                None
            }

            fn exact_field(key: &str, value: &serde_json::Value) -> Option<serde_json::Value> {
                $($crate::config::node::node!(@exact $kind $field $type, key, value);)*
                None
            }
        }
    };

    (@exact flatten $field:ident $type:ty, $key:ident, $value:ident) => {
        if <$type as $crate::config::node::Node>::is_known($key) {
            return <$type as $crate::config::node::Node>::exact_field($key, $value);
        }
    };
    (@exact vec $field:ident $type:ty, $key:ident, $value:ident) => {};
    (@exact $kind:ident $field:ident $type:ty, $key:ident, $value:ident) => {
        if $key == stringify!($field) {
            return <$type as $crate::config::value::Scalar>::decode($value)
                .map(|value| $crate::config::value::Scalar::encode_exact(&value));
        }
    };

    (@fields flatten $field:ident $type:ty, $self:ident, $out:ident) => {
        $crate::config::node::Node::write_fields(&$self.$field, $out)
    };
    (@fields vec $field:ident $type:ty, $self:ident, $out:ident) => {
        $out.insert(
            stringify!($field).to_owned(),
            $crate::config::node::vec_value(&$self.$field),
        )
    };
    (@fields $kind:ident $field:ident $type:ty, $self:ident, $out:ident) => {
        $out.insert(
            stringify!($field).to_owned(),
            $crate::config::value::Scalar::encode(&$self.$field),
        )
    };

    (@defaults flatten $field:ident $type:ty, [], $out:ident) => {
        <$type as $crate::config::node::Node>::write_default_fields($out)
    };
    (@defaults vec $field:ident $type:ty, [$default:expr], $out:ident) => {
        let default: $type = $default;
        $out.insert(
            stringify!($field).to_owned(),
            $crate::config::node::vec_value(&default),
        )
    };
    (@defaults $kind:ident $field:ident $type:ty, [$default:expr], $out:ident) => {
        let default: $type = $default;
        $out.insert(
            stringify!($field).to_owned(),
            $crate::config::value::Scalar::encode(&default),
        )
    };
    (@defaults $kind:ident $field:ident $type:ty, [], $out:ident) => {
        $out.insert(stringify!($field).to_owned(), serde_json::Value::Null)
    };

    (@decode flatten $field:ident $type:ty, [], $key:ident, $value:ident, $path:ident) => {
        if <$type as $crate::config::node::Node>::is_known($key) {
            return <$type as $crate::config::node::Node>::decode_field($key, $value, $path);
        }
    };
    (@decode vec $field:ident $type:ty, [], $key:ident, $value:ident, $path:ident) => {
        if $key == stringify!($field) {
            let path = $crate::config::node::field_path($path, $key);
            return Some(
                $crate::config::node::load_vec($value, &path)
                    .map(|nodes: $type| $crate::config::node::vec_value(&nodes)),
            );
        }
    };
    (@decode optstr $field:ident $type:ty, $valid:tt, $key:ident, $value:ident, $path:ident) => {
        if $key == stringify!($field) {
            return Some(
                $crate::config::node::decode::<$type>(
                    $value, $path, $key, $crate::config::value::normalize_optional_string,
                    $crate::config::node::node!(@valid $type, $valid),
                )
                .map(|value| $crate::config::value::Scalar::encode(&value)),
            );
        }
    };
    (@decode scalar $field:ident $type:ty, $valid:tt, $key:ident, $value:ident, $path:ident) => {
        if $key == stringify!($field) {
            return Some(
                $crate::config::node::decode::<$type>(
                    $value, $path, $key, |value| value,
                    $crate::config::node::node!(@valid $type, $valid),
                )
                .map(|value| $crate::config::value::Scalar::encode(&value)),
            );
        }
    };

    (@known flatten $field:ident $type:ty, $key:ident) => {
        <$type as $crate::config::node::Node>::is_known($key)
    };
    (@known $kind:ident $field:ident $type:ty, $key:ident) => {
        $key == stringify!($field)
    };

    (@valid $type:ty, []) => {
        |_: &$type| true
    };
    (@valid $type:ty, [$valid:expr]) => {
        |value: &$type| $valid(value)
    };

    (@load scalar $field:ident $type:ty, $default:tt, $valid:tt, $object:ident, $base:ident, $path:ident) => {
        $crate::config::node::node!(
            @scalar $field $type, $default, $valid, |value| value, $object, $base, $path
        )
    };
    (@load optstr $field:ident $type:ty, $default:tt, $valid:tt, $object:ident, $base:ident, $path:ident) => {
        $crate::config::node::node!(
            @scalar $field $type, $default, $valid, $crate::config::value::normalize_optional_string,
            $object, $base, $path
        )
    };
    (@load flatten $field:ident $type:ty, [], [], $object:ident, $base:ident, $path:ident) => {
        <$type as $crate::config::node::Node>::load_fields(
            $object, $base.map(|base| &base.$field), $path
        )?
    };
    (@load vec $field:ident $type:ty, [$default:expr], [], $object:ident, $base:ident, $path:ident) => {
        match $object.get(stringify!($field)) {
            Some(value) => $crate::config::node::load_vec(
                value, &$crate::config::node::field_path($path, stringify!($field))
            )?,
            None => match $base {
                Some(base) => base.$field.clone(),
                None => $default,
            },
        }
    };

    (@scalar $field:ident $type:ty, [$default:expr], $valid:tt, $post:expr, $object:ident, $base:ident, $path:ident) => {
        match $object.get(stringify!($field)) {
            Some(value) => $crate::config::node::decode(
                value, $path, stringify!($field), $post, $crate::config::node::node!(@valid $type, $valid)
            )?,
            None => match $base {
                Some(base) => base.$field.clone(),
                None => $default,
            },
        }
    };
    (@scalar $field:ident $type:ty, [], $valid:tt, $post:expr, $object:ident, $base:ident, $path:ident) => {
        match $object.get(stringify!($field)) {
            Some(value) => $crate::config::node::decode(
                value, $path, stringify!($field), $post, $crate::config::node::node!(@valid $type, $valid)
            )?,
            None => match $base {
                Some(base) => base.$field.clone(),
                None => {
                    return Err($crate::config::Error::MissingKey {
                        path: $crate::config::node::field_path($path, stringify!($field)),
                    })
                }
            },
        }
    };

    (@save flatten $field:ident $type:ty, [], $self:ident, $base:ident, $out:ident, $allow:ident) => {
        $crate::config::node::Node::save_fields(
            &$self.$field, $base.map(|base| &base.$field), $out, $allow
        )
    };
    (@save vec $field:ident $type:ty, [$default:expr], $self:ident, $base:ident, $out:ident, $allow:ident) => {
        let key = stringify!($field);
        let default: $type;
        let reference = match $base {
            Some(base) => &base.$field,
            None => {
                default = $default;
                &default
            }
        };
        if $allow(key) && $self.$field != *reference {
            let elements = $self
                .$field
                .iter()
                .map(|element| {
                    let object = $crate::config::node::save_node(
                        element, None, &$crate::config::node::allow_all
                    );
                    serde_json::Value::Object(object)
                })
                .collect();
            $out.insert(key.to_owned(), serde_json::Value::Array(elements));
        }
    };
    (@save $kind:ident $field:ident $type:ty, [], $self:ident, $base:ident, $out:ident, $allow:ident) => {
        let key = stringify!($field);
        let write = match $base {
            Some(base) => key == "name" || $self.$field != base.$field,
            None => true,
        };
        if $allow(key) && write {
            $out.insert(key.to_owned(), $crate::config::value::Scalar::encode(&$self.$field));
        }
    };
    (@save $kind:ident $field:ident $type:ty, [$default:expr], $self:ident, $base:ident, $out:ident, $allow:ident) => {
        let key = stringify!($field);
        let default: $type;
        let reference = match $base {
            Some(base) => &base.$field,
            None => {
                default = $default;
                &default
            }
        };
        if $allow(key) && $self.$field != *reference {
            $out.insert(key.to_owned(), $crate::config::value::Scalar::encode(&$self.$field));
        }
    };
}

pub(crate) use node;

macro_rules! node_default {
    ($($name:ident),* $(,)?) => {
        $(
            impl Default for $name {
                fn default() -> Self {
                    <$name as $crate::config::node::Node>::load_fields(
                        &serde_json::Map::new(), None, "config"
                    )
                    .expect("every field has a default")
                }
            }
        )*
    };
}

pub(crate) use node_default;
