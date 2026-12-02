//! `log.page` (TS-CKP-007): a page of commits with a cursor, answered from the query pool.

use std::sync::{Arc, Mutex};

use gitraptor_api::rpc::{ErrorObject, Request, code};

use super::ServerCtx;
use super::bus::Outbox;
use super::query::QueryTable;

pub(super) mod cursor;

pub(super) fn start(
    ctx: &ServerCtx,
    queries: &QueryTable,
    cursors: &Arc<Mutex<cursor::LogCursors>>,
    outbox: &Arc<Outbox>,
    request: &Request,
) -> Result<(), ErrorObject> {
    let _ = (ctx, queries, cursors, outbox, request);
    Err(ErrorObject::new(code::INTERNAL, "not implemented"))
}
