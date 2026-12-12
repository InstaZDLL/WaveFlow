use std::{
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use tiny_http::{Header, Method, Response, Server};

use super::*;

const CLIENT_ID: &str = "waveflow-desktop";
const CALLBACK: &str = "/wf/callback";

pub(crate) struct Login {
    base: Url,
    listener: Server,
    redirect: String,
    verifier: String,
    state: String,
}

pub(crate) struct Grant(Session);

impl Login {
    pub fn prepare(raw: &str) -> Result<Self> {
        let base = server_base(raw)?;
        let listener = Server::http("127.0.0.1:0")
            .map_err(|_| anyhow!("Could not open the sign-in listener."))?;
        let port = listener
            .server_addr()
            .to_ip()
            .context("Invalid sign-in listener.")?
            .port();
        Ok(Self {
            base,
            listener,
            redirect: format!("http://127.0.0.1:{port}{CALLBACK}"),
            verifier: random_token(),
            state: random_token(),
        })
    }

    pub fn open_url(&self) -> String {
        let mut url = endpoint(&self.base, "/authorize");
        url.query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("redirect_uri", &self.redirect)
            .append_pair(
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes())),
            )
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &self.state)
            .append_pair("device_name", "WaveFlow Native");
        url.into()
    }

    pub fn complete(self, cancelled: &AtomicBool) -> Result<Grant> {
        let code = self.wait(cancelled)?;
        ensure!(!cancelled.load(Relaxed), "Sign-in cancelled.");
        let tokens: Tokens = super::super::on_network(
            async {
                let response = http()?
                    .post(endpoint(&self.base, "/api/v2/oauth/token"))
                    .json(&json!({
                        "client_id": CLIENT_ID,
                        "code": code,
                        "code_verifier": self.verifier,
                        "redirect_uri": self.redirect,
                    }))
                    .send()
                    .await
                    .map_err(|_| anyhow!(UNREACHABLE))?;
                ensure!(
                    response.status().is_success(),
                    "The WaveFlow server refused the sign-in."
                );
                decode(response).await
            },
            18,
        )?;
        ensure!(!cancelled.load(Relaxed), "Sign-in cancelled.");
        ensure!(
            !tokens.access_token.is_empty()
                && !tokens.refresh_token.is_empty()
                && !tokens.user.id.is_empty(),
            "Unexpected reply from the WaveFlow server."
        );
        Ok(Grant(Session::with_tokens(
            uuid::Uuid::new_v4().simple().to_string(),
            self.base.to_string(),
            tokens,
        )))
    }

    fn wait(&self, cancelled: &AtomicBool) -> Result<String> {
        let deadline = Instant::now() + Duration::from_secs(180);
        while Instant::now() < deadline && !cancelled.load(Relaxed) {
            let request = self
                .listener
                .recv_timeout(Duration::from_millis(200))
                .map_err(|_| anyhow!("The sign-in listener stopped."))?;
            let Some(request) = request else { continue };
            let Some((path, query)) = request.url().split_once('?') else {
                let _ = request.respond(Response::empty(404));
                continue;
            };
            if request.method() != &Method::Get || path != CALLBACK {
                let _ = request.respond(Response::empty(404));
                continue;
            }
            let mut code = None;
            let mut state = None;
            let mut denied = false;
            for (key, value) in reqwest::Url::parse(&format!("http://127.0.0.1/{CALLBACK}?{query}"))
                .map_err(|_| anyhow!("Invalid sign-in response."))?
                .query_pairs()
            {
                match key.as_ref() {
                    "code" if code.is_none() => code = Some(value.into_owned()),
                    "state" if state.is_none() => state = Some(value.into_owned()),
                    "code" | "state" | "error" => denied = true,
                    _ => (),
                }
            }
            if state.as_deref() != Some(self.state.as_str()) {
                let _ = request.respond(Response::empty(403));
                continue;
            }
            if denied {
                let _ = request.respond(Response::from_string("Sign-in was cancelled."));
                bail!("Sign-in was declined.");
            }
            if let Some(code) = code.filter(|code| !code.is_empty()) {
                let _ = request.respond(
                    Response::from_string("<!doctype html><title>WaveFlow</title><p>Return to WaveFlow to finish signing in.</p>")
                        .with_header(Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap())
                        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
                        .with_header(Header::from_bytes("Referrer-Policy", "no-referrer").unwrap()),
                );
                return Ok(code);
            }
            let _ = request.respond(Response::empty(404));
        }
        bail!("Sign-in cancelled or timed out.")
    }
}

impl Grant {
    pub fn save(self, settings: &Settings) -> Result<Client> {
        let path = session_path(settings).context("Sign in from a saved local profile.")?;
        let client = Client::from_session(path.clone(), &self.0, settings.offline)?;
        let _guard = SESSION_IO.lock().unwrap();
        persist(&path, &self.0)?;
        Ok(client)
    }
}

fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
