//! Tests for resuming an interrupted package download, against a local HTTP server.
//!
//! ```text
//! cargo test -p piko-net --test resume
//! ```
//!
//! Hermetic, with the harness of `tests/package.rs`: a `TcpListener` on `127.0.0.1:0` answers
//! each connection with the next canned response, and returns the request headers it read, so a
//! test can check the `Range` header a request carried.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    str::FromStr as _,
    sync::atomic::{AtomicU64, Ordering},
};

use alpm_types::PackageFileName;
use piko_net::{Cancel, Event, PackageFetch, Refresher};
use piko_sig::Policy;

mod connection;

const NAME: &str = "foo-1.0.0-1-x86_64.pkg.tar.zst";

/// The package every test downloads: 4096 bytes that differ from one offset to the next.
fn body() -> Vec<u8> {
    (0..4096_u32).map(|n| n.to_le_bytes()[0] ^ n.to_le_bytes()[1]).collect()
}

fn file_name() -> PackageFileName {
    PackageFileName::from_str(NAME).unwrap()
}

fn unsigned() -> Policy {
    Policy::for_package(piko_db::config::SigLevel::default())
}

fn part(cache: &Path) -> PathBuf {
    cache.join(format!("{NAME}.part"))
}

/// One response per connection, in order. Returns the request headers it read, lowercased.
fn serve(responses: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for response in responses {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line.to_ascii_lowercase());
            }
            seen.push(request);
            connection::write_closing(&mut stream, &response);
            let _ = stream.flush();
        }
        seen
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

fn ok(body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

/// A `206` that sends `body[start..]` and says it starts at `claimed`.
fn partial(body: &[u8], start: usize, claimed: usize) -> Vec<u8> {
    let rest = body.get(start..).unwrap();
    let last = claimed.saturating_add(rest.len()).saturating_sub(1);
    let mut out = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes \
         {claimed}-{last}/{}\r\n\r\n",
        rest.len(),
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(rest);
    out
}

/// A `200` that announces all of `body` and sends only its first `sent` bytes.
fn cut(body: &[u8], sent: usize) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body.get(..sent).unwrap());
    out
}

/// Sends a `200` for `body`, with only its first `first` bytes before a pause of two seconds.
fn serve_with_a_pause(body: Vec<u8>, first: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else { return };
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) != 0 && line != "\r\n" {
            line.clear();
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let (start, rest) = body.split_at(first);
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(start);
        let _ = stream.flush();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let _ = stream.write_all(rest);
    });
    format!("http://127.0.0.1:{port}")
}

fn unsatisfiable(length: usize) -> Vec<u8> {
    format!(
        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{length}\r\n\
         Content-Length: 0\r\n\r\n"
    )
    .into_bytes()
}

fn fetch(
    cache: &Path,
    servers: &[String],
    size: Option<u64>,
) -> piko_net::Result<std::path::PathBuf> {
    let file_name = file_name();
    Refresher::default().fetch_package(
        cache,
        PackageFetch::new(&file_name, "core", servers, unsigned()).with_size(size),
        &Cancel::new(),
    )
}

/// The byte a request's `Range` header starts at, if it has one.
fn range(request: &str) -> Option<&str> {
    request.lines().find_map(|line| line.strip_prefix("range: bytes=")).map(str::trim)
}

#[test]
fn a_partial_file_is_resumed_with_a_range_request() {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    std::fs::write(part(cache.path()), body.get(..1000).unwrap()).unwrap();
    let (url, server) = serve(vec![partial(&body, 1000, 1000)]);

    let path = fetch(cache.path(), &[url], Some(body.len() as u64)).unwrap();

    assert_eq!(std::fs::read(path).unwrap(), body);
    assert!(!part(cache.path()).exists(), "the partial file survived the download");
    let seen = server.join().unwrap();
    assert_eq!(range(seen.first().unwrap()), Some("1000-"), "{seen:?}");
}

#[test]
fn a_full_answer_to_a_range_request_replaces_the_partial_file() {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    std::fs::write(part(cache.path()), b"stale bytes").unwrap();
    let (url, server) = serve(vec![ok(&body)]);

    let path = fetch(cache.path(), &[url], None).unwrap();

    assert_eq!(std::fs::read(path).unwrap(), body);
    assert_eq!(range(server.join().unwrap().first().unwrap()), Some("11-"));
}

