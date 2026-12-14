//! A real listener and a real guest on the loopback: TLS, the WebSocket and
//! the exchange as they run between two machines.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_rustls::rustls::crypto::{aws_lc_rs, CryptoProvider};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, NamedGroup};
use tokio_tungstenite::tungstenite::Message;

use crate::lan::address::PeerFilter;
use crate::lan::cert::{Fingerprint, Identity, SERVER_NAME};
use crate::lan::client::{self, ClientStream, JoinError, Joined};
use crate::lan::code::Code;
use crate::lan::exchange::GuestExchange;
use crate::lan::handshake::{GuestHandshake, HandshakeRefusal, HostHandshake};
use crate::lan::listener::{Admission, Config, Incoming, Listener};
use crate::lan::{HANDSHAKE_TIMEOUT, HANDSHAKE_VERSION};

const CONTEXT: &str = "test";

struct Host {
    identity: Identity,
    listener: Listener,
    incoming: mpsc::Receiver<Incoming>,
    addr: SocketAddr,
}

async fn host_with(code: Option<&Code>, handshake_timeout: Duration) -> Host {
    host_as(Identity::generate().unwrap(), code, handshake_timeout).await
}

async fn host_as(identity: Identity, code: Option<&Code>, handshake_timeout: Duration) -> Host {
    let (listener, incoming) = Listener::start(
        &identity,
        Config {
            context: CONTEXT.into(),
            allow_private_vpn: false,
            port: 0,
            handshake_timeout,
        },
    )
    .await
    .unwrap();
    listener.set_code(code.cloned());
    let addr = SocketAddr::from(([127, 0, 0, 1], listener.port()));
    Host {
        identity,
        listener,
        incoming,
        addr,
    }
}

async fn host(code: Option<&Code>) -> Host {
    host_with(code, HANDSHAKE_TIMEOUT).await
}

fn filter() -> PeerFilter {
    PeerFilter::new(false, [])
}

fn code(text: &str) -> Code {
    Code::parse(text).unwrap()
}

async fn next(incoming: &mut mpsc::Receiver<Incoming>) -> Incoming {
    tokio::time::timeout(Duration::from_secs(10), incoming.recv())
        .await
        .expect("the listener said nothing")
        .expect("the listener stopped")
}

async fn send_json<T: serde::Serialize>(
    socket: &mut tokio_tungstenite::WebSocketStream<ClientStream>,
    message: &T,
) {
    socket
        .send(Message::text(serde_json::to_string(message).unwrap()))
        .await
        .unwrap();
}

async fn read_host(socket: &mut tokio_tungstenite::WebSocketStream<ClientStream>) -> HostHandshake {
    let Message::Text(text) = socket.next().await.unwrap().unwrap() else {
        panic!("not a text frame");
    };
    serde_json::from_str(text.as_str()).unwrap()
}

#[tokio::test]
async fn a_guest_with_the_code_gets_in_and_both_can_talk() {
    let right = code("ABCDEFGH");
    let mut host = host(Some(&right)).await;
    let mut joined = client::join(host.addr, None, &right, CONTEXT, filter())
        .await
        .unwrap();
    assert_eq!(joined.fingerprint, host.identity.fingerprint());

    let Incoming::Accepted(mut accepted) = next(&mut host.incoming).await else {
        panic!("not admitted");
    };
    assert_eq!(accepted.admission, Admission::Code);
    assert!(accepted.peer.ip().is_loopback());

    joined
        .socket
        .send(Message::text("from the guest"))
        .await
        .unwrap();
    let got = accepted.socket.next().await.unwrap().unwrap();
    assert_eq!(got, Message::text("from the guest"));
    accepted
        .socket
        .send(Message::binary(vec![1u8, 2, 3]))
        .await
        .unwrap();
    let got = joined.socket.next().await.unwrap().unwrap();
    assert_eq!(got, Message::binary(vec![1u8, 2, 3]));
    assert_eq!(host.listener.wrong_codes(), 0);
}

