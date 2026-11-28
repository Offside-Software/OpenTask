use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::Deserialize;
use sqlx::Row;

use crate::{error::AppError, models::{history::DatabaseActivity, project::{ProjectDashboardMetric, ProjectDashboardResponse}}};
use crate::extractors::auth::OptionalCurrentUser;
use crate::models::bucket::DatabaseBucket;
use crate::models::project::{
    BoardResponse, DatabaseProject, ProjectApiKeyResponse, ProjectMember,
};
use crate::models::safe_id::SafeId;
use crate::models::task::DatabaseTask;
use crate::routes::auth::AppState;
use crate::services::id_generator::next_id;

#[derive(Debug, Deserialize)]
pub struct BoardQuery {
    pub limit_per_bucket: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct MemberPayload {
    pub user_id: Option<SafeId>,
    pub gh_username: Option<String>,
    pub role: Option<String>,
    pub kpi_score: Option<f64>,
    pub max_capacity: Option<i32>,
    pub current_load: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct ProjectInstallationPayload {
    pub installation_id: i64,
    pub account_login: String,
    pub account_type: String,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/projects", post(create_project)
            .get(list_projects))
        .route("/projects/mine", get(list_my_projects))
        .route(
            "/projects/{project_id}",
            get(get_project)
            .put(update_project)
            .delete(delete_project),
        )
        .route("/projects/{project_id}/board", get(get_project_board))
        .route(
            "/projects/{project_id}/installations",
            post(link_project_installation),
        )
        .route(
            "/projects/{project_id}/installations/{installation_id}",
            delete(unlink_project_installation),
        )
        .route(
            "/projects/{project_id}/dashboard",
            get(get_project_dashboard),
        )
        .route(
            "/projects/{project_id}/api-key",
            get(get_project_api_key)
                .post(create_project_api_key)
                .delete(delete_project_api_key),
        )
        .route(
            "/projects/{project_id}/members",
            post(add_project_member).get(list_project_members),
        )
        .route(
            "/projects/{project_id}/members/{member_id}",
            get(get_project_member_by_id)
                .put(update_project_member)
                .delete(remove_project_member),
        )
        .route("/users/me/project_members", get(list_my_project_members))
}

pub async fn create_project(
    State(state): State<AppState>,
    OptionalCurrentUser(user): OptionalCurrentUser,
    Json(payload): Json<DatabaseProject>,
) -> Result<Json<DatabaseProject>, AppError> {
    let project_id = next_id();
    let repos = payload.gh_repo_url.unwrap_or_default();

    let mut tx = state.pool.begin().await?;

    let row = crate::db::query_as::<_, DatabaseProject>(
        r#"
        INSERT INTO opentask.projects (id, name, gh_repo_url, description, created_at, updated_at)
        VALUES ($1, $2, $3, $4, NOW(), NOW())
        RETURNING id, name, gh_repo_url, description, custom_ai_api_key, api_key, created_at, updated_at;
        "#
    )
    .bind(project_id)
    .bind(&payload.name)
    .bind(&repos)
    .bind(&payload.description)
    .fetch_one(&mut *tx)
    .await?;

    // Create default "AI Drafts" bucket
    let bucket_id = next_id();
    crate::db::query(
        r#"
        INSERT INTO opentask.buckets (id, project_id, name, state, is_system_locked, order_idx, created_at)
        VALUES ($1, $2, 'AI Drafts', 'DRAFT', TRUE, 0, NOW());
        "#
    )
    .bind(bucket_id)
    .bind(project_id)
    .execute(&mut *tx)
    .await?;

    // Add creator as MANAGER if authenticated
    if let Some(u) = user {
        let member_id = next_id();
        let _ = crate::db::query(
            r#"
            INSERT INTO opentask.project_member (id, project_id, user_id, role, current_load, gh_username)
            SELECT $1, $2, id, 'MANAGER', 0, gh_username
            FROM opentask.users
            WHERE gh_id = $3 OR gh_username = $4
            LIMIT 1
            ON CONFLICT (user_id, project_id) DO NOTHING;
            "#
        )
        .bind(member_id)
        .bind(project_id)
        .bind(u.id.to_string())
        .bind(&u.login)
        .execute(&mut *tx)
        .await;
    }

    tx.commit().await?;
    state.realtime.publish(project_id, "project", "created", Some(project_id));

    Ok(Json(row))
}

pub async fn list_projects(
    State(state): State<AppState>,
) -> Result<Json<Vec<DatabaseProject>>, AppError> {
    let rows = crate::db::query_as::<_, DatabaseProject>(
        r#"
        SELECT id, name, gh_repo_url, description, custom_ai_api_key, api_key, created_at, updated_at
        FROM opentask.projects
        ORDER BY created_at DESC;
        "#
    )
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

pub async fn list_my_projects(
    State(state): State<AppState>,
    OptionalCurrentUser(user): OptionalCurrentUser,
) -> Result<Json<Vec<DatabaseProject>>, AppError> {
    let u = match user {
        Some(u) => u,
        None => return list_projects(State(state)).await,
    };

    let rows = crate::db::query_as::<_, DatabaseProject>(
        r#"
        SELECT DISTINCT p.id, p.name, p.gh_repo_url, p.description, p.custom_ai_api_key, p.api_key, p.created_at, p.updated_at
        FROM opentask.projects p
        JOIN opentask.project_member pm ON p.id = pm.project_id
        JOIN opentask.users u ON pm.user_id = u.id
        WHERE u.gh_id = $1 OR u.gh_username = $2
        ORDER BY p.created_at DESC;
        "#
    )
    .bind(u.id.to_string())
    .bind(&u.login)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

async fn ensure_project_member(
    pool: &sqlx::PgPool,
    project_id: i64,
    user: &crate::models::user::GitHubUserResponse,
) -> Result<(), AppError> {
    let is_member: Option<i32> = crate::db::query_scalar(
        r#"
        SELECT 1
        FROM opentask.project_member pm
        JOIN opentask.users u ON pm.user_id = u.id
        WHERE pm.project_id = $1
          AND (u.gh_id = $2 OR u.gh_username = $3)
        LIMIT 1;
        "#,
    )
    .bind(project_id)
    .bind(user.id.to_string())
    .bind(&user.login)
    .fetch_optional(pool)
    .await?;

    if is_member.is_none() {
        return Err(AppError::NotFound(format!("Project {project_id} not found")));
    }

    Ok(())
}

pub async fn get_project(
    State(state): State<AppState>,
    OptionalCurrentUser(user): OptionalCurrentUser,
    Path(project_id): Path<SafeId>,
) -> Result<Json<DatabaseProject>, AppError> {
    if let Some(ref u) = user {
        ensure_project_member(&state.pool, project_id.0, u).await?;
    }

    let row = crate::db::query_as::<_, DatabaseProject>(
        r#"
        SELECT id, name, gh_repo_url, description, custom_ai_api_key, api_key, created_at, updated_at
        FROM opentask.projects
        WHERE id = $1
        LIMIT 1;
        "#
    )
    .bind(project_id.0)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("Project {project_id} not found")))?;

    Ok(Json(row))
}

pub async fn update_project(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
    Json(payload): Json<DatabaseProject>,
) -> Result<Json<DatabaseProject>, AppError> {
    let repos = payload.gh_repo_url.unwrap_or_default();

    let row = crate::db::query_as::<_, DatabaseProject>(
        r#"
        UPDATE opentask.projects
        SET name = COALESCE($1, name),
            gh_repo_url = $2,
            description = COALESCE($3, description),
            updated_at = NOW()
        WHERE id = $4
        RETURNING id, name, gh_repo_url, description, custom_ai_api_key, api_key, created_at, updated_at;
        "#
    )
    .bind(payload.name)
    .bind(&repos)
    .bind(payload.description)
    .bind(project_id.0)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("Project {project_id} not found")))?;

    state.realtime.publish(project_id.0, "project", "updated", Some(project_id.0));
    Ok(Json(row))
}

