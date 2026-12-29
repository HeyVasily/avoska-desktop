//! Blocking REST client for one Syncthing instance on the loopback interface.

use crate::types::*;
use serde::de::DeserializeOwned;
use std::io::{BufReader, Read};
use std::net::SocketAddr;
use std::time::Duration;

/// The API key. It has no `Display` and its `Debug` output is redacted, so that it cannot reach
/// a log or an error text by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(redacted)")
    }
}

/// Where Syncthing listens. The address is always a loopback one, see `locate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub addr: SocketAddr,
    pub key: ApiKey,
}

#[derive(Debug)]
pub enum Error {
    /// Nothing answers, or the answer is cut off.
    Unreachable(String),
    /// Something else than Syncthing listens on the port.
    NotSyncthing,
    /// The API key is refused.
    Auth,
    Http(u16, String),
    Decode(String),
}

impl Error {
    /// True when the connection as a whole is unusable, not only this request.
    pub fn is_disconnect(&self) -> bool {
        matches!(self, Self::Unreachable(_) | Self::NotSyncthing | Self::Auth)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(reason) => write!(f, "Syncthing does not answer: {reason}"),
            Self::NotSyncthing => f.write_str("the port is used by another program"),
            Self::Auth => f.write_str("Syncthing refused the API key"),
            Self::Http(code, text) => write!(f, "Syncthing answered {code}: {text}"),
            Self::Decode(reason) => write!(f, "unexpected answer from Syncthing: {reason}"),
        }
    }
}

const QUICK: Duration = Duration::from_secs(20);
/// Browsing or saving in a huge folder keeps Syncthing busy for many seconds.
const SLOW: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    base: String,
    key: ApiKey,
}

impl Client {
    pub fn new(endpoint: &Endpoint) -> Self {
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                // The default reads HTTP_PROXY; the key must not leave this computer.
                .proxy(None)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(2)))
                .build(),
        );
        Self { agent, base: format!("http://{}", endpoint.addr), key: endpoint.key.clone() }
    }

    fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<T, Error> {
        let request = self
            .agent
            .get(format!("{}{path}", self.base))
            .query_pairs(query.iter().copied())
            .header("X-API-Key", &self.key.0)
            .config()
            .timeout_global(Some(timeout))
            .build();
        decode(checked(request.call())?)
    }

    fn post(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<ureq::Body, Error> {
        let request = self
            .agent
            .post(format!("{}{path}", self.base))
            .query_pairs(query.iter().copied())
            .header("X-API-Key", &self.key.0)
            .header("Content-Type", "application/json")
            .config()
            .timeout_global(Some(timeout))
            .build();
        checked(request.send(body.to_string()))
    }

    pub fn system_status(&self) -> Result<SystemStatus, Error> {
        self.get("/rest/system/status", &[], QUICK)
    }

    pub fn version(&self) -> Result<SystemVersion, Error> {
        self.get("/rest/system/version", &[], QUICK)
    }

    pub fn config(&self) -> Result<Config, Error> {
        self.get("/rest/config", &[], QUICK)
    }

    pub fn connections(&self) -> Result<Connections, Error> {
        self.get("/rest/system/connections", &[], QUICK)
    }

    pub fn folder_status(&self, folder: &str) -> Result<FolderStatus, Error> {
        self.get("/rest/db/status", &[("folder", folder)], SLOW)
    }

    pub fn completion(&self, folder: &str, device: &str) -> Result<Completion, Error> {
        let query = [("folder", folder), ("device", device)];
        let mut answer: Completion = self.get("/rest/db/completion", &query, SLOW)?;
        answer.folder = folder.into();
        answer.device = device.into();
        Ok(answer)
    }

    /// Long-polls for events after `since`; `limit` 0 means all of them.
    pub fn events(
        &self,
        mask: &str,
        since: u64,
        limit: u32,
        wait: Duration,
    ) -> Result<Vec<Event>, Error> {
        let query = [
            ("events", mask),
            ("since", &since.to_string()),
            ("limit", &limit.to_string()),
            ("timeout", &wait.as_secs().to_string()),
        ];
        let events: Option<Vec<Event>> =
            self.get("/rest/events", &query, wait + Duration::from_secs(15))?;
        Ok(events.unwrap_or_default())
    }

    /// Direct children of `prefix` in the global tree of the folder.
    pub fn browse(&self, folder: &str, prefix: &str) -> Result<Vec<BrowseEntry>, Error> {
        let query = [("folder", folder), ("prefix", prefix), ("levels", "0")];
        let entries: Option<Vec<BrowseEntry>> = self.get("/rest/db/browse", &query, SLOW)?;
        Ok(entries.unwrap_or_default())
    }

    pub fn ignores(&self, folder: &str) -> Result<Ignores, Error> {
        self.get("/rest/db/ignores", &[("folder", folder)], QUICK)
    }

    /// Writes the lines as they are. Syncthing also stores invalid lines and reports them in
    /// `error`, so the caller has to check the answer.
    pub fn set_ignores(&self, folder: &str, lines: &[String]) -> Result<Ignores, Error> {
        let body = serde_json::json!({ "ignore": lines });
        decode(self.post("/rest/db/ignores", &[("folder", folder)], &body, SLOW)?)
    }

    pub fn set_all_paused(&self, paused: bool) -> Result<(), Error> {
        let path = if paused { "/rest/system/pause" } else { "/rest/system/resume" };
        self.post(path, &[], &serde_json::Value::Null, QUICK).map(drop)
    }

    /// Adds a send-receive folder that is shared with nobody.
    pub fn add_folder(&self, id: &str, label: &str, path: &str) -> Result<(), Error> {
        let body = serde_json::json!({
            "id": id, "label": label, "path": path, "type": "sendreceive",
        });
        self.post("/rest/config/folders", &[], &body, QUICK).map(drop)
    }
}

fn checked(
    answer: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<ureq::Body, Error> {
    let answer = answer.map_err(|error| Error::Unreachable(error.to_string()))?;
    if !answer.headers().contains_key("X-Syncthing-ID") {
        return Err(Error::NotSyncthing);
    }
    let status = answer.status().as_u16();
    let body = answer.into_body();
    match status {
        200..=299 => Ok(body),
        401 | 403 => Err(Error::Auth),
        _ => {
            let mut text = String::new();
            let _ = body.into_reader().take(300).read_to_string(&mut text);
            Err(Error::Http(status, text.trim().to_owned()))
        }
    }
}

/// Parses from the stream: `read_json` of ureq stops at 10 MB, and one flat directory can be
/// larger than that.
fn decode<T: DeserializeOwned>(body: ureq::Body) -> Result<T, Error> {
    serde_json::from_reader(BufReader::new(body.into_reader())).map_err(|error| {
        if error.is_io() {
            Error::Unreachable(error.to_string())
        } else {
            Error::Decode(error.to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_is_never_in_debug_output() {
        let endpoint =
            Endpoint { addr: ([127, 0, 0, 1], 1).into(), key: ApiKey::new("very-secret") };
        assert!(!format!("{endpoint:?} {:?}", endpoint.key).contains("very-secret"));
    }
}