#[tokio::test]
async fn a_wrong_code_is_counted_and_its_sender_waits() {
    let right = code("ABCDEFGH");
    let mut host = host(Some(&right)).await;
    let wrong = client::join(host.addr, None, &code("HGFEDCBA"), CONTEXT, filter()).await;
    assert_eq!(wrong.err(), Some(JoinError::CodeRejected));
    let failed_at = Instant::now();
    assert!(matches!(
        next(&mut host.incoming).await,
        Incoming::WrongCode { total: 1 }
    ));
    assert_eq!(host.listener.wrong_codes(), 1);

    // Even the right code waits now, from the same address; unless the
    // machine was so slow that the second of waiting is already over.
    match client::join(host.addr, None, &right, CONTEXT, filter()).await {
        Err(JoinError::Refused(HandshakeRefusal::RetryLater, Some(wait))) => {
            assert!(wait <= 1_000, "{wait}");
        }
        Ok(_) if failed_at.elapsed() >= Duration::from_millis(900) => {}
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("the right code got in during the wait"),
    }
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    client::join(host.addr, None, &right, CONTEXT, filter())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_pinned_certificate_is_checked_before_anything_is_sent() {
    let right = code("ABCDEFGH");
    let host = host(Some(&right)).await;
    let other = Identity::generate().unwrap().fingerprint();
    let result = client::join(host.addr, Some(other), &right, CONTEXT, filter()).await;
    assert_eq!(result.err(), Some(JoinError::FingerprintMismatch));
    assert_eq!(host.listener.wrong_codes(), 0, "no exchange was attempted");
    let joined = client::join(
        host.addr,
        Some(host.identity.fingerprint()),
        &right,
        CONTEXT,
        filter(),
    )
    .await
    .unwrap();
    assert_eq!(joined.fingerprint, host.identity.fingerprint());
}

/// Somebody else on the network announces a session; the guest types the
/// real host's code into it. The impostor cannot confirm, and the guest stops
/// before sending a confirmation of its own.
#[tokio::test]
async fn an_impostor_without_the_code_is_found_out() {
    let real = code("ABCDEFGH");
    let mut impostor = host(Some(&code("ZZZZZZZZ"))).await;
    let result = client::join(impostor.addr, None, &real, CONTEXT, filter()).await;
    assert_eq!(result.err(), Some(JoinError::CodeRejected));
    // The impostor only sees a guest that stopped.
    assert!(matches!(
        next(&mut impostor.incoming).await,
        Incoming::WrongCode { .. }
    ));
}

#[tokio::test]
async fn a_listener_says_why_it_refuses() {
    let right = code("ABCDEFGH");
    let closed = host(None).await;
    assert_eq!(
        client::join(closed.addr, None, &right, CONTEXT, filter())
            .await
            .err(),
        Some(JoinError::Refused(HandshakeRefusal::Closed, None))
    );
    let open = host(Some(&right)).await;
    assert_eq!(
        client::join(open.addr, None, &right, "phone-link", filter())
            .await
            .err(),
        Some(JoinError::Refused(HandshakeRefusal::Context, None))
    );
    // A new code replaces the old one at once.
    open.listener.set_code(Some(code("JKLMNPQR")));
    assert_eq!(
        client::join(open.addr, None, &right, CONTEXT, filter())
            .await
            .err(),
        Some(JoinError::CodeRejected)
    );
}

/// The host draws a new code while a guest is answering with the old one:
/// a correct answer to the old code opens nothing, and costs the guest no
/// wait.
#[tokio::test]
async fn a_code_withdrawn_while_the_guest_answers_opens_nothing() {
    let right = code("ABCDEFGH");
    let host = host(Some(&right)).await;
    let (mut joined, exporter) =
        client::connect(host.addr, Some(host.identity.fingerprint()), filter())
            .await
            .unwrap();
    let (exchange, message) = GuestExchange::start(&right, CONTEXT);
    send_json(
        &mut joined.socket,
        &GuestHandshake::ExchangeStart {
            version: HANDSHAKE_VERSION,
            context: CONTEXT.into(),
            guest: hex::encode(message),
        },
    )
    .await;
    let HostHandshake::ExchangeReply {
        host: host_message,
        confirm,
    } = read_host(&mut joined.socket).await
    else {
        panic!("not a reply");
    };
    host.listener.set_code(Some(code("JKLMNPQR")));
    let confirm = exchange
        .finish(
            &hex::decode(host_message).unwrap(),
            &hex::decode(confirm).unwrap(),
            &exporter,
        )
        .unwrap();
    send_json(
        &mut joined.socket,
        &GuestHandshake::ExchangeConfirm {
            confirm: hex::encode(confirm),
        },
    )
    .await;
    assert_eq!(
        read_host(&mut joined.socket).await,
        HostHandshake::ExchangeRefused {
            reason: HandshakeRefusal::Expired,
            retry_after_ms: None
        }
    );
    assert_eq!(host.listener.wrong_codes(), 0);
    // And the new code works straight away from the same address.
    client::join(host.addr, None, &code("JKLMNPQR"), CONTEXT, filter())
        .await
        .unwrap();
}

/// Closing admission and opening it again with the same code still ends the
/// exchanges begun before.
#[tokio::test]
async fn closing_admission_ends_the_exchanges_under_way() {
    let right = code("ABCDEFGH");
    let host = host(Some(&right)).await;
    let (mut joined, exporter) =
        client::connect(host.addr, Some(host.identity.fingerprint()), filter())
            .await
            .unwrap();
    let (exchange, message) = GuestExchange::start(&right, CONTEXT);
    send_json(
        &mut joined.socket,
        &GuestHandshake::ExchangeStart {
            version: HANDSHAKE_VERSION,
            context: CONTEXT.into(),
            guest: hex::encode(message),
        },
    )
    .await;
    let HostHandshake::ExchangeReply {
        host: host_message,
        confirm,
    } = read_host(&mut joined.socket).await
    else {
        panic!("not a reply");
    };
    host.listener.set_code(None);
    host.listener.set_code(Some(right.clone()));
    let confirm = exchange
        .finish(
            &hex::decode(host_message).unwrap(),
            &hex::decode(confirm).unwrap(),
            &exporter,
        )
        .unwrap();
    send_json(
        &mut joined.socket,
        &GuestHandshake::ExchangeConfirm {
            confirm: hex::encode(confirm),
        },
    )
    .await;
    assert_eq!(
        read_host(&mut joined.socket).await,
        HostHandshake::ExchangeRefused {
            reason: HandshakeRefusal::Expired,
            retry_after_ms: None
        }
    );
}

/// Start an exchange with the right code and stop after the host's reply:
/// the exchange stays under way, unconfirmed, as long as the socket is held.
async fn silent_after_the_reply(host: &Host, right: &Code) -> Joined {
    let (mut joined, _) = client::connect(host.addr, Some(host.identity.fingerprint()), filter())
        .await
        .unwrap();
    let (_exchange, message) = GuestExchange::start(right, CONTEXT);
    send_json(
        &mut joined.socket,
        &GuestHandshake::ExchangeStart {
            version: HANDSHAKE_VERSION,
            context: CONTEXT.into(),
            guest: hex::encode(message),
        },
    )
    .await;
    assert!(matches!(
        read_host(&mut joined.socket).await,
        HostHandshake::ExchangeReply { .. }
    ));
    joined
}

/// A guest that goes silent after the host's confirmation is counted when its
/// handshake runs out.
#[tokio::test]
async fn a_guest_that_never_confirms_is_counted() {
    let right = code("ABCDEFGH");
    let mut host = host_with(Some(&right), Duration::from_millis(300)).await;
    let joined = silent_after_the_reply(&host, &right).await;
    assert!(matches!(
        next(&mut host.incoming).await,
        Incoming::WrongCode { total: 1 }
    ));
    drop(joined);
}

/// A second attempt from the same address while the first is under way
/// waits for it, whatever is left of any penalty; the first is counted once
/// it ends. The first ends when the test lets it go, never on a clock, so the
/// order of the two does not depend on how loaded the machine is.
#[tokio::test]
async fn a_second_attempt_waits_for_the_one_under_way() {
    let right = code("ABCDEFGH");
    let mut host = host_with(Some(&right), Duration::from_secs(3_600)).await;
    let joined = silent_after_the_reply(&host, &right).await;
    assert_eq!(
        client::join(host.addr, None, &right, CONTEXT, filter())
            .await
            .err(),
        Some(JoinError::Refused(
            HandshakeRefusal::RetryLater,
            Some(1_000)
        ))
    );
    drop(joined);
    assert!(matches!(
        next(&mut host.incoming).await,
        Incoming::WrongCode { total: 1 }
    ));
}

#[tokio::test]
async fn a_returning_guest_is_handed_over_unverified() {
    let mut host = host(None).await;
    let mut joined = client::reconnect(host.addr, host.identity.fingerprint(), filter())
        .await
        .unwrap();
    let first = r#"{"type":"resume","participant":2}"#;
    joined.socket.send(Message::text(first)).await.unwrap();
    let Incoming::Accepted(accepted) = next(&mut host.incoming).await else {
        panic!("not handed over");
    };
    assert_eq!(
        accepted.admission,
        Admission::Unverified {
            first: first.to_string()
        }
    );

    let wrong_pin = Identity::generate().unwrap().fingerprint();
    assert_eq!(
        client::reconnect(host.addr, wrong_pin, filter())
            .await
            .err(),
        Some(JoinError::FingerprintMismatch)
    );
}

#[tokio::test]
async fn a_guest_never_connects_to_a_public_address() {
    let result = client::join(
        "8.8.8.8:9".parse().unwrap(),
        None,
        &code("ABCDEFGH"),
        CONTEXT,
        filter(),
    )
    .await;
    assert_eq!(result.err(), Some(JoinError::NotPrivate));
}

#[tokio::test]
async fn the_listener_answers_on_ipv6_too() {
    // Whether this machine has IPv6 on the loopback at all, asked of the
    // system rather than of the listener: if it has, the listener must answer
    // there.
    if std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0)).is_err() {
        return;
    }
    let right = code("ABCDEFGH");
    let host = host(Some(&right)).await;
    let v6 = SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, host.listener.port()));
    client::join(v6, None, &right, CONTEXT, filter())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_dropped_listener_lets_nobody_in() {
    let right = code("ABCDEFGH");
    let Host {
        listener,
        incoming,
        addr,
        ..
    } = host(Some(&right)).await;
    // Only the listener goes: with the receiver kept, a connection still
    // accepted would get through, so what is checked is the port itself.
    drop(listener);
    let mut closed = false;
    for _ in 0..20 {
        if tokio::net::TcpStream::connect(addr).await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(closed, "the port still takes connections");
    drop(incoming);
}

/// `in_turn` over the addresses `127.0.0.n`, each answering as `answers`
/// says: what came back, where from, and the addresses asked.
async fn join_in_turn(
    answers: &[Result<u8, JoinError>],
) -> (Result<u8, JoinError>, SocketAddr, Vec<SocketAddr>) {
    let candidates: Vec<SocketAddr> = (1..=answers.len())
        .map(|n| SocketAddr::from(([127, 0, 0, n as u8], 1)))
        .collect();
    let mut asked = Vec::new();
    let (result, from) = client::in_turn(&candidates, |addr| {
        asked.push(addr);
        let answer = answers[asked.len() - 1].clone();
        async move { answer }
    })
    .await;
    (result, from, asked)
}

#[tokio::test]
async fn an_address_that_does_not_answer_in_time_is_passed_for_the_next() {
    use JoinError as E;
    // The LAN address, dropped from another network; the VPN's answers.
    let (result, from, asked) = join_in_turn(&[Err(E::TimedOut), Ok(7)]).await;
    assert_eq!(result, Ok(7));
    assert_eq!(from, SocketAddr::from(([127, 0, 0, 2], 1)));
    assert_eq!(asked.len(), 2);
    // Another machine at an address, then nothing, then the host.
    let (result, _, asked) = join_in_turn(&[
        Err(E::FingerprintMismatch),
        Err(E::Unreachable),
        Err(E::NotPrivate),
        Err(E::Tls),
        Ok(1),
    ])
    .await;
    assert_eq!((result, asked.len()), (Ok(1), 5));
}

#[tokio::test]
async fn the_host_refusing_stops_the_addresses_in_turn() {
    use JoinError as E;
    for stop in [
        E::CodeRejected,
        E::Refused(HandshakeRefusal::RetryLater, Some(1_000)),
        E::Protocol,
        E::Closed,
    ] {
        let (result, from, asked) = join_in_turn(&[Err(stop.clone()), Ok(1)]).await;
        assert_eq!(result, Err(stop.clone()));
        assert_eq!(from, SocketAddr::from(([127, 0, 0, 1], 1)));
        assert_eq!(asked.len(), 1, "{stop:?}");
    }
}

#[tokio::test]
async fn none_answering_tells_the_first_failure_that_says_more() {
    use JoinError as E;
    let (result, from, _) = join_in_turn(&[
        Err(E::TimedOut),
        Err(E::FingerprintMismatch),
        Err(E::NotPrivate),
        Err(E::Unreachable),
    ])
    .await;
    assert_eq!(result, Err(E::FingerprintMismatch));
    assert_eq!(
        from,
        SocketAddr::from(([127, 0, 0, 2], 1)),
        "where it was said"
    );
    let (result, _, asked) = join_in_turn(&[Err(E::Unreachable), Err(E::TimedOut)]).await;
    assert_eq!((result, asked.len()), (Err(E::TimedOut), 2));
}

/// The groups a build from before aws-lc-rs had: *ring*'s list, in its order.
const OLDER_GROUPS: [NamedGroup; 3] = [
    NamedGroup::X25519,
    NamedGroup::secp256r1,
    NamedGroup::secp384r1,
];

/// The key exchange group a TLS session settled on, from either end.
fn key_exchange<S>(conn: &rustls::ConnectionCommon<S>) -> NamedGroup {
    conn.negotiated_key_exchange_group()
        .expect("a finished handshake")
        .name()
}

/// A provider that offers only [`OLDER_GROUPS`], so no hybrid group: what
/// the TLS of an older build can agree on, which is all these tests ask.
fn provider_of_an_older_build() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![
        aws_lc_rs::kx_group::X25519,
        aws_lc_rs::kx_group::SECP256R1,
        aws_lc_rs::kx_group::SECP384R1,
    ];
    assert_eq!(
        provider
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect::<Vec<_>>(),
        OLDER_GROUPS
    );
    Arc::new(provider)
}

