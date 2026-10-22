use std::collections::BTreeMap;

use serde::Serialize;
use serde::de;
use serde_json::{Map, Value};
use strum::VariantArray;

use super::error;
use super::item::Kind;
use super::refusal::Number;
use super::schema::{
    Character, CharacterFilter, ChatCompletionsSamplers, ChatSortBy, ColorScheme, ConnectionPreset, ContextRow,
    ContextTemplate, GenerationType, Greeting, IncludeNames, InstructTemplate, LogLevel, LoreBook, LoreEntry,
    LoreEntrySortBy, LoreInsertionStrategy, LorePosition, LoreRole, LoreSettings, MessageTimingDisplay, PatternMacros,
    Persona, PromptPostProcessing, Protocol, ReadingFormat, ReasoningDisplay, ReasoningEffort, RegexMode, RegexScript,
    RegexTarget, ReplyAlert, SelectiveLogic, StopSequence, SystemPrompt, TextCompletionsSamplers, Ui, Verbosity,
};
use super::value::{encode, out_of_range};
use crate::json::plain;
use crate::provider::ProviderKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Account,
    BannedTokens,
    Boolean,
    Characters,
    CheckboxList,
    Checkboxes,
    Enum,
    Json,
    Keys,
    Login,
    LoreBooks,
    ModelPicker,
    ModelProviderPicker,
    MultiSelect,
    Number,
    Orderable,
    RegexScripts,
    Secret,
    Text,
    TextArea,
    TextList,
    Tristate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabeledOption {
    pub value: String,
    pub label: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct Field {
    pub key: &'static str,
    pub(super) label: Option<&'static str>,
    pub description: Option<&'static str>,
    pub category: Option<&'static str>,
    pub control: Control,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub nullable: bool,
    pub integer: bool,
    pub(super) options: fn() -> Vec<LabeledOption>,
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

    pub fn shown(&self) -> bool {
        self.category.is_some()
    }

    pub fn options(&self) -> Vec<LabeledOption> {
        (self.options)()
    }

    fn holds(&self, number: f64) -> bool {
        self.min.is_none_or(|min| number >= min.as_f64()) && self.max.is_none_or(|max| number <= max.as_f64())
    }
}

impl Kind {
    pub fn fields(self) -> &'static [Field] {
        match self {
            Kind::Connection => ConnectionPreset::FIELDS,
            Kind::ChatCompletions => ChatCompletionsSamplers::FIELDS,
            Kind::TextCompletions => TextCompletionsSamplers::FIELDS,
            Kind::SystemPrompt => SystemPrompt::FIELDS,
            Kind::ContextTemplate => ContextTemplate::FIELDS,
            Kind::InstructTemplate => InstructTemplate::FIELDS,
            Kind::Persona => Persona::FIELDS,
            Kind::Character => Character::FIELDS,
            Kind::LoreBook => LoreBook::FIELDS,
            Kind::RegexScript => RegexScript::FIELDS,
        }
    }
}

pub(crate) fn field_label(field: &error::Field) -> Option<String> {
    let (kind, key) = match field {
        error::Field::Item(kind, key) => (Some(*kind), key.as_str()),
        error::Field::Ui(key) => (None, key.as_str()),
        error::Field::Lore(key) => {
            return LoreSettings::FIELDS.iter().filter(|row| row.shown()).find(|row| row.key == key).map(Field::label);
        }
    };
    let entries = if kind == Some(Kind::LoreBook) { LoreEntry::FIELDS } else { &[] };
    let labeled = |row: &&Field| row.shown() || (kind == Some(Kind::Connection) && row.key != "name");
    (kind.map_or(Ui::FIELDS, Kind::fields).iter().chain(entries))
        .filter(labeled)
        .find(|row| row.key == key)
        .map(Field::label)
}

pub(crate) trait Lookup {
    fn lookup(&self, key: &str) -> Option<Value>;
}

pub(crate) trait Shape {
    const NULLABLE: bool = false;
    const INTEGER: bool = false;

    fn options() -> Vec<LabeledOption> {
        Vec::new()
    }

    fn number(&self) -> Option<f64> {
        None
    }
}

impl Shape for i64 {
    const INTEGER: bool = true;

    #[expect(clippy::cast_precision_loss)]
    fn number(&self) -> Option<f64> {
        Some(*self as f64)
    }
}

impl Shape for f64 {
    fn number(&self) -> Option<f64> {
        Some(*self)
    }
}

impl<T: Shape> Shape for Option<T> {
    const NULLABLE: bool = true;
    const INTEGER: bool = T::INTEGER;

    fn options() -> Vec<LabeledOption> {
        T::options()
    }

    fn number(&self) -> Option<f64> {
        self.as_ref().and_then(T::number)
    }
}

impl<T: Shape> Shape for Vec<T> {
    fn options() -> Vec<LabeledOption> {
        T::options()
    }
}

