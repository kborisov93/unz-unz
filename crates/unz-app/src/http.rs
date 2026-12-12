//! Lets `img("https://…")` load pictures (cover art). GPUI fetches them through
//! an `HttpClient` the app hands it, and GPUI Kit ships none for the desktop, so
//! this is a small one over `ureq`, the HTTP library unz-core already uses.
//!
//! `ureq` blocks, so each request runs on its own thread and the result is sent
//! back over a one-shot channel, which is a future GPUI can `.await`.

use std::time::Duration;

use futures::future::BoxFuture;
use gpui_kit::http_client::http::{HeaderValue, Method, Request, Response};
use gpui_kit::http_client::{AsyncBody, HttpClient, Url};

/// Pictures are small; refuse anything bigger than this.
const MAX_BYTES: u64 = 20 * 1024 * 1024;

pub struct UreqClient {
    agent: ureq::Agent,
}

impl UreqClient {
    pub fn new() -> UreqClient {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false) // a 404 is an answer, not a failure
            .build();
        UreqClient { agent: config.into() }
    }
}

impl HttpClient for UreqClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        None
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(&self, request: Request<AsyncBody>) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let agent = self.agent.clone();
        let (method, uri) = (request.method().clone(), request.uri().to_string());
        let (tx, rx) = futures::channel::oneshot::channel();
        let spawned = std::thread::Builder::new().name("http".into()).spawn(move || {
            let result = (|| {
                anyhow::ensure!(method == Method::GET, "only GET is supported, not {method}");
                let mut response = agent.get(&uri).call()?;
                let status = response.status().as_u16();
                let bytes = response.body_mut().with_config().limit(MAX_BYTES).read_to_vec()?;
                Ok(Response::builder().status(status).body(AsyncBody::from(bytes))?)
            })();
            tx.send(result).ok(); // the receiver may be gone; nothing to do then
        });
        Box::pin(async move {
            spawned?;
            rx.await?
        })
    }
}
