//! The CLI's connection to the daemon on this computer.
//!
//! The commands speak the same typed protocol as every app, with the local
//! access token, so the daemon stays the only writer and every rule applies
//! the same way.
//!
//! The token only ever goes to a loopback address, and only down a TCP
//! connection whose other end proved that it holds the same token
//! (`/loopback-proof`, ADR-179). The proof is signed for that connection's two
//! addresses, so a program that took the port cannot pass on the real daemon's
//! answer either. A connection that ends is never replaced under a request:
//! the command fails, and a new connection starts with a new proof.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures::{SinkExt as _, StreamExt as _};
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, HostId, ProtoError, ResponseBody, ServerFrame,
};
use serde::Deserialize;
use subtle::ConstantTimeEq as _;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::client::Response;
use tokio_tungstenite::tungstenite::handshake::machine::TryParse as _;
use tokio_tungstenite::tungstenite::http::header;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};
use zeroize::Zeroizing;

use super::output;
use crate::config::Config;

/// How long the daemon gets to accept a connection and prove itself.
const CONNECT_WAIT: Duration = Duration::from_secs(5);

/// How long an ordinary request may take.
const ANSWER_WAIT: Duration = Duration::from_secs(60);

/// The largest answer read. A long thread arrives in one message here.
const MAX_ANSWER: usize = 256 * 1024 * 1024;

/// The largest proof read, from a program that is still a stranger.
const MAX_PROOF: usize = 16 * 1024;

/// The most an HTTP answer may spend on its status line and headers.
const MAX_HEAD: usize = 64 * 1024;

/// Why a request got no usable answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RequestError {
    /// The daemon answered no; nothing it says otherwise happened.
    #[error("{}", refusal(.0))]
    Refused(ProtoError),
    /// The answer never came, so the request may or may not have been done.
    #[error("{0}")]
    Lost(String),
}

/// The daemon's words for a refusal, with what to do about it.
pub(super) fn refusal(error: &ProtoError) -> String {
    let text = match &error.hint {
        Some(hint) if !hint.is_empty() => {
            format!("{}. {hint}", error.message.trim_end_matches('.'))
        }
        _ => error.message.clone(),
    };
    output::clean(&text)
}

/// An answer of another kind than the one asked for. Its content is left out:
/// it may be private.
pub(super) fn unexpected() -> anyhow::Error {
    anyhow!(
        "reind answered with something this command does not understand; update rein and try again"
    )
}

/// The daemon's local address and the token for it.
pub(super) struct Endpoint {
    target: SocketAddr,
    token: Zeroizing<String>,
}

/// What `/loopback-proof` answers.
#[derive(Deserialize)]
struct Proof {
    version: String,
    journal_id: String,
    active_turns: u64,
    running_installs: u64,
    uptime_ms: u64,
    proof: String,
    /// Signs `proof` for this connection. Older daemons leave it out.
    connection_proof: Option<String>,
}

/// What `/healthz` answers.
#[derive(Clone, Debug, Deserialize)]
pub(super) struct Health {
    pub(super) version: String,
    #[serde(default)]
    pub(super) threads: u64,
    #[serde(default)]
    pub(super) active_turns: u64,
    #[serde(default)]
    pub(super) uptime_ms: u64,
}

/// A wildcard listener is contacted through its own loopback address.
/// Always verify the daemon before sending credentials, on either bind.
fn local_target(config: &Config) -> Result<SocketAddr> {
    for addr in std::iter::once(config.bind).chain(config.extra_bind) {
        let ip = addr.ip();
        if ip.is_loopback() {
            return Ok(addr);
        }
        if ip.is_unspecified() {
            let loopback = match ip {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            };
            return Ok(SocketAddr::new(loopback, addr.port()));
        }
    }
    bail!(
        "reind listens on {}, which is not this computer's loopback address. The local access token is only sent to 127.0.0.1 or ::1; use a loopback --bind (the default).",
        config.bind
    )
}

/// An HTTP client that never leaves this computer: no proxy from the
/// environment, and no redirect. It picks its own connections, so nothing
/// secret may go through it.
fn http(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .context("prepare the local connection")
}

