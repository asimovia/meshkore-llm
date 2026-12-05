//! The public account of a machine or a wallet (pool-trust-and-balance A1):
//! `GET /pool/v1/balance/{id}`, where `id` is a node id (full, or at least
//! 8 hex characters that name one machine) or a wallet `mkw_<hex>`.
//!
//! Read-only and open to anyone, like the monitor: balance, earned, spent,
//! requests and tokens served, time lending, the last 30 days and the
//! latest activity. Counts and tokens only: no prompt, no answer, no
//! address, no host name. It reads the ledger the hub already keeps; asking
//! writes nothing.

use crate::credits::{parse_wallet, DayRow, WALLET_PREFIX};
use crate::hub::{short, unix_now};
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

pub const PATH: &str = "/pool/v1/balance/{id}";

pub(crate) fn day_iso(day: u64) -> String {
    // Days since 1970 to YYYY-MM-DD (civil-from-days, H. Hinnant).
    let z = day as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn day_json(day: u64, r: &DayRow) -> Value {
    json!({
        "day": day_iso(day),
        "earned": r.earned.floor() as u64,
        "spent": r.spent,
        "served_tokens": r.served_tokens,
        "served_requests": r.served_requests,
        "asked_requests": r.asked_requests,
        "online_secs": r.online_secs,
    })
}

/// What `raw` names: `(full id, is a wallet)`.
pub fn resolve(s: &AppState, raw: &str) -> Option<(String, bool)> {
    if raw.starts_with(WALLET_PREFIX) {
        return parse_wallet(raw).map(|w| (w, true));
    }
    if let Some(full) = parse_wallet(raw) {
        return Some((full, false));
    }
    s.hub.ledger.resolve(raw).map(|id| (id, false))
}

fn reply(status: StatusCode, body: Value) -> Response {
    let mut r = (status, Json(body)).into_response();
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    r
}

/// `GET /pool/v1/admin/nodes` (POOL73): every node with all it reports,
/// engine log included. Bearer `HYVERK_ADMIN_TOKEN`; without that
/// variable the view is off.
pub const ADMIN_PATH: &str = "/pool/v1/admin/nodes";

/// The request carries the operator's bearer (`HYVERK_ADMIN_TOKEN`, at
/// least 24 characters), compared in constant time.
pub(crate) fn admin_ok(headers: &axum::http::HeaderMap) -> bool {
    let want = std::env::var("HYVERK_ADMIN_TOKEN").ok().filter(|t| t.len() >= 24);
    let got = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    match (want, got) {
        (Some(w), Some(g)) => w.len() == g.len() && w.bytes().zip(g.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0,
        _ => false,
    }
}

pub async fn admin_nodes(State(s): State<AppState>, headers: axum::http::HeaderMap) -> Response {
    if !admin_ok(&headers) {
        return reply(StatusCode::UNAUTHORIZED, json!({"error": "admin view: bearer token required"}));
    }
    let mut r = reply(StatusCode::OK, s.hub.admin_nodes());
    r.headers_mut().remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
    r
}

pub async fn balance(State(s): State<AppState>, Path(raw): Path<String>) -> Response {
    let Some((id, wallet)) = resolve(&s, &raw) else {
        return reply(
            StatusCode::NOT_FOUND,
            json!({"error": "unknown id: give a node id (at least 8 hex characters of one machine) or a wallet mkw_<64 hex>"}),
        );
    };
    let now = unix_now();
    let Some(st) = s.hub.ledger.statement(&id, now) else {
        return reply(StatusCode::NOT_FOUND, json!({"error": "this id has no account yet: it never served, asked or earned"}));
    };
    let live = s.hub.stats().nodes;
    let live_of = |node: &str| live.iter().find(|n| n.id == short(node));
    let machine = |node: &str| -> Value {
        let earned = s.hub.ledger.node(node);
        match live_of(node) {
            Some(n) => json!({
                "id": node,
                "name": n.name,
                "connected": true,
                "lending": n.lending,
                "serving": n.cluster.is_some(),
                "role": n.role,
                "why": n.why,
                "connected_secs": n.online_secs,
                "version": n.version,
                "disk": n.disk,
                "telemetry": s.hub.telemetry_of(node, true).map(|(t, ago)| json!({"report": t, "secs_ago": ago})),
                "earned": earned.credits.floor() as u64,
                "tokens_served": earned.tokens_served,
            }),
            None => json!({
                "id": node,
                "name": crate::hub::public_alias(node),
                "connected": false,
                "earned": earned.credits.floor() as u64,
                "tokens_served": earned.tokens_served,
            }),
        }
    };
    let sum = |f: fn(&DayRow) -> u64| st.days.iter().map(|(_, r)| f(r)).sum::<u64>();
    let totals = json!({
        "served_requests_30d": sum(|r| r.served_requests),
        "served_tokens_30d": sum(|r| r.served_tokens),
        "asked_requests_30d": sum(|r| r.asked_requests),
        "online_secs_30d": sum(|r| r.online_secs),
        "earned_today": st.days.last().filter(|(d, _)| *d == crate::credits::utc_day(now)).map_or(0, |(_, r)| r.earned.floor() as u64),
    });
    let days: Vec<Value> = st.days.iter().map(|(d, r)| day_json(*d, r)).collect();
    let recent: Vec<Value> = st
        .recent
        .iter()
        .map(|a| json!({"t": a.t, "kind": a.kind, "requests": a.requests, "tokens": a.tokens, "credits": a.credits.round() as u64}))
        .collect();
    let mut body = json!({
        "id": if wallet { format!("{WALLET_PREFIX}{id}") } else { id.clone() },
        "kind": if wallet { "wallet" } else { "node" },
        "unit": "1 credit = 1 token (prompt tokens plus answer tokens)",
        "credits": st.credits,
        "totals": totals,
        "days": days,
        "recent": recent,
    });
    if wallet {
        body["machines"] = s.hub.ledger.wallet_nodes(&id).iter().map(|(n, _)| machine(n)).collect::<Vec<_>>().into();
    } else {
        let m = machine(&id);
        body["machine"] = m;
        let w = s.hub.ledger.wallet_of(&id);
        if w != id {
            body["wallet"] = json!(format!("{WALLET_PREFIX}{w}"));
        }
        // All time, from the node's own entry.
        let c = s.hub.ledger.node(&id);
        body["totals"]["tokens_served"] = json!(c.tokens_served);
        body["totals"]["tokens_as_head"] = json!(c.tokens_as_head);
    }
    reply(StatusCode::OK, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_read_as_dates() {
        assert_eq!(day_iso(0), "1970-01-01");
        assert_eq!(day_iso(20_423), "2025-12-01");
        assert_eq!(day_iso(20_788), "2026-12-01");
    }
}
