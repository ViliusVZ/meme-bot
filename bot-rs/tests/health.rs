use laravel::testing::prelude::*;

#[laravel::test(app = app::testing::create)]
async fn health_reports_the_version(app: Application) {
    app.get("/health")
        .await
        .assert_ok()
        .assert_json(json!({ "ok": true, "version": "dev", "framework": laravel::VERSION }));
}
