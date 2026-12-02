use axum::{
    extract::{Path, Query, State},
    routing::{get, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::models::alert::DatabaseAlert;
use crate::models::safe_id::SafeId;
use crate::routes::auth::AppState;

#[derive(Debug, Deserialize)]
pub struct UpdateAlertPayload {
    pub is_resolved: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct BatchResolveAlertsPayload {
    #[serde(default)]
    pub alert_ids: Vec<SafeId>,
    #[serde(default)]
    pub resolve_all: bool,
    pub user_id: Option<SafeId>,
    pub is_resolved: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct AlertListQuery {
    pub user_id: Option<SafeId>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/alerts", get(list_all_alerts))
        .route("/alerts/batch-resolve", put(batch_resolve_alerts).post(batch_resolve_alerts))
        .route("/users/{user_id}/alerts", get(list_user_alerts))
        .route("/alerts/{alert_id}", get(get_alert).put(update_alert))
}

pub async fn list_all_alerts(
    State(state): State<AppState>,
    Query(query): Query<AlertListQuery>,
) -> Result<Json<Vec<DatabaseAlert>>, AppError> {
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);
    let ttl_days = state.config.general_alert_ttl_days;

    let rows = if let Some(uid) = query.user_id {
        crate::db::query_as::<_, DatabaseAlert>(
            r#"
            SELECT id, user_id, context_id, project_id,
                   title, description, type as alert_type, severity, suggested_actions, is_resolved, pr_url, created_at, updated_at
            FROM opentask.alerts
            WHERE (user_id = $1 OR user_id IS NULL)
              AND (
                  $4 <= 0
                  OR created_at >= NOW() - make_interval(days => $4)
                  OR type = 'PR_REVIEWED'
                  OR type ILIKE 'PR_%'
                  OR type ILIKE '%AI_REVIEW%'
                  OR (pr_url IS NOT NULL AND BTRIM(pr_url) <> '')
              )
            ORDER BY created_at DESC
            LIMIT $2 OFFSET $3;
            "#
        )
        .bind(uid.0)
        .bind(limit)
        .bind(offset)
        .bind(ttl_days)
        .fetch_all(&state.pool)
        .await?
    } else {
        crate::db::query_as::<_, DatabaseAlert>(
            r#"
            SELECT id, user_id, context_id, project_id,
                   title, description, type as alert_type, severity, suggested_actions, is_resolved, pr_url, created_at, updated_at
            FROM opentask.alerts
            WHERE (
                $3 <= 0
                OR created_at >= NOW() - make_interval(days => $3)
                OR type = 'PR_REVIEWED'
                OR type ILIKE 'PR_%'
                OR type ILIKE '%AI_REVIEW%'
                OR (pr_url IS NOT NULL AND BTRIM(pr_url) <> '')
            )
            ORDER BY created_at DESC
            LIMIT $1 OFFSET $2;
            "#
        )
        .bind(limit)
        .bind(offset)
        .bind(ttl_days)
        .fetch_all(&state.pool)
        .await?
    };

    Ok(Json(rows))
}

pub async fn list_user_alerts(
    State(state): State<AppState>,
    Path(user_id): Path<SafeId>,
) -> Result<Json<Vec<DatabaseAlert>>, AppError> {
    let ttl_days = state.config.general_alert_ttl_days;
    let rows = crate::db::query_as::<_, DatabaseAlert>(
        r#"
        SELECT id, user_id, context_id, project_id,
               title, description, type as alert_type, severity, suggested_actions, is_resolved, pr_url, created_at, updated_at
        FROM opentask.alerts
        WHERE (user_id = $1 OR user_id IS NULL)
          AND is_resolved = FALSE
          AND (
              $2 <= 0
              OR created_at >= NOW() - make_interval(days => $2)
              OR type = 'PR_REVIEWED'
              OR type ILIKE 'PR_%'
              OR type ILIKE '%AI_REVIEW%'
              OR (pr_url IS NOT NULL AND BTRIM(pr_url) <> '')
          )
        ORDER BY created_at DESC
        LIMIT 200;
        "#
    )
    .bind(user_id.0)
    .bind(ttl_days)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

pub async fn batch_resolve_alerts(
    State(state): State<AppState>,
    Json(payload): Json<BatchResolveAlertsPayload>,
) -> Result<Json<Value>, AppError> {
    let target = payload.is_resolved.unwrap_or(true);

    let updated = if payload.resolve_all {
        let uid = payload
            .user_id
            .ok_or_else(|| AppError::BadRequest("user_id is required when resolve_all is true".to_string()))?;

        crate::db::query(
            r#"
            UPDATE opentask.alerts
            SET is_resolved = $1,
                updated_at = NOW()
            WHERE (user_id = $2 OR user_id IS NULL)
              AND COALESCE(is_resolved, FALSE) != $1;
            "#,
        )
        .bind(target)
        .bind(uid.0)
        .execute(&state.pool)
        .await?
        .rows_affected()
    } else {
        if payload.alert_ids.is_empty() {
            return Ok(Json(json!({ "status": "ok", "updated": 0 })));
        }

        let raw_ids: Vec<i64> = payload.alert_ids.iter().map(|id| id.0).collect();
        crate::db::query(
            r#"
            UPDATE opentask.alerts
            SET is_resolved = $1,
                updated_at = NOW()
            WHERE id = ANY($2);
            "#,
        )
        .bind(target)
        .bind(&raw_ids)
        .execute(&state.pool)
        .await?
        .rows_affected()
    };

    Ok(Json(json!({
        "status": "ok",
        "updated": updated
    })))
}

pub async fn get_alert(
    State(state): State<AppState>,
    Path(alert_id): Path<SafeId>,
) -> Result<Json<DatabaseAlert>, AppError> {
    let row = crate::db::query_as::<_, DatabaseAlert>(
        r#"
        SELECT id, user_id, context_id, project_id,
               title, description, type as alert_type, severity, suggested_actions, is_resolved, pr_url, created_at, updated_at
        FROM opentask.alerts
        WHERE id = $1
        LIMIT 1;
        "#
    )
    .bind(alert_id.0)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("Alert {alert_id} not found")))?;

    Ok(Json(row))
}

pub async fn update_alert(
    State(state): State<AppState>,
    Path(alert_id): Path<SafeId>,
    Json(payload): Json<UpdateAlertPayload>,
) -> Result<Json<DatabaseAlert>, AppError> {
    let row = crate::db::query_as::<_, DatabaseAlert>(
        r#"
        UPDATE opentask.alerts
        SET is_resolved = COALESCE($1, is_resolved),
            updated_at = NOW()
        WHERE id = $2
        RETURNING id, user_id, context_id, project_id,
                  title, description, type as alert_type, severity, suggested_actions, is_resolved, pr_url, created_at, updated_at;
        "#
    )
    .bind(payload.is_resolved)
    .bind(alert_id.0)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("Alert {alert_id} not found")))?;

    Ok(Json(row))
}