pub async fn delete_project(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
) -> Result<StatusCode, AppError> {
    let res = crate::db::query("DELETE FROM opentask.projects WHERE id = $1;")
        .bind(project_id.0)
        .execute(&state.pool)
        .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::NotFound(format!(
            "Project {project_id} not found"
        )));
    }

    state.realtime.publish(project_id.0, "project", "deleted", Some(project_id.0));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_project_board(
    State(state): State<AppState>,
    OptionalCurrentUser(user): OptionalCurrentUser,
    Path(project_id): Path<SafeId>,
    Query(query): Query<BoardQuery>,
) -> Result<Json<BoardResponse>, AppError> {
    if let Some(ref u) = user {
        ensure_project_member(&state.pool, project_id.0, u).await?;
    }

    let mut buckets = crate::db::query_as::<_, DatabaseBucket>(
        r#"
        SELECT id, project_id, name, description, state, is_system_locked, order_idx, NULL::BIGINT as task_count, created_at, updated_at
        FROM opentask.buckets
        WHERE project_id = $1
        ORDER BY order_idx ASC;
        "#
    )
    .bind(project_id.0)
    .fetch_all(&state.pool)
    .await?;

    let counts = crate::db::query(
        "SELECT bucket_id, COUNT(*) as count FROM opentask.tasks WHERE project_id = $1 GROUP BY bucket_id;"
    )
    .bind(project_id.0)
    .fetch_all(&state.pool)
    .await?;

    let count_map: std::collections::HashMap<Option<i64>, i64> = counts
        .into_iter()
        .map(|r| {
            let bid: Option<i64> = r.try_get("bucket_id").ok();
            let count: i64 = r.try_get("count").unwrap_or(0);
            (bid, count)
        })
        .collect();

    for b in &mut buckets {
        if let Some(id) = b.id {
            b.task_count = Some(count_map.get(&Some(id.0)).copied().unwrap_or(0));
        }
    }

    let limit = query.limit_per_bucket.unwrap_or(20);
    let tasks = crate::db::query_as::<_, DatabaseTask>(
        r#"
        SELECT id, project_id, bucket_id, meeting_id,
               parent_task_id, lead_assignee_id, suggested_assignee_id,
               COALESCE(assignee_ids, '{}'::BIGINT[]) as assignee_ids,
               title, description, type as task_type, weight, branch_name, repo_url,
               COALESCE(attachments, '[]'::jsonb) as attachments,
               COALESCE(diagram_ids, '{}'::BIGINT[]) as diagram_ids,
               start_date, target_date, completed_at,
               last_activity_at, order_idx, created_at, updated_at
        FROM (
            SELECT *, ROW_NUMBER() OVER (PARTITION BY bucket_id ORDER BY order_idx ASC) as rn
            FROM opentask.tasks
            WHERE project_id = $1
        ) sub
        WHERE rn <= $2
        ORDER BY order_idx ASC;
        "#
    )
    .bind(project_id.0)
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(BoardResponse { buckets, tasks }))
}

