use std::sync::Arc;

use crate::prompt::{Candidate, Inputs};
use crate::report::Chain;
use crate::tokenizer::{Vocabularies, Vocabulary};
use log::warn;
use strum::IntoStaticStr;

use super::{
    CHAT_MESSAGE_OVERHEAD_TOKENS, Category, Estimate, Method, RequestType, Snapshot, Tier, TokenWeight,
    collect_context_item_groups, combine_context_estimate_confidence, combine_context_estimate_method,
    combine_context_estimate_tiers, estimate_token_weight, measure_token_weight, sum_context_estimates,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr)]
pub enum Overhead {
    #[strum(serialize = "Story string")]
    StoryString,
    #[strum(serialize = "Filler message")]
    FillerMessage,
    #[strum(serialize = "Generation prefix")]
    GenerationPrefix,
    #[strum(serialize = "Message envelope")]
    MessageEnvelope,
    #[strum(serialize = "Request overhead")]
    RequestOverhead,
}

impl Overhead {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

pub trait ProviderCounts {
    fn max_context_size(&self) -> Option<i64> {
        None
    }

    fn count_item(&self, _inputs: &Inputs, _items: &[Candidate], _index: usize) -> Option<i64> {
        None
    }

    fn count_prompt(&self, _snapshot: &Snapshot) -> Option<(i64, Method)> {
        None
    }

    fn estimate_overhead(&self, _snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        None
    }