/// Bytes that do not start where the partial file ends would leave a gap or an overlap.
#[test]
fn a_range_that_starts_elsewhere_is_refused_and_the_next_server_serves() {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    std::fs::write(part(cache.path()), body.get(..1000).unwrap()).unwrap();
    let (wrong, wrong_server) = serve(vec![partial(&body, 1000, 0)]);
    let (right, right_server) = serve(vec![partial(&body, 1000, 1000)]);

    let path = fetch(cache.path(), &[wrong, right], Some(body.len() as u64)).unwrap();

    assert_eq!(std::fs::read(path).unwrap(), body);
    assert_eq!(range(wrong_server.join().unwrap().first().unwrap()), Some("1000-"));
    assert_eq!(range(right_server.join().unwrap().first().unwrap()), Some("1000-"));
}

/// A `416` says the partial file is not a prefix of the server's file. The same server is asked
/// for all of it: a package named by URL has no other server.
#[test]
fn an_unsatisfiable_range_starts_over() {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    std::fs::write(part(cache.path()), vec![0_u8; 5000]).unwrap();
    let (url, server) = serve(vec![unsatisfiable(body.len()), ok(&body)]);

    let path = fetch(cache.path(), &[url], None).unwrap();

    assert_eq!(std::fs::read(path).unwrap(), body);
    let seen = server.join().unwrap();
    assert_eq!(range(seen.first().unwrap()), Some("5000-"), "{seen:?}");
    assert_eq!(range(seen.get(1).unwrap()), None, "{seen:?}");
}

/// The server is deliberately not joined: it is never dialled, so it waits forever.
#[test]
fn a_partial_file_of_the_declared_size_is_not_requested_again() {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    std::fs::write(part(cache.path()), &body).unwrap();
    let (url, server) = serve(vec![ok(b"must not be asked")]);

    let path = fetch(cache.path(), &[url], Some(body.len() as u64)).unwrap();

    assert_eq!(std::fs::read(path).unwrap(), body);
    assert!(!server.is_finished(), "a complete partial file was requested again");
}

#[test]
fn a_transfer_cut_on_one_mirror_resumes_on_the_next() {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    let (first, first_server) = serve(vec![cut(&body, 1500)]);
    let (second, second_server) = serve(vec![partial(&body, 1500, 1500)]);

    let path = fetch(cache.path(), &[first, second], Some(body.len() as u64)).unwrap();

    assert_eq!(std::fs::read(path).unwrap(), body);
    assert_eq!(range(first_server.join().unwrap().first().unwrap()), None);
    assert_eq!(range(second_server.join().unwrap().first().unwrap()), Some("1500-"));
}

/// The bytes already present count toward `%CSIZE%`. A resumed download never grows past what
/// one download in a single attempt could, and its bytes are dropped when it tries.
///
/// The server does not give the size of its file, so only the bytes that arrive can show it.
#[test]
fn the_bound_counts_the_bytes_already_present() {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    std::fs::write(part(cache.path()), body.get(..1000).unwrap()).unwrap();
    let mut answer = b"HTTP/1.1 206 Partial Content\r\nConnection: close\r\n\
        Content-Range: bytes 1000-4195/*\r\n\r\n"
        .to_vec();
    answer.extend_from_slice(body.get(1000..).unwrap());
    answer.extend_from_slice(&[0_u8; 100]);
    let (url, server) = serve(vec![answer]);

    let error = fetch(cache.path(), &[url], Some(body.len() as u64)).unwrap_err();

    let text = format!("{error:?}");
    assert!(text.contains("larger than the 4096 bytes its repository declares"), "{text}");
    assert!(!part(cache.path()).exists(), "the bytes of an oversized download were kept");
    assert!(!cache.path().join(NAME).exists());
    drop(server.join());
}

