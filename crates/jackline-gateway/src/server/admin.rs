//! Admin, approvals, hold and key-management HTTP handlers (split from `server.rs`).

use super::*;
use crate::journal::{ApprovalDecision, ApprovalRow};

async fn admin_reason(req: Request, default: &str) -> Result<String, Response> {
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_reason",
                "Jackline gateway: the admin request body is too large.",
                Value::Null,
            ))
        }
    };
    if body.is_empty() {
        return Ok(default.to_string());
    }
    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_reason",
                "Jackline gateway: send JSON like {\"reason\": \"...\"}.",
                Value::Null,
            ))
        }
    };
    let reason = match v.get("reason") {
        None | Some(Value::Null) => default.to_string(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(_) => {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_reason",
                "Jackline gateway: reason must be a string.",
                Value::Null,
            ))
        }
    };
    if reason.is_empty() || reason.len() > 512 {
        return Err(api_error(
            Endpoint::Other,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_reason",
            "Jackline gateway: reason must be 1 to 512 characters.",
            Value::Null,
        ));
    }
    Ok(reason)
}

/// `POST /jackline/v1/admin/keys/issue`: mint a short-lived scoped gateway key.
/// The secret is returned once; the journal stores only its hash.
pub(super) async fn admin_issue_key(State(app): State<Arc<App>>, req: Request) -> Response {
    let endpoint = Endpoint::Other;
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    if app.config.auth.disabled {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "auth_disabled",
            "Jackline gateway: auth is disabled; issued keys are not needed.",
            Value::Null,
        );
    }
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_key_request",
                "Jackline gateway: key request body is too large.",
                Value::Null,
            )
        }
    };
    let v: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(Value::Object(map)) => Value::Object(map),
            _ => return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_key_request",
                "Jackline gateway: send a JSON object with optional scope, run and ttl_seconds.",
                Value::Null,
            ),
        }
    };
    let scope = match v.get("scope") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => match Scope::parse(text.trim()) {
            Ok(parsed) => Some(parsed),
            Err(e) => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_scope",
                    &format!("Jackline gateway: bad scope: {e}"),
                    Value::Null,
                )
            }
        },
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_scope",
                "Jackline gateway: scope must be a string.",
                Value::Null,
            )
        }
    };
    let run = match v.get("run") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => {
            let text = text.trim().to_string();
            if text.len() > 256 || text.chars().any(char::is_control) {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_run",
                    "Jackline gateway: run must be at most 256 printable characters.",
                    Value::Null,
                );
            }
            Some(text)
        }
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_run",
                "Jackline gateway: run must be a string.",
                Value::Null,
            )
        }
    };
    const MAX_TTL_SECONDS: u64 = 7 * 24 * 3600;
    let ttl = match v.get("ttl_seconds") {
        None | Some(Value::Null) => 3600,
        Some(n) => match n.as_u64() {
            Some(t) if (1..=MAX_TTL_SECONDS).contains(&t) => t,
            _ => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_ttl",
                    &format!(
                        "Jackline gateway: ttl_seconds must be between 1 and {MAX_TTL_SECONDS}."
                    ),
                    Value::Null,
                )
            }
        },
    };
    let mut random = [0u8; 32];
    if let Err(e) = getrandom::getrandom(&mut random) {
        return api_error(
            endpoint,
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "random_unavailable",
            &format!("Jackline gateway: can't generate a key: {e}"),
            Value::Null,
        );
    }
    let key = format!("gw-{}", hex::encode(random));
    let hash = blake3::hash(key.as_bytes());
    let key_id = key_id_for(&hash);
    let now = now_ms();
    let expires = now.saturating_add(ttl.saturating_mul(1000));
    let scope_text = scope.as_ref().map(Scope::as_string);
    if let Err(e) = app.journal.issue_key(
        &key_id,
        hash.to_hex().as_ref(),
        scope_text.as_deref(),
        run.as_deref(),
        now,
        expires,
    ) {
        return api_error(
            endpoint,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: can't persist the issued key: {e}"),
            Value::Null,
        );
    }
    app.issued_keys.lock().expect("issued keys lock").insert(
        hash,
        KeyScope {
            key_id: key_id.clone(),
            scope,
            run: run.clone(),
            expires_ms: Some(expires),
        },
    );
    app.metrics.count("admin_issue_key");
    app.record_admin_audit(
        &identity,
        "key.issue",
        Some(&key_id),
        Some(&format!(
            "scope={} run={} expires_at_ms={expires}",
            scope_text.as_deref().unwrap_or("*"),
            run.as_deref().unwrap_or("*")
        )),
        now,
    );
    crate::json_response(json!({
        "key": key,
        "key_id": key_id,
        "scope": scope_text,
        "run": run,
        "created_at_ms": now,
        "expires_at_ms": expires,
    }))
    .into_response()
}

