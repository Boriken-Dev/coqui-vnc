//! The client against real servers. `tools/live.sh` starts some and runs these.
//!
//! `VNC_LIVE` is the address of a server, `VNC_PASSWORD` its password, if any. The picture has to stand still.
#![cfg(feature = "tokio")]

use core::time::Duration;
use std::time::Instant;

use coqui_vnc::{
    Answer, Client, Clipboard, Credentials, Encoding, Error, Event, Feature, Formats, Host, Key,
    LoginOptions, Options, Picture, PixelFormat, Question, ResizeAnswer, Sound, SoundFormat, Tls,
};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// After this long without news, the server has sent all it had.
const QUIET: Duration = Duration::from_millis(700);

/// After this long it is not waited for, even where the server has more: a clock, for example.
const PATIENCE: Duration = Duration::from_secs(5);

/// Trusts every server, and notes what was asked.
struct Anyone {
    who: Credentials,
    asked: Vec<Question>,
}

impl Host for Anyone {
    async fn answer(&mut self, question: &Question) -> Answer {
        self.asked.push(question.clone());
        match question {
            Question::Credentials { .. } => Answer::LogIn(self.who.clone()),
            _ => Answer::Trust,
        }
    }
}

fn address() -> String {
    std::env::var("VNC_LIVE").expect("VNC_LIVE names no server")
}

async fn attempt(
    options: Options,
    tls: Tls,
    password: &str,
) -> (Result<Client<TcpStream>, Error>, Vec<Question>) {
    let stream = TcpStream::connect(address()).await.unwrap();
    stream.set_nodelay(true).unwrap();
    let mut host = Anyone {
        who: Credentials::new("somebody", password),
        asked: Vec::new(),
    };
    let login = LoginOptions::new("localhost").tls(tls);
    let client = Client::connect(stream, login, options, &mut host).await;
    (client, host.asked)
}

async fn open(options: Options) -> Client<TcpStream> {
    let password = std::env::var("VNC_PASSWORD").unwrap_or_default();
    let (client, _) = attempt(options, Tls::default(), &password).await;
    client.unwrap()
}

/// What the server tells until it has nothing more to say, or until `enough`.
async fn until(client: &mut Client<TcpStream>, enough: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut events = Vec::new();
    let start = Instant::now();
    while start.elapsed() < PATIENCE
        && let Ok(event) = timeout(QUIET, client.next_event()).await
    {
        let event = event.unwrap().expect("the server closed the connection");
        let last = enough(&event);
        events.push(event);
        if last {
            break;
        }
    }
    events
}

async fn settle(client: &mut Client<TcpStream>) -> Vec<Event> {
    until(client, |_| false).await
}

/// The whole picture, and how many rectangles came in each encoding.
async fn picture(options: Options) -> (Picture, Vec<(i32, u64)>) {
    let mut client = open(options).await;
    let events = settle(&mut client).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Updated(_)))
    );
    let seen = client.controls().act(|session| {
        let tally = session.tally().iter().map(|(kind, count)| (*kind, *count));
        (session.picture().clone(), tally.collect())
    });
    client.close().await.unwrap();
    seen
}

/// The mean difference of two pictures' bytes, and the largest.
fn difference(one: &Picture, two: &Picture) -> (f64, u8) {
    assert_eq!((one.width(), one.height()), (two.width(), two.height()));
    let pairs = one.pixels().iter().zip(two.pixels());
    let each: Vec<u8> = pairs.map(|(one, two)| one.abs_diff(*two)).collect();
    let sum: u64 = each.iter().copied().map(u64::from).sum();
    (
        sum as f64 / each.len() as f64,
        each.into_iter().max().unwrap_or(0),
    )
}

