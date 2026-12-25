use crate::routes::memu_proxy::{self, client, memu_json, memu_url, session};
use crate::state::{AppState, ServerEvent};
use actix_web::{web, HttpRequest, HttpResponse};
use atomic_core::agent::MemuCommittedChange;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

// Preserve explicit null for MCP: it clears a day but is invalid for type.
fn patch_value<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

#[derive(Deserialize, Serialize)]
pub struct SummaryUpdate {
    #[serde(default, deserialize_with = "patch_value", skip_serializing_if = "Option::is_none")]
    pub day: Option<Value>,
    #[serde(default, deserialize_with = "patch_value", skip_serializing_if = "Option::is_none")]
    pub memory_type: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summaries_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displayed_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displayed_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displayed_description: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct SummaryGuard {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summaries_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displayed_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displayed_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displayed_description: Option<String>,
}

#[derive(Deserialize)]
pub struct MemoryDeleteGuard {
    pub displayed_summary: String,
}

pub async fn status(state: web::Data<AppState>) -> HttpResponse {
    HttpResponse::Ok().json(json!({"enabled": state.memu_session.is_some()}))
}

pub async fn list_pending(request: HttpRequest, state: web::Data<AppState>) -> HttpResponse {
    scoped_get(request, state, "pending").await
}

pub async fn memorize_progress(request: HttpRequest, state: web::Data<AppState>) -> HttpResponse {
    scoped_get(request, state, "memorize/progress").await
}

async fn scoped_get(request: HttpRequest, state: web::Data<AppState>, path: &str) -> HttpResponse {
    let config = match session(&state, &request).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    let client = match client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    match memu_json(
        client.get(format!("{}/{path}", config.base_url)).query(&memu_proxy::scope_query(&config)),
        path,
    )
    .await
    {
        Ok(body) => HttpResponse::Ok().json(body),
        Err(response) => response,
    }
}

pub async fn approve_memory(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
    body: web::Json<SummaryGuard>,
) -> HttpResponse {
    approve(
        request,
        state,
        "memory",
        &path.into_inner(),
        body.into_inner(),
    )
    .await
}

pub async fn approve_category(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
    body: web::Json<SummaryGuard>,
) -> HttpResponse {
    approve_summary(
        request,
        state,
        "category",
        &path.into_inner(),
        body.into_inner(),
        true,
    )
    .await
}

async fn approve(
    request: HttpRequest,
    state: web::Data<AppState>,
    kind: &str,
    id: &str,
    body: SummaryGuard,
) -> HttpResponse {
    if body.displayed_summary.is_none() {
        return HttpResponse::BadRequest().json(json!({"error": "displayed_summary is required"}));
    }
    let config = match session(&state, &request).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    let client = match client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    let url = match memu_url(&config.base_url, &[kind, id, "approve"]) {
        Ok(url) => url,
        Err(response) => return response,
    };
    match memu_json(
        client
            .post(url)
            .query(&[
                ("user_id", config.user_id.as_str()),
                ("soul_id", config.soul_id.as_str()),
            ])
            .json(&body),
        "memU approve",
    )
    .await
    {
        Ok(body) => updated_atom_response(&state, body, &config),
        Err(response) => response,
    }
}

pub(super) fn updated_atom_response(
    state: &AppState,
    body: Value,
    scope: &memu_proxy::MemuScope,
) -> HttpResponse {
    updated_atom_response_with_membership(state, body, scope, None)
}

fn updated_atom_response_with_membership(
    state: &AppState,
    body: Value,
    scope: &memu_proxy::MemuScope,
    memory_id: Option<String>,
) -> HttpResponse {
    let atom = memu_proxy::atom_from_node(&body);
    broadcast_commit(state, scope, MemuCommittedChange::Updated {
        node: body, previous_summary: None, memory_id,
    });
    HttpResponse::Ok().json(atom)
}

pub(super) fn broadcast_commit(state: &AppState, scope: &memu_proxy::MemuScope, change: MemuCommittedChange) {
    if let Some(event) = ServerEvent::from_memu_commit(change, scope.user_id.clone(), scope.soul_id.clone()) {
        let _ = state.event_tx.send(event);
    }
}

fn broadcast_soul_summary(
    event_tx: &tokio::sync::broadcast::Sender<ServerEvent>,
    body: &Value,
    scope: &memu_proxy::MemuScope,
) {
    if body.get("summaries_revision").and_then(Value::as_i64).is_none() {
        tracing::warn!("memU soul-summary response omitted summaries_revision");
    }
    let _ = event_tx.send(ServerEvent::MemuSoulSummaryChanged {
        summary: body.clone(),
        user_id: scope.user_id.clone(),
        soul_id: scope.soul_id.clone(),
    });
}

fn updated_soul_summary_response(
    state: &AppState,
    body: Value,
    scope: &memu_proxy::MemuScope,
) -> HttpResponse {
    broadcast_soul_summary(&state.event_tx, &body, scope);
    HttpResponse::Ok().json(body)
}

pub async fn update_memory(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
    body: web::Json<SummaryUpdate>,
) -> HttpResponse {
    update(
        request,
        state,
        "memory",
        &path.into_inner(),
        body.into_inner(),
    )
    .await
}

pub async fn update_category(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
    body: web::Json<SummaryUpdate>,
) -> HttpResponse {
    update(
        request,
        state,
        "category",
        &path.into_inner(),
        body.into_inner(),
    )
    .await
}

pub async fn attach_category_memory(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<(String, String)>,
    body: web::Json<SummaryGuard>,
) -> HttpResponse {
    set_category_memory(request, state, path.into_inner(), body.into_inner(), true).await
}

pub async fn detach_category_memory(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<(String, String)>,
    body: web::Json<SummaryGuard>,
) -> HttpResponse {
    set_category_memory(request, state, path.into_inner(), body.into_inner(), false).await
}

async fn set_category_memory(
    request: HttpRequest,
    state: web::Data<AppState>,
    (category_id, memory_id): (String, String),
    body: SummaryGuard,
    attached: bool,
) -> HttpResponse {
    if body.summaries_revision.is_none()
        || body.displayed_summary.is_none()
        || body.displayed_title.is_none()
        || body.displayed_description.is_none()
    {
        return HttpResponse::BadRequest().json(json!({"error": "summary snapshot is required"}));
    }
    let config = match session(&state, &request).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    let client = match client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    let url = match memu_url(
        &config.base_url,
        &["category", &category_id, "memory", &memory_id],
    ) {
        Ok(url) => url,
        Err(response) => return response,
    };
    let request = if attached {
        client.put(url)
    } else {
        client.delete(url)
    };
    match memu_json(
        request
            .query(&[
                ("user_id", config.user_id.as_str()),
                ("soul_id", config.soul_id.as_str()),
            ])
            .json(&body),
        "memU category membership",
    )
    .await
    {
        Ok(body) => updated_atom_response_with_membership(&state, body, &config, Some(memory_id)),
        Err(response) => response,
    }
}

async fn update(
    request: HttpRequest,
    state: web::Data<AppState>,
    kind: &str,
    id: &str,
    body: SummaryUpdate,
) -> HttpResponse {
    if (kind == "memory" && body.summary.is_none() && body.day.is_none() && body.memory_type.is_none())
        || (kind == "category"
            && body.summary.is_none()
            && body.title.is_none()
            && body.description.is_none()
            && body.kind.is_none())
    {
        return HttpResponse::BadRequest().json(json!({"error": "no changes supplied"}));
    }
    if kind == "memory" && body.displayed_summary.is_none() {
        return HttpResponse::BadRequest().json(json!({"error": "displayed_summary is required"}));
    }
    if kind == "category"
        && (body.summaries_revision.is_none()
            || body.displayed_summary.is_none()
            || body.displayed_title.is_none()
            || body.displayed_description.is_none())
    {
        return HttpResponse::BadRequest()
            .json(json!({"error": "complete category snapshot is required"}));
    }
    let config = match session(&state, &request).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    let client = match client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    let url = match memu_url(&config.base_url, &[kind, id]) {
        Ok(url) => url,
        Err(response) => return response,
    };
    let mut payload = json!({
        "approved": true,
        "edited_by": "atomic:user",
    });
    if kind == "memory" {
        if let Some(day) = body.day {
            payload["day"] = day;
        }
        if let Some(memory_type) = body.memory_type {
            payload["memory_type"] = memory_type;
        }
    }
    if let Some(summary) = body.summary {
        payload["summary"] = summary.into();
    }
    if let Some(title) = body.title {
        payload["title"] = title.into();
    }
    if let Some(description) = body.description {
        payload["description"] = description.into();
    }
    if let Some(category_kind) = body.kind {
        payload["kind"] = category_kind.into();
    }
    if let Some(revision) = body.summaries_revision {
        payload["summaries_revision"] = revision.into();
    }
    if let Some(displayed) = body.displayed_summary {
        payload["displayed_summary"] = displayed.into();
    }
    if let Some(title) = body.displayed_title {
        payload["displayed_title"] = title.into();
    }
    if let Some(description) = body.displayed_description {
        payload["displayed_description"] = description.into();
    }
    match memu_json(
        client
            .patch(url)
            .query(&[
                ("user_id", config.user_id.as_str()),
                ("soul_id", config.soul_id.as_str()),
            ])
            .json(&payload),
        "memU update",
    )
    .await
    {
        Ok(body) => updated_atom_response(&state, body, &config),
        Err(response) => response,
    }
}

pub async fn update_soul_summary(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
    body: web::Json<SummaryUpdate>,
) -> HttpResponse {
    let body = body.into_inner();
    if body.summary.is_none() {
        return HttpResponse::BadRequest().json(json!({"error": "summary is required"}));
    }
    let config = match session(&state, &request).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    let client = match client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    let summary_id = path.into_inner();
    let url = match memu_url(&config.base_url, &["soul-summary", &summary_id]) {
        Ok(url) => url,
        Err(response) => return response,
    };
    match memu_json(
        client
            .patch(url)
            .query(&[
                ("user_id", config.user_id.as_str()),
                ("soul_id", config.soul_id.as_str()),
            ])
            .json(&body),
        "memU soul summary update",
    )
    .await
    {
        Ok(body) => updated_soul_summary_response(&state, body, &config),
        Err(response) => response,
    }
}

pub async fn approve_soul_summary(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
    body: web::Json<SummaryGuard>,
) -> HttpResponse {
    approve_summary(
        request,
        state,
        "soul-summary",
        &path.into_inner(),
        body.into_inner(),
        false,
    )
    .await
}

async fn approve_summary(
    request: HttpRequest,
    state: web::Data<AppState>,
    kind: &str,
    id: &str,
    body: SummaryGuard,
    atom_response: bool,
) -> HttpResponse {
    if body.summaries_revision.is_none() || body.displayed_summary.is_none() {
        return HttpResponse::BadRequest().json(json!({"error": "summary snapshot is required"}));
    }
    if kind == "category"
        && (body.displayed_title.is_none() || body.displayed_description.is_none())
    {
        return HttpResponse::BadRequest()
            .json(json!({"error": "complete category snapshot is required"}));
    }
    let config = match session(&state, &request).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    let client = match client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    let url = match memu_url(&config.base_url, &[kind, id, "approve"]) {
        Ok(url) => url,
        Err(response) => return response,
    };
    match memu_json(
        client
            .post(url)
            .query(&[
                ("user_id", config.user_id.as_str()),
                ("soul_id", config.soul_id.as_str()),
            ])
            .json(&body),
        "memU summary approve",
    )
    .await
    {
        Ok(body) if atom_response => updated_atom_response(&state, body, &config),
        Ok(body) => updated_soul_summary_response(&state, body, &config),
        Err(response) => response,
    }
}

pub async fn delete_memory(
    request: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
    guard: web::Query<MemoryDeleteGuard>,
) -> HttpResponse {
    let config = match session(&state, &request).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    let client = match client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    let memory_id = path.into_inner();
    let url = match memu_url(&config.base_url, &["memory", &memory_id]) {
        Ok(url) => url,
        Err(response) => return response,
    };
    match memu_json(
        client.delete(url).query(&[
            ("user_id", config.user_id.as_str()),
            ("soul_id", config.soul_id.as_str()),
            ("displayed_summary", guard.displayed_summary.as_str()),
        ]),
        "memU delete",
    )
    .await
    {
        Ok(body) => {
            broadcast_commit(&state, &config, MemuCommittedChange::Deleted {
                id: memory_id,
                by_agent: false,
            });
            HttpResponse::Ok().json(body)
        }
        Err(response) => response,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soul_summary_response_is_broadcast_even_without_revision() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(1);
        let scope = memu_proxy::MemuScope {
            base_url: "http://localhost".into(),
            user_id: "owner".into(),
            soul_id: "soul".into(),
        };

        broadcast_soul_summary(&tx, &json!({"kind": "narrative_self"}), &scope);

        match rx.try_recv().unwrap() {
            ServerEvent::MemuSoulSummaryChanged { summary, .. } => {
                assert_eq!(summary["kind"], "narrative_self");
            }
            event => panic!("unexpected event: {event:?}"),
        }
    }
}