#[tokio::test]
async fn two_builds_of_today_agree_on_the_hybrid_key_exchange() {
    let right = code("ABCDEFGH");
    let mut host = host(Some(&right)).await;
    let joined = client::join(host.addr, None, &right, CONTEXT, filter())
        .await
        .unwrap();
    let Incoming::Accepted(accepted) = next(&mut host.incoming).await else {
        panic!("not admitted");
    };
    assert_eq!(
        key_exchange(joined.socket.get_ref().get_ref().1),
        NamedGroup::X25519MLKEM768
    );
    assert_eq!(
        key_exchange(accepted.socket.get_ref().get_ref().1),
        NamedGroup::X25519MLKEM768
    );
}

/// A guest from before the change joins a host of today: the host has the
/// guest's groups in its list too, and the two settle on one of them.
#[tokio::test]
async fn a_guest_without_the_hybrid_group_is_still_answered() {
    let host = host(None).await;
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(host.identity.cert_der().to_vec()))
        .unwrap();
    let config = rustls::ClientConfig::builder_with_provider(provider_of_an_older_build())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(host.addr).await.unwrap();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(SERVER_NAME).unwrap(), tcp)
        .await
        .unwrap();
    assert!(OLDER_GROUPS.contains(&key_exchange(tls.get_ref().1)));
}

