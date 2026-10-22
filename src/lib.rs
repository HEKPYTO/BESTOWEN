//! Bestowen: an IDE-grade semantic engine for Elixir.
//!
//! Layering is strict, and the rule is what makes incremental results
//! trustworthy: L5 never touches a raw syntax node, L3 never parses, L1 never
//! resolves. A query that reached sideways would lie to the invalidation
//! layer, and stale answers that look correct are worse than no answer.
//!
//! | Layer | Module | Contents |
//! |---|---|---|
//! | L0 walk | `collector` | the one walk both binaries share: the files under a root, and the links it refused |
//! | L1 syntax | `syntax` | hand-written lexer and parser over a lossless `rowan` tree |
//! | L2 queries | `db` | `salsa` database; one tracked query per derived fact |

pub mod collector;
pub mod db;
pub mod features;
pub mod semantics;
pub mod syntax;