impl Shape for bool {}
impl Shape for String {}
impl Shape for ContextRow {}
impl Shape for Greeting {}
impl Shape for LoreEntry {}
impl Shape for CharacterFilter {}
impl<K, V> Shape for BTreeMap<K, V> {}
impl Shape for Map<String, Value> {}
impl Shape for ProviderKey {}
impl Shape for Protocol {}
impl Shape for StopSequence {}

fn variants<T: VariantArray + Serialize + Copy + Into<&'static str>>() -> Vec<LabeledOption> {
    (T::VARIANTS.iter())
        .map(|&variant| LabeledOption { value: plain(&encode(&variant)), label: variant.into() })
        .collect()
}

macro_rules! choices {
    ($($type:ty),* $(,)?) => {
        $(
            impl Shape for $type {
                fn options() -> Vec<LabeledOption> {
                    variants::<$type>()
                }
            }
        )*
    };
}

choices! {
    IncludeNames,
    PromptPostProcessing,
    ReasoningEffort,
    Verbosity,
    ColorScheme,
    ReasoningDisplay,
    MessageTimingDisplay,
    ReadingFormat,
    ReplyAlert,
    LogLevel,
    ChatSortBy,
    LoreEntrySortBy,
    LorePosition,
    LoreRole,
    LoreInsertionStrategy,
    SelectiveLogic,
    GenerationType,
    RegexTarget,
    RegexMode,
    PatternMacros,
}

pub(crate) const fn bound(integer: bool, value: f64) -> Number {
    if integer { Number::Integer(value as i64) } else { Number::Real(value) }
}

pub(crate) fn check<E: de::Error>(fields: &[Field], numbers: &[Option<f64>]) -> Result<(), E> {
    match fields.iter().zip(numbers).find(|(field, number)| number.is_some_and(|number| !field.holds(number))) {
        Some((field, _)) => Err(out_of_range(field.min, field.max)),
        None => Ok(()),
    }
}

macro_rules! fields {
    (@category _) => { None };
    (@category $title:literal) => { Some($title) };
    (@some) => { None };
    (@some $text:literal) => { Some($text) };
    (@bound $type:ty;) => { None };
    (@bound $type:ty; $value:literal) => {
        Some($crate::config::registry::bound(<$type as $crate::config::registry::Shape>::INTEGER, $value as f64))
    };
    (@default $type:ty;) => { <$type as ::core::default::Default>::default() };
    (@default $type:ty; $default:expr) => { $default };
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $($category:tt {
                $(
                    $(#[$attr:meta])*
                    $field:ident: $type:ty $(= $default:expr)? => $control:ident
                        $(($($min:literal)? $(..)? $(..= $max:literal)?))?
                        $($label:literal $($description:literal)?)?
                ),* $(,)?
            })*
        }
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $($($(#[$attr])* pub $field: $type,)*)*
        }

        const _: () = {
            #[derive(::serde::Deserialize)]
            struct Unchecked {
                $($($(#[$attr])* $field: $type,)*)*
            }

            impl<'de> ::serde::Deserialize<'de> for $name {
                fn deserialize<D: ::serde::Deserializer<'de>>(
                    deserializer: D,
                ) -> ::core::result::Result<Self, D::Error> {
                    let Unchecked { $($($field,)*)* } = <Unchecked as ::serde::Deserialize>::deserialize(deserializer)?;
                    let numbers = [$($($crate::config::registry::Shape::number(&$field),)*)*];
                    $crate::config::registry::check(Self::FIELDS, &numbers).map(|()| $name { $($($field,)*)* })
                }
            }
        };

        impl ::core::default::Default for $name {
            fn default() -> Self {
                $name { $($($field: $crate::config::registry::fields!(@default $type; $($default)?),)*)* }
            }
        }

        impl $name {
            pub const FIELDS: &'static [$crate::config::registry::Field] = &[$($(
                $crate::config::registry::Field {
                    key: stringify!($field),
                    label: $crate::config::registry::fields!(@some $($label)?),
                    description: $crate::config::registry::fields!(@some $($($description)?)?),
                    category: $crate::config::registry::fields!(@category $category),
                    control: $crate::config::registry::Control::$control,
                    min: $crate::config::registry::fields!(@bound $type; $($($min)?)?),
                    max: $crate::config::registry::fields!(@bound $type; $($($max)?)?),
                    nullable: <$type as $crate::config::registry::Shape>::NULLABLE,
                    integer: <$type as $crate::config::registry::Shape>::INTEGER,
                    options: <$type as $crate::config::registry::Shape>::options,
                },
            )*)*];
        }

        impl $crate::config::registry::Lookup for $name {
            fn lookup(&self, key: &str) -> ::core::option::Option<::serde_json::Value> {
                match key {
                    $($(stringify!($field) => ::core::option::Option::Some(
                        $crate::config::value::normalize($crate::config::value::encode(&self.$field)),
                    ),)*)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    };
}

pub(crate) use fields;