pub async fn get_project_dashboard(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
) -> Result<Json<ProjectDashboardResponse>, AppError> {

    // 1. Fetch project mebers with user info
    let mut members = crate::db::query_as::<_, ProjectMember>(
        r#"
            SELECT pm.id, pm.user_id, pm.project_id, pm.role, pm.kpi_score, pm.max_capacity, pm.current_load,
                COALESCE(pm.gh_username, u.gh_username) as gh_username,
                u.display_name,
                CASE
                    WHEN COALESCE(pm.gh_username, u.gh_username) IS NOT NULL
                    THEN 'https://github.com/' || COALESCE(pm.gh_username, u.gh_username) || '.png?size=64'
                    ELSE NULL
                END as avatar_url,
                0::BIGINT as task_count,
                0::BIGINT as task_point
            FROM opentask.project_member pm
            LEFT JOIN opentask.users u ON pm.user_id = u.id
            WHERE pm.project_id = $1
            ORDER BY pm.id ASC;
            "#
        )
        .bind(project_id.0)
        .fetch_all(&state.pool)
        .await?;

    // 2. Fetch tasks to calculate workload per member
    struct TaskWorkload {
        lead_assignee_id: Option<SafeId>,
        weight: i32,
        bucket_state: Option<String>,
    }

    let task_rows = crate::db::query(
        r#"
            SELECT t.id, t.lead_assignee_id, COALESCE(t.weight, 3) AS weight, b.state AS bucket_state
            FROM opentask.tasks t
            LEFT JOIN opentask.buckets b ON t.bucket_id = b.id
            WHERE t.project_id = $1
            "#
        )
        .bind(project_id.0)
        .fetch_all(&state.pool)
        .await?;


    let tasks: Vec<TaskWorkload> = task_rows
        .into_iter()
        .map(|r| TaskWorkload {
            lead_assignee_id: r.try_get::<Option<i64>, _>("lead_assignee_id").ok().flatten().map(SafeId),
            weight: r.try_get::<i32, _>("weight").unwrap_or(3),
            bucket_state: r.try_get::<Option<String>, _>("bucket_state").ok().flatten(),
        })
        .collect();

    // Active (non-completed) assigned tasks vs all assigned tasks fallback
    let active_tasks: Vec<&TaskWorkload> = tasks
        .iter()
        .filter(|t| t.lead_assignee_id.is_some()  && t.bucket_state.as_deref() != Some("COMPLETED"))
        .collect();


    let candidate_tasks: Vec<&TaskWorkload> = if !active_tasks.is_empty() {
        active_tasks
    } else {
        tasks
        .iter()
        .filter(|t| t.lead_assignee_id.is_some())
        .collect()
    };

    let total_weight: i64 = candidate_tasks
        .iter()
        .map(|t| t.weight as i64)
        .sum();

    // 3. Compute workload per member and update DB
    for m in &mut members {
        let m_tasks: Vec<&&TaskWorkload> = candidate_tasks
            .iter()
            .filter(|t| t.lead_assignee_id == Some(m.user_id))
            .collect();

        let m_weight: i64 = m_tasks.iter().map(|t| t.weight as i64).sum();
        let m_count = m_tasks.len() as i64;

        let calc_load = if total_weight > 0 {
            ((m_weight as f64 / total_weight as f64) * 100.0).round() as i32
        } else {
            0
        };

        m.current_load = Some(calc_load);
        m.task_count = Some(m_count);
        m.task_points = Some(m_weight);

        if let Some(mid) = m.id {
            let _ = crate::db::query("UPDATE opentask.project_member SET current_load = $1 WHERE id = $2;")
                .bind(calc_load)
                .bind(mid.0)
                .execute(&state.pool)
                .await?;
        }
    }

    // 4. Fetch recent activities (limit 20)
    let activities = crate::db::query_as::<_, DatabaseActivity>(
            r#"
            SELECT id, project_id, user_name, action, target, created_at
            FROM opentask.activities
            WHERE project_id = $1
            ORDER BY created_at DESC
            LIMIT 20;
            "#
        )
        .bind(project_id.0)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();

    // 5. Calculate metrics (e.g task completion). Drafts are not accepted work yet, so they are
    // counted apart and left out of the progress.
    let counts_row = crate::db::query(
            r#"
            SELECT
                COUNT(*) FILTER (WHERE b.state = 'COMPLETED') AS completed,
                COUNT(*) FILTER (WHERE b.state <> 'DRAFT') AS total,
                COUNT(*) FILTER (WHERE b.state = 'DRAFT') AS drafts
            FROM opentask.tasks t
            JOIN opentask.buckets b ON t.bucket_id = b.id
            WHERE t.project_id = $1
            "#
        )
        .bind(project_id.0)
        .fetch_optional(&state.pool)
        .await?;


    let (completed, total, drafts): (i64, i64, i64) = counts_row
        .map(|r| {
            let comp: i64 = r.try_get("completed").unwrap_or(0);
            let tot: i64 = r.try_get("total").unwrap_or(0);
            let drafts: i64 = r.try_get("drafts").unwrap_or(0);
            (comp, tot, drafts)
        })
        .unwrap_or((0, 0, 0));

    let progress = if total > 0 {
        ((completed as f64 / total as f64) * 100.0).round() as i32
    } else {
        0
    };

    let metrics = vec![ProjectDashboardMetric {
        label: "Task Completion".to_string(),
        value: format!("{completed}/{total}"),
        progress,
        status: Some(if progress >= 50 {"ON_TRACK".to_string()} else { "AT_RISK".to_string()} ),
        target_label: Some("100% by deadline".to_string()),
        draft_tasks: Some(drafts),
    }];

    Ok(Json(ProjectDashboardResponse {
        members,
        metrics,
        activities
    }))
}

