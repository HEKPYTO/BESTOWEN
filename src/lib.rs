//! Bestowen: an IDE-grade semantic engine for Elixir.
//!
//! Layering is strict, and the rule is what makes incremental results
//! trustworthy: L5 never touches a raw syntax node, L3 never parses, L1 never
//! resolves. A query that reaches sideways would lie to the invalidation
//! layer, and stale answers that look correct are worse than no answer.

pub mod syntax;