    fn tokenizer_vocabulary(&self, _inputs: &Inputs) -> Option<&'static str> {
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PromptEstimate {
    pub method: Method,
    pub confidence: f64,
    pub item_total: i64,
    pub overhead_total: i64,
    pub total: i64,
    pub overhead: Vec<(Overhead, Estimate)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TreeNodeKind {
    Root { description: Option<String> },
    Items,
    Item { index: usize, label: String },
    Overhead(Overhead),
    Remainder,
}

impl TreeNodeKind {
    pub fn label(&self) -> &str {
        match self {
            TreeNodeKind::Root { .. } => "Prompt",
            TreeNodeKind::Items => "Items",
            TreeNodeKind::Item { label, .. } => label,
            TreeNodeKind::Overhead(overhead) => overhead.label(),
            TreeNodeKind::Remainder => "Envelope overhead",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeNode {
    pub kind: TreeNodeKind,
    pub total: i64,
    pub method: Method,
    pub tier: Tier,
    pub confidence: f64,
    pub children: Vec<TreeNode>,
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
    pub tier: Tier,
    pub categories: Vec<OverviewCategory>,
}

impl Overview {
    pub const LABEL: &'static str = "Total tokens in prompt";
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverviewCategory {
    pub key: OverviewKey,
    pub total: i64,
    pub tier: Tier,
    pub count: Option<usize>,
    pub children: Vec<OverviewChild>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverviewChild {
    pub kind: crate::prompt::CandidateKind,
    pub total: i64,
}

pub fn measure_context_row_item_weight(inputs: &Inputs, items: &[Candidate], index: usize) -> TokenWeight {
    inputs.render_context_row_item(items, index).map_or_else(TokenWeight::default, |text| measure_token_weight(&text))
}

fn render_item(inputs: &Inputs, items: &[Candidate], index: usize) -> Option<String> {
    let item = &items[index];
    match &inputs.instruct {
        Some(_) if item.kind.is_context_row() => inputs.render_context_row_item(items, index),
        Some(instruct) => Some(instruct.render_message(inputs, item)),
        None => Some(inputs.render_chat_completions_item(items, index)),
    }
}

pub struct Estimator<'a> {
    pub provider: &'a dyn ProviderCounts,
    pub vocabularies: &'a Vocabularies,
}

impl Estimator<'_> {
    fn vocabulary(&self, inputs: &Inputs) -> Option<Arc<Vocabulary>> {
        let name = self.provider.tokenizer_vocabulary(inputs)?;
        self.vocabularies
            .get(name)
            .inspect_err(|error| {
                warn!("Counting with vocabulary {name} fell back a rung: {}", Chain(error));
            })
            .ok()
    }

    fn count_text(vocabulary: Option<&Vocabulary>, text: &str) -> Option<i64> {
        let vocabulary = vocabulary?;
        let count = vocabulary
            .count(text)
            .inspect_err(|error| {
                warn!("Counting with vocabulary {} fell back a rung: {}", vocabulary.name(), Chain(error));
            })
            .ok()?;
        i64::try_from(count).ok()
    }

    pub fn estimate_item(&self, inputs: &Inputs, items: &[Candidate], index: usize) -> Estimate {
        if let Some(count) = self.provider.count_item(inputs, items, index) {
            return Estimate::measured(count, Method::TokenCount);
        }
        let text = render_item(inputs, items, index);
        if let Some(text) = &text
            && let Some(count) = Self::count_text(self.vocabulary(inputs).as_deref(), text)
        {
            return Estimate::measured(count, Method::Tokenizer);
        }
        estimate_token_weight(text.map_or_else(TokenWeight::default, |text| measure_token_weight(&text)))
    }

    pub fn estimate_prompt_snapshot(&self, snapshot: &mut Snapshot) {
        let candidates = &snapshot.plan.candidates;
        let estimates: Vec<Estimate> =
            (0..candidates.len()).map(|index| self.estimate_item(&snapshot.inputs, candidates, index)).collect();
        for (candidate, estimate) in snapshot.plan.candidates.iter_mut().zip(estimates) {
            candidate.estimate = estimate;
        }
    }

    pub fn estimate_overhead(&self, snapshot: &Snapshot) -> Vec<(Overhead, Estimate)> {
        if let Some(overhead) = self.provider.estimate_overhead(snapshot) {
            return overhead;
        }
        let inputs = &snapshot.inputs;
        let selected = snapshot.plan.selected_items();
        let Some(instruct) = &inputs.instruct else {
            let messages = inputs.build_chat_completions_messages(&selected);
            let tokens = messages.len() as i64 * CHAT_MESSAGE_OVERHEAD_TOKENS;
            return vec![(Overhead::MessageEnvelope, Estimate::estimated(tokens, Method::FixedOverhead))];
        };
        let continuing = snapshot.request_type == RequestType::CompletionContinue;
        let items: Vec<&Candidate> = selected.iter().filter(|item| !item.kind.is_context_row()).collect();
        let story_string = instruct.render_story_string(inputs, &selected);
        let messages = instruct.render_messages(inputs, &items, continuing);
        let item_weight: TokenWeight =
            items.iter().map(|item| measure_token_weight(&instruct.render_message(inputs, item))).sum();
        let row_weight: TokenWeight = (0..selected.len())
            .filter(|&index| selected[index].kind.is_context_row())
            .map(|index| measure_context_row_item_weight(inputs, &selected, index))
            .sum();
        let mut overhead = vec![
            (Overhead::StoryString, estimate_token_weight(measure_token_weight(&story_string) - row_weight)),
            (Overhead::FillerMessage, estimate_token_weight(measure_token_weight(&messages) - item_weight)),
        ];
        if !continuing {
            let prefix = instruct.render_generation_prefix(inputs);
            overhead.push((Overhead::GenerationPrefix, estimate_token_weight(measure_token_weight(&prefix))));
        }
        overhead
    }

    pub fn measure_prompt_snapshot(&self, snapshot: &mut Snapshot) {
        snapshot.measured_count =
            self.provider.count_prompt(snapshot).map(|(tokens, method)| Estimate::measured(tokens, method));
    }

    pub fn build_prompt_estimate(&self, snapshot: &Snapshot) -> PromptEstimate {
        let overhead = self.estimate_overhead(snapshot);
        let items: Vec<Estimate> = selected_estimates(snapshot);
        let overhead_estimates: Vec<Estimate> = overhead.iter().map(|&(_, estimate)| estimate).collect();
        let estimates: Vec<Estimate> = items.iter().chain(&overhead_estimates).copied().collect();
        PromptEstimate {
            method: combine_context_estimate_method(&estimates),
            confidence: combine_context_estimate_confidence(&estimates),
            item_total: sum_context_estimates(&items),
            overhead_total: sum_context_estimates(&overhead_estimates),
            total: sum_context_estimates(&estimates),
            overhead,
        }
    }
}

fn selected_estimates(snapshot: &Snapshot) -> Vec<Estimate> {
    let plan = &snapshot.plan;
    plan.selected.iter().map(|&index| plan.candidates[index].estimate).collect()
}

fn leaf(kind: TreeNodeKind, total: i64, estimate: &Estimate) -> TreeNode {
    TreeNode {
        kind,
        total,
        method: estimate.method,
        tier: estimate.tier(),
        confidence: estimate.confidence,
        children: Vec::new(),
    }
}

fn sum_tree_children(children: &[TreeNode]) -> i64 {
    children.iter().map(|child| child.total).sum()
}

pub fn build_prompt_tree(snapshot: &Snapshot, estimate: &PromptEstimate) -> TreeNode {
    let plan = &snapshot.plan;
    let estimates = selected_estimates(snapshot);
    let items: Vec<TreeNode> = plan
        .selected
        .iter()
        .enumerate()
        .map(|(index, &candidate)| {
            let item = &plan.candidates[candidate];
            let label = item.participant.clone().unwrap_or_else(|| item.kind.label().to_owned());
            let value = item.estimate.value.unwrap_or(0);
            leaf(TreeNodeKind::Item { index, label }, value, &item.estimate)
        })
        .collect();
    let items_node = TreeNode {
        kind: TreeNodeKind::Items,
        total: sum_context_estimates(&estimates),
        method: combine_context_estimate_method(&estimates),
        tier: Tier::combine(items.iter().map(|node| node.tier)),
        confidence: combine_context_estimate_confidence(&estimates),
        children: items,
    };
    let mut children = vec![items_node];
    for (name, overhead) in &estimate.overhead {
        let value = overhead.value.unwrap_or(0);
        children.push(leaf(TreeNodeKind::Overhead(*name), value, overhead));
    }
    match &snapshot.measured_count {
        Some(measured) => {
            let count = measured.value.unwrap_or(0);
            let entries = sum_tree_children(&children);
            let counter = if measured.method == Method::TokenCount { "The backend" } else { "Ashyo" };
            let description = format!("{counter} counted {count} tokens; the itemized entries sum to ≈{entries}.");
            let mut remainder = leaf(TreeNodeKind::Remainder, count - entries, measured);
            remainder.method = Method::Remainder;
            children.push(remainder);
            TreeNode {
                kind: TreeNodeKind::Root { description: Some(description) },
                total: count,
                method: measured.method,
                tier: measured.tier(),
                confidence: measured.confidence,
                children,
            }
        }
        None => TreeNode {
            kind: TreeNodeKind::Root { description: None },
            total: sum_tree_children(&children),
            method: estimate.method,
            tier: Tier::combine(children.iter().map(|node| node.tier)),
            confidence: estimate.confidence,
            children,
        },
    }
}

pub fn build_prompt_overview(snapshot: &Snapshot, estimate: &PromptEstimate) -> Overview {
    let overhead: Vec<Estimate> = estimate.overhead.iter().map(|&(_, e)| e).collect();
    let plan = &snapshot.plan;
    let selected = plan.selected.iter().map(|&index| &plan.candidates[index]);
    let mut categories = vec![OverviewCategory {
        key: OverviewKey::TemplateScaffolding,
        total: sum_context_estimates(&overhead),
        tier: combine_context_estimate_tiers(&overhead),
        count: None,
        children: Vec::new(),
    }];
    for group in collect_context_item_groups(selected) {
        let estimates: Vec<Estimate> = group.items.iter().map(|item| item.estimate).collect();
        categories.push(OverviewCategory {
            key: OverviewKey::Category(group.category),
            total: sum_context_estimates(&estimates),
            tier: combine_context_estimate_tiers(&estimates),
            count: group.count,
            children: group
                .children
                .iter()
                .map(|child| {
                    let estimates: Vec<Estimate> = child.items.iter().map(|item| item.estimate).collect();
                    OverviewChild { kind: child.kind, total: sum_context_estimates(&estimates) }
                })
                .collect(),
        });
    }
    match &snapshot.measured_count {
        Some(measured) => {
            let count = measured.value.unwrap_or(0);
            let sum: i64 = categories.iter().map(|category| category.total).sum();
            categories[0].total += count - sum;
            Overview { total: count, tier: measured.tier(), categories }
        }
        None => Overview {
            total: estimate.total,
            tier: Tier::combine(categories.iter().map(|category| category.tier)),
            categories,
        },
    }
}