pub async fn get_project_api_key(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
) -> Result<Json<ProjectApiKeyResponse>, AppError> {
    let row = crate::db::query("SELECT api_key FROM opentask.projects WHERE id = $1;")
        .bind(project_id.0)
        .fetch_optional(&state.pool)
        .await?;

    let key = row
        .and_then(|r| r.try_get::<Option<String>, _>("api_key").ok())
        .flatten()
        .ok_or_else(|| AppError::NotFound("API key not generated for this project".to_string()))?;

    Ok(Json(ProjectApiKeyResponse {
        project_id,
        api_key: key,
    }))
}

pub async fn create_project_api_key(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
) -> Result<Json<ProjectApiKeyResponse>, AppError> {
    let generated = format!(
        "opk_{:x}{:x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    );

    let res = crate::db::query("UPDATE opentask.projects SET api_key = $1, updated_at = NOW() WHERE id = $2;")
        .bind(&generated)
        .bind(project_id.0)
        .execute(&state.pool)
        .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("Project {project_id} not found")));
    }

    Ok(Json(ProjectApiKeyResponse {
        project_id,
        api_key: generated,
    }))
}

pub async fn delete_project_api_key(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
) -> Result<StatusCode, AppError> {
    let res = crate::db::query("UPDATE opentask.projects SET api_key = NULL, updated_at = NOW() WHERE id = $1;")
        .bind(project_id.0)
        .execute(&state.pool)
        .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("Project {project_id} not found")));
    }

    Ok(StatusCode::NO_CONTENT)
}

