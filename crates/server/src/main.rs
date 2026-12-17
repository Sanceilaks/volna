//! Volna's HTTP process entry point.
//!
//! `VOLNA_BIND` selects the listen address. Local execution defaults to loopback
//! and the Docker image sets its own address to listen inside the container.
//! `VOLNA_REDIS_URL` enables the metadata cache when Redis answers at startup.

mod cache;
mod http_log;
mod lavalink;
mod routes;
mod stream;
mod ydls;

use std::{env, error::Error};

use tokio::{net::TcpListener, signal};
use volna_core::Providers;
use volna_soundcloud::SoundCloud;
use volna_spotify::Spotify;
use volna_yandex_music::YandexMusic;
use volna_youtube::YouTube;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init()?;

    let bind = env::var("VOLNA_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let metadata_cache = cache::open_metadata_cache().await?;
    let listener = TcpListener::bind(&bind).await?;
    log::info!("Volna listening on {}", listener.local_addr()?);
    let mut providers = Providers::default();
    providers.register(SoundCloud::new());
    providers.register(YandexMusic::new());
    let youtube = YouTube::new();
    providers.register(youtube.clone());
    providers.register(Spotify::with_playback(
        providers.clone(),
        move |track, artist, format| {
            let youtube = youtube.clone();
            Box::pin(async move {
                youtube
                    .open_music(&track.title, artist.as_deref(), format)
                    .await
            })
        },
    ));

    axum::serve(listener, routes::router(providers, metadata_cache))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

/// Tells Axum to stop accepting new connections and drain in-flight requests.
async fn shutdown() {
    #[cfg(unix)]
    {
        // Docker sends SIGTERM on stop. Interactive runs normally receive SIGINT.
        if let Ok(mut terminate) = signal::unix::signal(signal::unix::SignalKind::terminate()) {
            tokio::select! {
                _ = signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
            return;
        }
    }

    // Also covers non-Unix hosts and failure to register the SIGTERM handler.
    let _ = signal::ctrl_c().await;
}