/// A server whose file has another size than the package cannot continue it, and says nothing
/// about the bytes already received. They stay, for the next server.
#[test]
fn a_server_with_a_file_of_another_size_leaves_the_partial_file_alone() {
    let body = body();
    let mut longer = body.clone();
    longer.extend_from_slice(&[0_u8; 100]);
    let shorter = body.get(..2000).unwrap();
    let size = Some(body.len() as u64);
    for answer in [
        partial(&longer, 1000, 1000),
        partial(shorter, 1000, 1000),
        ok(b"<html>please log in</html>"),
    ] {
        let cache = tempfile::tempdir().unwrap();
        std::fs::write(part(cache.path()), body.get(..1000).unwrap()).unwrap();
        let (other, other_server) = serve(vec![answer]);
        let (right, right_server) = serve(vec![partial(&body, 1000, 1000)]);

        let path = fetch(cache.path(), &[other, right], size).unwrap();

        assert_eq!(std::fs::read(path).unwrap(), body);
        drop(other_server.join());
        assert_eq!(range(right_server.join().unwrap().first().unwrap()), Some("1000-"));
    }
}

/// The bytes counted by the events of one download, and the total they are shown against: the
/// size of the package without what `part` held, plus what was thrown away.
fn counted(servers: &[String], held: usize) -> (u64, u64) {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    if held > 0 {
        std::fs::write(part(cache.path()), body.get(..held).unwrap()).unwrap();
    }
    let received = AtomicU64::new(0);
    let total = AtomicU64::new((body.len().saturating_sub(held)) as u64);
    let file_name = file_name();
    Refresher::default()
        .fetch_package_with_progress(
            cache.path(),
            PackageFetch::new(&file_name, "core", servers, unsigned())
                .with_size(Some(body.len() as u64)),
            &Cancel::new(),
            &|event| match event {
                Event::Progress { bytes, .. } => {
                    received.fetch_add(bytes, Ordering::Relaxed);
                }
                Event::Discarded { bytes, .. } => {
                    total.fetch_add(bytes, Ordering::Relaxed);
                }
                _ => {}
            },
        )
        .unwrap();
    (received.into_inner(), total.into_inner())
}

/// A progress bar ends exactly at its end, whatever was on disk and whichever servers failed.
/// Its total is a plan's download size, which leaves out the bytes already on disk.
#[test]
fn the_progress_of_a_download_ends_at_its_total() {
    let body = body();
    let one = |answer: Vec<u8>| serve(vec![answer]).0;

    // Resumed: only the rest is received, and only the rest is counted.
    assert_eq!(counted(&[one(partial(&body, 1000, 1000))], 1000), (3096, 3096));
    // Cut on one server, and continued on the next.
    let servers = [one(cut(&body, 1500)), one(partial(&body, 1500, 1500))];
    assert_eq!(counted(&servers, 0), (4096, 4096));
    // The next server ignores the range, and sends the first 1500 bytes again.
    assert_eq!(counted(&[one(cut(&body, 1500)), one(ok(&body))], 0), (5596, 5596));
    // The bytes on disk are no prefix of the server's file.
    let (url, _server) = serve(vec![unsatisfiable(4096), ok(&body)]);
    assert_eq!(counted(&[url], 1000), (4096, 4096));
    // Nothing is left to receive.
    assert_eq!(counted(&[one(ok(&body))], 4096), (0, 0));
}

/// The point of a partial file: a cancellation keeps what was received, and the next call
/// continues from there.
#[test]
fn a_cancelled_download_keeps_its_part_file() {
    let cache = tempfile::tempdir().unwrap();
    let body = body();
    let first = serve_with_a_pause(body.clone(), 1000);

    let cancel = Cancel::new();
    let stopper = cancel.clone();
    let file_name = file_name();
    let servers = [first];
    let error = Refresher::default()
        .fetch_package_with_progress(
            cache.path(),
            PackageFetch::new(&file_name, "core", &servers, unsigned()),
            &cancel,
            &|event| {
                if matches!(event, Event::Progress { .. }) {
                    stopper.request();
                }
            },
        )
        .unwrap_err();
    assert!(matches!(error, piko_net::Error::Cancelled), "{error:?}");

    let kept = std::fs::read(part(cache.path())).unwrap();
    assert!(!kept.is_empty(), "the bytes received were not kept");
    assert!(kept.len() < body.len());
    assert_eq!(kept.as_slice(), body.get(..kept.len()).unwrap(), "the kept bytes are not a prefix");
    assert!(!cache.path().join(NAME).exists());

    let (second, second_server) = serve(vec![partial(&body, kept.len(), kept.len())]);
    let path = fetch(cache.path(), &[second], Some(body.len() as u64)).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), body);
    let expected = format!("{}-", kept.len());
    assert_eq!(range(second_server.join().unwrap().first().unwrap()), Some(expected.as_str()));
}
