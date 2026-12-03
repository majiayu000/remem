use super::SchemaInvariant;

pub(in crate::migrate) const V097_SCHEMA_INVARIANTS: &[SchemaInvariant] = &[
    SchemaInvariant::column(
        97,
        "candidate_review_attestation",
        "memory_candidates",
        "review_attestation",
    ),
    SchemaInvariant::column(
        97,
        "candidate_review_attestation",
        "memory_candidates",
        "review_confirmation_event_id",
    ),
    SchemaInvariant::index(
        97,
        "candidate_review_attestation",
        "idx_memory_candidates_confirmation_event",
    ),
];
