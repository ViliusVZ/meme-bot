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
            crate::leadership::services(app);
            app.singleton(async |app| {
                let alerts = app.resolve::<Alerts>().await?;
                let presence = app.resolve::<crate::presence::Presence>().await?;
                let jobs = crate::jobs::Jobs::new(alerts.clone(), app.resolve::<Metrics>().await?, (*app.resolve::<Clock>().await?).clone());
                // the minute jobs: one line each, in any order (jobs::ORDER is the order they run in)
                crate::interactions::jobs(&jobs, &app).await?;
                // WP7: the meme pool's refill, the WoW news, the downtime poll
                let (reddit, news, downtime) = (app.resolve::<crate::reddit::Reddit>().await?, app.resolve::<crate::news::News>().await?, app.resolve::<crate::downtime::Downtime>().await?);
                jobs.register("refill", move || { let r = reddit.clone(); async move { r.maybe_refill().await.map(crate::reddit::Refill::to_json).map_err(crate::alerts::Problem::error) } });
                jobs.register("wow-news", move || { let n = news.clone(); async move { n.check().await.map_err(crate::alerts::Problem::error) } });
                jobs.register("downtime", move || std::future::ready(Ok(downtime.check())));
                crate::gamenight::register_jobs(&jobs, &app.resolve::<crate::gamenight::GameNight>().await?, &app.resolve::<crate::late::LateSlips>().await?);
                jobs.register("voice", crate::botvoice::prewarm_job); // WP8: the bot's likely lines made ahead (resolved when it runs)
                jobs.register("gateway", move || std::future::ready(Ok(alerts.watch_gateway(presence.is_ready()).map_or_else(|| serde_json::json!({}), |mins| serde_json::json!({ "gatewayDown": mins })))));
                crate::voice::register_jobs(&jobs, &app).await?; // WP4: rooms, recaps, cleanup
                crate::spontaneous::register_jobs(&jobs, &app).await?; // WP6: calls, spontaneous
                Ok(jobs)
            });
            // ---- WP3
            crate::interactions::services(app);
            // ---- WP4
            crate::voice::services(app);
            // ---- WP5, WP6
            crate::gamenight::services(app);
            crate::spontaneous::services(app); // WP6
            // ---- WP7
            app.singleton(async |app| Ok(crate::newsfeeds::RedditNews::new(&*app.resolve::<AppConfig>().await?, app.resolve::<dyn Outbound>().await?, (*app.resolve::<Clock>().await?).clone())));
            app.singleton(async |app| Ok(crate::reddit::Reddit::new((*app.resolve::<AppConfig>().await?).clone(), (*app.resolve::<Clock>().await?).clone(), app.resolve::<dyn Outbound>().await?, app.resolve::<crate::newsfeeds::RedditNews>().await?, app.resolve::<Alerts>().await?, app.resolve::<dyn crate::reddit::MemePool>().await.ok())));
            app.singleton(async |app| Ok(crate::news::News::new((*app.resolve::<AppConfig>().await?).clone(), (*app.resolve::<Clock>().await?).clone(), app.resolve::<dyn Outbound>().await?, app.resolve::<dyn DiscordApi>().await?, app.resolve::<crate::newsfeeds::RedditNews>().await?, app.resolve::<Alerts>().await?, app.resolve::<Background>().await?, app.resolve::<LocalTime>().await?)));
            app.singleton(async |app| Ok(crate::downtime::Downtime::new((*app.resolve::<AppConfig>().await?).clone(), (*app.resolve::<Clock>().await?).clone(), app.resolve::<dyn Outbound>().await?, app.resolve::<dyn DiscordApi>().await?, app.resolve::<Background>().await?, app.resolve::<crate::presence::Presence>().await?, app.resolve::<LocalTime>().await?, app.resolve::<dyn crate::downtime::Aloud>().await.ok())));
            // ---- WP8
            app.singleton_as(async |_| Ok(Arc::new(crate::outbound::LiveWebSockets) as Arc<dyn crate::outbound::WebSockets>));
            app.singleton_as(async |app| Ok(Arc::new(crate::tts::LiveTts::new((*app.resolve::<Clock>().await?).clone(), app.resolve::<dyn Outbound>().await?, app.resolve::<dyn crate::outbound::WebSockets>().await?, app.resolve::<AppConfig>().await?.gemini_api_key.clone())) as Arc<dyn crate::tts::Tts>));
            app.singleton(async |app| Ok(crate::clips::Clips::new(app.resolve::<dyn crate::tts::Tts>().await?, (*app.resolve::<Clock>().await?).clone())));
            crate::botvoice::services(app);
        })
        .with_ticks(|ticks, _| {
            // ---- WP2: the leader's term (the gateway, the minute clock, live voice), and shutdown
            ticks.every(laravel::time::ToSpan::seconds(5), crate::shutdown::run).name("leadership").immediately().when(|host| host.is_server());
        })
        .with_middleware(|middleware, _| {
            // behind Caddy, whose health checks send the container's name as Host: any host, as the
            // Node bot (the framework's default trusts only APP_URL's host and answers 400 to the rest)
            middleware.trust_hosts(["*"]);
            // Fastify's answers: its 404 for every wrong method too, bodies up to 1 MiB
            // (routes::shell)
            middleware.append(routes::shell::FastifyShape);
            middleware.append(laravel::http::middleware::LimitBody::bytes(routes::shell::BODY_LIMIT));
        })
        .with_routing(|routing, _| {
            routing.routes(routes::health::routes);
            routing.routes(routes::shell::routes);
            // ---- WP3: /interactions, /ingest, /admin/*, /jokes*
            routing.routes(|r| { routes::interactions::routes(r); routes::admin::routes(r); routes::jokes::routes(r); });
            // ---- WP7: /news/*
            routing.routes(routes::news::routes);
            routing.routes(routes::spontaneous::routes); // WP6
            // ---- WP8: /admin/voicedrill
            routing.routes(routes::voicedrill::routes);
        })
        .booted(async |app| {
            // a missing variable stops startup, naming them all (config.ts)
            app.resolve::<AppConfig>().await?;
            app.resolve::<Lifecycle>().await?;
            crate::leadership::report_to_health(&*app.resolve::<Lifecycle>().await?, app.resolve::<crate::presence::Presence>().await?, app.resolve::<crate::scheduler::Ticker>().await?);
            Ok(())
        })
}

pub fn create() -> Application {
    configure().create()
}
