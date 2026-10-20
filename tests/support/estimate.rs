#![allow(dead_code)]

use ashyo::chat::Chat;
use ashyo::config::Config;
use ashyo::context::{
    Budget, Collector, Estimator, LoreRolls, Method, Plan, ProviderCounts, RequestType, Snapshot, Transcript,
};
use ashyo::prompt::{Candidate, CandidateKind, Inputs, Macros, Placement, Role};
use ashyo::provider::openrouter::{self, ModelSlugs};
use ashyo::tokenizer::find_canonical_vocabulary;
use uuid::Uuid;

pub use super::scratch::vocabularies;

pub struct NoCounts;

impl ProviderCounts for NoCounts {
    fn tokenizer_vocabulary(&self, inputs: &Inputs) -> Option<&'static str> {
        vocabulary_knowing_no_slugs(inputs)
    }
}

fn vocabulary_knowing_no_slugs(inputs: &Inputs) -> Option<&'static str> {
    let model = inputs.model.as_deref()?;
    if inputs.provider != openrouter::KEY {
        return None;
    }
    openrouter::canonicalize_model_name(model, &ModelSlugs::default()).and_then(find_canonical_vocabulary)
}

pub struct DenseCounts(pub i64);

impl ProviderCounts for DenseCounts {
    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let prompt =
            snapshot.inputs.render_text_completions_prompt(&snapshot.plan.selected_items(), snapshot.request_type)?;
        let characters = prompt.chars().count() as i64;
        Some((-(-characters).div_euclid(self.0), Method::TokenCount))
    }
}

pub fn estimator(provider: &dyn ProviderCounts) -> Estimator<'_> {
    Estimator { provider, vocabularies: vocabularies() }
}

pub fn frame<'a>(
    chat: &'a Chat,
    config: &Config,
    budget: Option<Budget>,
    generation: (RequestType, Option<Uuid>),
    rolls: LoreRolls,
) -> (Snapshot, Transcript<'a>) {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let transcript = Transcript::new(chat, generation.1, None);
    let macros = Macros::new(&inputs.persona, &inputs.character, &chat.id, transcript.messages());
    let framed = (chat, &transcript, &macros);
    let (snapshot, _) = Snapshot::frame(framed, config, inputs, budget, generation, rolls, None).unwrap();
    (snapshot, transcript)
}

pub fn full_snapshot(chat: &Chat, config: &Config, request_type: RequestType, skipped_turn: Option<Uuid>) -> Snapshot {
    let (mut snapshot, transcript) = frame(chat, config, None, (request_type, skipped_turn), LoreRolls::default());
    let mut candidates = snapshot.plan.candidates;
    candidates.extend((0..transcript.len()).map(|index| transcript.candidate(index)));
    snapshot.plan = Plan::new(candidates);
    snapshot
}

pub fn candidates(chat: &Chat, config: &Config) -> Vec<Candidate> {
    full_snapshot(chat, config, RequestType::Completion, None).plan.candidates
}

pub fn placed(role: Role, placement: Placement, content: &str) -> Candidate {
    let item = Candidate::new(CandidateKind::LoreLate, role, content.to_owned(), 0, Collector::LoreBook);
    Candidate { placement, ..item }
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
    let mut snapshot = full_snapshot(chat, config, RequestType::Completion, None);
    estimate_every_item(&estimator(provider), &mut snapshot);
    snapshot
}
