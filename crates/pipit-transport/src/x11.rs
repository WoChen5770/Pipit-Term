use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rand::RngCore;
use russh::{Channel, client};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub(crate) const AUTH_METHOD: &str = "MIT-MAGIC-COOKIE-1";

const UNAVAILABLE: &str = "X11 forwarding is unavailable. Start XQuartz, VcXsrv, or X410 and configure a local Xauthority cookie.";

#[derive(Clone)]
enum Endpoint {
    Tcp(SocketAddr),
    #[cfg(unix)]
    Unix(PathBuf),
}

pub(crate) struct X11Forward {
    endpoint: Endpoint,
    screen: u32,
    actual: Zeroizing<[u8; 16]>,
    substitute: Zeroizing<[u8; 16]>,
    slots: Arc<Semaphore>,
    stop: CancellationToken,
}

impl X11Forward {
    pub(crate) async fn discover() -> Result<Arc<Self>, &'static str> {
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| default_display());
        let (endpoint, display_number, screen) = parse_display(&display).ok_or(UNAVAILABLE)?;
        let authority = std::env::var_os("XAUTHORITY")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".Xauthority")))
            .ok_or(UNAVAILABLE)?;
        let file = tokio::fs::File::open(authority)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let mut data = Zeroizing::new(Vec::new());
        file.take(256 * 1024)
            .read_to_end(&mut data)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let actual = read_cookie(&data, display_number).ok_or(UNAVAILABLE)?;
        let mut substitute = Zeroizing::new([0; 16]);
        rand::rngs::OsRng
            .try_fill_bytes(&mut *substitute)
            .map_err(|_| UNAVAILABLE)?;
        let state = Arc::new(Self {
            endpoint,
            screen,
            actual: Zeroizing::new(actual),
            substitute,
            slots: Arc::new(Semaphore::new(8)),
            stop: CancellationToken::new(),
        });
        if !state.endpoint.available().await {
            Err(UNAVAILABLE)
        } else {
            Ok(state)
        }
    }

    pub(crate) async fn request(&self, channel: &Channel<client::Msg>) -> Result<(), russh::Error> {
        channel
            .request_x11(
                true,
                false,
                AUTH_METHOD,
                hex::encode(&*self.substitute),
                self.screen,
            )
            .await
    }

    pub(crate) fn open(self: Arc<Self>, channel: Channel<client::Msg>) {
        tokio::spawn(async move {
            let Ok(_permit) = self.slots.clone().try_acquire_owned() else {
                let _ = channel.close().await;
                return;
            };
            let forward = async {
                let mut remote = channel.into_stream();
                let setup = tokio::time::timeout(Duration::from_secs(5), async {
                    let mut header = [0; 12];
                    remote.read_exact(&mut header).await?;
                    let (name, cookie) = setup_sizes(&header).ok_or_else(bad_setup)?;
                    let mut authorization = Zeroizing::new(vec![0; name + cookie]);
                    remote.read_exact(&mut authorization).await?;
                    if !replace_cookie(&mut authorization, name, &self.substitute, &self.actual) {
                        return Err(bad_setup());
                    }
                    Ok::<_, io::Error>((header, authorization))
                })
                .await??;
                match &self.endpoint {
                    Endpoint::Tcp(address) => {
                        let mut local = tokio::net::TcpStream::connect(address).await?;
                        local.write_all(&setup.0).await?;
                        local.write_all(&setup.1).await?;
                        tokio::io::copy_bidirectional(&mut remote, &mut local).await?;
                    }
                    #[cfg(unix)]
                    Endpoint::Unix(path) => {
                        let mut local = tokio::net::UnixStream::connect(path).await?;
                        local.write_all(&setup.0).await?;
                        local.write_all(&setup.1).await?;
                        tokio::io::copy_bidirectional(&mut remote, &mut local).await?;
                    }
                }
                Ok::<_, io::Error>(())
            };
            tokio::select! {
                _ = self.stop.cancelled() => {}
                _ = forward => {}
            }
        });
    }

    pub(crate) fn stop(&self) {
        self.stop.cancel();
    }
}

impl Endpoint {
    async fn available(&self) -> bool {
        tokio::time::timeout(Duration::from_secs(1), async {
            match self {
                Self::Tcp(address) => tokio::net::TcpStream::connect(address).await.is_ok(),
                #[cfg(unix)]
                Self::Unix(path) => tokio::net::UnixStream::connect(path).await.is_ok(),
            }
        })
        .await
        .unwrap_or(false)
    }
}

