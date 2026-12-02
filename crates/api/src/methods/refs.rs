//! Every branch of a repo, on demand (types in [`crate::refs`]).
//! Never offered to `raptor-mcp`. No error block: everything not computable goes in the result.

use super::{Group, method};
use crate::capability::CAPABILITIES_PROTOCOL;

/// The branches of a repo, filtered and capped. Answered out of order.
pub const REFS_LIST: &str = "refs.list";

pub(super) const GROUP: Group = Group {
    methods: &[method(REFS_LIST, false, false).since(CAPABILITIES_PROTOCOL)],
    ..Group::new("refs")
};
