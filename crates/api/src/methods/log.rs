//! A page of the commits of any branch, on demand (types in [`crate::history`]).
//! Never offered to `raptor-mcp`. No error block: everything not computable goes in the result.

use super::{Group, method};
use crate::capability::CAPABILITIES_PROTOCOL;

/// One page of commits, with a cursor and filters. Answered out of order.
pub const LOG_PAGE: &str = "log.page";

pub(super) const GROUP: Group = Group {
    methods: &[method(LOG_PAGE, false, false).since(CAPABILITIES_PROTOCOL)],
    ..Group::new("log")
};
