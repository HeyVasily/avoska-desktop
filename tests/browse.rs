//! Reading from a real Syncthing.

mod common;

use avoska_desktop::client::{ApiKey, Client, Endpoint, Error};
use avoska_desktop::worker::browse;
use common::Syncthing;

#[test]
fn wrong_key_and_absent_syncthing_are_told_apart() {
    let mut syncthing = Syncthing::start();
    let endpoint = syncthing.endpoint();
    let wrong = Endpoint { key: ApiKey::new("wrong"), ..endpoint.clone() };
    assert!(matches!(Client::new(&wrong).config(), Err(Error::Auth)));
    syncthing.stop();
    assert!(matches!(Client::new(&endpoint).config(), Err(Error::Unreachable(_))));
}

#[test]
fn another_server_on_the_port_is_not_taken_for_syncthing() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = Endpoint { addr: listener.local_addr().unwrap(), key: ApiKey::new("k") };
    let server = std::thread::spawn(move || {
        let mut stream = listener.accept().unwrap().0;
        let _ = stream.read(&mut [0; 4096]);
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
    });
    assert!(matches!(Client::new(&endpoint).config(), Err(Error::NotSyncthing)));
    server.join().unwrap();
}

#[test]
fn a_scan_that_takes_long_is_no_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = Endpoint { addr: listener.local_addr().unwrap(), key: ApiKey::new("k") };
    // It connects, and the answer does not come.
    assert!(Client::new(&endpoint).scan("f").is_ok());
    drop(listener);
    assert!(Client::new(&endpoint).scan("f").is_err());
}

#[test]
fn one_level_at_a_time_with_unusual_names() {
    let syncthing = Syncthing::start();
    for name in ["b.txt", "A.txt", "dir/sub/deep.txt", "dir/a&b=c #1.txt", "dir/100%+.txt"] {
        syncthing.write(name, "text");
    }
    syncthing.add_folder(&[]);
    let names = |prefix: &str| {
        let entries = browse(&syncthing.client(), "f", prefix).unwrap();
        entries.into_iter().map(|entry| (entry.name, entry.is_dir)).collect::<Vec<_>>()
    };
    let file = |name: &str| (name.to_owned(), false);
    let dir = |name: &str| (name.to_owned(), true);
    assert_eq!(names(""), [dir("dir"), file("A.txt"), file("b.txt")]);
    assert_eq!(names("dir"), [dir("sub"), file("100%+.txt"), file("a&b=c #1.txt")]);
    assert_eq!(names("dir/sub"), [file("deep.txt")]);
    assert_eq!(browse(&syncthing.client(), "f", "dir/sub").unwrap()[0].size, 4);

    let unknown = syncthing.client().browse("other", "").unwrap_err();
    assert!(matches!(unknown, Error::Http(..)), "{unknown:?}");
}
