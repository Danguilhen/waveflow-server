//! Quality chosen at approval, member progress, and covers fetched through
//! the server (RFC-033, over the fixture of `worker_jobs`).

use super::worker_jobs::*;
use super::*;

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Clone)]
struct CoverCounter(Arc<AtomicUsize>);

async fn fake_cover(
    axum::extract::State(counter): axum::extract::State<CoverCounter>,
    axum::extract::Path(mbid): axum::extract::Path<uuid::Uuid>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    counter.0.fetch_add(1, Ordering::SeqCst);
    if mbid == group(1) {
        (
            [(axum::http::header::CONTENT_TYPE, "image/png")],
            b"\x89PNG\r\n\x1a\nfixture".to_vec(),
        )
            .into_response()
    } else if mbid == group(2) {
        StatusCode::NOT_FOUND.into_response()
    } else {
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    }
}

#[tokio::test]
async fn an_approver_may_choose_another_quality_for_the_release() {
    let fx = jobs_fixture().await;
    let job = fx.asked(group(1)).await;
    fx.decide(
        &job,
        "approve",
        Some(serde_json::json!({
            "release_mbid": release(1),
            "quality": "lossless",
        })),
    )
    .await
    .assert_status(StatusCode::UNPROCESSABLE_ENTITY)
    .await;

    let approved = fx
        .decide(
            &job,
            "approve",
            Some(serde_json::json!({
                "release_mbid": release(1),
                "quality": "flac",
            })),
        )
        .await
        .assert_status(StatusCode::OK)
        .await;
    assert_eq!(approved["quality"], "flac");
    assert_eq!(approved["payload"]["quality"], "flac");

    let mine = fx.mine(&fx.listener).await;
    assert_eq!(mine[0]["job"]["quality"], "flac");

    let claimed = send_json(
        &fx.router,
        "POST",
        "/api/v2/worker/jobs/claim",
        &fx.worker_token,
        Some(serde_json::json!({"kinds": ["acquire.release"], "wait_seconds": 0})),
    )
    .await
    .assert_status(StatusCode::OK)
    .await;
    assert_eq!(claimed["jobs"][0]["payload"]["quality"], "flac");

    // A member following the request reads the attempt's progress too.
    send_json(
        &fx.router,
        "POST",
        &format!("/api/v2/worker/jobs/{job}/heartbeat"),
        &fx.worker_token,
        Some(serde_json::json!({
            "attempt_id": claimed["jobs"][0]["attempt_id"],
            "phase": "downloading",
            "done": 42,
            "total": 100,
        })),
    )
    .await
    .assert_status(StatusCode::OK)
    .await;
    let mine = fx.mine(&fx.listener).await;
    assert_eq!(mine[0]["job"]["quality"], "flac");
    assert_eq!(mine[0]["job"]["phase"], "downloading");
    assert_eq!(mine[0]["job"]["progress_bytes"], 42);
    assert_eq!(mine[0]["job"]["progress_total"], 100);

    // A later job whose approver picks nothing falls back to Opus 160.
    let other = fx.asked(group(2)).await;
    let defaulted = fx
        .decide(&other, "approve", Some(approval(release(2))))
        .await
        .assert_status(StatusCode::OK)
        .await;
    assert_eq!(defaulted["quality"], "opus-160");
}

#[tokio::test]
async fn catalogue_covers_come_through_the_server_and_are_cached() {
    use waveflow_server::remote::coverart::CoverArtArchive;

    let fx = jobs_fixture().await;
    let asked = Arc::new(AtomicUsize::new(0));
    let cover = axum::Router::new()
        .route(
            "/release-group/{mbid}/front-500",
            axum::routing::get(fake_cover),
        )
        .with_state(CoverCounter(asked.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, cover).await.unwrap() });
    fx.state
        .services
        .use_coverart(CoverArtArchive::with_base(format!("http://{address}")));

    let path = format!("/api/v2/catalog-search/release-groups/{}/cover", group(1));
    let response = send_json(&fx.router, "GET", &path, &fx.listener, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .unwrap(),
        "image/png"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"\x89PNG\r\n\x1a\nfixture");
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    // A second ask is answered from memory.
    let again = send_json(&fx.router, "GET", &path, &fx.listener, None).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    // A record the archive has no cover for is 404, and remembered.
    let missing = format!("/api/v2/catalog-search/release-groups/{}/cover", group(2));
    send_json(&fx.router, "GET", &missing, &fx.listener, None)
        .await
        .assert_status(StatusCode::NOT_FOUND)
        .await;
    send_json(&fx.router, "GET", &missing, &fx.listener, None)
        .await
        .assert_status(StatusCode::NOT_FOUND)
        .await;
    assert_eq!(asked.load(Ordering::SeqCst), 2);

    // An archive that failed is 503 and not remembered.
    let failed = format!("/api/v2/catalog-search/release-groups/{}/cover", group(3));
    send_json(&fx.router, "GET", &failed, &fx.listener, None)
        .await
        .assert_status(StatusCode::SERVICE_UNAVAILABLE)
        .await;
    send_json(&fx.router, "GET", &failed, &fx.listener, None)
        .await
        .assert_status(StatusCode::SERVICE_UNAVAILABLE)
        .await;
    assert_eq!(asked.load(Ordering::SeqCst), 4);

    // A worker credential opens worker routes, never a member's cover.
    send_json(&fx.router, "GET", &path, &fx.worker_token, None)
        .await
        .assert_status(StatusCode::UNAUTHORIZED)
        .await;
}
