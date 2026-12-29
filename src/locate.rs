//! Finds the configuration of the local Syncthing and reads its address and API key from it.

use crate::client::{ApiKey, Endpoint};
use crate::problem::{Msg, Problem};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq)]
pub enum Located {
    Found(Endpoint),
    /// No `config.xml` in any of these directories.
    NotFound(Vec<PathBuf>),
    /// Syncthing is set up in a way this application cannot use.
    Unsupported(Problem),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
    Windows,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// Directories where Syncthing 1 and 2 keep `config.xml`, in the order Syncthing checks them.
pub fn candidates(
    os: Os,
    var: impl Fn(&str) -> Option<String>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let var = |name: &str| var(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if let Some(dir) = var("STHOMEDIR") {
        return vec![dir];
    }
    let in_home = |tail: &str| home.map(|home| home.join(tail));
    let found = match os {
        Os::Windows => vec![
            var("LocalAppData").map(|dir| dir.join("Syncthing")),
            var("AppData").map(|dir| dir.join("Syncthing")),
        ],
        Os::MacOs => vec![in_home("Library/Application Support/Syncthing")],
        Os::Linux => vec![
            var("XDG_CONFIG_HOME")
                .map(|dir| dir.join("syncthing"))
                .or_else(|| in_home(".config/syncthing")),
            var("XDG_STATE_HOME")
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("syncthing"))
                .or_else(|| in_home(".local/state/syncthing")),
        ],
    };
    found.into_iter().flatten().collect()
}

pub fn parse_config(xml: &str) -> Located {
    let unsupported = |what: Msg| Located::Unsupported(what.into());
    let unreadable =
        |detail: &str| Located::Unsupported(Problem::new(Msg::ConfigUnreadable, detail));
    let document = match roxmltree::Document::parse(xml) {
        Ok(document) => document,
        Err(error) => return unreadable(&error.to_string()),
    };
    let Some(gui) = document.root_element().children().find(|node| node.has_tag_name("gui")) else {
        return unreadable("no <gui> in config.xml");
    };
    if gui.attribute("enabled") == Some("false") {
        return unsupported(Msg::GuiOff);
    }
    if gui.attribute("tls") == Some("true") {
        return unsupported(Msg::Https);
    }
    let text = |tag: &str| {
        let node = gui.children().find(|node| node.has_tag_name(tag));
        node.and_then(|node| node.text()).unwrap_or("").trim()
    };
    let Some(addr) = loopback(text("address")) else {
        return unsupported(Msg::NotLocal);
    };
    match text("apikey") {
        "" => unsupported(Msg::NoApiKey),
        key => Located::Found(Endpoint { addr, key: ApiKey::new(key) }),
    }
}

/// The loopback address that reaches a GUI listening on `address`, if there is one.
fn loopback(address: &str) -> Option<SocketAddr> {
    let (host, port) = address.rsplit_once(':')?;
    let port = port.parse().ok().filter(|port| *port != 0)?;
    let ip = match host {
        "" | "localhost" => Ipv4Addr::LOCALHOST.into(),
        _ => host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().ok()?,
    };
    let ip = match ip {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip if ip.is_loopback() => ip,
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

/// Reads the configuration, and again only after the file has changed.
pub struct Locator {
    explicit: Option<PathBuf>,
    cached: Option<(PathBuf, SystemTime, Located)>,
}

impl Locator {
    pub fn new(explicit: Option<PathBuf>) -> Self {
        Self { explicit, cached: None }
    }

    pub fn forget(&mut self) {
        self.cached = None;
    }

    pub fn locate(&mut self) -> Located {
        let dirs = match &self.explicit {
            Some(dir) => vec![dir.clone()],
            None => candidates(
                Os::current(),
                |name| std::env::var(name).ok(),
                std::env::home_dir().as_deref(),
            ),
        };
        for dir in &dirs {
            let path = dir.join("config.xml");
            let Ok(modified) = std::fs::metadata(&path).and_then(|meta| meta.modified()) else {
                continue;
            };
            if let Some((cached_path, cached_time, located)) = &self.cached
                && *cached_path == path
                && *cached_time == modified
            {
                return located.clone();
            }
            let located = match std::fs::read_to_string(&path) {
                Ok(xml) => parse_config(&xml),
                Err(error) => {
                    return Located::Unsupported(Problem::new(Msg::ConfigUnreadable, error));
                }
            };
            self.cached = Some((path, modified, located.clone()));
            return located;
        }
        Located::NotFound(dirs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(os: Os, vars: &[(&str, &str)]) -> Vec<PathBuf> {
        let var = |name: &str| {
            vars.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned())
        };
        candidates(os, var, Some(Path::new("/home/u")))
    }

    #[test]
    fn candidate_directories() {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            dirs(Os::Linux, &[]),
            paths(&["/home/u/.config/syncthing", "/home/u/.local/state/syncthing"])
        );
        assert_eq!(
            dirs(Os::Linux, &[("XDG_CONFIG_HOME", "/c"), ("XDG_STATE_HOME", "relative")]),
            paths(&["/c/syncthing", "/home/u/.local/state/syncthing"])
        );
        assert_eq!(dirs(Os::MacOs, &[]), paths(&["/home/u/Library/Application Support/Syncthing"]));
        let windows = dirs(Os::Windows, &[("LocalAppData", "/local"), ("AppData", "/roaming")]);
        assert_eq!(windows, paths(&["/local/Syncthing", "/roaming/Syncthing"]));
        assert_eq!(dirs(Os::Linux, &[("STHOMEDIR", "/st")]), paths(&["/st"]));
    }

    fn config(attributes: &str, address: &str) -> Located {
        parse_config(&format!(
            "<configuration><gui {attributes}><address>{address}</address>\
             <apikey>k</apikey></gui></configuration>"
        ))
    }

    #[test]
    fn gui_address() {
        for (address, expected) in [
            ("127.0.0.1:8384", "127.0.0.1:8384"),
            ("localhost:1", "127.0.0.1:1"),
            ("0.0.0.0:8384", "127.0.0.1:8384"),
            (":8384", "127.0.0.1:8384"),
            ("[::]:8384", "[::1]:8384"),
        ] {
            let Located::Found(endpoint) = config("", address) else { panic!("{address}") };
            assert_eq!(endpoint.addr.to_string(), expected);
        }
        for address in ["192.0.2.1:8384", "/run/st.sock", "unix:///run/st.sock", "", "host:1"] {
            assert!(matches!(config("", address), Located::Unsupported(_)), "{address}");
        }
        assert!(matches!(config("tls=\"true\"", "127.0.0.1:1"), Located::Unsupported(_)));
        assert!(matches!(config("enabled=\"false\"", "127.0.0.1:1"), Located::Unsupported(_)));
    }

    #[test]
    fn missing_configuration_lists_the_directories() {
        let dir = tempfile::tempdir().unwrap();
        let mut locator = Locator::new(Some(dir.path().into()));
        assert_eq!(locator.locate(), Located::NotFound(vec![dir.path().into()]));
    }
}
