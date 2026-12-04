//! Port of `runtime.ts` (the service graph) and the registration half of `app.ts`. Each package
//! adds its services, ticks and routes here, one line each, in its own section.
//!
//! Every service is built from the container, so a test can swap any of them before first use
//! (`testing::Harness` swaps the clock, the random source and the outbound transport).

use std::sync::Arc;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use crate::alerts::Alerts;
use crate::background::Background;
use crate::channels::Channels;
use crate::clock::Clock;
use crate::config::{AppConfig, EnvSection};
use crate::discord::DiscordApi;
use crate::discord::rest::Rest;
use crate::lifecycle::Lifecycle;
use crate::localtime::LocalTime;
use crate::metrics::Metrics;
use crate::outbound::{Live, Outbound};
use crate::rng::Rng;
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        // OTLP_URL switches the framework's exporter (read from the process: the container's env)
        .with_envs(crate::config::otel_env(|k| std::env::var(k).ok()))
        .with_migrations(migrations())
        .with_services(|app| {
            // ---- WP1
            app.instance(Clock::live());
            // resolved at boot (below), so uptime counts from startup on the bot's clock
            app.singleton(async |app| Ok(Lifecycle::starting(app.resolve::<Clock>().await?.now_ms())));
            app.instance(Rng::live());
            app.instance(Metrics::default());
            app.instance(Channels::default());
            app.singleton(async |app| Ok(AppConfig::from_section(app.config().section::<EnvSection>())?));
            app.singleton_as(async |_| Ok(Arc::new(Live::new()) as Arc<dyn Outbound>));
            app.singleton_as(async |app| {
                let config = app.resolve::<AppConfig>().await?;
                let rest = Rest::new(
                    &config,
                    app.resolve::<dyn Outbound>().await?,
                    (*app.resolve::<Clock>().await?).clone(),
                    app.resolve::<Channels>().await?,
                    app.resolve::<Metrics>().await?,
                );
                Ok(Arc::new(rest) as Arc<dyn DiscordApi>)
            });
            app.singleton(async |app| {
                let config = app.resolve::<AppConfig>().await?;
                Ok(Alerts::new(
                    &config,
                    app.resolve::<dyn DiscordApi>().await?,
                    (*app.resolve::<Clock>().await?).clone(),
                    app.resolve::<Metrics>().await?,
                ))
            });
            app.singleton(async |app| {
                Ok(Background::new(
                    app.resolve::<Alerts>().await?,
                    app.resolve::<Metrics>().await?,
                    (*app.resolve::<Clock>().await?).clone(),
                ))
            });
            app.singleton(async |app| Ok(LocalTime::new(&*app.resolve::<AppConfig>().await?, (*app.resolve::<Clock>().await?).clone())));
            // ---- WP2
            // ---- WP3
            // ---- WP4
            // ---- WP5, WP6
            // ---- WP7
            // ---- WP8
        })
        .with_ticks(|_ticks, _| {
            // ---- WP2: the minute tick, exact timers, the gateway
        })
        // behind Caddy, whose health checks send the container's name as Host: any host, as the Node
        // bot (the framework's default trusts only APP_URL's host and answers 400 to the rest)
        .with_middleware(|middleware, _| {
            middleware.trust_hosts(["*"]);
        })
        .with_middleware(|middleware, _| {
            // Node answered any Host (Caddy and the deploy check call it by name), and every wrong
            // method with Fastify's 404; bodies up to 1 MiB
            middleware.trust_hosts(["*"]);
            middleware.append(routes::shell::FastifyShape);
            middleware.append(laravel::http::middleware::LimitBody::bytes(routes::shell::BODY_LIMIT));
        })
        .with_routing(|routing, _| {
            routing.routes(routes::health::routes);
            routing.routes(routes::shell::routes);
            // ---- WP3: /interactions, /ingest, /admin/*, /jokes*
            // ---- WP7: /news/*
        })
        .booted(async |app| {
            // a missing variable stops startup, naming them all (config.ts)
            app.resolve::<AppConfig>().await?;
            app.resolve::<Lifecycle>().await?;
            Ok(())
        })
}

pub fn create() -> Application {
    configure().create()
}
