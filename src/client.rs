//! Blocking REST client for one Syncthing instance on the loopback interface.

use crate::problem::{Msg, Problem};
use crate::types::*;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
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

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        match error {
            Error::Unreachable(reason) => Self::new(Msg::Unreachable, reason),
            Error::NotSyncthing => Msg::NotSyncthing.into(),
            Error::Auth => Msg::Auth.into(),
            Error::Http(code, text) => Self::new(Msg::Http, format!("{code} {text}")),
            Error::Decode(reason) => Self::new(Msg::Decode, reason),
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

/// The client and the own ID of the Syncthing that answers it. They stay together, so that nothing
/// that is known about one Syncthing is used for another after a new connection.
#[derive(Clone)]
pub struct Session {
    pub client: Client,
    pub own_id: String,
}

impl std::ops::Deref for Session {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.client
    }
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
        decode(self.get_body(path, query, timeout)?)
    }

    fn get_body(
        &self,
        path: &str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<ureq::Body, Error> {
        let request = self
            .agent
            .get(format!("{}{path}", self.base))
            .query_pairs(query.iter().copied())
            .header("X-API-Key", &self.key.0)
            .config()
            .timeout_global(Some(timeout))
            .build();
        checked(request.call())
    }

    fn post(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<ureq::Body, Error> {
        let request = self.agent.post(format!("{}{path}", self.base));
        self.send(request, query, &body.to_string(), timeout)
    }

    fn send(
        &self,
        request: ureq::RequestBuilder<ureq::typestate::WithBody>,
        query: &[(&str, &str)],
        body: &str,
        timeout: Duration,
    ) -> Result<ureq::Body, Error> {
        let request = request
            .query_pairs(query.iter().copied())
            .header("X-API-Key", &self.key.0)
            .header("Content-Type", "application/json")
            .config()
            .timeout_global(Some(timeout))
            .build();
        checked(request.send(body))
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

    /// When each device was connected last.
    pub fn device_statistics(&self) -> Result<BTreeMap<String, DeviceStatistics>, Error> {
        self.get("/rest/stats/device", &[], QUICK)
    }

    /// Folders that other devices offer, by the ID of the folder.
    pub fn pending_folders(&self) -> Result<BTreeMap<String, PendingFolder>, Error> {
        self.get("/rest/cluster/pending/folders", &[], QUICK)
    }

    /// Unknown devices that want to connect, by their IDs.
    pub fn pending_devices(&self) -> Result<BTreeMap<String, PendingDevice>, Error> {
        self.get("/rest/cluster/pending/devices", &[], QUICK)
    }

    /// The devices that announce themselves in the local network, by their IDs, and those whose
    /// addresses Syncthing has looked up.
    pub fn discovery(&self) -> Result<BTreeMap<String, Discovered>, Error> {
        self.get("/rest/system/discovery", &[], QUICK)
    }

    /// The device ID in its usual form, or None when the text is not one.
    pub fn device_id(&self, text: &str) -> Result<Option<String>, Error> {
        #[derive(serde::Deserialize)]
        struct Answer {
            id: Option<String>,
        }
        let answer: Answer = self.get("/rest/svc/deviceid", &[("id", text)], QUICK)?;
        // Syncthing takes no text at all for an ID too.
        Ok(answer.id.filter(|id| !id.is_empty()))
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

    /// The changed files since the entry `since`. Syncthing keeps the last 1000 since its start.
    pub fn changes(&self, since: u64) -> Result<Vec<Event>, Error> {
        let query = [("since", &*since.to_string()), ("timeout", "0")];
        let events: Option<Vec<Event>> = self.get("/rest/events/disk", &query, QUICK)?;
        Ok(events.unwrap_or_default())
    }

    /// The file as this computer has it, or None when it does not.
    pub fn file(&self, folder: &str, path: &str) -> Result<Option<FileVersion>, Error> {
        let query = [("folder", folder), ("file", path)];
        match self.get::<FileVersions>("/rest/db/file", &query, QUICK) {
            Ok(it) => Ok(Some(it.local).filter(|it| !it.name.is_empty() && !it.deleted)),
            // It says 404 about a folder that it does not know too.
            Err(Error::Http(404, text)) if text.starts_with("No such object") => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The first items of the folder that could not be synced.
    pub fn failures(&self, folder: &str) -> Result<Vec<ItemFailure>, Error> {
        let query = [("folder", folder), ("perpage", "100")];
        let answer: FolderFailures = self.get("/rest/folder/errors", &query, QUICK)?;
        Ok(answer.errors)
    }

    /// Looks at the files of the folder now. The error is the one of the folder, if it has any. That
    /// comes at once, but a scan can take hours: it goes on in Syncthing when nobody waits.
    pub fn scan(&self, folder: &str) -> Result<(), Error> {
        let request = self
            .agent
            .post(format!("{}/rest/db/scan", self.base))
            .query("folder", folder)
            .header("X-API-Key", &self.key.0)
            .config()
            .timeout_global(Some(Duration::from_secs(5)))
            .build();
        match request.send_empty() {
            Err(ureq::Error::Timeout(ureq::Timeout::Global | ureq::Timeout::RecvResponse)) => {
                Ok(())
            }
            answer => checked(answer).map(drop),
        }
    }

    pub fn limits(&self) -> Result<Limits, Error> {
        self.get("/rest/config/options", &[], QUICK)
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

    /// The folders of the configuration with everything that Syncthing knows about them. An ID that
    /// comes from another device can have any characters, so a folder is not asked for by its ID.
    pub(crate) fn folders(&self) -> Result<Vec<serde_json::Value>, Error> {
        self.get("/rest/config/folders", &[], QUICK)
    }

    pub(crate) fn device(&self, id: &str) -> Result<serde_json::Value, Error> {
        self.get(&format!("/rest/config/devices/{id}"), &[], QUICK)
    }

    pub fn device_exists(&self, id: &str) -> Result<bool, Error> {
        self.exists(&format!("/rest/config/devices/{id}"))
    }

    fn exists(&self, path: &str) -> Result<bool, Error> {
        match self.get::<serde::de::IgnoredAny>(path, &[], QUICK) {
            Ok(_) => Ok(true),
            Err(Error::Http(404, _)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    // The configuration is changed only by `edit`, which knows the traps of these requests.

    pub(crate) fn post_folder(&self, folder: &serde_json::Value) -> Result<(), Error> {
        self.post("/rest/config/folders", &[], folder, QUICK).map(drop)
    }

    pub(crate) fn patch_folder(&self, id: &str, change: &serde_json::Value) -> Result<(), Error> {
        let request = self.agent.patch(format!("{}{}", self.base, folder_address(id)));
        self.send(request, &[], &change.to_string(), QUICK).map(drop)
    }

    pub(crate) fn delete_folder(&self, id: &str) -> Result<(), Error> {
        self.delete(&folder_address(id), &[])
    }

    pub(crate) fn patch_device(&self, id: &str, change: &serde_json::Value) -> Result<(), Error> {
        let request = self.agent.patch(format!("{}/rest/config/devices/{id}", self.base));
        self.send(request, &[], &change.to_string(), QUICK).map(drop)
    }

    pub(crate) fn post_device(&self, device: &serde_json::Value) -> Result<(), Error> {
        self.post("/rest/config/devices", &[], device, QUICK).map(drop)
    }

    pub(crate) fn delete_device(&self, id: &str) -> Result<(), Error> {
        self.delete(&format!("/rest/config/devices/{id}"), &[])
    }

    pub(crate) fn delete_pending_device(&self, id: &str) -> Result<(), Error> {
        self.delete("/rest/cluster/pending/devices", &[("device", id)])
    }

    pub(crate) fn delete_pending_folder(&self, folder: &str, device: &str) -> Result<(), Error> {
        self.delete("/rest/cluster/pending/folders", &[("folder", folder), ("device", device)])
    }

    pub(crate) fn patch_options(&self, change: &serde_json::Value) -> Result<(), Error> {
        let request = self.agent.patch(format!("{}/rest/config/options", self.base));
        self.send(request, &[], &change.to_string(), QUICK).map(drop)
    }

    fn delete(&self, path: &str, query: &[(&str, &str)]) -> Result<(), Error> {
        let request = self
            .agent
            .delete(format!("{}{path}", self.base))
            .query_pairs(query.iter().copied())
            .header("X-API-Key", &self.key.0)
            .config()
            .timeout_global(Some(QUICK))
            .build();
        checked(request.call()).map(drop)
    }

    /// The whole configuration as Syncthing has written it. There are secrets in it.
    pub(crate) fn config_text(&self) -> Result<String, Error> {
        let mut text = String::new();
        let body = self.get_body("/rest/config", &[], QUICK)?;
        match body.into_reader().read_to_string(&mut text) {
            Ok(_) => Ok(text),
            Err(error) => Err(Error::Unreachable(error.to_string())),
        }
    }

    pub(crate) fn put_config(&self, text: &str) -> Result<(), Error> {
        let request = self.agent.put(format!("{}/rest/config", self.base));
        self.send(request, &[], text, QUICK).map(drop)
    }
}

/// The ID can come from another device and must not lead to another address.
fn folder_address(id: &str) -> String {
    let mut path = "/rest/config/folders/".to_owned();
    for byte in id.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => path.push(byte.into()),
            _ => path.push_str(&format!("%{byte:02X}")),
        }
    }
    path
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
    fn a_folder_id_stays_one_part_of_the_address() {
        assert_eq!(folder_address("abcd-1234"), "/rest/config/folders/abcd-1234");
        let odd = folder_address("../devices/A?b#%я");
        assert_eq!(odd, "/rest/config/folders/%2E%2E%2Fdevices%2FA%3Fb%23%25%D1%8F");
    }

    #[test]
    fn api_key_is_never_in_debug_output() {
        let endpoint =
            Endpoint { addr: ([127, 0, 0, 1], 1).into(), key: ApiKey::new("very-secret") };
        assert!(!format!("{endpoint:?} {:?}", endpoint.key).contains("very-secret"));
    }
}
