//! The request expiry task (issue #395, ADR 0013): the `requests.expire`
//! scheduled task expires due `pending` requests and audits each move.

use std::time::{Duration, Instant};

use api::AppState;
use api::scheduler::Scheduler;
use better_auth::seaorm::sea_orm::{ActiveModelTrait, Set};
use db::audit::Filter;
use db::entities::media_requests;
use unseenarr_core::request::State;

const PAST: &str = "2026-01-01T00:00:00.000Z";
const FAR_FUTURE: &str = "2999-01-01T00:00:00.000Z";

async fn insert_request(
    state: &AppState,
    tmdb_id: i32,
    state_name: State,
    expires_at: Option<&str>,
) -> i32 {
    let library_id = db::libraries::default_id(&state.db).await.unwrap().unwrap();
    media_requests::ActiveModel {
        target_kind: Set("movie".into()),
        tmdb_id: Set(Some(tmdb_id)),
        title: Set(format!("Movie {tmdb_id}")),
        library_id: Set(library_id),
        requester_name: Set("Requester".into()),
        state: Set(state_name.as_str().into()),
        expires_at: Set(expires_at.map(str::to_owned)),
        created_at: Set(PAST.into()),
        updated_at: Set(PAST.into()),
        ..Default::default()
    }
    .insert(&state.db)
    .await
    .unwrap()
    .id
}

async fn wait_for_task_ok(state: &AppState, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(row) = db::tasks::find(&state.db, name).await.unwrap()
            && row.last_status.as_deref() == Some("ok")
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {name} to report ok"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_expiry_task_expires_due_pending_requests_and_audits_them() {
    let (db, _dir) = db::testing::temp_db().await;
    let state = AppState::new(db, "test secret", None).await.unwrap();

    let due = insert_request(&state, 1, State::Pending, Some(PAST)).await;
    let not_yet = insert_request(&state, 2, State::Pending, Some(FAR_FUTURE)).await;
    let approved = insert_request(&state, 3, State::Approved, Some(PAST)).await;

    // The interval setting drives the registered task interval.
    db::settings::set_i64(&state.db, "tasks.requests_expire_interval_hours", 2)
        .await
        .unwrap();
    let scheduler = Scheduler::new(state.clone()).await.unwrap();
    let row = db::tasks::find(&state.db, "requests.expire")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.interval_seconds, 7200);

    // No spawn: the loop would run every task. Trigger this one by hand.
    scheduler.trigger("requests.expire").await.unwrap();
    wait_for_task_ok(&state, "requests.expire").await;

    assert_eq!(
        db::requests::find(&state.db, due)
            .await
            .unwrap()
            .unwrap()
            .state,
        "expired"
    );
    assert_eq!(
        db::requests::find(&state.db, not_yet)
            .await
            .unwrap()
            .unwrap()
            .state,
        "pending"
    );
    assert_eq!(
        db::requests::find(&state.db, approved)
            .await
            .unwrap()
            .unwrap()
            .state,
        "approved"
    );

    let (rows, total) = db::audit::list(
        &state.db,
        &Filter {
            action: Some("request.expired".into()),
            ..Default::default()
        },
        1,
        50,
    )
    .await
    .unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor_user_id, None);
    assert_eq!(rows[0].actor_name, "system");
    assert_eq!(rows[0].api_key_id, None);
    assert_eq!(rows[0].target_kind.as_deref(), Some("request"));
    assert_eq!(rows[0].target_id.as_deref(), Some(due.to_string().as_str()));
    let library_id = db::libraries::default_id(&state.db).await.unwrap().unwrap();
    assert_eq!(
        rows[0].data,
        Some(serde_json::json!({ "libraryId": library_id, "state": "expired" }))
    );
}
