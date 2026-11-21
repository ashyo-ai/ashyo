#![allow(dead_code)]

use ashyo::chat::Chat;
use ashyo::config::{Config, GenerationType};
use ashyo::context::{
    Budget, Estimator, LoreRolls, Plan, ProviderCounts, Snapshot, Transcript, estimate_token_weight,
    measure_token_weight,
};
use ashyo::prompt::{Candidate, CandidateKind, Inputs, Macros, Placement, Role};
use uuid::Uuid;

pub struct NoCounts;

impl ProviderCounts for NoCounts {}

pub fn tokens(text: &str) -> i64 {
    estimate_token_weight(measure_token_weight(text)).value.unwrap()
}

pub fn estimator(provider: &dyn ProviderCounts) -> Estimator<'_> {
    Estimator { provider }
}

pub fn frame<'a>(
    chat: &'a Chat,
    config: &Config,
    budget: Option<Budget>,
    generation: (GenerationType, Option<Uuid>),
    rolls: LoreRolls,
) -> (Snapshot, Transcript<'a>) {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let transcript = Transcript::new(chat, generation.1, None);
    let macros = Macros::new(&inputs.persona, &inputs.character);
    let framed = (chat, &transcript, &macros);
    let snapshot = Snapshot::frame(framed, config, inputs, budget, generation, rolls).unwrap();
    (snapshot, transcript)
}

pub fn full_snapshot(
    chat: &Chat,
    config: &Config,
    request_type: GenerationType,
    skipped_turn: Option<Uuid>,
) -> Snapshot {
    let (mut snapshot, transcript) = frame(chat, config, None, (request_type, skipped_turn), LoreRolls::default());
    let mut candidates = snapshot.plan.candidates;
    candidates.extend((0..transcript.len()).map(|index| transcript.candidate(index)));
    snapshot.plan = Plan::new(candidates);
    snapshot
}

pub fn candidates(chat: &Chat, config: &Config) -> Vec<Candidate> {
    full_snapshot(chat, config, GenerationType::Send, None).plan.candidates
}

pub fn placed(role: Role, placement: Placement, content: &str) -> Candidate {
    Candidate { placement, ..Candidate::new(CandidateKind::LoreAtDepth, role, content.to_owned()) }
}

pub fn estimate_every_item(estimator: &Estimator, snapshot: &mut Snapshot) {
    let candidates = &snapshot.plan.candidates;
    let estimates: Vec<_> =
        (0..candidates.len()).map(|index| estimator.estimate_item(&snapshot.inputs, candidates, index)).collect();
    for (candidate, estimate) in snapshot.plan.candidates.iter_mut().zip(estimates) {
        candidate.estimate = estimate;
    }
}

pub fn estimated(chat: &Chat, config: &Config, provider: &dyn ProviderCounts) -> Snapshot {
    let mut snapshot = full_snapshot(chat, config, GenerationType::Send, None);
    estimate_every_item(&estimator(provider), &mut snapshot);
    snapshot
}
