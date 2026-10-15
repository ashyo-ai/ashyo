use serde::Serialize;

use super::State;

#[derive(Serialize)]
struct Tagged<'a, T> {
    kind: &'static str,
    #[serde(flatten)]
    body: &'a T,
}

pub fn state_to_string(state: &State) -> String {
    serde_json::to_string_pretty(&Tagged { kind: "state", body: state }).expect("state serializes")
}
