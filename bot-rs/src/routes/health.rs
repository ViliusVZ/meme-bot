use laravel::prelude::*;
use serde_json::json;

pub fn routes(route: &mut Router) {
    route.get("/health", async || {
        Json(json!({
            "ok": true,
            // the image's git revision (Dockerfile ARG REVISION), as the Node bot reports it; the deploy checks it
            "version": std::env::var("REVISION").unwrap_or_else(|_| "dev".into()),
            "framework": laravel::VERSION,
        }))
    });
}