fn formats() -> [(&'static str, PixelFormat); 6] {
    let small = |bits, maxima: [u16; 3], shifts: [u8; 3]| PixelFormat {
        bits_per_pixel: bits,
        depth: bits,
        big_endian: false,
        true_colour: true,
        red_max: maxima[0],
        green_max: maxima[1],
        blue_max: maxima[2],
        red_shift: shifts[0],
        green_shift: shifts[1],
        blue_shift: shifts[2],
    };
    let rgb565 = small(16, [31, 63, 31], [11, 5, 0]);
    let backwards = |format| PixelFormat {
        big_endian: true,
        ..format
    };
    [
        ("bgrx", PixelFormat::BGRX),
        ("rgbx", PixelFormat::RGBX),
        ("bgrx, high byte first", backwards(PixelFormat::BGRX)),
        ("rgb565", rgb565),
        ("rgb565, high byte first", backwards(rgb565)),
        ("bgr233", small(8, [7, 7, 3], [0, 3, 6])),
    ]
}

#[tokio::test]
#[ignore = "needs a server"]
async fn every_encoding_gives_the_same_picture() {
    let encodings = [
        (vec![Encoding::Rre, Encoding::CopyRect], 2),
        (vec![Encoding::CoRre], 4),
        (vec![Encoding::Hextile], 5),
        (vec![Encoding::Zlib], 6),
        (vec![Encoding::Tight], 7),
        (vec![Encoding::Trle], 15),
        (vec![Encoding::Zrle], 16),
    ];
    let mut wrong = Vec::new();
    for (name, format) in formats() {
        let options =
            |encodings: Vec<Encoding>| Options::new().pixel_format(format).encodings(encodings);
        let (plain, _) = picture(options(vec![Encoding::Raw])).await;
        for (encodings, number) in &encodings {
            let (other, tally) = picture(options(encodings.clone())).await;
            let used = tally.iter().any(|(kind, _)| kind == number);
            let (mean, most) = difference(&plain, &other);
            if !used && name == "bgrx" {
                println!("this server has no {encodings:?}");
            }
            if most > 0 {
                println!("{name}, {encodings:?}: {tally:?}, differs by {most} ({mean:.3})");
                wrong.push((name, *number));
            }
        }
    }
    assert_eq!(wrong, []);
}

#[tokio::test]
#[ignore = "needs a server"]
async fn jpeg_comes_close() {
    // One update, since a server may send a better picture as soon as it has time.
    let options = |encoding| Options::new().encodings([encoding]).automatic(false);
    let (plain, _) = picture(options(Encoding::Raw)).await;
    let mut before = f64::MAX;
    for quality in [1, 5, 9] {
        let (other, tally) = picture(options(Encoding::Tight).quality(quality)).await;
        let (mean, most) = difference(&plain, &other);
        println!("quality {quality}: {tally:?}, differs by {most} ({mean:.3})");
        assert!(mean <= before + 0.1 && mean < 20.0);
        before = mean;
    }
}

#[tokio::test]
#[ignore = "needs a server"]
async fn a_wrong_password_is_told_apart() {
    let (refused, asked) = attempt(Options::new(), Tls::default(), "not this").await;
    let error = refused.err();
    println!("{asked:?}\n{error:?}");
    if asked
        .iter()
        .any(|question| matches!(question, Question::Credentials { .. }))
    {
        assert!(matches!(error, Some(Error::LoginFailed(_))));
    }
}

#[tokio::test]
#[ignore = "needs a server"]
async fn it_tells_what_it_can_do_and_takes_input() {
    let mut client = open(Options::new().relative_pointer(true).continuous(true)).await;
    println!("encrypted: {}", client.is_encrypted());
    for event in settle(&mut client).await {
        match event {
            Event::Updated(parts) => println!("updated {} parts", parts.len()),
            Event::Cursor(cursor) => println!("a pointer of {} by {}", cursor.width, cursor.height),
            other => println!("{other:?}"),
        }
    }
    let controls = client.controls();
    let name = controls.act(|session| {
        for down in [true, false] {
            session.key(Key::new(0xffe5).scancode(0x3a), down);
        }
        session.pointer(10, 20, coqui_vnc::Buttons::LEFT);
        session.pointer(10, 20, coqui_vnc::Buttons::NONE);
        session.name().to_owned()
    });
    println!("{name:?}, after a press of Caps Lock:");
    for event in settle(&mut client).await {
        if !matches!(event, Event::Updated(_)) {
            println!("{event:?}");
        }
    }
    client.close().await.unwrap();
}

#[tokio::test]
#[ignore = "needs a server"]
async fn the_picture_takes_another_size() {
    let mut client = open(Options::new()).await;
    settle(&mut client).await;
    let controls = client.controls();
    if !controls.act(|session| session.supports(Feature::Resize)) {
        println!("this server cannot do that");
        return;
    }
    let size =
        |session: &mut coqui_vnc::Session| (session.picture().width(), session.picture().height());
    let before = controls.act(size);
    for (width, height) in [(801, 603), before] {
        controls
            .act(|session| session.resize(width, height))
            .unwrap();
        for event in settle(&mut client).await {
            if !matches!(event, Event::Updated(_)) {
                println!("{event:?}");
            }
            // A virtual machine without a driver for it says no.
            if matches!(event, Event::ResizeAnswered(answer) if answer != ResizeAnswer::Done) {
                assert_eq!(controls.act(size), before);
                return;
            }
        }
        assert_eq!(controls.act(size), (width, height));
    }
}

#[tokio::test]
#[ignore = "needs a server"]
async fn it_sends_sound() {
    let format = SoundFormat::default();
    let mut client = open(Options::new().sound(format)).await;
    let mut samples = Vec::new();
    let heard = async {
        while samples.len() < format.rate as usize {
            match client.next_event().await.unwrap().unwrap() {
                Event::Sound(Sound::Samples(data)) => samples.extend(
                    // The left side of each pair.
                    data.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|pair| i16::from_le_bytes([pair[0], pair[1]])),
                ),
                Event::Sound(other) => println!("{other:?}"),
                Event::Supports(Feature::Sound) => println!("it can send sound"),
                _ => {}
            }
        }
    };
    if timeout(Duration::from_secs(10), heard).await.is_err() {
        println!(
            "no sound within ten seconds, only {} samples",
            samples.len()
        );
        assert!(std::env::var_os("VNC_TONE").is_none());
        return;
    }
    let rises = samples.windows(2).filter(|two| two[0] < 0 && two[1] >= 0);
    let tone = rises.count() as f64 * f64::from(format.rate) / samples.len() as f64;
    let loudest = samples.iter().map(|sample| sample.unsigned_abs()).max();
    println!("{} samples, {tone:.0} Hz, up to {loudest:?}", samples.len());
    if let Ok(expected) = std::env::var("VNC_TONE") {
        let expected: f64 = expected.parse().unwrap();
        assert!((tone - expected).abs() < expected / 50.0);
    }
    client
        .controls()
        .act(|session| session.stop_sound())
        .unwrap();
    client.close().await.unwrap();
}

#[tokio::test]
#[ignore = "needs a server"]
async fn a_text_goes_through_the_clipboard() {
    let mut client = open(Options::new().clipboard(Formats::ALL)).await;
    settle(&mut client).await;
    let controls = client.controls();
    let text = "año, 日本, two\nlines";
    controls.act(|session| {
        session.offer_clipboard(vec![coqui_vnc::ClipboardItem::Text(text.to_owned())]);
    });
    // `VNC_ECHO` says that something at the server copies what it is given, with "echo: " in front.
    let echoed = until(&mut client, |event| {
        matches!(event, Event::Clipboard(Clipboard::Arrived(_)))
    })
    .await;
    for event in &echoed {
        if !matches!(event, Event::Updated(_)) {
            println!("{event:?}");
        }
    }
    if std::env::var_os("VNC_ECHO").is_some() {
        let expected = coqui_vnc::ClipboardItem::Text(format!("echo: {text}"));
        assert!(echoed.iter().any(|event| {
            matches!(event, Event::Clipboard(Clipboard::Arrived(items)) if items.contains(&expected))
        }));
    }
}
