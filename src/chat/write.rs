use std::collections::BTreeMap;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::{Selection, Slot, State};
use crate::config::Kind;

#[derive(Serialize)]
struct Tagged<'a, T> {
    kind: &'static str,
    #[serde(flatten)]
    body: &'a T,
}

#[derive(Serialize)]
struct Preset<'a> {
    preset: &'a Option<String>,
}

pub(super) fn selections<S: Serializer>(
    selections: &BTreeMap<Kind, Selection>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(selections.len()))?;
    for (kind, selection) in selections {
        match Slot::of(*kind) {
            Some(slot) if !slot.overrides => map.serialize_entry(slot.key, &Preset { preset: &selection.preset })?,
            _ => map.serialize_entry(Slot::key(*kind), selection)?,
        }
    }
    map.end()
}

pub fn state_to_string(state: &State) -> String {
    serde_json::to_string_pretty(&Tagged { kind: "state", body: state }).expect("state serializes")
}