/// One HTTP answer.
struct Answer {
    status: u16,
    /// The daemon ends the connection after this answer.
    closes: bool,
    body: Vec<u8>,
}

/// Sends one HTTP/1.1 request on an open connection and reads its answer.
///
/// An ordinary HTTP client may open another connection whenever it likes, which
/// is exactly what must not happen between the proof and the token. This only
/// ever uses the stream it is given and follows nothing. It takes the one kind
/// of answer the daemon's local routes give, with a `Content-Length`, and
/// refuses any other, so what is read next always belongs to the next request.
async fn exchange<S>(stream: &mut S, request: &[u8], limit: usize) -> std::io::Result<Answer>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let ended = || std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
    stream.write_all(request).await?;
    stream.flush().await?;

    let mut read = Vec::with_capacity(4096);
    let (head_len, head) = loop {
        if let Some(parsed) = Response::try_parse(&read).map_err(|_| invalid())? {
            break parsed;
        }
        if read.len() >= MAX_HEAD {
            return Err(invalid());
        }
        if stream.read_buf(&mut read).await? == 0 {
            return Err(ended());
        }
    };
    let headers = head.headers();
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    let length = match (lengths.next(), lengths.next()) {
        (Some(length), None) if !headers.contains_key(header::TRANSFER_ENCODING) => length
            .to_str()
            .ok()
            .and_then(|length| length.parse::<usize>().ok())
            .filter(|length| *length <= limit),
        _ => None,
    }
    .ok_or_else(invalid)?;

    let mut body = read.split_off(head_len);
    while body.len() < length {
        if stream.read_buf(&mut body).await? == 0 {
            return Err(ended());
        }
    }
    if body.len() > length {
        return Err(invalid());
    }
    let closes = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|option| option.trim().eq_ignore_ascii_case("close"));
    Ok(Answer {
        status: head.status().as_u16(),
        closes,
        body,
    })
}

