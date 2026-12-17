//! Volna's HTTP process entry point.
//!
//! `VOLNA_BIND` selects the listen address. Local execution defaults to loopback
//! and the Docker image sets its own address to listen inside the container.
//! `VOLNA_REDIS_URL` enables the metadata cache when Redis answers at startup.

mod cache;
mod http_log;
mod lavalink;
mod logging;
mod outbound;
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
    logging::init()?;

    let bind = env::var("VOLNA_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let outbound = outbound::Outbound::from_env()?;
    let mut providers = Providers::default();
    // Never include reqwest builder errors: they may contain proxy addresses.
    let client_error = |_| std::io::Error::other("outbound HTTP client initialization failed");
    providers.register(SoundCloud::with_transport(outbound.soundcloud()).map_err(client_error)?);
    providers.register(YandexMusic::with_transport(outbound.yandex_music()).map_err(client_error)?);
    let youtube = YouTube::with_transport(outbound.youtube()).map_err(client_error)?;
    providers.register(youtube.clone());
    providers.register(
        Spotify::with_playback_and_transport(
            outbound.spotify(),
            providers.clone(),
            move |track, artist, format| {
                let youtube = youtube.clone();
                Box::pin(async move {
                    youtube
                        .open_music(&track.title, artist.as_deref(), format)
                        .await
                })
            },
        )
        .map_err(client_error)?,
    );

    let metadata_cache = cache::open_metadata_cache().await?;
    let listener = TcpListener::bind(&bind).await?;
    log::info!("Volna listening on {}", listener.local_addr()?);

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
