use laravel::prelude::*;
use serde_json::json;

pub fn routes(route: &mut Router) {
    route.get("/health", async || {
        Json(json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "framework": laravel::VERSION,
        }))
    });
}
