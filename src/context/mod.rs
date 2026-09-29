//! Context candidates, estimator, calibration, budget, planner, and store.

mod budget;
mod calibration;
mod candidate;
mod estimate;
mod estimator;
mod eviction;
mod gc;
mod inspection;
mod kind;
mod planner;
mod record;
mod snapshot;
mod store;

pub use budget::{
    Budget, COLD_START_ESTIMATOR_MARGIN, ParityDeltas, ParityKey, PromptBudget,
    build_prompt_budget, effective_context_size, ensure_chat_context_size, estimator_margin,
    fetch_chat_connection_context_size, freeze_context_budget, update_chat_connection_context_size,
};
pub use calibration::{Calibration, Envelope, Fit, Ratio, Sample, sum_tokenized_context_items};
pub(crate) use candidate::collect_system_prompt_candidate;
pub use candidate::{Collector, Provenance, Trigger, collect_context_candidates};
pub use estimate::{
    CHAT_MESSAGE_OVERHEAD_TOKENS, ESTIMATED_CONFIDENCE, Estimate, MEASURED_CONFIDENCE, Method,
    TOKENIZED_CONFIDENCE, Tier, TokenWeight, Unit, combine_context_estimate_confidence,
    combine_context_estimate_method, combine_context_estimate_tiers, estimate_token_weight,
    measure_token_weight, sum_context_estimates,
};
pub use estimator::{
    Estimator, Overhead, Overview, OverviewCategory, OverviewChild, OverviewKey, PromptEstimate,
    ProviderCounts, TreeNode, TreeNodeKind, build_prompt_overview, build_prompt_tree,
    measure_context_row_item_weight,
};
pub use eviction::{EvictionPolicy, EvictionRun, EvictionStrategy, RejectionKind};
pub use gc::{sweep_chat_context_records, sweep_chat_context_store};
pub(crate) use inspection::encode_prompt_inspection;
pub use inspection::read_message_itemization;
pub use kind::{
    Category, Eviction, Group, GroupChild, Origin, Presentation, collect_context_item_groups,
};
pub use planner::MAX_PREFLIGHT_PASSES;
pub(crate) use record::decode_context_record;
pub use record::{ItemIndex, index_context_item_log, persist_context_record};
pub use snapshot::{Plan, RequestType, Snapshot};
pub use store::{CONTEXT_SWEEP_GRACE, Store, hash_context_content};
