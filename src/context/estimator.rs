use crate::prompt::{Candidate, Inputs};

use super::{
    CHAT_MESSAGE_OVERHEAD_TOKENS, Category, Estimate, Method, Snapshot, collect_context_item_groups,
    estimate_token_weight, measure_token_weight, sum_context_estimates,
};

pub trait ProviderCounts {
    fn max_context_size(&self) -> Option<i64> {
        None
    }

    fn count_item(&self, _inputs: &Inputs, _items: &[Candidate], _index: usize) -> Option<i64> {
        None
    }

    fn count_envelope(&self, _inputs: &Inputs, _item: &Candidate) -> Option<i64> {
        None
    }

    fn store_count(&self, _item: &Candidate, _count: i64) {}

    fn count_prompt(&self, _snapshot: &Snapshot) -> Option<i64> {
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PromptEstimate {
    pub total: i64,
    pub overhead: Vec<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverviewKey {
    TemplateScaffolding,
    Category(Category),
}

impl OverviewKey {
    pub fn label(self) -> &'static str {
        match self {
            OverviewKey::TemplateScaffolding => "Envelope overhead",
            OverviewKey::Category(category) => category.label(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Overview {
    pub total: i64,
    pub categories: Vec<OverviewCategory>,
}

impl Overview {
    pub const LABEL: &'static str = "Total tokens in prompt";
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverviewCategory {
    pub key: OverviewKey,
    pub total: i64,
    pub count: Option<usize>,
    pub children: Vec<OverviewChild>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverviewChild {
    pub kind: crate::prompt::CandidateKind,
    pub total: i64,
}

pub fn measure_context_row_item_weight(inputs: &Inputs, items: &[Candidate], index: usize) -> i64 {
    inputs.render_context_row_item(items, index).map_or(0, |text| measure_token_weight(&text))
}

pub struct Estimator<'a> {
    pub provider: &'a dyn ProviderCounts,
}

impl Estimator<'_> {
    fn store_content_count(&self, inputs: &Inputs, item: &Candidate, count: i64) {
        if inputs.instruct.is_none() && item.source_message.is_some() {
            self.provider.store_count(item, count);
        }
    }

    pub fn estimate_item(&self, inputs: &Inputs, items: &[Candidate], index: usize) -> Estimate {
        let item = &items[index];
        if let Some(count) = self.provider.count_item(inputs, items, index) {
            self.store_content_count(inputs, item, count);
            return Estimate::measured(count, Method::TokenCount);
        }
        let rendered = match &inputs.instruct {
            Some(_) if item.is_context_row() => inputs.render_context_row_item(items, index),
            Some(instruct) => Some(instruct.render_message(inputs, item)),
            None => Some(inputs.render_chat_completions_item(items, index)),
        };
        let weight = |text: Option<String>| text.map_or(0, |text| measure_token_weight(&text));
        let content = weight(rendered);
        let counted = item.source_message.as_ref().is_some_and(|message| {
            let tokens = message.current_tokens();
            tokens.content.is_some() || tokens.completion.is_some_and(|completion| completion > 0)
        });
        if !counted {
            self.store_content_count(inputs, item, estimate_token_weight(content).value.unwrap_or(0));
        }
        estimate_token_weight(content + weight(inputs.render_speaker_label(item)))
    }

    pub fn measure_prompt_snapshot(&self, snapshot: &mut Snapshot) {
        snapshot.measured_count =
            self.provider.count_prompt(snapshot).map(|tokens| Estimate::measured(tokens, Method::TokenCount));
    }
}

fn estimate_overhead(snapshot: &Snapshot) -> Vec<i64> {
    let inputs = &snapshot.inputs;
    let selected = snapshot.plan.selected_items();
    let Some(instruct) = &inputs.instruct else {
        let messages = inputs.build_chat_completions_messages(&selected);
        return vec![messages.len() as i64 * CHAT_MESSAGE_OVERHEAD_TOKENS];
    };
    let items: Vec<&Candidate> = selected.iter().filter(|item| !item.is_context_row()).collect();
    let story_string = instruct.render_story_string(inputs, &selected);
    let messages = instruct.render_messages(inputs, &items);
    let item_weight: i64 = items.iter().map(|item| measure_token_weight(&instruct.render_message(inputs, item))).sum();
    let row_weight: i64 = (0..selected.len())
        .filter(|&index| selected[index].is_context_row())
        .map(|index| measure_context_row_item_weight(inputs, &selected, index))
        .sum();
    let prefix = instruct.render_generation_prefix(inputs);
    let tokens = |weight: i64| estimate_token_weight(weight).value.unwrap_or(0);
    vec![
        tokens(measure_token_weight(&story_string) - row_weight),
        tokens(measure_token_weight(&messages) - item_weight),
        tokens(measure_token_weight(&prefix)),
    ]
}

pub fn build_prompt_estimate(snapshot: &Snapshot) -> PromptEstimate {
    let overhead = estimate_overhead(snapshot);
    let plan = &snapshot.plan;
    let items = sum_context_estimates(plan.selected.iter().map(|&index| plan.candidates[index].estimate));
    PromptEstimate { total: items + overhead.iter().sum::<i64>(), overhead }
}

fn share_out(items: &mut [Candidate], rest: i64, whole: i64) {
    let (mut seen, mut given) = (0_i128, 0_i64);
    for item in items.iter_mut().filter(|item| item.estimate.method == Method::ByteClasses) {
        seen += i128::from(item.estimate.value.unwrap_or(0));
        let due = i64::try_from((2 * seen * i128::from(rest) + i128::from(whole)) / (2 * i128::from(whole)))
            .expect("a share lies between zero and the rest");
        item.estimate.value = Some(due - given);
        given = due;
    }
}

pub fn share_prompt_total(snapshot: &Snapshot, estimate: &PromptEstimate) -> (Vec<Candidate>, i64) {
    let mut items = snapshot.plan.selected_items();
    let Some(measured) = &snapshot.measured_count else {
        return (items, estimate.total);
    };
    let count = measured.value.unwrap_or(0);
    let sum = |byte_classes: bool| -> i64 {
        (items.iter().filter(|item| (item.estimate.method == Method::ByteClasses) == byte_classes))
            .map(|item| item.estimate.value.unwrap_or(0))
            .sum()
    };
    let (whole, exact) = (sum(true), sum(false));
    if whole > 0 {
        let envelope: i64 = estimate.overhead.iter().sum();
        share_out(&mut items, (count - envelope - exact).max(0), whole);
    }
    (items, count)
}

pub fn build_prompt_overview(items: &[Candidate], total: i64) -> Overview {
    let mut categories = vec![OverviewCategory {
        key: OverviewKey::TemplateScaffolding,
        total: total - sum_context_estimates(items.iter().map(|item| item.estimate)),
        count: None,
        children: Vec::new(),
    }];
    for group in collect_context_item_groups(items) {
        categories.push(OverviewCategory {
            key: OverviewKey::Category(group.category),
            total: sum_context_estimates(group.items.iter().map(|item| item.estimate)),
            count: group.count,
            children: group
                .children
                .iter()
                .map(|child| OverviewChild {
                    kind: child.kind,
                    total: sum_context_estimates(child.items.iter().map(|item| item.estimate)),
                })
                .collect(),
        });
    }
    Overview { total, categories }
}