/// `POST /jackline/v1/admin/keys/{id}/revoke`: immediately revoke an issued key.
pub(super) async fn admin_revoke_key(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let endpoint = Endpoint::Other;
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.journal.revoke_key(&id, now) {
        Ok(true) => {
            let mut issued = app.issued_keys.lock().expect("issued keys lock");
            issued.retain(|_, v| v.key_id != id);
            drop(issued);
            app.metrics.count("admin_revoke_key");
            app.record_admin_audit(&identity, "key.revoke", Some(&id), None, now);
            crate::json_response(json!({"key_id": id, "revoked": true})).into_response()
        }
        Ok(false) => api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "unknown_key",
            &format!("Jackline gateway: no active issued key has id {id}."),
            Value::Null,
        ),
        Err(e) => api_error(
            endpoint,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: can't revoke the key: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_status(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    crate::json_response(app.status_json()).into_response()
}

fn audit_limit(query: &std::collections::HashMap<String, String>) -> usize {
    query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 500)
}

pub(super) async fn admin_audit(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    match app.journal.admin_audit(audit_limit(&query)) {
        Ok(entries) => crate::json_response(json!({"entries": entries})).into_response(),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_policy(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    match app.journal.policy_history(audit_limit(&query)) {
        Ok(history) => crate::json_response(json!({
            "version": app.config.policy_version,
            "history": history,
        }))
        .into_response(),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_hold_status(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    match app.journal.legal_hold() {
        Ok(hold) => crate::json_response(json!({"legal_hold": hold})).into_response(),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_hold_set(State(app): State<Arc<App>>, req: Request) -> Response {
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let reason = match admin_reason(req, "").await {
        Ok(r) if !r.is_empty() => r,
        Ok(_) => {
            return api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_reason",
                "Jackline gateway: send a non-empty legal hold reason.",
                Value::Null,
            )
        }
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.journal.set_legal_hold(&reason, &identity.actor, now) {
        Ok(hold) => {
            app.record_admin_audit(&identity, "hold.set", Some("journal"), Some(&reason), now);
            crate::json_response(json!({"legal_hold": hold})).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_hold_clear(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.journal.clear_legal_hold() {
        Ok(cleared) => {
            app.record_admin_audit(&identity, "hold.clear", Some("journal"), None, now);
            crate::json_response(json!({"cleared": cleared, "legal_hold": null})).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_freeze(State(app): State<Arc<App>>, req: Request) -> Response {
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let reason = match admin_reason(req, "emergency kill switch").await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.freeze_gateway(&reason, now) {
        Ok(_) => {
            app.metrics.count("admin_freeze");
            app.record_admin_audit(
                &identity,
                "gateway.freeze",
                Some("gateway"),
                Some(&reason),
                now,
            );
            let outcomes = app.trip_freeze_brakes(now).await;
            let mut status = app.status_json();
            status["brake_results"] = json!(outcomes);
            crate::json_response(status).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: the gateway is frozen, but persisting it failed: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_unfreeze(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    match app.unfreeze_gateway() {
        Ok(_) => {
            app.metrics.count("admin_unfreeze");
            app.record_admin_audit(
                &identity,
                "gateway.unfreeze",
                Some("gateway"),
                None,
                now_ms(),
            );
            let outcomes = app.restore_freeze_brakes().await;
            let mut status = app.status_json();
            status["brake_results"] = json!(outcomes);
            crate::json_response(status).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_suspend(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    if !app.known_keys.iter().any(|k| k.key_id == id) && !app.issued_key_known(&id) {
        return api_error(
            Endpoint::Other,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "unknown_key",
            &format!("Jackline gateway: no gateway key has id {id}."),
            Value::Null,
        );
    }
    let reason = match admin_reason(req, "suspended by admin").await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.suspend_key(&id, &reason, now) {
        Ok(_) => {
            app.metrics.count("admin_suspend");
            app.record_admin_audit(&identity, "key.suspend", Some(&id), Some(&reason), now);
            let outcomes = app.trip_key_brakes(&id, now).await;
            let mut status = app.status_json();
            status["brake_results"] = json!(outcomes);
            crate::json_response(status).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_resume(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    match app.resume_key(&id) {
        Ok(_) => {
            app.metrics.count("admin_resume");
            app.record_admin_audit(&identity, "key.resume", Some(&id), None, now_ms());
            let outcomes = app.restore_key_brakes(&id).await;
            let mut status = app.status_json();
            status["brake_results"] = json!(outcomes);
            crate::json_response(status).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

fn approval_view(app: &App, row: ApprovalRow, required: u32) -> Value {
    let votes = app.journal.approval_votes(&row.id).unwrap_or_default();
    let approved = votes.iter().filter(|v| v.decision == "approved").count() as u32;
    let pending = row.status == "pending";
    let mut value = serde_json::to_value(&row).unwrap_or(Value::Null);
    if let Some(obj) = value.as_object_mut() {
        obj.insert("votes".into(), serde_json::json!(votes));
        obj.insert("required_approvals".into(), json!(required));
        if pending {
            obj.insert(
                "remaining_approvals".into(),
                json!(required.saturating_sub(approved)),
            );
        }
    }
    value
}

pub(super) async fn admin_approvals(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    let limit = query
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    let status_filter = query.get("status").map(String::as_str).unwrap_or("all");
    if !matches!(status_filter, "all" | "pending" | "recent") {
        return api_error(
            Endpoint::Other,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_status",
            "Jackline gateway: status must be pending, recent or all.",
            Value::Null,
        );
    }
    let required = app.config.approvals.required_approvals;
    let now = now_ms();
    let _ = app.journal.expire_pending_approvals(now);
    match app.journal.list_approvals(now, 500) {
        Ok((pending, recent)) => {
            let matches = |row: &ApprovalRow| -> bool {
                if let Some(tool) = query.get("tool") {
                    if &row.tool != tool {
                        return false;
                    }
                }
                if let Some(scope) = query.get("scope") {
                    if &row.scope != scope {
                        return false;
                    }
                }
                if let Some(run) = query.get("run") {
                    if &row.run_id != run {
                        return false;
                    }
                }
                true
            };
            let view = |rows: Vec<ApprovalRow>| -> Vec<Value> {
                rows.into_iter()
                    .filter(matches)
                    .take(limit)
                    .map(|row| approval_view(&app, row, required))
                    .collect()
            };
            let pending = if status_filter == "recent" {
                Vec::new()
            } else {
                view(pending)
            };
            let recent = if status_filter == "pending" {
                Vec::new()
            } else {
                view(recent)
            };
            crate::json_response(json!({
                "pending": pending,
                "recent": recent,
                "required_approvals": required,
                "status": status_filter,
            }))
            .into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

pub(super) async fn admin_approval_detail(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    match app.journal.approval_by_request_id(&id) {
        Ok(Some(row)) => {
            let required = app.config.approvals.required_approvals;
            let approval = approval_view(&app, row, required);
            let votes = app.journal.approval_votes(&id).unwrap_or_default();
            let escalations = app.journal.approval_escalations(&id).unwrap_or_default();
            let audit: Vec<_> = app
                .journal
                .admin_audit(1000)
                .unwrap_or_default()
                .into_iter()
                .filter(|e| e.target.as_deref() == Some(id.as_str()))
                .collect();
            crate::json_response(json!({
                "approval": approval,
                "votes": votes,
                "escalations": escalations,
                "audit": audit,
                "required_approvals": required,
            }))
            .into_response()
        }
        Ok(None) => api_error(
            Endpoint::Other,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "approval_not_found",
            &format!("Jackline gateway: no approval has id {id}."),
            Value::Null,
        ),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

/// Optional JSON body for an approval decision: `{"by": "...", "reason": "..."}`.
async fn admin_decision_body(
    req: Request,
    default_reason: &str,
    identity: &AdminIdentity,
) -> Result<(String, String), Response> {
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_decision",
                "Jackline gateway: the decision body is too large.",
                Value::Null,
            ))
        }
    };
    let v: Value =
        if body.is_empty() {
            Value::Null
        } else {
            match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(_) => return Err(api_error(
                    Endpoint::Other,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_decision",
                    "Jackline gateway: send JSON like {\"by\": \"alice\", \"reason\": \"...\"}.",
                    Value::Null,
                )),
            }
        };
    let provided_by = v
        .get("by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let by = if identity.fixed_actor {
        if provided_by.is_some_and(|by| by != identity.actor) {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_decision",
                "Jackline gateway: by must match the authenticated admin identity.",
                Value::Null,
            ));
        }
        identity.actor.clone()
    } else {
        provided_by.unwrap_or("admin").to_string()
    };
    let reason = v
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_reason)
        .to_string();
    if by.len() > 256 || reason.len() > 512 {
        return Err(api_error(
            Endpoint::Other,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_decision",
            "Jackline gateway: by must be at most 256 characters and reason at most 512.",
            Value::Null,
        ));
    }
    Ok((by, reason))
}

async fn admin_approval_decision(
    app: Arc<App>,
    id: String,
    status: &str,
    req: Request,
) -> Response {
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Approve)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let default_reason = if status == "approved" {
        "approved by admin"
    } else {
        "denied by admin"
    };
    let (by, reason) = match admin_decision_body(req, default_reason, &identity).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let now = now_ms();
    let _ = app.journal.expire_pending_approvals(now);
    let required = app.config.approvals.required_approvals;
    let outcome = app.journal.decide_approval_quorum(
        &id,
        status,
        &identity.actor,
        &by,
        Some(&reason),
        now,
        required,
    );
    finish_approval_decision(&app, &id, status, &identity, &by, &reason, now, outcome)
}

#[allow(clippy::too_many_arguments)]
fn finish_approval_decision(
    app: &Arc<App>,
    id: &str,
    status: &str,
    identity: &AdminIdentity,
    by: &str,
    reason: &str,
    now: u64,
    outcome: anyhow::Result<ApprovalDecision>,
) -> Response {
    match outcome {
        Ok(ApprovalDecision::Decided(row)) => {
            app.metrics.count(if status == "approved" {
                "admin_approve"
            } else {
                "admin_deny"
            });
            app.record_admin_audit(
                identity,
                if status == "approved" {
                    "approval.approve"
                } else {
                    "approval.deny"
                },
                Some(id),
                Some(&format!("by={by} reason={reason}")),
                now,
            );
            let votes = app.journal.approval_votes(id).unwrap_or_default();
            let mut value = serde_json::to_value(&row).unwrap_or(Value::Null);
            if let Some(obj) = value.as_object_mut() {
                obj.insert("votes".into(), serde_json::json!(votes));
            }
            crate::json_response(value).into_response()
        }
        Ok(ApprovalDecision::Pending {
            row,
            votes,
            remaining,
        }) => {
            app.metrics.count("admin_approval_vote");
            app.record_admin_audit(
                identity,
                "approval.vote",
                Some(id),
                Some(&format!(
                    "by={by} reason={reason} remaining_approvals={remaining}"
                )),
                now,
            );
            let mut value = serde_json::to_value(&row).unwrap_or(Value::Null);
            if let Some(obj) = value.as_object_mut() {
                obj.insert("votes".into(), serde_json::json!(votes));
                obj.insert("remaining_approvals".into(), serde_json::json!(remaining));
            }
            crate::json_response(value).into_response()
        }
        Ok(ApprovalDecision::NotFound) => api_error(
            Endpoint::Other,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "approval_not_pending",
            &format!(
                "Jackline gateway: no pending approval has id {id} (it may be decided or expired)."
            ),
            Value::Null,
        ),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

fn slack_form_payload(body: &str) -> Option<String> {
    let raw = body
        .split('&')
        .find_map(|pair| pair.strip_prefix("payload="))?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = raw.get(i + 1..i + 3)?;
                let byte = u8::from_str_radix(hex, 16).ok()?;
                out.push(byte);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// `POST /jackline/v1/approvals/slack`: Slack interactive button actions.
/// The request is authenticated by Slack's request signature, and the Slack
/// member must be mapped in `[approvals.slack] users`.
pub(super) async fn slack_approval_action(State(app): State<Arc<App>>, req: Request) -> Response {
    let endpoint = Endpoint::Other;
    let Some(runtime) = app.slack_approvals.clone() else {
        return api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "slack_approvals_disabled",
            "Jackline gateway: Slack approval actions are not configured.",
            Value::Null,
        );
    };
    let headers = req.headers().clone();
    let bytes = match axum::body::to_bytes(req.into_body(), 256 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "slack_payload_too_large",
                "Jackline gateway: Slack payload is too large.",
                Value::Null,
            )
        }
    };
    let body = match String::from_utf8(bytes.to_vec()) {
        Ok(s) => s,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "slack_payload_invalid",
                "Jackline gateway: Slack payload isn't valid UTF-8.",
                Value::Null,
            )
        }
    };
    let timestamp = header(&headers, "x-slack-request-timestamp").unwrap_or("");
    let Ok(ts) = timestamp.parse::<u64>() else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "slack_signature_invalid",
            "Jackline gateway: missing or invalid Slack request timestamp.",
            Value::Null,
        );
    };
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if ts.abs_diff(now_secs) > runtime.max_skew_seconds {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "slack_signature_invalid",
            "Jackline gateway: Slack request timestamp is outside the allowed skew.",
            Value::Null,
        );
    }
    let Some(signature) = header(&headers, "x-slack-signature")
        .and_then(|s| s.strip_prefix("v0="))
        .and_then(|s| hex::decode(s).ok())
    else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "slack_signature_invalid",
            "Jackline gateway: missing or invalid Slack request signature.",
            Value::Null,
        );
    };
    {
        use hmac::{Hmac, Mac};
        use sha2::Sha256;
        let mut mac = Hmac::<Sha256>::new_from_slice(&runtime.secret)
            .expect("HMAC accepts any signing secret length");
        mac.update(format!("v0:{timestamp}:{body}").as_bytes());
        if mac.verify_slice(&signature).is_err() {
            return api_error(
                endpoint,
                StatusCode::UNAUTHORIZED,
                "invalid_request_error",
                "slack_signature_invalid",
                "Jackline gateway: Slack request signature doesn't match.",
                Value::Null,
            );
        }
    }
    let Some(decoded) = slack_form_payload(&body) else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "slack_payload_invalid",
            "Jackline gateway: Slack request has no payload field.",
            Value::Null,
        );
    };
    let payload: Value = match serde_json::from_str(&decoded) {
        Ok(v) => v,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "slack_payload_invalid",
                "Jackline gateway: Slack payload isn't valid JSON.",
                Value::Null,
            )
        }
    };
    if payload.get("type").and_then(Value::as_str) != Some("block_actions") {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "slack_payload_invalid",
            "Jackline gateway: expected a Slack block_actions payload.",
            Value::Null,
        );
    }
    let slack_user = payload
        .pointer("/user/id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(actor) = runtime.users.get(slack_user) else {
        return api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "permission_error",
            "slack_user_forbidden",
            "Jackline gateway: this Slack member isn't mapped to an approver.",
            Value::Null,
        );
    };
    let mut action_pair: Option<(&str, &str)> = None;
    for action in payload
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let action_id = action
            .get("action_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let value = action.get("value").and_then(Value::as_str).unwrap_or("");
        if !value.is_empty() && matches!(action_id, "jackline_approve" | "jackline_deny") {
            action_pair = Some((action_id, value));
            break;
        }
    }
    let Some((action_id, approval_id)) = action_pair else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "slack_action_invalid",
            "Jackline gateway: expected a Jackline approve or deny button action.",
            Value::Null,
        );
    };
    let (status, reason) = if action_id == "jackline_approve" {
        ("approved", "approved via Slack")
    } else {
        ("denied", "denied via Slack")
    };
    let identity = AdminIdentity {
        actor: actor.clone(),
        role: AdminRole::Approver,
        fixed_actor: true,
    };
    let now = now_ms();
    let _ = app.journal.expire_pending_approvals(now);
    let required = app.config.approvals.required_approvals;
    let outcome = app.journal.decide_approval_quorum(
        approval_id,
        status,
        &identity.actor,
        &identity.actor,
        Some(reason),
        now,
        required,
    );
    finish_approval_decision(
        &app,
        approval_id,
        status,
        &identity,
        &identity.actor,
        reason,
        now,
        outcome,
    )
}

pub(super) async fn admin_approve(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    admin_approval_decision(app, id, "approved", req).await
}

pub(super) async fn admin_deny(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    admin_approval_decision(app, id, "denied", req).await
}
