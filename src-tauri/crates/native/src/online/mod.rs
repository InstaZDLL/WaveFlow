pub mod extensions;
pub mod podcasts;
pub mod radar;
pub mod radio;
pub mod server;

use anyhow::{ensure, Result};
use reqwest::blocking::{Client, Response};
use serde::de::DeserializeOwned;
use std::{io::Read, time::Duration};

pub const USER_AGENT: &str = "WaveFlow Native/0.1 (https://waveflow.app)";

fn http() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(USER_AGENT)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(8))
        .build()?)
}

fn json<T: DeserializeOwned>(response: Response, limit: u64) -> Result<T> {
    let response = response.error_for_status()?;
    ensure!(response.status().is_success(), "Unexpected HTTP response");
    let mut bytes = Vec::new();
    response.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "The response is too large");
    Ok(serde_json::from_slice(&bytes)?)
}

/// Follow the same public-host checks as Web Radio. A manually entered local
/// feed may stay on its own origin; links from directories, imports and
/// redirects to other origins are always public.
async fn open(
    url: reqwest::Url,
    local_origin: Option<reqwest::Url>,
) -> Result<(reqwest::Response, reqwest::Url)> {
    open_range(url, local_origin, None).await
}

async fn open_range(
    mut url: reqwest::Url,
    local_origin: Option<reqwest::Url>,
    start: Option<u64>,
) -> Result<(reqwest::Response, reqwest::Url)> {
    use waveflow_core::podcast::address::{is_fetchable, next_hop};
    for _ in 0..=waveflow_core::podcast::MAX_REDIRECTS {
        ensure!(is_fetchable(&url), "Invalid address");
        let local = local_origin
            .as_ref()
            .is_some_and(|origin| url.origin() == origin.origin());
        let response = radio::request_range(&url, local, start)
            .await
            .map_err(|_| anyhow::anyhow!("Could not reach the server"))?;
        if !response.status().is_redirection() {
            let status = response.status();
            ensure!(status.is_success(), "Server returned HTTP {status}");
            return Ok((response, url));
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|header| header.to_str().ok())
            .ok_or_else(|| anyhow::anyhow!("Invalid redirect"))?;
        url = next_hop(&url, location).map_err(|_| anyhow::anyhow!("Invalid redirect"))?;
    }
    anyhow::bail!("Too many redirects")
}

async fn read(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("The response was interrupted"))?
    {
        ensure!(
            chunk.len() <= limit - bytes.len(),
            "The response is too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn on_network<T>(work: impl std::future::Future<Output = Result<T>>, seconds: u64) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async { tokio::time::timeout(Duration::from_secs(seconds), work).await? })
}
