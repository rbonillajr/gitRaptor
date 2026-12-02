//! `refs.list` (TS-CKP-007): the branches of a repo, answered from the query pool.

use std::sync::Arc;

use gitraptor_api::rpc::{ErrorObject, Request, code};

use super::ServerCtx;
use super::bus::Outbox;
use super::query::QueryTable;

pub(super) fn start(
    ctx: &ServerCtx,
    queries: &QueryTable,
    outbox: &Arc<Outbox>,
    request: &Request,
) -> Result<(), ErrorObject> {
    let _ = (ctx, queries, outbox, request);
    Err(ErrorObject::new(code::INTERNAL, "not implemented"))
}