impl Endpoint {
    /// Reads where the daemon listens and the token for it.
    pub(super) fn load(config: &Config) -> Result<Self> {
        // Follow the listener announced by this data directory, including
        // an ephemeral port. Still require proof on the very same connection.
        let target = if config
            .data_dir
            .join(crate::serving::SERVING_FILE)
            .try_exists()?
        {
            crate::serving::own_address(&config.data_dir)?
        } else {
            local_target(config)?
        };
        let token = crate::auth::TokenStore::new(&config.data_dir)
            .load()
            .context("read the local access token")?
            .ok_or_else(|| anyhow!("this computer has no access token yet; start reind first"))?;
        // It goes into a header and a URL as it is.
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte);
        if !token.bytes().all(plain) {
            bail!("the local access token is damaged; `reind token --rotate` makes a new one");
        }
        Ok(Self {
            target,
            token: Zeroizing::new(token),
        })
    }

    fn not_running(&self) -> anyhow::Error {
        anyhow!(
            "reind is not running on {}. Start it with `reind serve` (or the desktop app) and try again.",
            self.target
        )
    }

    /// The program on the port is not this computer's daemon, or cannot show it.
    fn stranger(&self) -> anyhow::Error {
        anyhow!(
            "the program on {} could not prove it is this computer's reind, so nothing was sent to it. If reind uses another --data-dir, name it here too.",
            self.target
        )
    }

    fn not_ready(&self) -> anyhow::Error {
        anyhow!("reind on {} is not ready yet; try again", self.target)
    }

    /// Opens a connection whose other end proved that it holds the same token.
    ///
    /// The token may only be sent on the stream this returns. When that ends,
    /// call this again: a new connection may reach another program.
    async fn open(&self) -> Result<TcpStream> {
        tokio::time::timeout(CONNECT_WAIT, self.open_and_verify())
            .await
            .map_err(|_| anyhow!("reind did not answer on {}", self.target))?
    }

    async fn open_and_verify(&self) -> Result<TcpStream> {
        let mut stream = TcpStream::connect(self.target)
            .await
            .map_err(|_| self.not_running())?;
        let (Ok(here), Ok(there)) = (stream.local_addr(), stream.peer_addr()) else {
            return Err(self.not_running());
        };
        let nonce = hex::encode(rand::random::<[u8; 16]>());
        let request = format!(
            "GET /loopback-proof?nonce={nonce} HTTP/1.1\r\nhost: {}\r\naccept: application/json\r\n\r\n",
            self.target
        );
        let answer = exchange(&mut stream, request.as_bytes(), MAX_PROOF)
            .await
            .map_err(|_| self.stranger())?;
        match answer.status {
            200 => {}
            404 => bail!(
                "the program on {} is not this version of reind. Update rein (or stop the other program) and try again.",
                self.target
            ),
            503 => return Err(self.not_ready()),
            _ => return Err(self.stranger()),
        }
        let proof: Proof = serde_json::from_slice(&answer.body).map_err(|_| self.stranger())?;
        let same =
            |expected: &str, given: &str| bool::from(expected.as_bytes().ct_eq(given.as_bytes()));
        let expected = crate::server::hmac_sha256_hex(
            self.token.as_bytes(),
            format!(
                "rein-loopback-proof-v1:{nonce}:{}:{}:{}:{}:{}",
                proof.journal_id,
                proof.version,
                proof.active_turns,
                proof.running_installs,
                proof.uptime_ms
            )
            .as_bytes(),
        );
        if !same(&expected, &proof.proof) {
            return Err(self.stranger());
        }
        // Without this the daemon answered, but perhaps not on this connection.
        let Some(connection_proof) = &proof.connection_proof else {
            bail!(
                "the reind running on {} is older than this command, so nothing was sent to it. Restart it, or update rein, and try again.",
                self.target
            );
        };
        let expected =
            crate::server::connection_proof(self.token.as_bytes(), &nonce, here, there, &expected);
        if !same(&expected, connection_proof) {
            return Err(self.stranger());
        }
        if answer.closes {
            return Err(self.not_ready());
        }
        Ok(stream)
    }

    /// The running daemon's own counts, or `None` when none answers. Sends no
    /// token.
    pub(super) async fn health(&self) -> Option<Health> {
        http(CONNECT_WAIT)
            .ok()?
            .get(format!("http://{}/healthz", self.target))
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()
    }

    /// Posts JSON to one of the daemon's local routes.
    pub(super) async fn post(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let body = serde_json::to_string(body).context("write the request")?;
        let mut stream = self.open().await?;
        let request = Zeroizing::new(format!(
            "POST {path} HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {}\r\naccept: application/json\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            self.target,
            self.token.as_str(),
            body.len()
        ));
        let answer = tokio::time::timeout(
            ANSWER_WAIT,
            exchange(&mut stream, request.as_bytes(), MAX_ANSWER),
        )
        .await
        .ok()
        .and_then(|answer| answer.ok())
        .ok_or_else(|| anyhow!("reind did not answer; a change may still have been made"))?;
        if (200..300).contains(&answer.status) {
            return serde_json::from_slice(&answer.body).map_err(|_| unexpected());
        }
        match serde_json::from_slice::<ProtoError>(&answer.body) {
            Ok(error) => bail!("{}", refusal(&error)),
            Err(_) if answer.status == 404 => {
                bail!("the running reind is too old for this command. Update rein and try again.")
            }
            Err(_) => bail!("reind answered with HTTP {}", answer.status),
        }
    }
}

/// An open connection, past its handshake.
pub(crate) struct Client {
    socket: WebSocketStream<TcpStream>,
    next_id: u64,
    /// The computer the daemon runs on.
    pub(super) host: HostId,
    /// It reads a thread by its newest turns.
    pub(super) thread_tail: bool,
    /// It answers `GetAccountLimits`.
    pub(super) account_limits: bool,
    /// It takes a message with the same id only once.
    pub(super) message_ids: bool,
    /// It answers `Workflow` requests.
    pub(crate) workflows: bool,
}

impl Client {
    /// Connects to the daemon on this computer.
    pub(crate) async fn connect(config: &Config) -> Result<Self> {
        Self::connect_to(&Endpoint::load(config)?).await
    }

