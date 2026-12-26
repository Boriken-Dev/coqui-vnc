//! Writes the first picture of a desktop to a file: `look ADDRESS FILE.ppm [USER]`, with the password in `VNC_PASSWORD`.
//! `VNC_QUALITY`, from 0 to 9, lets the server send JPEG.

use std::error::Error;
use std::io::{BufWriter, Write as _};

use coqui_vnc::{Answer, Client, Credentials, Event, Host, LoginOptions, Options, Question};

/// Trusts whatever the server shows, and says so. A program for daily use would remember it instead.
struct Terminal(Credentials);

impl Host for Terminal {
    async fn answer(&mut self, question: &Question) -> Answer {
        match question {
            Question::Certificate { problem, .. } => {
                let problem = problem.as_deref().unwrap_or("nothing is wrong with it");
                eprintln!("the server has a certificate: {problem}");
                Answer::Trust
            }
            Question::ServerKey { fingerprint, .. } => {
                eprintln!("the server has the key {fingerprint}");
                Answer::Trust
            }
            Question::Credentials { .. } => Answer::LogIn(self.0.clone()),
            _ => Answer::Decline,
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let (Some(address), Some(file)) = (arguments.next(), arguments.next()) else {
        return Err("usage: look ADDRESS FILE.ppm [USER]".into());
    };
    let mut host = Terminal(Credentials::new(
        arguments.next().unwrap_or_default(),
        std::env::var("VNC_PASSWORD").unwrap_or_default(),
    ));
    let name = address.rsplit_once(':').map_or(&*address, |(name, _)| name);
    let quality = std::env::var("VNC_QUALITY")
        .ok()
        .and_then(|quality| quality.parse::<u8>().ok());

    let stream = tokio::net::TcpStream::connect(&address).await?;
    // One update has the whole picture.
    let options = Options::new().automatic(false).quality(quality);
    let mut client = Client::connect(stream, LoginOptions::new(name), options, &mut host).await?;
    while let Some(event) = client.next_event().await? {
        if matches!(event, Event::Updated(_)) {
            break;
        }
    }
    let picture = client.controls().act(|session| {
        eprintln!("{:?}", session.name());
        session.picture().clone()
    });
    client.close().await?;

    let mut out = BufWriter::new(std::fs::File::create(file)?);
    writeln!(out, "P6 {} {} 255", picture.width(), picture.height())?;
    for pixel in picture.pixels().as_chunks::<4>().0 {
        out.write_all(&[pixel[2], pixel[1], pixel[0]])?;
    }
    Ok(out.flush()?)
}
