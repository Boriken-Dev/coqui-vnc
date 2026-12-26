//! The client on streams, against a server played here.
#![cfg(feature = "tokio")]

use core::time::Duration;

use coqui_vnc::{Client, Credentials, Error, Event, Key, LoginOptions, Options, PixelFormat, Tls};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, duplex};
use tokio::time::timeout;

const SOON: Duration = Duration::from_secs(5);

fn login() -> LoginOptions {
    LoginOptions::new("desk.example").tls(Tls::Never)
}

/// Lets a client in without a password and shows it a desktop of 2 by 1.
async fn welcome(stream: &mut DuplexStream) {
    stream.write_all(b"RFB 003.008\n\x01\x01").await.unwrap();
    let mut answer = [0; 13];
    stream.read_exact(&mut answer).await.unwrap();
    stream.write_all(&[0; 4]).await.unwrap();
    stream.read_exact(&mut [0]).await.unwrap();
    let mut desktop = vec![0, 2, 0, 1];
    // 32 bits, 24 used, true colour of 8 bits each, blue lowest.
    desktop.extend([32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
    desktop.extend(b"\0\0\0\x04desk");
    stream.write_all(&desktop).await.unwrap();
}

/// Reads until `wanted` has been sent.
async fn hear(stream: &mut DuplexStream, wanted: &[u8]) {
    let mut heard = Vec::new();
    while !heard.windows(wanted.len()).any(|part| part == wanted) {
        heard.push(stream.read_u8().await.unwrap());
    }
}

#[tokio::test]
async fn a_picture_arrives_and_a_key_leaves_while_the_client_waits() {
    // So narrow that everything is sent and received in pieces.
    let (near, mut far) = duplex(7);
    let server = tokio::spawn(async move {
        welcome(&mut far).await;
        // One rectangle of raw pixels.
        let update = [
            &[0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0][..],
            &[1, 2, 3, 0, 4, 5, 6, 0],
        ];
        far.write_all(&update.concat()).await.unwrap();
        hear(&mut far, b"\x04\x01\0\0\0\0\0a").await;
        far
    });

    let options = Options::new().pixel_format(PixelFormat::BGRX);
    let mut client = Client::connect(near, login(), options, &mut Credentials::default())
        .await
        .unwrap();
    assert!(!client.is_encrypted());
    let controls = client.controls();
    loop {
        let event = timeout(SOON, client.next_event()).await.unwrap().unwrap();
        if let Some(Event::Updated(_)) = event {
            break;
        }
    }
    let pixels = controls.act(|session| session.picture().pixels().to_vec());
    assert_eq!(pixels, [1, 2, 3, 255, 4, 5, 6, 255]);

    let typing = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        controls.act(|session| session.key(Key::new('a'.into()), true));
        server.await.unwrap()
    });
    // Nothing arrives, so only the notice can make it send.
    let waited = async { while client.next_event().await.unwrap().is_some() {} };
    timeout(SOON, async {
        tokio::join!(waited, async { drop(typing.await.unwrap()) })
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_silent_server_and_a_closed_one_are_told_apart() {
    let limit = Duration::from_millis(50);
    let (near, far) = duplex(100);
    let silent = Client::connect(
        near,
        login().timeout(limit),
        Options::new(),
        &mut Credentials::default(),
    )
    .await;
    assert!(matches!(silent, Err(Error::TimedOut)));

    let (near, other) = duplex(100);
    drop((far, other));
    let closed = Client::connect(near, login(), Options::new(), &mut Credentials::default()).await;
    assert!(matches!(closed, Err(Error::Closed | Error::Io(_))));
}

#[tokio::test(start_paused = true)]
async fn a_server_may_take_its_time_once_the_login_is_accepted() {
    struct Listens(bool);
    impl coqui_vnc::Host for Listens {
        async fn answer(&mut self, _: &coqui_vnc::Question) -> coqui_vnc::Answer {
            coqui_vnc::Answer::Decline
        }

        fn accepted(&mut self) {
            assert!(!self.0);
            self.0 = true;
        }
    }
    let (near, mut far) = duplex(100);
    let server = tokio::spawn(async move {
        far.write_all(b"RFB 003.008\n\x01\x01").await.unwrap();
        far.read_exact(&mut [0; 13]).await.unwrap();
        far.write_all(&[0; 4]).await.unwrap();
        far.read_exact(&mut [0]).await.unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
        let mut desktop = vec![
            0, 2, 0, 1, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0,
        ];
        desktop.extend([0; 5]);
        far.write_all(&desktop).await.unwrap();
        far
    });
    let mut host = Listens(false);
    Client::connect(near, login(), Options::new(), &mut host)
        .await
        .unwrap();
    assert!(host.0);
    drop(server.await.unwrap());
}

#[tokio::test]
async fn nobody_logs_in_where_the_host_declines() {
    struct Nobody;
    impl coqui_vnc::Host for Nobody {
        async fn answer(&mut self, _: &coqui_vnc::Question) -> coqui_vnc::Answer {
            coqui_vnc::Answer::Decline
        }
    }
    let (near, mut far) = duplex(100);
    far.write_all(b"RFB 003.008\n\x01\x02").await.unwrap();
    far.write_all(&[3; 16]).await.unwrap();
    let declined = Client::connect(near, login(), Options::new(), &mut Nobody).await;
    assert!(matches!(declined, Err(Error::Declined)));
    let mut sent = Vec::new();
    far.read_to_end(&mut sent).await.unwrap();
    assert_eq!(sent, b"RFB 003.008\n\x02");
}
