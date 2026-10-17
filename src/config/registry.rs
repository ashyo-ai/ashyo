use std::collections::BTreeMap;

use super::refusal::Number;
use super::schema::{ReasoningEffort, Verbosity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Account,
    BannedTokens,
    Boolean,
    CheckboxList,
    Enum,
    Json,
    Keys,
    Login,
    ModelPicker,
    ModelProviderPicker,
    MultiSelect,
    Number,
    Orderable,
    Secret,
    Text,
    TextArea,
    TextList,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    pub key: &'static str,
    pub(super) label: Option<&'static str>,
    pub category: Option<&'static str>,
    pub control: Control,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub nullable: bool,
    pub integer: bool,
}

impl Field {
    pub fn label(&self) -> String {
        if let Some(label) = self.label {
            return label.to_owned();
        }
        let text = self.key.replace('_', " ");
        let mut chars = text.chars();
        chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
    }
}

pub(crate) trait Shape {
    const NULLABLE: bool = false;
    const INTEGER: bool = false;
}

impl Shape for i64 {
    const INTEGER: bool = true;
}

impl<T: Shape> Shape for Option<T> {
    const NULLABLE: bool = true;
    const INTEGER: bool = T::INTEGER;
}

impl Shape for f64 {}
impl Shape for bool {}
impl Shape for String {}
impl<T> Shape for Vec<T> {}
impl<K, V> Shape for BTreeMap<K, V> {}
impl Shape for ReasoningEffort {}
impl Shape for Verbosity {}

pub(crate) const fn bound(integer: bool, value: f64) -> Number {
    if integer { Number::Integer(value as i64) } else { Number::Real(value) }
}

macro_rules! fields {
    (@category _) => { None };
    (@category $title:literal) => { Some($title) };
    (@label) => { None };
    (@label $label:literal) => { Some($label) };
    (@bound $type:ty;) => { None };
    (@bound $type:ty; $value:literal) => {
        Some($crate::config::registry::bound(<$type as $crate::config::registry::Shape>::INTEGER, $value as f64))
    };
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $($category:tt {
                $(
                    $(#[$attr:meta])*
                    $field:ident: $type:ty => $control:ident
                        $(($($min:literal)? $(..)? $(..= $max:literal)?))? $($label:literal)?
                ),* $(,)?
            })*
        }
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $($($(#[$attr])* pub $field: $type,)*)*
        }

        impl $name {
            pub const FIELDS: &'static [$crate::config::registry::Field] = &[$($(
                $crate::config::registry::Field {
                    key: stringify!($field),
                    label: $crate::config::registry::fields!(@label $($label)?),
                    category: $crate::config::registry::fields!(@category $category),
                    control: $crate::config::registry::Control::$control,
                    min: $crate::config::registry::fields!(@bound $type; $($($min)?)?),
                    max: $crate::config::registry::fields!(@bound $type; $($($max)?)?),
                    nullable: <$type as $crate::config::registry::Shape>::NULLABLE,
                    integer: <$type as $crate::config::registry::Shape>::INTEGER,
                },
            )*)*];
        }
    };
}

pub(crate) use fields;
