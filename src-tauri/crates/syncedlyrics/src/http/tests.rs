use super::*;

#[test]
fn redact_strips_userinfo_and_query() {
    assert_eq!(
        redact_url("https://user:secret@host.example/path?token=xyz"),
        "https://host.example/path"
    );
    assert_eq!(
        redact_url("https://lrclib.net/api/get?artist_name=a&track_name=b"),
        "https://lrclib.net/api/get"
    );
    assert_eq!(redact_url("not a url"), "<unparseable url>");
}

#[test]
fn host_allowlist_round_trips() {
    assert!(host_is_allowed("apic-desktop.musixmatch.com"));
    assert!(host_is_allowed("lrclib.net"));
    // Suffix match for CDNs.
    assert!(host_is_allowed("static.musixmatch.com"));
    assert!(host_is_allowed("img.genius.com"));
    // Adjacent but distinct hosts must not slip through.
    assert!(!host_is_allowed("musixmatch.com.attacker.com"));
    assert!(!host_is_allowed("evil.com"));
}

#[test]
fn no_redirect_leads_to_megalobiz() {
    // Megalobiz is asked through a client that follows no redirect, so
    // none of its hosts is in the allowlist: another provider's redirect
    // cannot land there either.
    assert!(!host_is_allowed("api.megalobiz.com"));
    assert!(!host_is_allowed("megalobiz.com"));
    assert!(!host_is_allowed("www.megalobiz.com"));
}

#[tokio::test]
async fn the_client_without_redirects_hands_a_3xx_back() {
    use std::io::{Read, Write};
    // A server answering one request with a redirect to itself.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0u8; 1024];
        let _ = stream.read(&mut request);
        let answer = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/elsewhere\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(answer.as_bytes()).unwrap();
    });
    let client = build_client_without_redirects().unwrap();
    let response = client
        .get(format!("http://127.0.0.1:{port}/search"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FOUND);
    // A followed redirect would have opened a second connection, which
    // nothing accepts: the request would have timed out instead.
    server.join().unwrap();
}

#[test]
fn validate_outbound_url_rejects_off_host() {
    let allowed = &["genius.com"];
    assert!(validate_outbound_url("https://genius.com/song", allowed).is_ok());
    assert!(validate_outbound_url("https://evil.com/song", allowed).is_err());
    assert!(validate_outbound_url("ftp://genius.com/song", allowed).is_err());
    assert!(validate_outbound_url("file:///etc/passwd", allowed).is_err());
    assert!(validate_outbound_url("garbage", allowed).is_err());
}
