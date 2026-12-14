//! The web tier's readiness (0057 §9; 0097 §5): `/readyz` on the admin listener is not
//! ready unless the API reports an `api_version` of the major the tier was built against,
//! at its minor or above, and says why.

#![cfg(unix)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};

/// The binary's path: nextest's, where the test was run from an archive and the binary is
/// not where it was built; otherwise Cargo's, as built.
macro_rules! bin_exe {
    ($name:literal) => {
        std::env::var_os(concat!("NEXTEST_BIN_EXE_", $name))
            .unwrap_or_else(|| env!(concat!("CARGO_BIN_EXE_", $name)).into())
    };
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// An API that answers every request `200 ok`, with the `api_version` header it is given.
fn api(version: Option<&'static str>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                line.clear();
            }
            let header = version
                .map(|v| format!("Triplespace-Api-Version: {v}\r\n"))
                .unwrap_or_default();
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n{header}\r\nok"
                )
                .as_bytes(),
            );
        }
    });
    port
}

/// The web tier in front of the API at `api_port`; its admin listener's port.
fn web(api_port: u16) -> (Child, u16) {
    let (port, admin) = (free_port(), free_port());
    let mut child = Command::new(bin_exe!("triplespace-web"))
        .args([
            "--api",
            &format!("http://127.0.0.1:{api_port}"),
            "--listen",
            &format!("127.0.0.1:{port}"),
            "--admin-listen",
            &format!("127.0.0.1:{admin}"),
        ])
        .env_remove("TRIPLESPACE_ENV_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the web tier starts");
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let listening = lines
        .by_ref()
        .map_while(Result::ok)
        .any(|l| l.contains(&format!("127.0.0.1:{port}")));
    assert!(listening, "the web tier did not start listening");
    (child, admin)
}

fn get(port: u16, path: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("it accepts");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

// 0057 §9: in front of an API older than it was built against, the tier is not ready
// and says why; in front of one that serves it, it is.
#[test]
fn readyz_follows_the_apis_version() {
    // An API from before `api_version` was reported at `/healthz`.
    let (mut old, admin) = web(api(None));
    let answer = get(admin, "/readyz");
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    assert!(
        answer.contains("not ready: the API does not report its api_version"),
        "{answer}"
    );
    // The tier itself is alive all the same: only readiness follows the API.
    assert!(get(admin, "/healthz").starts_with("HTTP/1.1 200"));
    let _ = old.kill();
    let _ = old.wait();

    // An API of another major.
    let (mut other, admin) = web(api(Some("1.0.0")));
    let answer = get(admin, "/readyz");
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    assert!(answer.contains("another major"), "{answer}");
    let _ = other.kill();
    let _ = other.wait();

    // An API at the tier's major, at a later minor.
    let (mut current, admin) = web(api(Some("0.7.0")));
    let answer = get(admin, "/readyz");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    // The tier's metrics are on the same listener (0057 §11), the response cache's
    // counts among them.
    let metrics = get(admin, "/metrics");
    assert!(metrics.starts_with("HTTP/1.1 200"), "{metrics}");
    assert!(
        metrics.contains("web_response_cache_requests_total{result=\"hit\"} 0"),
        "{metrics}"
    );
    // A second probe within a few seconds is answered from the first: the API was
    // asked once.
    assert!(get(admin, "/readyz").starts_with("HTTP/1.1 200"));
    let metrics = get(admin, "/metrics");
    assert!(
        metrics.contains("web_api_calls_total{outcome=\"ok\"} 1"),
        "two probes, one call to the API: {metrics}"
    );
    let _ = current.kill();
    let _ = current.wait();
}
