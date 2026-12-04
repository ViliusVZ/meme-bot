use std::sync::Arc;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::discord::api::{DiscordApi, Twilight};
use crate::discord::voice::Voice;
use crate::discord::{DiscordConfig, gateway, interactions};
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_services(|app| {
            app.instance(Voice::default());
            app.singleton_as(async |app| {
                let config = app.config().section::<DiscordConfig>();
                let http = twilight_http::Client::new(config.token.clone().unwrap_or_default());
                Ok(Arc::new(Twilight { http: Arc::new(http), app_id: config.app_id.unwrap_or(1) }) as Arc<dyn DiscordApi>)
            });
        })
        .with_ticks(|ticks, _| {
            ticks
                .every(5.seconds(), gateway::run)
                .name("discord-gateway")
                .immediately()
                .when(|host| host.is_server());
            ticks
                .every(1.minutes(), crate::night::post_vote_card)
                .name("vote-card")
                .when(|host| host.is_server());
        })
        .with_routing(|routing, config| {
            routing.routes(routes::health::routes);
            routing.routes(|route| {
                route.post("/interactions", interactions::store);
            });
            if config.section::<DiscordConfig>().spike_routes {
                routing.routes(routes::spike::routes);
            }
        })
}

pub fn create() -> Application {
    configure().create()
}