pub async fn add_project_member(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
    Json(payload): Json<MemberPayload>,
) -> Result<Json<ProjectMember>, AppError> {
    let member_id = next_id();
    let role = payload.role.unwrap_or_else(|| "PROGRAMMER".to_string());

    let mut resolved_user_id = payload.user_id.map(|u| u.0);
    let mut resolved_gh_username = payload.gh_username.clone();

    if resolved_user_id.is_none() && resolved_gh_username.is_some() {
        if let Ok(u) = crate::routes::auth::get_or_create_user(
            &state.pool,
            None,
            None,
            resolved_gh_username.as_deref(),
            None,
            None,
            None,
        )
        .await
        {
            resolved_user_id = u.id.map(|id| id.0);
        }
    } else if let Some(uid) = resolved_user_id {
        if resolved_gh_username.is_none() {
            let row = crate::db::query("SELECT gh_username FROM opentask.users WHERE id = $1;")
                .bind(uid)
                .fetch_optional(&state.pool)
                .await
                .ok()
                .flatten();
            if let Some(r) = row {
                resolved_gh_username = r.try_get::<Option<String>, _>("gh_username").ok().flatten();
            }
        }
    }

    let uid = match resolved_user_id {
        Some(id) => id,
        None => {
            return Err(AppError::BadRequest(
                "user_id or valid gh_username is required".to_string(),
            ));
        }
    };

    let row = crate::db::query_as::<_, ProjectMember>(
        r#"
        INSERT INTO opentask.project_member (id, project_id, user_id, role, kpi_score, max_capacity, current_load, gh_username)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        ON CONFLICT (user_id, project_id) DO UPDATE 
        SET role = EXCLUDED.role,
            gh_username = COALESCE(EXCLUDED.gh_username, opentask.project_member.gh_username)
        RETURNING id, project_id, user_id, role, kpi_score, max_capacity, current_load, gh_username,
                  (SELECT display_name FROM opentask.users WHERE id = opentask.project_member.user_id) as display_name,
                  CASE 
                      WHEN gh_username IS NOT NULL 
                      THEN 'https://github.com/' || gh_username || '.png?size=64'
                      ELSE NULL
                  END as avatar_url;
        "#
    )
    .bind(member_id)
    .bind(project_id.0)
    .bind(uid)
    .bind(role)
    .bind(payload.kpi_score.unwrap_or(0.0))
    .bind(payload.max_capacity.unwrap_or(10))
    .bind(payload.current_load.unwrap_or(0))
    .bind(resolved_gh_username)
    .fetch_one(&state.pool)
    .await?;

    state.realtime.publish(project_id.0, "member", "upserted", row.id.as_ref().map(|id| id.0));
    Ok(Json(row))
}