    async fn connect_to(endpoint: &Endpoint) -> Result<Self> {
        let stream = endpoint.open().await?;
        let target = endpoint.target;
        let url = Zeroizing::new(format!(
            "ws://{target}/ws?token={}",
            endpoint.token.as_str()
        ));
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_ANSWER))
            .max_frame_size(Some(MAX_ANSWER));
        let (socket, _) = tokio::time::timeout(
            CONNECT_WAIT,
            tokio_tungstenite::client_async_with_config(url.as_str(), stream, Some(limits)),
        )
        .await
        .map_err(|_| anyhow!("reind did not answer on {target}"))?
        // The error itself could name the URL, which holds the token.
        .map_err(|error| match error {
            SocketError::Http(_) => anyhow!(
                "reind on {target} refused this computer's access token. If it uses another --data-dir, name it here too."
            ),
            _ => endpoint.not_running(),
        })?;
        let mut client = Self {
            socket,
            next_id: 1,
            host: HostId::new(""),
            thread_tail: false,
            workspace_updates: false,
            account_limits: false,
            message_ids: false,
            workflows: false,
        };
        let hello = client
            .request(ClientRequest::Hello {
                protocol_version: rein_protocol::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_reind_cli"),
                    name: "reind CLI".into(),
                    platform: std::env::consts::OS.to_owned(),
                    app_version: crate::version().to_owned(),
                },
            })
            .await?;
        let ResponseBody::Hello {
            local_host,
            thread_tail,
            account_limits,
            client_message_ids,
            workflows,
            ..
        } = hello
        else {
            return Err(unexpected());
        };
        client.host = local_host;
        client.thread_tail = thread_tail;
        client.account_limits = account_limits;
        client.message_ids = client_message_ids;
        client.workflows = workflows;
        Ok(client)
    }

    /// Sends one request and waits for its answer.
    pub(super) async fn request(
        &mut self,
        body: ClientRequest,
    ) -> Result<ResponseBody, RequestError> {
        self.request_within(body, ANSWER_WAIT).await
    }

    /// [`Self::request`] with its own time limit.
    pub(crate) async fn request_within(
        &mut self,
        body: ClientRequest,
        wait: Duration,
    ) -> Result<ResponseBody, RequestError> {
        let asked = self.next_id;
        self.next_id += 1;
        let text = serde_json::to_string(&ClientFrame { id: asked, body })
            .map_err(|error| RequestError::Lost(format!("could not write the request: {error}")))?;
        let socket = &mut self.socket;
        let answer = async {
            let closed = || RequestError::Lost("reind closed the connection".into());
            socket
                .send(Message::Text(text.into()))
                .await
                .map_err(|_| closed())?;
            loop {
                let message = match socket.next().await {
                    Some(Ok(message)) => message,
                    Some(Err(_)) | None => return Err(closed()),
                };
                let Message::Text(text) = message else {
                    continue;
                };
                let Ok(ServerFrame::Response { id, result }) =
                    serde_json::from_str::<ServerFrame>(&text)
                else {
                    continue;
                };
                match result {
                    Ok(body) if id == asked => return Ok(body),
                    // A frame the daemon could not read is answered as 0.
                    Err(error) if id == asked || id == 0 => {
                        return Err(RequestError::Refused(error));
                    }
                    _ => {}
                }
            }
        };
        tokio::time::timeout(wait, answer)
            .await
            .unwrap_or_else(|_| Err(RequestError::Lost("reind did not answer in time".into())))
    }

    /// Says goodbye, so the daemon does not log a dropped connection.
    pub(crate) async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(1), self.socket.close(None)).await;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use rein_protocol::ProtoErrorCode;
    use tokio::net::TcpListener;

    use super::*;

    fn target(bind: &str, extra: Option<&str>) -> Result<SocketAddr> {
        local_target(&Config {
            bind: bind.parse().unwrap(),
            extra_bind: extra.map(|extra| extra.parse().unwrap()),
            ..Config::default()
        })
    }

    #[test]
    fn the_token_only_goes_to_a_loopback_address() {
        assert_eq!(
            target("127.0.0.1:47800", None).unwrap(),
            "127.0.0.1:47800".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            target("[::1]:47800", None).unwrap(),
            "[::1]:47800".parse::<SocketAddr>().unwrap()
        );
        // A wildcard bind is still reached and verified through loopback.
        assert_eq!(
            target("0.0.0.0:5000", None).unwrap(),
            "127.0.0.1:5000".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            target("[::]:5000", None).unwrap(),
            "[::1]:5000".parse::<SocketAddr>().unwrap()
        );
        // A LAN bind is never used; a loopback extra bind is.
        assert!(target("192.168.1.20:47800", None).is_err());
        assert!(target("100.64.0.7:47800", Some("10.0.0.2:1")).is_err());
        assert_eq!(
            target("192.168.1.20:47800", Some("127.0.0.1:47801")).unwrap(),
            "127.0.0.1:47801".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn a_refusal_keeps_its_hint_and_loses_control_characters() {
        assert_eq!(
            refusal(&ProtoError::new(
                ProtoErrorCode::Conflict,
                "a turn is \u{1b}[31mrunning.",
                "Wait for it"
            )),
            "a turn is [31mrunning. Wait for it"
        );
    }

    pub(crate) const TOKEN: &str = "ownertoken";

    fn endpoint(target: SocketAddr) -> Endpoint {
        Endpoint {
            target,
            token: Zeroizing::new(TOKEN.into()),
        }
    }

    pub(crate) async fn listen() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap();
        (listener, target)
    }

    /// Reads one request with everything sent along with it, or nothing when
    /// the client hung up.
    pub(crate) async fn heard(stream: &mut TcpStream) -> String {
        let mut read = Vec::new();
        loop {
            // The client sends each request in one write, but it may arrive in parts.
            let text = String::from_utf8_lossy(&read).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |length| length.parse::<usize>().unwrap());
                if body.len() >= length {
                    return text;
                }
            }
            match stream.read_buf(&mut read).await {
                Ok(0) | Err(_) => return text,
                Ok(_) => {}
            }
        }
    }

    /// Everything the client still sends before it hangs up.
    async fn rest(stream: &mut TcpStream) -> String {
        let mut read = Vec::new();
        let _ = stream.read_to_end(&mut read).await;
        String::from_utf8_lossy(&read).into_owned()
    }

    fn answer(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{headers}\r\n{body}",
            body.len()
        )
    }

    /// What the daemon that holds [`TOKEN`] answers a challenge that reached it
    /// on `stream`.
    fn proof(request: &str, stream: &TcpStream) -> serde_json::Value {
        let nonce = request
            .strip_prefix("GET /loopback-proof?nonce=")
            .and_then(|rest| rest.split(' ').next())
            .expect("a challenge");
        let v1 = crate::server::hmac_sha256_hex(
            TOKEN.as_bytes(),
            format!("rein-loopback-proof-v1:{nonce}:j:1:0:0:1").as_bytes(),
        );
        let bound = crate::server::connection_proof(
            TOKEN.as_bytes(),
            nonce,
            stream.peer_addr().unwrap(),
            stream.local_addr().unwrap(),
            &v1,
        );
        serde_json::json!({
            "version": "1",
            "journal_id": "j",
            "active_turns": 0,
            "running_installs": 0,
            "uptime_ms": 1,
            "proof": v1,
            "connection_proof": bound,
        })
    }

    /// Takes one connection and proves itself on it, with `headers` added.
    pub(crate) async fn prove(listener: &TcpListener, headers: &str) -> TcpStream {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = heard(&mut stream).await;
        assert!(!request.contains(TOKEN), "{request}");
        let body = proof(&request, &stream).to_string();
        stream
            .write_all(answer("200 OK", headers, &body).as_bytes())
            .await
            .unwrap();
        stream
    }

    /// Nobody is waiting to be accepted, and nobody comes.
    async fn assert_left_alone(listener: &TcpListener) {
        let wait = Duration::from_millis(200);
        assert!(
            tokio::time::timeout(wait, listener.accept()).await.is_err(),
            "the client opened another connection"
        );
    }

    /// Runs both ways of sending the token, which must fail, and returns why.
    async fn both_fail(endpoint: &Endpoint) -> [String; 2] {
        let post = endpoint.post("/x", &serde_json::json!({})).await;
        let socket = Client::connect_to(endpoint).await;
        [
            post.unwrap_err().to_string(),
            socket.err().expect("no client").to_string(),
        ]
    }

    /// Another program on the port answers the proof with one it cannot have
    /// made. It must never be sent the token.
    #[tokio::test]
    async fn a_stranger_on_the_port_never_gets_the_token() {
        let (listener, target) = listen().await;
        let seen = tokio::spawn(async move {
            let mut seen = String::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                seen += &heard(&mut stream).await;
                let body = r#"{"version":"1","journal_id":"j","active_turns":0,"running_installs":0,"uptime_ms":1,"proof":"00","connection_proof":"00"}"#;
                stream
                    .write_all(answer("200 OK", "", body).as_bytes())
                    .await
                    .unwrap();
                seen += &rest(&mut stream).await;
            }
            assert_left_alone(&listener).await;
            seen
        });
        for error in both_fail(&endpoint(target)).await {
            assert!(error.contains("nothing was sent"), "{error}");
        }
        assert!(!seen.await.unwrap().contains(TOKEN));
    }

    /// A program in front of the real daemon passes the challenge on and the
    /// answer back. The proof is real, but made for the program's connection.
    #[tokio::test]
    async fn a_passed_on_proof_does_not_count() {
        let (daemon, daemon_target) = listen().await;
        let (relay, target) = listen().await;
        tokio::spawn(async move {
            loop {
                let mut stream = prove(&daemon, "").await;
                rest(&mut stream).await;
            }
        });
        let seen = tokio::spawn(async move {
            let mut seen = String::new();
            for _ in 0..2 {
                let (mut client, _) = relay.accept().await.unwrap();
                let mut upstream = TcpStream::connect(daemon_target).await.unwrap();
                let request = heard(&mut client).await;
                let passed = exchange(&mut upstream, request.as_bytes(), MAX_PROOF)
                    .await
                    .unwrap();
                let body = String::from_utf8(passed.body).unwrap();
                client
                    .write_all(answer("200 OK", "", &body).as_bytes())
                    .await
                    .unwrap();
                seen += &rest(&mut client).await;
            }
            seen
        });
        for error in both_fail(&endpoint(target)).await {
            assert!(error.contains("nothing was sent"), "{error}");
        }
        assert_eq!(seen.await.unwrap(), "");
    }

    /// A daemon from before connection proofs looks just like a program that
    /// passes its proof on and drops the new field, so it is refused too.
    #[tokio::test]
    async fn a_proof_without_its_connection_is_not_enough() {
        let (listener, target) = listen().await;
        let seen = tokio::spawn(async move {
            let mut seen = String::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = heard(&mut stream).await;
                let mut body = proof(&request, &stream);
                body.as_object_mut().unwrap().remove("connection_proof");
                stream
                    .write_all(answer("200 OK", "", &body.to_string()).as_bytes())
                    .await
                    .unwrap();
                seen += &rest(&mut stream).await;
            }
            seen
        });
        for error in both_fail(&endpoint(target)).await {
            assert!(error.contains("older than this command"), "{error}");
        }
        assert_eq!(seen.await.unwrap(), "");
    }

    /// The listener is gone before the proof arrives, so only the proven
    /// connection can carry the request.
    #[tokio::test]
    async fn a_post_uses_the_proven_connection() {
        let (listener, target) = listen().await;
        let seen = tokio::spawn(async move {
            let mut stream = prove(&listener, "").await;
            drop(listener);
            let request = heard(&mut stream).await;
            stream
                .write_all(answer("200 OK", "connection: close\r\n", r#"{"ok":true}"#).as_bytes())
                .await
                .unwrap();
            request
        });
        let body = serde_json::json!({"op": "read"});
        let answer = endpoint(target).post("/cli/x", &body).await.unwrap();
        assert_eq!(answer, serde_json::json!({"ok": true}));
        let request = seen.await.unwrap();
        assert!(request.starts_with("POST /cli/x HTTP/1.1\r\n"), "{request}");
        assert!(request.contains(&format!("authorization: Bearer {TOKEN}\r\n")));
        assert!(request.ends_with(&format!("\r\n\r\n{body}")), "{request}");
    }

    #[tokio::test]
    async fn the_socket_uses_the_proven_connection() {
        let (listener, target) = listen().await;
        let seen = tokio::spawn(async move {
            let stream = prove(&listener, "").await;
            drop(listener);
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let hello = socket.next().await.unwrap().unwrap();
            hello.into_text().unwrap().as_str().to_owned()
        });
        // The daemon here hangs up after the greeting.
        assert!(Client::connect_to(&endpoint(target)).await.is_err());
        let hello: ClientFrame = serde_json::from_str(&seen.await.unwrap()).unwrap();
        assert!(matches!(hello.body, ClientRequest::Hello { .. }));
    }

    /// The daemon proves itself and goes away, as in a restart. Whoever has the
    /// port next must not be sent the request that was waiting.
    #[tokio::test]
    async fn an_ended_connection_is_not_replaced() {
        for headers in ["connection: close\r\n", ""] {
            let (listener, target) = listen().await;
            let left_alone = tokio::spawn(async move {
                for _ in 0..2 {
                    drop(prove(&listener, headers).await);
                }
                assert_left_alone(&listener).await;
            });
            both_fail(&endpoint(target)).await;
            left_alone.await.unwrap();
        }
    }

    /// Every new connection is challenged with a nonce of its own, so an old
    /// answer does not open a later one.
    #[tokio::test]
    async fn a_new_connection_needs_a_new_proof() {
        let (listener, target) = listen().await;
        let daemon = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let request = heard(&mut first).await;
            let old = answer("200 OK", "", &proof(&request, &first).to_string());
            first.write_all(old.as_bytes()).await.unwrap();
            let (mut second, _) = listener.accept().await.unwrap();
            assert_ne!(heard(&mut second).await, request);
            second.write_all(old.as_bytes()).await.unwrap();
            rest(&mut second).await
        });
        let endpoint = endpoint(target);
        let _first = endpoint.open().await.unwrap();
        let error = endpoint.open().await.unwrap_err().to_string();
        assert!(error.contains("nothing was sent"), "{error}");
        assert_eq!(daemon.await.unwrap(), "");
    }

    /// Neither the challenge nor a request with the token follows a redirect.
    #[tokio::test]
    async fn redirects_are_not_followed() {
        let (elsewhere, other) = listen().await;
        let location = format!("location: http://{other}/loopback-proof\r\n");

        let (listener, target) = listen().await;
        let moved = answer("307 Temporary Redirect", &location, "");
        let daemon = tokio::spawn(async move {
            let mut seen = String::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                heard(&mut stream).await;
                stream.write_all(moved.as_bytes()).await.unwrap();
                seen += &rest(&mut stream).await;
            }
            for _ in 0..2 {
                let mut stream = prove(&listener, "").await;
                heard(&mut stream).await;
                stream.write_all(moved.as_bytes()).await.unwrap();
            }
            seen
        });
        let endpoint = endpoint(target);
        for error in both_fail(&endpoint).await {
            assert!(error.contains("nothing was sent"), "{error}");
        }
        let [post, _] = both_fail(&endpoint).await;
        assert!(post.contains("HTTP 307"), "{post}");
        assert_eq!(daemon.await.unwrap(), "");
        assert_left_alone(&elsewhere).await;
    }

    #[tokio::test]
    async fn only_an_answer_with_one_clear_end_is_read() {
        async fn read(answer: &str) -> std::io::Result<Answer> {
            let (mut client, mut server) = tokio::io::duplex(4096);
            server.write_all(answer.as_bytes()).await.unwrap();
            server.shutdown().await.unwrap();
            exchange(&mut client, b"GET / HTTP/1.1\r\n\r\n", 8).await
        }
        let good = read("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: Close\r\n\r\nok")
            .await
            .unwrap();
        assert_eq!((good.status, good.closes), (200, true));
        assert_eq!(good.body, b"ok");
        for bad in [
            // No length, two of them, chunks, and over the limit.
            "HTTP/1.1 200 OK\r\n\r\nok",
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\ncontent-length: 3\r\n\r\nok",
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\ntransfer-encoding: chunked\r\n\r\nok",
            "HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nok ok ok ",
            // More than it said, and less.
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok HTTP/1.1 200 OK",
            "HTTP/1.1 200 OK\r\ncontent-length: 3\r\n\r\nok",
            "SSH-2.0-OpenSSH_9.9\r\n",
            "",
        ] {
            assert!(read(bad).await.is_err(), "{bad}");
        }
    }
}
