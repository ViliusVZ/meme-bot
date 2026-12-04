use laravel::testing::prelude::*;

#[laravel::test]
async fn health_reports_the_version(app: Application) {
    app.get("/health")
        .await
        .assert_ok()
        .assert_json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION"), "framework": laravel::VERSION }));
}