pub async fn update_project_member(
    State(state): State<AppState>,
    Path((project_id, member_id)): Path<(SafeId, SafeId)>,
    Json(payload): Json<MemberPayload>,
) -> Result<Json<ProjectMember>, AppError> {
    let row = crate::db::query_as::<_, ProjectMember>(
        r#"
        UPDATE opentask.project_member
        SET role = COALESCE($1, role),
            kpi_score = COALESCE($2, kpi_score),
            max_capacity = COALESCE($3, max_capacity),
            current_load = COALESCE($4, current_load)
        WHERE id = $5 AND project_id = $6
        RETURNING id, project_id, user_id, role, kpi_score, max_capacity, current_load, gh_username,
                  (SELECT display_name FROM opentask.users WHERE id = opentask.project_member.user_id) as display_name,
                  CASE
                      WHEN gh_username IS NOT NULL
                      THEN 'https://github.com/' || gh_username || '.png?size=64'
                      ELSE NULL
                  END as avatar_url;
        "#,
    )
    .bind(payload.role)
    .bind(payload.kpi_score)
    .bind(payload.max_capacity)
    .bind(payload.current_load)
    .bind(member_id.0)
    .bind(project_id.0)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("member: {member_id} not found in project {project_id}")))?;

    state.realtime.publish(project_id.0, "member", "updated", Some(member_id.0));
    Ok(Json(row))
}

pub async fn remove_project_member(
    State(state): State<AppState>,
    Path((project_id, member_id)): Path<(SafeId, SafeId)>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;

    // Task assignee columns reference users.id, while the route receives
    // project_member.id. Resolve the member's user_id before clearing tasks.
    crate::db::query(
        r#"
        UPDATE opentask.tasks t
        SET lead_assignee_id = CASE
                WHEN t.lead_assignee_id = pm.user_id THEN NULL
                ELSE t.lead_assignee_id
            END,
            suggested_assignee_id = CASE
                WHEN t.suggested_assignee_id = pm.user_id THEN NULL
                ELSE t.suggested_assignee_id
            END
        FROM opentask.project_member pm
        WHERE pm.id = $1
          AND pm.project_id = $2
          AND t.project_id = $2
          AND (t.lead_assignee_id = pm.user_id OR t.suggested_assignee_id = pm.user_id);
        "#
    )
    .bind(member_id.0)
    .bind(project_id.0)
    .execute(&mut *tx)
    .await?;

    let res = crate::db::query(
        r#"
        DELETE FROM opentask.project_member WHERE id = $1 AND project_id = $2;
        "#
    )
    .bind(member_id.0)
    .bind(project_id.0)
    .execute(&mut *tx)
    .await?;

    if res.rows_affected() == 0 {
        tx.rollback().await?;
        return Err(AppError::NotFound(format!("member: {member_id} not found in project {project_id}")));
    }

    tx.commit().await?;

    state.realtime.publish(project_id.0, "member", "deleted", Some(member_id.0));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_project_members(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
) -> Result<Json<Vec<ProjectMember>>, AppError> {
    let rows = crate::db::query_as::<_, ProjectMember>(
        r#"
        SELECT pm.id, pm.project_id, pm.user_id, pm.role, pm.kpi_score, pm.max_capacity, pm.current_load,
               COALESCE(pm.gh_username, u.gh_username) as gh_username,
               u.display_name,
               CASE 
                   WHEN COALESCE(pm.gh_username, u.gh_username) IS NOT NULL 
                   THEN 'https://github.com/' || COALESCE(pm.gh_username, u.gh_username) || '.png?size=64'
                   ELSE NULL
               END as avatar_url
        FROM opentask.project_member pm
        LEFT JOIN opentask.users u ON pm.user_id = u.id
        WHERE pm.project_id = $1
        ORDER BY pm.id ASC;
        "#
    )
    .bind(project_id.0)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

pub async fn list_my_project_members(
    State(state): State<AppState>,
    OptionalCurrentUser(user): OptionalCurrentUser,
) -> Result<Json<Vec<ProjectMember>>, AppError> {
    let u = match user {
        Some(u) => u,
        None => return Ok(Json(vec![])),
    };

    let rows = crate::db::query_as::<_, ProjectMember>(
        r#"
        SELECT pm.id, pm.project_id, pm.user_id, pm.role, pm.kpi_score, pm.max_capacity, pm.current_load,
               COALESCE(pm.gh_username, u.gh_username) as gh_username,
               u.display_name,
               CASE 
                   WHEN COALESCE(pm.gh_username, u.gh_username) IS NOT NULL 
                   THEN 'https://github.com/' || COALESCE(pm.gh_username, u.gh_username) || '.png?size=64'
                   ELSE NULL
               END as avatar_url
        FROM opentask.project_member pm
        JOIN opentask.users u ON pm.user_id = u.id
        WHERE u.gh_id = $1 OR u.gh_username = $2;
        "#
    )
    .bind(u.id.to_string())
    .bind(&u.login)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows))
}