/// A guest of today joins a host from before the change: the hybrid group
/// it offers first is unknown to the host, which takes one of the others.
#[tokio::test]
async fn a_host_without_the_hybrid_group_is_still_joined() {
    let identity = Identity::generate().unwrap();
    let pin = identity.fingerprint();
    let (chain, key) = identity.rustls_parts();
    let config = rustls::ServerConfig::builder_with_provider(provider_of_an_older_build())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let tls = tokio_rustls::TlsAcceptor::from(Arc::new(config))
            .accept(tcp)
            .await
            .unwrap();
        let group = key_exchange(tls.get_ref().1);
        // The guest's WebSocket upgrade, so that its connection completes.
        let socket = tokio_tungstenite::accept_async(tls).await.unwrap();
        (group, socket)
    });

    let joined = client::reconnect(addr, pin, filter()).await.unwrap();
    let (group, _socket) = served.await.unwrap();
    assert!(OLDER_GROUPS.contains(&group));
    assert_eq!(key_exchange(joined.socket.get_ref().get_ref().1), group);
}

/// A certificate and its key written by a build whose `rcgen` and TLS were
/// on *ring* (the files under `testdata/`, made by `rcgen` 0.14.12 with its
/// `ring` feature): kept by whoever stored them, they are read back by
/// aws-lc-rs, served, and still the fingerprint a peer pinned.
#[tokio::test]
async fn a_certificate_made_before_the_change_still_serves() {
    let cert = include_bytes!("testdata/ring-made-cert.der");
    let key = include_bytes!("testdata/ring-made-key.der");
    let pinned_then: Fingerprint =
        "c6bb17755084066a131eb6b7360e1ce9f98ec8f6d7db9d9b10adb014361133bc"
            .parse()
            .unwrap();
    let identity = Identity::from_der(cert.to_vec(), key.to_vec());
    assert_eq!(identity.fingerprint(), pinned_then);

    let right = code("ABCDEFGH");
    let mut host = host_as(identity, Some(&right), HANDSHAKE_TIMEOUT).await;
    let joined = client::join(host.addr, Some(pinned_then), &right, CONTEXT, filter())
        .await
        .unwrap();
    assert_eq!(joined.fingerprint, pinned_then);
    assert!(matches!(
        next(&mut host.incoming).await,
        Incoming::Accepted(_)
    ));
}
