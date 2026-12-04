use super::guest::{invitation, parse_target};
use waveflow_core::lan::cert::Identity;
use waveflow_core::lan::code::Code;

#[test]
fn a_target_is_an_address_with_its_port_or_an_invitation() {
    let plain = parse_target(" 192.168.1.20:43399 ").unwrap();
    assert_eq!(plain.addr, "192.168.1.20:43399".parse().unwrap());
    assert_eq!((plain.fingerprint, plain.code), (None, None));
    assert_eq!(
        parse_target("[fd00::2]:9").unwrap().addr,
        "[fd00::2]:9".parse().unwrap()
    );

    let identity = Identity::generate().unwrap();
    let code = Code::parse("ABCD-EFGH").unwrap();
    let link = invitation(
        &["192.168.1.20:43399".parse().unwrap()],
        &identity.fingerprint(),
        &code,
    )
    .unwrap();
    let read = parse_target(&link).unwrap();
    assert_eq!(read.addr, "192.168.1.20:43399".parse().unwrap());
    assert_eq!(read.fingerprint, Some(identity.fingerprint()));
    assert_eq!(read.code.as_deref(), Some("ABCDEFGH"));
    assert!(read.alternatives.is_empty());
    assert_eq!(invitation(&[], &identity.fingerprint(), &code), None);

    // A host on a private VPN too: the link names its LAN address first,
    // then the others, which a join tries when the first does not answer.
    let addresses: Vec<std::net::SocketAddr> = [
        "192.168.1.20:43399",
        "100.101.102.103:43399",
        "10.0.0.5:43399",
        "172.16.0.9:43399",
        "192.168.9.9:43399",
    ]
    .iter()
    .map(|a| a.parse().unwrap())
    .collect();
    let read =
        parse_target(&invitation(&addresses, &identity.fingerprint(), &code).unwrap()).unwrap();
    assert_eq!(read.addr, addresses[0]);
    assert_eq!(read.alternatives, addresses[1..4].to_vec(), "three at most");
    // A pasted link is read under the same bound, a repeat once.
    let pasted = format!(
        "wavesync://192.168.1.20:9/?fp={}&alt=10.0.0.1:9&alt=10.0.0.1:9&alt=192.168.1.20:9&alt=10.0.0.2:9&alt=10.0.0.3:9&alt=10.0.0.4:9",
        identity.fingerprint()
    );
    assert_eq!(
        parse_target(&pasted).unwrap().alternatives,
        ["10.0.0.1:9", "10.0.0.2:9", "10.0.0.3:9"]
            .iter()
            .map(|a| a.parse().unwrap())
            .collect::<Vec<std::net::SocketAddr>>()
    );

    for bad in [
        "",
        "192.168.1.20",
        "host.local:9",
        "wavesync://host.local:9/",
        "wavesync://192.168.1.20/",
        "wavesync://192.168.1.20:9/?fp=xyz",
        "http://192.168.1.20:9/",
        "wavesync://192.168.1.20:9/?alt=host.local:9",
    ] {
        assert!(parse_target(bad).is_err(), "{bad:?}");
    }
}

/// A session asked for while the profile is being closed waits for the close,
/// then is refused: no profile is active any more. With one active, the
/// switch lock is handed over and held.
#[tokio::test]
async fn a_session_asked_for_during_a_profile_close_is_refused() {
    use std::sync::Arc;
    use tokio::sync::{Mutex, RwLock};

    let switch = Arc::new(Mutex::new(()));
    let profile = Arc::new(RwLock::new(Some(1_i64)));

    // The close holds the switch lock while it takes the profile away.
    let closing = switch.clone().lock_owned().await;
    let asked = {
        let (switch, profile) = (switch.clone(), profile.clone());
        tokio::spawn(async move { super::with_a_profile(switch, &profile).await.map(drop) })
    };
    tokio::task::yield_now().await;
    assert!(
        !asked.is_finished(),
        "the request did not wait for the close"
    );
    *profile.write().await = None;
    drop(closing);
    assert!(matches!(
        asked.await.unwrap(),
        Err(crate::error::AppError::NoActiveProfile)
    ));

    *profile.write().await = Some(2);
    let held = super::with_a_profile(switch.clone(), &profile)
        .await
        .unwrap();
    assert!(switch.try_lock().is_err(), "the switch lock is not held");
    drop(held);
    assert!(switch.try_lock().is_ok());
}

/// A load sent without a cover shows the one that came while it was sent;
/// one sent with its cover shows nothing again.
#[test]
fn a_cover_that_came_during_a_load_is_shown_after_it() {
    use super::announce::came_since;
    use std::path::{Path, PathBuf};

    let cached = PathBuf::from("cover.jpg");
    assert_eq!(came_since(None, Some(cached.clone())), Some(cached.clone()));
    assert_eq!(came_since(None, None), None);
    assert_eq!(came_since(Some(Path::new("cover.jpg")), Some(cached)), None);
}