pub async fn link_project_installation(
    State(state): State<AppState>,
    Path(project_id): Path<SafeId>,
    Json(payload): Json<ProjectInstallationPayload>,
) -> Result<StatusCode, AppError> {
    if payload.installation_id <= 0
        || payload.account_login.trim().is_empty()
        || payload.account_type.trim().is_empty()
    {
        return Err(AppError::BadRequest(
            "A valid installation ID and GitHub account are required".to_string(),
        ));
    }

    let project_exists = crate::db::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM opentask.projects WHERE id = $1);",
    )
    .bind(project_id.0)
    .fetch_one(&state.pool)
    .await?;
    if !project_exists {
        return Err(AppError::NotFound(format!("Project {project_id} not found")));
    }

    crate::db::query(
        r#"
        INSERT INTO opentask.github_installations
            (id, installation_id, account_login, account_type, project_id)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (installation_id, project_id) DO UPDATE
        SET account_login = EXCLUDED.account_login,
            account_type = EXCLUDED.account_type;
        "#,
    )
    .bind(next_id())
    .bind(payload.installation_id)
    .bind(payload.account_login.trim())
    .bind(payload.account_type.trim())
    .bind(project_id.0)
    .execute(&state.pool)
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

pub async fn unlink_project_installation(
    State(state): State<AppState>,
    Path((project_id, installation_id)): Path<(SafeId, i64)>,
) -> Result<StatusCode, AppError> {
    crate::db::query(
        "DELETE FROM opentask.github_installations WHERE project_id = $1 AND installation_id = $2;",
    )
    .bind(project_id.0)
    .bind(installation_id)
    .execute(&state.pool)
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_project_member_by_id(
    State(state): State<AppState>,
    Path((project_id, member_id)): Path<(SafeId, SafeId)>,
) -> Result<Json<ProjectMember>, AppError> {
    let row = crate::db::query_as::<_, ProjectMember>(
        r#"
        SELECT pm.id, pm.project_id, pm.user_id, pm.role, pm.kpi_score, pm.max_capacity, pm.current_load,
               COALESCE(pm.gh_username, u.gh_username) as gh_username,
               u.display_name,
               CASE 
                   WHEN COALESCE(pm.gh_username, u.gh_username) IS NOT NULL 
                   THEN 'https://github.com/' || COALESCE(pm.gh_username, u.gh_username) || '.png?size=64'
                   ELSE NULL
               END as avatar_url
        FROM opentask.project_member pm
        LEFT JOIN opentask.users u ON pm.user_id = u.id
        WHERE pm.project_id = $1 AND (pm.user_id = $2 OR pm.id = $2)
        LIMIT 1;
        "#
    )
    .bind(project_id.0)
    .bind(member_id.0)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Project member not found".to_string()))?;

    Ok(Json(row))
}