fn default_display() -> String {
    #[cfg(unix)]
    {
        if let Ok(entries) = std::fs::read_dir("/private/tmp") {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("com.apple.launchd.")
                {
                    let server = entry.path().join("org.xquartz:0");
                    if server.exists() {
                        return server.to_string_lossy().into_owned();
                    }
                }
            }
        }
    }
    ":0".into()
}

fn parse_display(display: &str) -> Option<(Endpoint, u16, u32)> {
    let (host, tail) = display.rsplit_once(':')?;
    let (display_number, screen) = tail.split_once('.').unwrap_or((tail, "0"));
    let number = display_number.parse::<u16>().ok().filter(|&n| n < 256)?;
    let screen = screen.parse::<u32>().ok().filter(|&n| n < 256)?;
    #[cfg(unix)]
    {
        if host.starts_with('/') {
            return Some((
                Endpoint::Unix(format!("{host}:{display_number}").into()),
                number,
                screen,
            ));
        }
        if host.is_empty() || matches!(host, "unix" | "unix/") {
            let path = PathBuf::from(format!("/tmp/.X11-unix/X{number}"));
            if host != "" || path.exists() {
                return Some((Endpoint::Unix(path), number, screen));
            }
        }
    }
    if !matches!(host, "" | "localhost" | "127.0.0.1" | "tcp/localhost") {
        return None;
    }
    Some((
        Endpoint::Tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 6000 + number))),
        number,
        screen,
    ))
}

fn read_cookie(mut data: &[u8], display_number: u16) -> Option<[u8; 16]> {
    fn read_number(data: &mut &[u8]) -> Option<u16> {
        let (number, remainder) = data.split_first_chunk::<2>()?;
        *data = remainder;
        Some(u16::from_be_bytes(*number))
    }
    fn read_field<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
        let length = usize::from(read_number(data)?);
        let (field, remainder) = data.split_at_checked(length)?;
        *data = remainder;
        Some(field)
    }

    let display = display_number.to_string();
    let mut fallback = None;
    while !data.is_empty() {
        let family = read_number(&mut data)?;
        let address = read_field(&mut data)?;
        let number = read_field(&mut data)?;
        let name = read_field(&mut data)?;
        let cookie = read_field(&mut data)?;
        if number != display.as_bytes() || name != AUTH_METHOD.as_bytes() || cookie.len() != 16 {
            continue;
        }
        match family {
            256 => return cookie.try_into().ok(),
            0 if address == [127, 0, 0, 1] => fallback = cookie.try_into().ok(),
            65535 => fallback = fallback.or_else(|| cookie.try_into().ok()),
            _ => {}
        }
    }
    fallback
}

fn setup_sizes(header: &[u8; 12]) -> Option<(usize, usize)> {
    let number = |offset: usize| match header[0] {
        b'l' => Some(u16::from_le_bytes([header[offset], header[offset + 1]])),
        b'B' => Some(u16::from_be_bytes([header[offset], header[offset + 1]])),
        _ => None,
    };
    if number(2)? != 11 || usize::from(number(6)?) != AUTH_METHOD.len() || number(8)? != 16 {
        return None;
    }
    Some((AUTH_METHOD.len().next_multiple_of(4), 16))
}

fn replace_cookie(
    data: &mut [u8],
    name_len: usize,
    substitute: &[u8; 16],
    actual: &[u8; 16],
) -> bool {
    if data.get(..AUTH_METHOD.len()) != Some(AUTH_METHOD.as_bytes()) {
        return false;
    }
    let Some(cookie) = data.get_mut(name_len..) else {
        return false;
    };
    if !bool::from(cookie.ct_eq(substitute)) {
        return false;
    }
    cookie.copy_from_slice(actual);
    true
}

fn bad_setup() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "invalid X11 connection cookie",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_display_and_endianness_are_validated_before_substituting_cookies() {
        assert!(parse_display("external.example:0").is_none());
        assert!(parse_display("localhost:0.1").is_some());
        let mut setup = [0u8; 12];
        setup[0] = b'B';
        setup[3] = 11;
        setup[7] = AUTH_METHOD.len() as u8;
        setup[9] = 16;
        let (name, cookie) = setup_sizes(&setup).unwrap();
        let mut auth = vec![7; name + cookie];
        auth[..AUTH_METHOD.len()].copy_from_slice(AUTH_METHOD.as_bytes());
        assert!(!replace_cookie(&mut auth, name, &[3; 16], &[9; 16]));
        assert!(replace_cookie(&mut auth, name, &[7; 16], &[9; 16]));
        assert_eq!(&auth[name..], &[9; 16]);
    }
}
